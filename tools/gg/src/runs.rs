//! The file a `gg run` keeps about itself, in the target directory beside its lock.
//!
//! The run rewrites the file when what it tells changes, and every [`WRITE`]. The run removes the
//! file as it ends. Other commands and `gg mcp`'s tools read the file while no game answers, to
//! tell a rebuild under way from one that failed. `wait` waits on it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use gg_api::events::{self, BY_PATH, RELOADED};
use gg_api::{Failure, LogEvents, Status};
use serde_json::{Value, json};

use crate::game::{self, Pick};
use crate::{codes, ops};

/// How often the file is written when what it tells hasn't changed, to refresh its `updated`.
const WRITE: Duration = Duration::from_millis(200);

/// How often `wait` reads the file and asks the game whether it looked at its files. The run
/// writes an outcome at once.
const READ: Duration = Duration::from_millis(25);

/// A file unwritten for this long is a killed run's.
const STALE: Duration = Duration::from_secs(5);

/// How long `wait` waits, within its timeout, for a just-started `gg run`'s file. The run writes
/// the file once cargo names the target directory.
const GRACE: Duration = Duration::from_secs(5);

/// The most files `wait` lists the game's last event for. It lists the latest files.
const MOST_FILE_EVENTS: usize = 20;

/// The most warnings `wait` lists after a rebuild.
pub(crate) const MOST_WARNINGS: usize = 20;

/// How many patch and rebuild outcomes the run keeps for `wait` to list.
pub(crate) const MOST_KEPT: usize = 20;

/// The most outcomes `wait` lists. It lists the latest.
const MOST_RELOADS: usize = 10;

/// How many of the game's latest events, at `info` or above, `wait` reads to find those about
/// files.
const FILE_EVENTS_READ: usize = 1_000;

/// The fields `wait` lists of an event about a file, where the event has them.
const FILE_FIELDS: [&str; 15] = [
    "timestamp",
    "level",
    "code",
    "message",
    "path",
    "script",
    "ui",
    "prefab",
    "shader",
    "texture",
    "model",
    "font",
    "sound",
    "music",
    "operations",
];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct State {
    /// The run's phase, one of:
    ///
    /// - `building`: the first build.
    /// - `starting`: before each process serves.
    /// - `running`: each process serves.
    /// - `changed`: sources changed, not yet acted on.
    /// - `patching`.
    /// - `rebuilding`.
    /// - `restarting`: rebuilt, the game stopping to start anew.
    /// - `stopping`.
    /// - `waiting`: the game ended, and the run waits for a change to rebuild it.
    /// - `held`: `gg hold` holds the edits, which the run acts on after `gg release` ([`hold`]).
    pub(crate) phase: &'static str,
    /// Why, as the run's events say.
    pub(crate) why: Option<String>,
    pub(crate) pids: Vec<u32>,
    /// Whether the game's code holds every edit to the watched sources, as of the last look.
    /// `None` while none are watched.
    pub(crate) current: Option<bool>,
    /// The last build's or patch's failure, until one succeeds or an edit undoes it.
    pub(crate) error: Option<Failure>,
    /// The last patch or rebuild that succeeded, as its event told it.
    ///
    /// It has `at`, when it landed (ms since the epoch). It is one of:
    /// - `patched`, with its `files`, `build_ms`, `apply_ms` and `saved_ms` (from the newest
    ///   file's save);
    /// - `restarted`, restarted in place, with its `files`, `why`, `build_ms`, `restart_ms`,
    ///   `saved_ms` and the game's `warnings` as it restored its world;
    /// - `rebuilt`, with its `why` and `build_ms`. A rebuild a save started also has `saved_ms`
    ///   once its game serves again.
    ///
    /// A rebuild's game then starts again from a snapshot.
    pub(crate) reload: Option<Value>,
    /// The latest [`MOST_KEPT`] outcomes, oldest first, each with `at`.
    ///
    /// An outcome is one of:
    /// - [`reload`](Self::reload)'s kind;
    /// - `patch_failed`, `restart_failed` and `rebuild_failed`, with their `error`;
    /// - [`TestCode`](crate::test_code::TestCode)'s `tests_broken` and `tests_fixed`;
    /// - `crashed` and `hung`, a process that ended so, with its first errors and what followed
    ///   (`ended_outcome` in run.rs). The next `wait` fails with it ([`crashed_since`]).
    ///
    /// A rebuild's outcome has `warnings` once its processes ended, restarting for the next.
    pub(crate) reloads: Vec<Value>,
    /// Whether `gg hold` holds the edits ([`hold`]). The phase is `held` only once nothing else
    /// is under way.
    pub(crate) held: bool,
}

impl State {
    pub(crate) fn new(phase: &'static str) -> Self {
        Self {
            phase,
            why: None,
            pids: Vec::new(),
            current: None,
            error: None,
            reload: None,
            reloads: Vec::new(),
            held: false,
        }
    }
}

pub(crate) fn path(target: &Path, package: &str) -> PathBuf {
    target.join(format!("gg-run-{package}.json"))
}

/// The file through which `gg quit` asks the run whose file is `told` to end ([`quit`]). It holds
/// the run's process ID, so a request left over never ends a later run.
fn quit_path(told: &Path) -> PathBuf {
    told.with_extension("quit")
}

/// The file through which `gg rebuild` asks the run whose file is `told` to rebuild the game
/// ([`rebuild`]).
///
/// Like [`quit_path`]'s file, it holds the run's process ID. With `fresh`, the request also asks to
/// start the game afresh. Explicit discards have their own file so a plain request cannot
/// overwrite them or inherit a stale discard.
fn rebuild_path(told: &Path, fresh: bool) -> PathBuf {
    told.with_extension(if fresh { "fresh" } else { "rebuild" })
}

/// The file through which `gg hold` asks the run whose file is `told` to hold the edits
/// ([`hold`]).
///
/// Like [`quit_path`]'s file, it holds the run's process ID. The hold lasts while the file does:
/// `gg release` removes it, and so does the run as it ends.
fn hold_path(told: &Path) -> PathBuf {
    told.with_extension("hold")
}

/// A `gg rebuild` the run took: when (ms since the epoch), and whether it asked to start the game
/// afresh.
///
/// Requests taken together count as one, at the latest time, and afresh if any asked to be.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Asked {
    pub(crate) at: u64,
    pub(crate) fresh: bool,
    /// Only `--fresh --discard` may skip the final check for unsaved changes.
    pub(crate) discard: bool,
}

impl Asked {
    /// This and `other`, as one request.
    pub(crate) fn and(self, other: Asked) -> Asked {
        Asked {
            at: self.at.max(other.at),
            fresh: self.fresh || other.fresh,
            discard: self.discard || other.discard,
        }
    }
}

/// The last 256 named agents keep their place. An older one sees the latest events again.
const MOST_AGENTS: usize = 256;

/// Each `gg wait` is a new process. The run owns this file beside its own, which it rewrites
/// from memory. Plain `gg` keeps its original fields. Named agents have their own in `agents`.
fn answers(told: &Path, gg: u64) -> io::Result<Value> {
    let text = fs::read_to_string(told.with_extension("answered"));
    match text {
        Ok(text) => {
            if let Ok(read) = serde_json::from_str::<Value>(&text)
                && read["gg"].as_u64() == Some(gg)
            {
                return Ok(read);
            }
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        Err(_) => {}
    }
    Ok(json!({"gg": gg}))
}

/// The latest outcome this agent saw and where it read the game's log to, if any.
fn answered(told: &Path, gg: u64, client: &str) -> (u64, Option<Value>) {
    let read = answers(told, gg).unwrap_or_default();
    let cursor = if client == "gg" {
        &read
    } else {
        let mut agents = read["agents"].as_array().into_iter().flatten();
        let Some(cursor) = agents.find(|agent| agent["client"] == client) else {
            return (0, None);
        };
        cursor
    };
    let logs = cursor.get("logs").filter(|logs| logs.is_object()).cloned();
    (cursor["at"].as_u64().unwrap_or(0), logs)
}

/// Lock only while merging answers, never while waiting on the game. A failed write lists the
/// events again. A slower call by the same agent mustn't move its place back.
fn answer(told: &Path, gg: u64, client: &str, until: u64, logs: Option<&Value>) {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(told.with_extension("answered.lock"));
    let Ok(lock) = lock else { return };
    if lock.lock().is_err() {
        return;
    }
    let Ok(mut saved) = answers(told, gg) else {
        return;
    };
    let cursor = if client == "gg" {
        &mut saved
    } else {
        if !saved["agents"].is_array() {
            saved["agents"] = json!([]);
        }
        let agents = saved["agents"].as_array_mut().expect("array above");
        let cursor = match agents.iter().position(|agent| agent["client"] == client) {
            Some(at) => agents.remove(at),
            None => json!({"client": client}),
        };
        agents.insert(0, cursor);
        agents.truncate(MOST_AGENTS);
        &mut agents[0]
    };
    let previous = cursor["at"].as_u64().unwrap_or(0);
    cursor["at"] = json!(until.max(previous));
    if let Some(logs) = logs {
        let last = &cursor["logs"];
        let newer = if last["run"] == logs["run"] {
            last["from"].as_u64() < logs["from"].as_u64()
        } else {
            until >= previous
        };
        if newer {
            cursor["logs"] = logs.clone();
        }
    }
    write(&told.with_extension("answered"), &saved);
}

/// Milliseconds since the Unix epoch, the file's unit.
pub(crate) fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// A run's file, written by a thread and removed on drop.
///
/// The thread writes the file when a [`tell`](Self::tell) changes what it says, and every
/// [`WRITE`].
pub(crate) struct Told {
    path: PathBuf,
    gg: u32,
    shared: Arc<Mutex<Value>>,
    wake: Arc<(Mutex<Wake>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

/// What wakes a [`Told`]'s writer before its next [`WRITE`].
#[derive(Default)]
struct Wake {
    changed: bool,
    ending: bool,
}

impl Told {
    /// Starts telling `state` at `path`, for `package`'s run in process `gg`.
    ///
    /// The run is in the project at `project`, if any. `rebuilds` says whether the run builds the
    /// game itself, as `gg rebuild` asks.
    pub(crate) fn start(
        path: PathBuf,
        gg: u32,
        package: &str,
        project: Option<&Path>,
        rebuilds: bool,
        state: &State,
    ) -> Self {
        let mut told = json!({
            "gg": gg,
            "package": package,
            "project": project,
            "rebuilds": rebuilds,
            "rebuild": null,
        });
        fill(&mut told, state, now_ms());
        let shared = Arc::new(Mutex::new(told));
        let wake = Arc::new((Mutex::new(Wake::default()), Condvar::new()));
        let (writing, waking, at) = (shared.clone(), wake.clone(), path.clone());
        let thread = thread::spawn(move || {
            let (lock, woken) = &*waking;
            loop {
                let told = writing.lock().map(|told| told.clone());
                if let Ok(mut told) = told {
                    told["updated"] = json!(now_ms());
                    write(&at, &told);
                }
                let Ok(wake) = lock.lock() else {
                    return;
                };
                let waited =
                    woken.wait_timeout_while(wake, WRITE, |wake| !wake.changed && !wake.ending);
                let Ok((mut wake, _)) = waited else {
                    return;
                };
                if wake.ending {
                    return;
                }
                wake.changed = false;
            }
        });
        Self {
            path,
            gg,
            shared,
            wake,
            thread: Some(thread),
        }
    }

    /// Tells `state`, as of the look at the sources at `looked` (ms since the epoch).
    pub(crate) fn tell(&self, state: &State, looked: u64) {
        let changed = (self.shared.lock()).is_ok_and(|mut told| fill(&mut told, state, looked));
        if changed {
            self.wake(|wake| wake.changed = true);
        }
    }

    /// Tells how each recipe's build goes in the run's `art`, for [`wait`]: its state, and once it ends
    /// what it did, with what's wrong in the art, or why it failed.
    ///
    /// A new attempt clears the last failure of that recipe. The stamp proves a success.
    pub(crate) fn recipe_reports(&self) -> impl Fn(&str, crate::art::Report<'_>) + Send + 'static {
        use crate::art::Report;
        let shared = self.shared.clone();
        move |name, report| {
            let Ok(mut told) = shared.lock() else { return };
            let mut art = match told["art"].take() {
                Value::Array(art) => art,
                _ => Vec::new(),
            };
            art.retain(|item| item["recipe"] != name);
            let mut went = match report {
                Report::Building => json!({"state": "building"}),
                Report::Built(built) => built.clone(),
                Report::Failed(_, failure) => json!({"state": "failed", "error": failure}),
            };
            went["recipe"] = json!(name);
            went["at"] = json!(now_ms());
            art.push(went);
            art.drain(..art.len().saturating_sub(MOST_KEPT));
            told["art"] = Value::Array(art);
            let mut failures = match told["art_failures"].take() {
                Value::Array(failures) => failures,
                _ => Vec::new(),
            };
            failures.retain(|item| item["recipe"] != name);
            if let Report::Failed(Some(digest), failure) = report {
                let message = &failure.message[..failure.message.floor_char_boundary(512)];
                failures.push(json!({
                    "recipe":name, "digest":digest,
                    "error":{"code":failure.code, "message":message}
                }));
                failures.drain(..failures.len().saturating_sub(MOST_KEPT));
            }
            told["art_failures"] = Value::Array(failures);
        }
    }

    /// Wakes the writer. `how` sets why.
    fn wake(&self, how: impl FnOnce(&mut Wake)) {
        let (lock, woken) = &*self.wake;
        if let Ok(mut wake) = lock.lock() {
            how(&mut wake);
            woken.notify_one();
        }
    }

    /// Whether `gg quit` asked this run to end ([`quit`]). Takes the request if so. The run calls
    /// this only while it waits, with no game to answer `quit` itself.
    pub(crate) fn asked_to_quit(&self) -> bool {
        let at = quit_path(&self.path);
        let asked = fs::read_to_string(&at).is_ok_and(|gg| gg.trim() == self.gg.to_string());
        if asked {
            ops::remove_if_present(&at);
        }
        asked
    }

    /// Whether `gg hold` holds this run's edits ([`hold`]).
    pub(crate) fn held(&self) -> bool {
        let at = hold_path(&self.path);
        fs::read_to_string(&at).is_ok_and(|gg| gg.trim() == self.gg.to_string())
    }

    /// When `gg rebuild` asked this run to rebuild the game ([`rebuild`]), if it did.
    ///
    /// The time is now, as the requests are taken (ms since the epoch). The result is afresh if one
    /// request asked. Each request was written before now, so a rebuild started after answers every
    /// `gg rebuild` that asked by then.
    pub(crate) fn asked_to_rebuild(&self) -> Option<Asked> {
        let [rebuild, fresh, discard] = [
            rebuild_path(&self.path, false),
            rebuild_path(&self.path, true),
            self.path.with_extension("discard"),
        ]
        .map(|at| {
            let asked = fs::read_to_string(&at).is_ok_and(|gg| gg.trim() == self.gg.to_string());
            // A locked discard marker is still pending. Acting before removal could
            // discard a second time after the user makes new edits.
            asked && fs::remove_file(&at).is_ok()
        });
        (rebuild || fresh || discard).then(|| Asked {
            at: now_ms(),
            fresh: fresh || discard,
            discard,
        })
    }

    /// Answers the `gg rebuild`s whose requests were taken by `asked`.
    ///
    /// The answer is the rebuild's failure, or `None` once it succeeded. A `gg rebuild` that asked
    /// to start afresh waits for an answer that started afresh.
    pub(crate) fn answer(&self, asked: Asked, failure: Option<&Failure>) {
        let error =
            failure.map(|failure| json!({"code": failure.code, "message": failure.message}));
        if let Ok(mut told) = self.shared.lock() {
            told["rebuild"] = json!({"asked": asked.at, "fresh": asked.fresh, "error": error});
        }
        self.wake(|wake| wake.changed = true);
    }
}

impl Drop for Told {
    fn drop(&mut self) {
        self.wake(|wake| wake.ending = true);
        if let Some(thread) = self.thread.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a panicked thread has nothing more to tell"
            )]
            let _ = thread.join();
        }
        ops::remove_if_present(&self.path);
        ops::remove_if_present(&quit_path(&self.path));
        ops::remove_if_present(&rebuild_path(&self.path, false));
        ops::remove_if_present(&rebuild_path(&self.path, true));
        ops::remove_if_present(&self.path.with_extension("discard"));
        ops::remove_if_present(&hold_path(&self.path));
        ops::remove_if_present(&self.path.with_extension("answered"));
        ops::remove_if_present(&self.path.with_extension("answered.lock"));
    }
}

/// Fills `told` with `state`, as of the look at `looked`.
///
/// Returns whether `told` changed more than `looked`. Each turn of the run's loop moves `looked`
/// on.
fn fill(told: &mut Value, state: &State, looked: u64) -> bool {
    let error = (state.error.as_ref())
        .map(|failure| json!({"code": failure.code, "message": failure.message}));
    let fields = [
        ("state", json!(state.phase)),
        ("why", json!(state.why)),
        ("pids", json!(state.pids)),
        ("current", json!(state.current)),
        ("error", error.unwrap_or(Value::Null)),
        ("reload", state.reload.clone().unwrap_or(Value::Null)),
        ("reloads", json!(state.reloads)),
        ("held", json!(state.held)),
    ];
    let mut changed = false;
    for (key, value) in fields {
        if told[key] != value {
            told[key] = value;
            changed = true;
        }
    }
    told["looked"] = json!(looked);
    changed
}

/// Writes `told` to a file beside `path`, then renames that file over `path`, so a reader never
/// reads half. A write that fails, such as while Windows has a reader hold the file, is redone
/// next time.
fn write(path: &Path, told: &Value) {
    let mut writing = path.as_os_str().to_owned();
    writing.push(".writing");
    let writing = PathBuf::from(writing);
    if fs::write(&writing, told.to_string()).is_ok() && fs::rename(&writing, path).is_err() {
        ops::remove_if_present(&writing);
    }
}

fn live(at: &Path) -> Option<Value> {
    let told: Value = serde_json::from_slice(&fs::read(at).ok()?).ok()?;
    let age = now_ms().saturating_sub(told["updated"].as_u64()?);
    (Duration::from_millis(age) <= STALE).then_some(told)
}

/// The files of the runs in `target` written within [`STALE`]. If `project` is given, only its
/// runs' files, compared by canonical path.
fn runs_in(target: &Path, project: Option<&Path>) -> Vec<Value> {
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let project = project.map(canonical);
    let entries = fs::read_dir(target).into_iter().flatten().flatten();
    let files = entries.filter(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("gg-run-") && name.ends_with(".json")
    });
    let ours = files
        .filter_map(|entry| live(&entry.path()))
        .filter(|told| match &project {
            None => true,
            Some(project) => (told["project"].as_str())
                .is_some_and(|theirs| canonical(Path::new(theirs)) == *project),
        });
    ours.collect()
}

/// The only run of `pick`'s project and `--pid`, with the target directory it's in. `None` if
/// several match.
///
/// Fails with `gg.cargo` if cargo can't name the target directory.
fn picked(pick: &Pick) -> Result<Option<(PathBuf, Value)>, Failure> {
    let targets = game::targets(pick.project.as_deref())?;
    let mut runs = runs_of(&targets, pick);
    Ok(match runs.len() {
        1 => runs.pop(),
        _ => None,
    })
}

/// The runs in each of `targets` of `pick`'s project and `--pid`, each with its target directory.
fn runs_of(targets: &[PathBuf], pick: &Pick) -> Vec<(PathBuf, Value)> {
    let runs = targets.iter().flat_map(|target| {
        let runs = runs_in(target, pick.project.as_deref()).into_iter();
        runs.map(move |told| (target.clone(), told))
    });
    let picked = runs.filter(|(_, told)| {
        pick.pid.is_none_or(|pid| {
            (told["pids"].as_array()).is_some_and(|pids| pids.contains(&json!(pid)))
        })
    });
    picked.collect()
}

/// A build failure belongs to one set of inputs of a recipe in one run.
pub(crate) fn recipe_failure(
    targets: &[PathBuf],
    pick: &Pick,
    name: &str,
    digest: &str,
) -> Option<Value> {
    let runs = runs_of(targets, pick);
    let [(_, told)] = runs.as_slice() else {
        return None;
    };
    let failed = told["art_failures"]
        .as_array()?
        .iter()
        .find(|item| item["recipe"] == name && item["digest"] == digest)?;
    Some(failed["error"].clone())
}

/// Why no game answers `pick`, if its `gg run` says:
///
/// - `gg.rebuilding`: it builds the game or starts it again.
/// - `gg.build_failed`: the game ended after a failed build, with its errors.
/// - `gg.waiting`: it waits for another reason.
/// - `gg.starting`: the processes start or stop.
///
/// `None` if no run, or several, do.
pub(crate) fn down(pick: &Pick) -> Option<Failure> {
    let (_, told) = picked(pick).ok()??;
    Some(down_as(&told))
}

/// Asks the `gg run` `pick` picks to end, like `gg quit` does when no game answers.
///
/// It asks only if the run waits with no game for a change to its sources, such as after a failed
/// build. It writes the request beside the run's file ([`quit_path`]), and the run's waits poll
/// for it. Returns `{"run": PID}`, the run's process, once the run's file is gone.
///
/// # Errors
///
/// - `down`, why no game answers, if no run waits, or several do, whatever the grant
/// - `api.ungranted` if a run waits and `pick`'s grant lacks `quit`, as a game would refuse it
/// - `gg.timeout` if the run doesn't end within the pick's timeout, such as when it began a build
///   first
/// - `gg.run` if the request can't be written
pub(crate) fn quit(pick: &Pick, down: Failure) -> Result<Value, Failure> {
    let Ok(Some((target, told))) = picked(pick) else {
        return Err(down);
    };
    let (Some(gg), Some(package)) = (told["gg"].as_u64(), told["package"].as_str()) else {
        return Err(down);
    };
    if told["state"] != "waiting" {
        return Err(down);
    }
    game::granted(pick, "quit", Some("quit"))?;
    let at = path(&target, package);
    let request = quit_path(&at);
    fs::write(&request, gg.to_string()).map_err(|error| {
        let message = format!(
            "can't ask the `gg run` in process {gg} to end, writing {}: {error}",
            request.display()
        );
        Failure::new(codes::GG_RUN, message)
    })?;
    let start = Instant::now();
    while start.elapsed() < pick.timeout {
        if !at.exists() {
            return Ok(json!({"run": gg}));
        }
        thread::sleep(WRITE);
    }
    ops::remove_if_present(&request);
    let message = format!(
        "the `gg run` in process {gg} didn't end within {} s of being asked, as when a change \
         began a build first; `gg quit` asks the game once it runs",
        pick.timeout.as_secs()
    );
    Err(Failure::new(codes::GG_TIMEOUT, message))
}

fn down_as(told: &Value) -> Failure {
    let phase = told["state"].as_str().unwrap_or_default();
    let error = &told["error"];
    let code = match phase {
        "building" | "rebuilding" | "restarting" => codes::GG_REBUILDING,
        "waiting" if !error.is_null() => codes::GG_BUILD_FAILED,
        "waiting" => codes::GG_WAITING,
        _ => codes::GG_STARTING,
    };
    let doing = match phase {
        "building" => "builds the game",
        "rebuilding" => "rebuilds the game",
        "restarting" => "has rebuilt the game, and starts it again",
        "waiting" => "waits for a change to the game's sources to rebuild it, as it ended",
        "stopping" => "stops the game",
        _ => "starts the game",
    };
    let gg = &told["gg"];
    let mut message = format!("no game answers, as the `gg run` in process {gg} {doing}");
    if let Some(why) = told["why"].as_str() {
        message.push_str(&format!(" ({why})"));
    }
    if let Some(failed) = error["message"].as_str() {
        message.push_str(&format!("; its last build failed: {failed}"));
    }
    message.push_str("; `gg wait` waits until the game runs the code of the edits saved before it");
    Failure::new(code, message)
}

/// Waits, for at most `timeout`, until `pick`'s game runs every edit saved before this call.
///
/// The edits are those to the watched sources. The game must also have looked at the scene and
/// script files it watches since, and reloaded the UI and prefab files saved just before. The code
/// holds once the run has looked at the sources since and the processes serve, patched or rebuilt.
/// With no sources watched, the code holds once the game serves.
///
/// Returns the run's file, with `files_looked`, `files` and `reloads`, the outcomes since the last
/// answer ([`looked`]).
///
/// # Errors
///
/// - `api.ungranted`: the connection lacks `read` for the run's diagnostics.
/// - `gg.build_failed`: an edit's patch or rebuild failed, with rustc's errors. The game runs its
///   old code, or none.
/// - `gg.crashed` or `gg.hung`: a process of the game crashed or hung since the last answer, with
///   its first error and the play its restart lost ([`crashed_since`]).
/// - `gg.waiting`: the game ended and waits for a change to rebuild it.
/// - `gg.held`: `gg hold` holds the edits ([`hold`]).
///
/// A wait that fails with `gg.build_failed`, `gg.crashed` or `gg.hung` answers the outcomes it
/// failed for ([`answer_failed`]), so the next wait doesn't list them again.
/// - `gg.no_run`: there is no run. No file appeared within [`GRACE`] of the call, or the file is
///   gone since.
/// - `gg.which_run`: several runs do. `--pid` tells them apart.
/// - `gg.timeout`: the code isn't running within `timeout`, or the game hasn't looked at its
///   files since.
/// - `gg.cargo`: cargo can't name the target directory.
pub(crate) fn wait(pick: &Pick, timeout: Duration) -> Result<Value, Failure> {
    game::granted(pick, "wait", Some("read"))?;
    let targets = game::targets(pick.project.as_deref())?;
    // A look within this millisecond may have started before the call, missing a save just before
    // it. A look in the next millisecond started after: the run times its looks as they start.
    let (asked, start) = (now_ms().saturating_add(1), Instant::now());
    let run = found(&targets, pick, start, timeout)?;
    wait_for(run, pick, asked, start, timeout)
}

/// A restart replaces the game processes together, in host then joiner order. Follow the
/// selected peer through the run's file, even while the run has no game.
struct Selected {
    at: PathBuf,
    gg: u64,
    peer: usize,
    told: Value,
}

impl Selected {
    fn refresh(&mut self) -> Result<(), Failure> {
        self.told = live(&self.at)
            .filter(|told| told["gg"].as_u64() == Some(self.gg))
            .ok_or_else(|| {
                let message = format!("the `gg run` in process {} is gone", self.gg);
                Failure::new(codes::GG_NO_RUN, message)
            })?;
        Ok(())
    }

    fn pid(&self) -> Option<u32> {
        u32::try_from(self.told["pids"][self.peer].as_u64()?).ok()
    }
}

fn wait_for(
    mut run: Selected,
    pick: &Pick,
    asked: u64,
    start: Instant,
    timeout: Duration,
) -> Result<Value, Failure> {
    let mut pick = pick.clone();
    loop {
        let told = &run.told;
        if let Some(ready) = waited(told, asked) {
            pick.pid = run.pid();
            let (until, logs) = answered(&run.at, run.gg, &pick.client);
            if let Some(failure) = crashed_since(told, until).or_else(|| ready.err()) {
                if ANSWERING.contains(&failure.code.as_str()) {
                    answer_failed(&pick, &run.at, run.gg, told, until, logs);
                }
                return Err(failure);
            }
            if let Some(answer) = looked(&pick, &run.at, told, asked) {
                return Ok(answer);
            }
            if start.elapsed() >= timeout {
                let message = format!(
                    "the game runs the code of the edits saved before `wait`, but didn't look at its \
                     scene, script and asset files within {} s, as while its frames pause",
                    timeout.as_secs()
                );
                return Err(Failure::new(codes::GG_TIMEOUT, message));
            }
        } else if start.elapsed() >= timeout {
            let phase = told["state"].as_str().unwrap_or_default();
            let why = (told["why"].as_str()).map_or(String::new(), |why| format!(" ({why})"));
            let message = format!(
                "the game didn't run the code of the edits saved before `wait` within {} s; the \
                 run's state is `{phase}`{why}",
                timeout.as_secs()
            );
            return Err(Failure::new(codes::GG_TIMEOUT, message));
        }
        thread::sleep(READ);
        run.refresh()?;
    }
}

/// The one run in `targets` ([`game::targets`]) of `pick`'s project and `--pid`.
///
/// It waits for a just-started run's file, within [`GRACE`] and `timeout` of `start`.
///
/// # Errors
///
/// - `gg.no_run`: no run, past the grace. The message names the directories looked in.
/// - `gg.which_run`: several runs.
fn found(
    targets: &[PathBuf],
    pick: &Pick,
    start: Instant,
    timeout: Duration,
) -> Result<Selected, Failure> {
    loop {
        let mut runs = runs_of(targets, pick);
        match runs.len() {
            0 if start.elapsed() < GRACE.min(timeout) => thread::sleep(READ),
            0 => {
                let message = format!(
                    "no `gg run` runs the game, looking for its file under {}; `gg run` runs it, \
                     watching its sources. A run built with another CARGO_TARGET_DIR is under \
                     that directory: set it for gg too",
                    game::listed(targets)
                );
                return Err(Failure::new(codes::GG_NO_RUN, message));
            }
            1 => {
                let (target, told) = runs.remove(0);
                let peer = pick
                    .pid
                    .and_then(|pid| told["pids"].as_array()?.iter().position(|p| *p == pid));
                return Ok(Selected {
                    at: path(&target, told["package"].as_str().unwrap_or_default()),
                    gg: told["gg"].as_u64().unwrap_or(0),
                    peer: peer.unwrap_or(0),
                    told,
                });
            }
            _ => {
                let message = format!(
                    "{} `gg run`s run games; `--pid` chooses one by its game's process",
                    runs.len()
                );
                return Err(Failure::new(codes::GG_WHICH_RUN, message));
            }
        }
    }
}

/// Asks the `gg run` `pick` picks to rebuild the game and start it again from a snapshot.
///
/// An edit no patch carries does the same. The request goes in a file beside the run's file
/// ([`rebuild_path`]). With `fresh`, the game starts afresh instead, and its layers' `attach`
/// builds the world again. The run takes the request at once, and rebuilds once no patch or build
/// is under way. Then this waits like [`wait`] until the game runs the new build, and returns what
/// `wait` does. All of this happens within `timeout`.
///
/// # Errors
///
/// - `api.ungranted`: `pick`'s grant lacks `patch`, or `scene` with `fresh` and `discard`.
/// - `gg.no_rebuild`: the run doesn't build the game itself, with `--no-patch` or restarts off.
/// - `gg.build_failed`: the rebuild failed, with rustc's errors. The game runs on as it was.
/// - `gg.timeout`: the run didn't rebuild, or the game didn't serve again, within `timeout`.
/// - `gg.run`: the request can't be written.
/// - `scene.unsaved`: asked `fresh` without `discard` while a scene has unsaved edits
///   ([`unsaved`]).
/// - Like [`wait`]: `gg.no_run`, `gg.which_run`, `gg.waiting`, `gg.cargo`.
pub(crate) fn rebuild(
    pick: &Pick,
    timeout: Duration,
    fresh: bool,
    discard: bool,
) -> Result<Value, Failure> {
    game::granted(pick, "rebuild", Some("patch"))?;
    if fresh && discard {
        // As a game's `scene` needs to discard unsaved edits. Without `fresh`, none are lost.
        game::granted(pick, "rebuild --fresh --discard", Some("scene"))?;
    }
    let targets = game::targets(pick.project.as_deref())?;
    let start = Instant::now();
    let mut run = found(&targets, pick, start, timeout)?;
    // Refuse early when possible. The supervisor checks again after compiling, while each
    // game's frame is held at the final snapshot.
    if fresh
        && !discard
        && let Ok(mut client) = game::connect(pick)
        && let Ok(status) = client.call_as::<Status>("status", Value::Null)
        && let Some(refused) = unsaved(&status)
    {
        return Err(refused);
    }
    let gg = run.gg;
    if run.told["rebuilds"] != true {
        let message = format!(
            "the `gg run` in process {gg} doesn't build the game itself: with `--no-patch`, it \
             restarts the game from a snapshot as you rebuild it; with restarts off (`--snapshot \
             0`, `--record`, `--replay` or `--no-api`), it never restarts it"
        );
        return Err(Failure::new(codes::GG_NO_REBUILD, message));
    }
    let request = if fresh && discard {
        run.at.with_extension("discard")
    } else {
        rebuild_path(&run.at, fresh)
    };
    let asked = asking();
    fs::write(&request, gg.to_string()).map_err(|error| {
        let message = format!(
            "can't ask the `gg run` in process {gg} to rebuild the game, writing {}: {error}",
            request.display()
        );
        Failure::new(codes::GG_RUN, message)
    })?;
    loop {
        run.refresh()?;
        let answer = &run.told["rebuild"];
        let taken = answer["asked"].as_u64().is_some_and(|taken| taken >= asked);
        if taken && (!fresh || answer["fresh"] == true) {
            if let Some(failed) = answer["error"]["message"].as_str() {
                if answer["error"]["code"] == gg_api::codes::SCENE_UNSAVED.as_str() {
                    return Err(Failure::new(gg_api::codes::SCENE_UNSAVED, failed));
                }
                let message =
                    format!("the rebuild failed, so the game runs its code as it was: {failed}");
                return Err(Failure::new(codes::GG_BUILD_FAILED, message));
            }
            return wait_for(run, pick, now_ms().saturating_add(1), start, timeout);
        }
        if start.elapsed() >= timeout {
            ops::remove_if_present(&request);
            let phase = run.told["state"].as_str().unwrap_or_default();
            let message = format!(
                "the `gg run` in process {gg} didn't rebuild the game within {} s of being asked, \
                 as a patch or build under way goes first; the run's state is `{phase}`",
                timeout.as_secs()
            );
            return Err(Failure::new(codes::GG_TIMEOUT, message));
        }
        thread::sleep(READ);
    }
}

/// Has the `gg run` `pick` picks hold the edits saved from now on, or with `release`, act on them.
///
/// For an edit across several files: each save would otherwise be built as it lands, and a
/// half-done edit that builds could restart the game and drop field values the finished edit
/// keeps. While held, the run watches the sources but neither patches, restarts nor rebuilds for
/// them; `gg rebuild` still rebuilds. The request is a file beside the run's file
/// ([`hold_path`]), which the run reads each turn of its loop.
///
/// A hold returns once the run holds, so the next save waits. A release returns once the run
/// has let go, then waits as [`wait`] does, all within `timeout`. A hold already in place, or a
/// release of none, does the same as the first.
///
/// # Errors
///
/// - `api.ungranted`: `pick`'s grant lacks `patch`.
/// - `gg.no_rebuild`: the run doesn't build the game itself, with `--no-patch` or restarts off.
/// - `gg.run`: the request can't be written or removed.
/// - `gg.timeout`: the run didn't take the request within `timeout`.
/// - After a release, like [`wait`]. Before, like it: `gg.no_run`, `gg.which_run`, `gg.cargo`.
pub(crate) fn hold(pick: &Pick, release: bool, timeout: Duration) -> Result<Value, Failure> {
    let tool = if release { "release" } else { "hold" };
    game::granted(pick, tool, Some("patch"))?;
    let targets = game::targets(pick.project.as_deref())?;
    let start = Instant::now();
    let mut run = found(&targets, pick, start, timeout)?;
    let gg = run.gg;
    if run.told["rebuilds"] != true {
        let message = format!(
            "the `gg run` in process {gg} doesn't build the game itself, so it has no edits to \
             hold: with `--no-patch`, it restarts the game as you rebuild it; with restarts off \
             (`--snapshot 0`, `--record`, `--replay` or `--no-api`), it never restarts it"
        );
        return Err(Failure::new(codes::GG_NO_REBUILD, message));
    }
    let request = hold_path(&run.at);
    let done = match release {
        true => fs::remove_file(&request).or_else(|error| match error.kind() {
            io::ErrorKind::NotFound => Ok(()),
            _ => Err(error),
        }),
        false => fs::write(&request, gg.to_string()),
    };
    done.map_err(|error| {
        let asked = if release { "let go of" } else { "hold" };
        let message = format!(
            "can't ask the `gg run` in process {gg} to {asked} the edits, through {}: {error}",
            request.display()
        );
        Failure::new(codes::GG_RUN, message)
    })?;
    loop {
        run.refresh()?;
        if run.told["held"] == json!(!release) {
            return match release {
                true => wait_for(run, pick, now_ms().saturating_add(1), start, timeout),
                false => Ok(run.told),
            };
        }
        if start.elapsed() >= timeout {
            if !release {
                ops::remove_if_present(&request);
            }
            let message = format!(
                "the `gg run` in process {gg} didn't take the request within {} s",
                timeout.as_secs()
            );
            return Err(Failure::new(codes::GG_TIMEOUT, message));
        }
        thread::sleep(READ);
    }
}

/// The refusal of a fresh start for a game whose `status` says a scene has unsaved edits: the open
/// scene, or one edited as the game played it.
///
/// A fresh start runs the layers' `attach` again, which builds the world anew, so the edits made
/// through `gg set`, `gg apply` or the Inspector would be lost. `scene open` refuses alike.
fn unsaved(status: &Status) -> Option<Failure> {
    let open = status.scene.as_deref().filter(|_| status.unsaved);
    let also = status.also_unsaved.iter().map(String::as_str);
    let scenes: Vec<&str> = open.into_iter().chain(also).collect();
    if !status.unsaved && scenes.is_empty() {
        return None;
    }
    let scene = match scenes.is_empty() {
        true => String::new(),
        false => format!(" to {}", scenes.join(", ")),
    };
    let message = format!(
        "the game has unsaved edits, which a fresh start would lose, as the layers' `attach` \
         builds the world anew: `gg scene save` writes them{scene} first; `gg rebuild --fresh \
         --discard` drops them"
    );
    Some(Failure::new(gg_api::codes::SCENE_UNSAVED, message))
}

/// The time a [`rebuild`] asks at (ms since the epoch): the next millisecond, returned once it
/// has begun.
///
/// A run's take of an earlier request may share the current millisecond, such as when a `rebuild`
/// is called just after another's answer. That take's answer then never passes for this request's
/// answer, because the run takes this request after.
fn asking() -> u64 {
    let asked = now_ms().saturating_add(1);
    thread::sleep(Duration::from_millis(1));
    asked
}

/// Answers once `pick`'s game has looked at its scene, script and asset files since `asked`
/// (ms since the epoch). On a restart the next poll calls the replacement process.
///
/// By then, each file saved before `asked` has been applied or refused. Returns `told` with:
///
/// - `files_looked`: when the game last looked.
/// - `art`: the recipes building now, and those whose builds ended since the last `wait` answered, with
///   what's wrong in the art.
/// - `reloads`: every outcome the run had since the last `wait` answered, oldest first
///   ([`listed`]). It holds at most [`MOST_RELOADS`], with `reloads_more` for those before them.
///   `reload` stays the latest.
/// - `warnings` and `warnings_more` ([`about_warnings`]): what the games restarted by those
///   rebuilds warned of. They also hold what the game warned of since the last `wait` answered,
///   or among its latest [`FILE_EVENTS_READ`] events if none has. They leave out gg's notes of
///   its failed outcomes ([`OUTCOME_NOTES`]).
/// - `files`: the last event the game logged for each scene, script, UI and prefab file
///   ([`about_files`]). The events are those since the last `wait` answered, or among the latest
///   [`FILE_EVENTS_READ`] if none has. So a save the game applied before this wait began is
///   listed, but not again in the next wait.
///
/// A game that watches no files has nothing to wait for.
fn looked(pick: &Pick, at: &Path, told: &Value, asked: u64) -> Option<Value> {
    let peer = pick.pid?;
    let mut client = game::connect(pick).ok()?;
    let status = client.call_as::<Status>("status", Value::Null).ok()?;
    if status.files_looked.is_some_and(|looked| looked < asked) {
        return None;
    }
    let mut told = told.clone();
    told.as_object_mut()?.remove("art_failures");
    told["files_looked"] = json!(status.files_looked);
    let gg = told["gg"].as_u64().unwrap_or(0);
    let (until, logs) = answered(at, gg, &pick.client);
    recipes_since(&mut told, at, gg, &pick.client);
    let params = match &logs {
        Some(logs) => json!({"level": "info", "from": logs["from"], "run": logs["run"]}),
        None => json!({"level": "info", "last": FILE_EVENTS_READ}),
    };
    let page = read_events_on(&mut client, params);
    if let Some(gap) = page.gap() {
        told["logs_incomplete"] = gap;
    }
    let events = page.events;
    let read = page.cursor;
    told["files"] = Value::Array(about_files(&events));
    let shown = listed(&mut told, until);
    let logs = read.as_ref().or(logs.as_ref());
    answer(at, gg, &pick.client, shown.until.unwrap_or(until), logs);
    let mut tally = shown.warnings;
    // Peers' warnings are told apart by pid. The picked peer is the host unless `--pid` says.
    let pids = told["pids"].as_array().filter(|pids| pids.len() > 1);
    let pid = pids.map(|_| u64::from(peer));
    if shown.rebuilt {
        // The game runs since the latest rebuild. The listed outcomes, the latest, always hold it,
        // so all the game's events since it started are that rebuild's.
        let warnings = read_events_on(&mut client, json!({"level": "warn", "from": 0}));
        if let Some(gap) = warnings.gap() {
            told["warnings_incomplete"] = gap;
        }
        tally_events(&mut tally, &warnings.events, pid);
    }
    tally_since(&mut tally, &events, pid);
    without_outcome_notes(&mut tally);
    let (warnings, more) = told_warnings(tally, MOST_WARNINGS);
    if !warnings.is_empty() {
        told["warnings"] = Value::Array(warnings);
    }
    if more > 0 {
        told["warnings_more"] = json!(more);
    }
    Some(told)
}

/// Keeps of `told["art"]` the recipes building now and those whose builds ended since the last `wait` of
/// `client` answered.
///
/// It has a place of its own among the answers, because the run tells a build when it ends, which can be
/// between an outcome's `at` and its telling.
fn recipes_since(told: &mut Value, at: &Path, gg: u64, client: &str) {
    let place = format!("{client}\nart");
    let (until, _) = answered(at, gg, &place);
    let ended = |its: &Value| its["at"].as_u64().filter(|_| its["state"] != "building");
    let went = told["art"].as_array().into_iter().flatten();
    let went = went.filter(|its| ended(its).is_none_or(|at| at > until));
    let went: Vec<Value> = went.cloned().collect();
    if let Some(latest) = went.iter().filter_map(ended).max() {
        answer(at, gg, &place, latest, None);
    }
    match (went.is_empty(), told.as_object_mut()) {
        (true, Some(told)) => _ = told.remove("art"),
        _ => told["art"] = json!(went),
    }
}

/// What [`listed`] found in the outcomes it listed.
#[derive(Debug, Default, PartialEq)]
struct Listed {
    /// The latest outcome's `at`: where the next `wait` goes on from.
    until: Option<u64>,
    /// Whether it listed a rebuild.
    rebuilt: bool,
    /// The warnings the listed rebuilds and restarts in place kept, as a tally
    /// ([`tally_events`]).
    warnings: Tally,
}

/// Sets `told["reloads"]` to the outcomes after `answered` (ms since the epoch), oldest first.
///
/// It keeps the latest [`MOST_RELOADS`], with `reloads_more` for those before. It takes the
/// warnings off the listed rebuilds and restarts in place, and those warnings are told as
/// `warnings`.
fn listed(told: &mut Value, answered: u64) -> Listed {
    let all = told["reloads"].as_array().cloned().unwrap_or_default();
    let at = |outcome: &Value| outcome["at"].as_u64().unwrap_or(0);
    let mut new: Vec<Value> = all
        .into_iter()
        .filter(|outcome| at(outcome) > answered)
        .collect();
    let more = new.len().saturating_sub(MOST_RELOADS);
    new.drain(..more);
    let mut found = Listed {
        until: new.last().map(at),
        ..Listed::default()
    };
    for outcome in &mut new {
        match outcome["event"].as_str() {
            Some("rebuilt") => found.rebuilt = true,
            Some("restarted") => {}
            _ => continue,
        }
        let kept = outcome
            .as_object_mut()
            .and_then(|outcome| outcome.remove("warnings"));
        for warning in kept.iter().filter_map(Value::as_array).flatten() {
            let count = warning["count"].as_u64().unwrap_or(1);
            let (code, message) = (warning["code"].clone(), warning["message"].clone());
            let pid = warning["pid"].as_u64();
            tally_add(&mut found.warnings, code, message, pid, count);
        }
    }
    told["reloads"] = Value::Array(new);
    if more > 0 {
        told["reloads_more"] = json!(more);
    }
    found
}

/// The events the game's `logs` method answers to `params`.
///
/// It reads on to the end, a few times at most, because a read stops at half a line's bytes.
pub(crate) fn read_events(
    client: &mut gg_api::Client,
    params: Value,
) -> Vec<Box<serde_json::value::RawValue>> {
    read_events_on(client, params).events
}

#[derive(Default)]
struct Pages {
    events: Vec<Box<serde_json::value::RawValue>>,
    cursor: Option<Value>,
    missed: u64,
    remaining: u64,
    error: Option<Failure>,
}

impl Pages {
    fn gap(&self) -> Option<Value> {
        (self.missed > 0 || self.remaining > 0 || self.error.is_some()).then(|| {
            json!({"missed":self.missed, "remaining":self.remaining, "cursor":self.cursor, "error":self.error})
        })
    }
}

fn read_events_on(client: &mut gg_api::Client, params: Value) -> Pages {
    pages(params, |query| client.call_as("logs", query))
}

/// Keep the last cursor the game actually returned, even when the next page fails.
fn pages(mut params: Value, mut fetch: impl FnMut(Value) -> Result<LogEvents, Failure>) -> Pages {
    let level = params["level"].clone();
    let mut result = Pages::default();
    for _ in 0..8 {
        let read = match fetch(params) {
            Ok(read) => read,
            Err(error) => {
                result.error = Some(error);
                break;
            }
        };
        result.events.extend(read.events);
        result.missed += read.missed;
        result.cursor = Some(json!({"run":read.run,"from":read.next}));
        result.remaining = read.end.saturating_sub(read.next);
        if result.remaining == 0 {
            break;
        }
        params = json!({"level": level, "from": read.next, "run": read.run});
    }
    result
}

/// The warnings and errors among `events`, in the order first seen.
///
/// Each has its `code` and `message`, and a `count` where the same code and message came more than
/// once. Returns at most `most`, and how many more there were.
pub(crate) fn about_warnings(
    events: &[Box<serde_json::value::RawValue>],
    most: usize,
) -> (Vec<Value>, usize) {
    let mut listed = Vec::new();
    tally_events(&mut listed, events, None);
    told_warnings(listed, most)
}

/// [`about_warnings`] of the events of each game, given by its pid.
///
/// Peers' warnings each carry the `pid` of the game that logged the warning, so a warning both
/// peers logged isn't counted twice.
pub(crate) fn about_games_warnings(
    games: &[(u32, Vec<Box<serde_json::value::RawValue>>)],
    most: usize,
) -> (Vec<Value>, usize) {
    let mut listed = Vec::new();
    for (pid, events) in games {
        let pid = (games.len() > 1).then_some(u64::from(*pid));
        tally_events(&mut listed, events, pid);
    }
    told_warnings(listed, most)
}

/// A tally of warnings: code, message, the pid of the peer that logged it, and how many came.
type Tally = Vec<(Value, Value, Option<u64>, u64)>;

/// Adds the warnings and errors among `events` to `listed`, as the peer `pid`'s if given.
fn tally_events(listed: &mut Tally, events: &[Box<serde_json::value::RawValue>], pid: Option<u64>) {
    let events = events.iter();
    let events = events.filter_map(|event| serde_json::from_str::<Value>(event.get()).ok());
    for event in events {
        let severe = event["level"].as_str().is_some_and(|level| {
            level.eq_ignore_ascii_case("warn") || level.eq_ignore_ascii_case("error")
        });
        if severe {
            let (code, message) = (event["code"].clone(), event["message"].clone());
            tally_add(listed, code, message, pid, 1);
        }
    }
}

/// Adds to `listed` the warnings and errors among `events` that `listed` lacks.
///
/// `events` are the game's since the last `wait` answered, as the peer `pid`'s if given. The
/// warnings `listed` has, which the listed outcomes kept, are counted there already. So a wait
/// tells what the game warned of besides those, such as a script's write refused at a tick after
/// its reload. `files` lists that warning only until the script's next event.
fn tally_since(listed: &mut Tally, events: &[Box<serde_json::value::RawValue>], pid: Option<u64>) {
    let mut since = Tally::new();
    tally_events(&mut since, events, pid);
    for warning in since {
        let (code, message, pid) = (&warning.0, &warning.1, &warning.2);
        if !(listed.iter()).any(|(c, m, p, _)| (c, m, p) == (code, message, pid)) {
            listed.push(warning);
        }
    }
}

/// Takes gg's notes of its failed outcomes ([`OUTCOME_NOTES`]) out of `listed`.
fn without_outcome_notes(listed: &mut Tally) {
    listed.retain(|(code, ..)| !(code.as_str()).is_some_and(|code| OUTCOME_NOTES.contains(&code)));
}

/// Adds `count` of the warning with `code` and `message`, of the peer `pid` if given, to `listed`,
/// as a new one if it has none.
fn tally_add(listed: &mut Tally, code: Value, message: Value, pid: Option<u64>, count: u64) {
    match listed
        .iter_mut()
        .find(|(c, m, p, _)| *c == code && *m == message && *p == pid)
    {
        Some((.., counted)) => *counted += count,
        None => listed.push((code, message, pid, count)),
    }
}

/// `listed` as JSON: at most `most` warnings, and how many more there were.
fn told_warnings(mut listed: Tally, most: usize) -> (Vec<Value>, usize) {
    let more = listed.len().saturating_sub(most);
    listed.truncate(most);
    let told = listed.into_iter().map(|(code, message, pid, count)| {
        let mut told = json!({"code": code, "message": message});
        if count > 1 {
            told["count"] = json!(count);
        }
        if let Some(pid) = pid {
            told["pid"] = json!(pid);
        }
        told
    });
    (told.collect(), more)
}

/// The last of `events` about each scene, script and asset file, in the order of those events.
///
/// An event names its file as gg-api's [`events`] says: by its `script`, a scene or actions event's
/// `path` ([`BY_PATH`]), an asset reload's or add's field ([`RELOADED`]), a warning's asset field
/// ([`events::ASSET_FIELDS`]), or a shader's or a refused scene's `path`.
/// Returns at most [`MOST_FILE_EVENTS`] files' events, the latest, each with [`FILE_FIELDS`].
fn about_files(events: &[Box<serde_json::value::RawValue>]) -> Vec<Value> {
    let events = events.iter();
    let events = events.filter_map(|event| serde_json::from_str::<Value>(event.get()).ok());
    let mut listed: Vec<(String, Value)> = Vec::new();
    for event in events {
        let code = event["code"].as_str().unwrap_or_default();
        let by_path = code.starts_with(events::SCENE_PREFIX) || BY_PATH.contains(&code);
        let reloaded = RELOADED.iter().find(|(reload, _)| *reload == code);
        let severe = event["level"].as_str().is_some_and(|level| {
            level.eq_ignore_ascii_case("warn") || level.eq_ignore_ascii_case("error")
        });
        let warned = || {
            let fields = events::ASSET_FIELDS.into_iter();
            let asset = fields.filter_map(|field| event[field].as_str()).next();
            asset.or_else(|| {
                let named = event[events::SHADER].as_str();
                let named = named.or_else(|| event[events::SCENE].as_str());
                named.and(event[events::PATH].as_str())
            })
        };
        let asset = match reloaded {
            Some((_, field)) => event[*field].as_str(),
            None if severe => warned(),
            None => None,
        };
        let file = match (
            event[events::SCRIPT].as_str(),
            event[events::PATH].as_str(),
            asset,
        ) {
            (Some(script), ..) => script,
            (None, Some(path), _) if by_path => path,
            (None, _, Some(asset)) => asset,
            _ => continue,
        };
        let file = file.to_owned();
        let fields = FILE_FIELDS.iter().filter_map(|&name| {
            let value = event.get(name).filter(|value| !value.is_null())?;
            Some((name.to_owned(), value.clone()))
        });
        listed.retain(|(listed, _)| *listed != file);
        listed.push((file, Value::Object(fields.collect())));
    }
    let over = listed.len().saturating_sub(MOST_FILE_EVENTS);
    listed.drain(..over);
    listed.into_iter().map(|(_, event)| event).collect()
}

/// The wait's end, from `told`, for a wait started at `asked` (ms since the epoch), or `None`.
fn waited(told: &Value, asked: u64) -> Option<Result<(), Failure>> {
    if told["looked"].as_u64().unwrap_or(0) < asked {
        return None;
    }
    let phase = told["state"].as_str().unwrap_or_default();
    let current = told["current"].as_bool();
    let failed = told["error"]["message"].as_str();
    match (phase, current, failed) {
        ("running", Some(true) | None, _) => Some(Ok(())),
        ("running" | "waiting", Some(false) | None, Some(failed)) => {
            let message = format!(
                "the edits' build failed, so the game runs its code as it was, or not at all: \
                 {failed}"
            );
            Some(Err(Failure::new(codes::GG_BUILD_FAILED, message)))
        }
        ("waiting", _, None) => Some(Err(down_as(told))),
        ("held", ..) => {
            let message = "`gg hold` holds the edits saved since, so the game runs its code as it \
                           was: `gg release` lets the run act on them all at once, and waits as \
                           `gg wait` does";
            Some(Err(Failure::new(codes::GG_HELD, message)))
        }
        _ => None,
    }
}

/// The codes of the failures a wait answers the run's outcomes with ([`answer_failed`]).
const ANSWERING: [&str; 3] = [
    codes::GG_BUILD_FAILED.as_str(),
    codes::GG_CRASHED.as_str(),
    codes::GG_HUNG.as_str(),
];

/// The codes of the warnings gg has the game log for a failed patch, restart in place or rebuild.
///
/// A wait leaves them out of `warnings`: the outcome it lists in `reloads`, or an earlier wait's
/// failure, tells the same failure.
const OUTCOME_NOTES: [&str; 3] = [
    codes::GG_PATCH_FAILED.as_str(),
    codes::GG_RESTART_FAILED.as_str(),
    codes::GG_REBUILD_FAILED.as_str(),
];

/// The failure for the crashes and hangs among `told`'s outcomes after `answered` (ms since the
/// epoch), or `None` if there are none.
///
/// The code is `gg.crashed` or `gg.hung`, as the latest was. The message tells the latest: its
/// first error, then the snapshot its restart started from and the play lost since, or why the
/// run waits for a rebuild.
fn crashed_since(told: &Value, answered: u64) -> Option<Failure> {
    let reloads = told["reloads"].as_array()?;
    let ended = reloads.iter().filter(|outcome| {
        outcome["at"].as_u64().unwrap_or(0) > answered
            && matches!(outcome["event"].as_str(), Some("crashed" | "hung"))
    });
    let ended: Vec<&Value> = ended.collect();
    let last = *ended.last()?;
    let pid = &last["pid"];
    let hung = last["event"] == "hung";
    let mut message = if hung {
        let seconds = &last["seconds"];
        format!(
            "the game's process {pid} hung, its frames stopped for {seconds} s, and gg killed it"
        )
    } else {
        let status = (last["status"].as_i64()).map_or("no status".to_owned(), |s| s.to_string());
        format!("the game's process {pid} crashed ({status})")
    };
    if let Some(error) = last["errors"].as_array().and_then(|errors| errors.first()) {
        let code = error["code"].as_str().unwrap_or("error");
        let said = error["message"].as_str().unwrap_or_default();
        message.push_str(&format!(": {code}: {said}"));
        if let Some(location) = error["location"].as_str() {
            message.push_str(&format!(", at {location}"));
        }
    }
    match (last.get("restored"), last["waits"].as_str()) {
        (Some(Value::Object(restored)), _) => {
            let ticks = &restored["ticks"];
            let lost = (restored["lost_ms"].as_u64())
                .map_or(String::new(), |lost| format!(", written {lost} ms before"));
            message.push_str(&format!(
                "; it restarted from its snapshot at tick {ticks}{lost}, so play and world edits \
                 since then may be lost. gg reapplied the code patches"
            ));
        }
        (Some(_), _) => message.push_str("; it started afresh"),
        (None, Some(why)) => {
            message.push_str(&format!("; gg waits for a change to rebuild it, as {why}"));
        }
        (None, None) => {}
    }
    if let Some(stacks) = last["stacks"].as_str() {
        message.push_str(&format!("; its threads' stacks are in {stacks}"));
    }
    if let Some(log) = last["log"].as_str() {
        message.push_str(&format!("; its log is {log}"));
    }
    if ended.len() > 1 {
        message.push_str(&format!(
            "; that is the latest of {} crashes and hangs since the last answer",
            ended.len()
        ));
    }
    let code = if hung {
        codes::GG_HUNG
    } else {
        codes::GG_CRASHED
    };
    // This wait answers every pending crash, even when the message describes only the latest.
    let risks: Vec<events::EditsAtRisk> = ended
        .iter()
        .filter_map(|outcome| serde_json::from_value(outcome.get("edits_at_risk")?.clone()).ok())
        .collect();
    let mut failure = Failure::new(code, message);
    if !risks.is_empty() {
        failure
            .message
            .push_str(". Check edits_at_risk against the game before retrying any edits");
        failure.edits_at_risk = Some(risks.into_boxed_slice());
    }
    Some(failure)
}

/// Records that a wait that failed, as [`ANSWERING`] says, answered run `gg`'s outcomes in `told`.
///
/// The failure told the agent of them, so the next wait lists only those after. It also moves the
/// read of the game's log to its end, if the game answers, so the next wait's warnings leave out
/// what the game logged of the failure. `until` and `logs` are what was answered before.
fn answer_failed(pick: &Pick, at: &Path, gg: u64, told: &Value, until: u64, logs: Option<Value>) {
    let outcomes = told["reloads"].as_array().into_iter().flatten();
    let latest = outcomes.filter_map(|outcome| outcome["at"].as_u64()).max();
    let read = pick.pid.and_then(|_| {
        let mut client = game::connect(pick).ok()?;
        let read = client
            .call_as::<LogEvents>("logs", json!({"last": 0}))
            .ok()?;
        Some(json!({"run": read.run, "from": read.next}))
    });
    let until = latest.unwrap_or(until).max(until);
    answer(at, gg, &pick.client, until, read.as_ref().or(logs.as_ref()));
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::build;

    #[test]
    fn wait_reports_missing_events_and_the_last_confirmed_cursor() {
        let read = |fail_at| {
            pages(json!({"level":"info","from":0}), |params| {
                let from = params["from"].as_u64().unwrap();
                if from == fail_at {
                    return Err(Failure::new(gg_api::codes::API_CLOSED, "closed"));
                }
                Ok(LogEvents {
                    run: 7,
                    next: from + 1,
                    end: 10,
                    missed: u64::from(from == 2),
                    events: vec![],
                })
            })
        };
        let gap = read(10).gap().unwrap();
        assert_eq!(
            gap,
            json!({"missed":1,"remaining":2,"cursor":{"run":7,"from":8},"error":null})
        );
        let interrupted = read(3).gap().unwrap();
        assert_eq!(interrupted["cursor"]["from"], 3);
        assert_eq!(interrupted["error"]["code"], "api.closed");
        assert!(read(0).cursor.is_none());
    }

    /// A turn's look by itself doesn't write the file at once. Anything else the turn tells does.
    #[test]
    fn a_look_alone_is_no_change_to_write() {
        let mut told = json!({"gg": 1});
        assert!(fill(&mut told, &State::new("running"), 1));
        assert!(!fill(&mut told, &State::new("running"), 2));
        assert_eq!(told["looked"], 2);
        let patched = State {
            reloads: vec![json!({"event": "patched", "at": 3})],
            ..State::new("running")
        };
        assert!(fill(&mut told, &patched, 3));
        assert!(!fill(&mut told, &patched, 4));
        assert!(fill(&mut told, &State::new("changed"), 5));
    }

    /// How long a test waits for what a run's thread does, such as its file's next write.
    ///
    /// The tests poll until it happens, so this bounds only a run that never does it.
    const PATIENCE: Duration = Duration::from_secs(30);

    fn pick(project: Option<PathBuf>) -> Pick {
        Pick {
            pid: None,
            app: None,
            timeout: PATIENCE,
            client: "gg".to_owned(),
            grant: None,
            project,
        }
    }

    /// Waits until the file of `project`'s run in `target` says `phase`, failing past
    /// [`PATIENCE`]. Returns the file.
    fn until_told(target: &Path, project: &Path, phase: &str) -> Value {
        let start = Instant::now();
        loop {
            let told = runs_in(target, Some(project)).into_iter();
            if let Some(told) = told.into_iter().find(|told| told["state"] == phase) {
                return told;
            }
            assert!(start.elapsed() < PATIENCE, "never told `{phase}`");
            thread::sleep(READ);
        }
    }

    /// A line of a game's log holding `event`.
    fn line(event: Value) -> Box<serde_json::value::RawValue> {
        serde_json::value::to_raw_value(&event).expect("JSON")
    }

    /// A line of a game's log holding an event with only a level, a code and a message.
    fn logged(level: &str, code: &str, message: &str) -> Box<serde_json::value::RawValue> {
        line(json!({"level": level, "code": code, "message": message}))
    }

    /// Peers' warnings are told apart by pid, so a warning both logged counts once for each. A lone
    /// game's warnings carry no pid.
    #[test]
    fn peers_warnings_are_told_apart_by_pid() {
        let warned = || logged("WARN", "snapshot.changed", "lives added");
        let games = [(7, vec![warned(), warned()]), (8, vec![warned()])];
        let (told, _) = about_games_warnings(&games, MOST_WARNINGS);
        let lives = json!({"code": "snapshot.changed", "message": "lives added"});
        let mut twice = lives.clone();
        twice["count"] = json!(2);
        twice["pid"] = json!(7);
        let mut once = lives.clone();
        once["pid"] = json!(8);
        assert_eq!(told, [twice, once]);
        let (told, _) = about_games_warnings(&games[1..], MOST_WARNINGS);
        assert_eq!(told, [lives]);
    }

    /// Only warnings and errors are listed, a repeat as a count, up to a limit.
    #[test]
    fn warnings_repeat_as_a_count_and_stop_at_the_most() {
        let events = vec![
            logged("WARN", "snapshot.changed", "lives added"),
            logged("INFO", "scene.applied", "applied"),
            logged("WARN", codes::GG_ATTACH_CHANGED.as_str(), "attach"),
            logged("WARN", "snapshot.changed", "lives added"),
            logged("ERROR", "asset.missing", "a.png"),
            logged("WARN", "snapshot.changed", "lives added"),
            logged("WARN", "snapshot.changed", "score added"),
        ];
        let (told, more) = about_warnings(&events, 3);
        let seen: Vec<_> = told
            .iter()
            .map(|told| told["code"].as_str().unwrap())
            .collect();
        assert_eq!(
            seen,
            [
                "snapshot.changed",
                codes::GG_ATTACH_CHANGED.as_str(),
                "asset.missing"
            ]
        );
        assert_eq!(
            (told[0]["count"].clone(), told[1].get("count")),
            (json!(3), None)
        );
        assert_eq!(more, 1);
        assert_eq!(about_warnings(&events[1..2], 3), (Vec::new(), 0));
    }

    /// A run's file follows its state and goes as the run ends. A stale file isn't read.
    #[test]
    fn a_runs_file_tells_what_it_does_until_it_ends() {
        let dir = std::env::temp_dir().join(format!("gg-runs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a directory");
        let manifest = dir.join("project.ron");
        fs::write(&manifest, "()").expect("written");
        let at = path(&dir, "shards");
        let told = Told::start(
            at.clone(),
            7,
            "shards",
            Some(&manifest),
            true,
            &State::new("building"),
        );
        let mut state = State::new("running");
        state.pids = vec![42];
        state.current = Some(true);
        let patched = json!({"event": "patched", "files": ["src/main.rs"], "at": 1200});
        state.reload = Some(patched.clone());
        use crate::art::Report;
        let error = Failure::new(codes::ART_LINT, "a missing image");
        let report = told.recipe_reports();
        report("building", Report::Failed(Some("v1"), &error));
        report("figure", Report::Failed(Some("v1"), &error));
        report("figure", Report::Building);
        let built = json!({"state": "built", "found": {"px.unlined": 2}});
        report("hero", Report::Built(&built));
        told.tell(&state, 1234);
        until_told(&dir, &manifest, "running");
        let selected = pick(Some(manifest.clone()));
        let failure =
            |name, digest| recipe_failure(std::slice::from_ref(&dir), &selected, name, digest);
        assert_eq!(failure("building", "v1"), Some(json!(error)));
        assert_eq!(failure("building", "v2"), None);
        assert_eq!(failure("figure", "v1"), None);
        let read = runs_in(&dir, Some(&manifest));
        let other = runs_in(&dir, Some(&dir.join("other.ron")));
        answer(&at, 7, "art", 1200, None);
        assert_eq!(answered(&at, 7, "art"), (1200, None));
        let since = || {
            let mut told = read[0].clone();
            recipes_since(&mut told, &at, 7, "art");
            told
        };
        let (first, second) = (since(), since());
        drop(told);
        assert!(!at.with_extension("answered").exists());
        assert!(!at.with_extension("answered.lock").exists());
        let gone = at.exists();
        let stale = json!({"gg": 8, "state": "running", "updated": 1});
        fs::write(path(&dir, "foxball"), stale.to_string()).expect("written");
        let left = runs_in(&dir, None);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(read.len(), 1);
        let read = &read[0];
        assert_eq!(
            (&read["gg"], &read["state"], &read["pids"], &read["looked"]),
            (&json!(7), &json!("running"), &json!([42]), &json!(1234))
        );
        assert_eq!(read["reload"], patched);
        let art = |at: usize| (&read["art"][at]["recipe"], &read["art"][at]["state"]);
        assert_eq!(art(0), (&json!("building"), &json!("failed")));
        assert_eq!(art(1), (&json!("figure"), &json!("building")));
        assert_eq!(art(2), (&json!("hero"), &json!("built")));
        assert_eq!(read["art"][2]["found"], built["found"]);
        assert_eq!(first["art"].as_array().map(Vec::len), Some(3));
        let building = second["art"].as_array().map(|art| art[0]["recipe"].clone());
        assert_eq!(
            building,
            Some(json!("figure")),
            "the one still building: {second}"
        );
        assert!(other.is_empty() && !gone && left.is_empty());
    }

    /// A wait lists the last event the game logged for each scene and script file. Each event has
    /// only its own fields, and only the latest files' events are listed.
    #[test]
    fn a_wait_lists_the_last_event_the_game_logged_of_each_file() {
        let mut events = vec![
            line(json!({"level": "INFO", "message": "Starting GGEngine", "pid": 7})),
            line(
                json!({"level": "WARN", "code": "scene.file", "path": "scenes/main.ron",
                        "message": "doesn't load"}),
            ),
            line(
                json!({"timestamp": "t", "level": "INFO", "code": "scene.applied",
                        "path": "scenes/main.ron", "operations": 2, "message": "Applied",
                        "target": "gg_engine", "line_number": 449}),
            ),
            line(
                json!({"level": "INFO", "script": "scripts/report.luau", "component": "Report",
                        "message": "Each `Report` holds its fields"}),
            ),
            line(json!({"level": "INFO", "code": events::SCRIPT_RELOADED,
                        "script": "scripts/report.luau", "message": "Script reloaded",
                        "threadName": "main"})),
            line(
                json!({"level": "WARN", "code": "script.bad", "script": "scripts/a.luau",
                        "message": "a.luau:3: expected"}),
            ),
            line(
                json!({"level": "WARN", "code": "asset.no_id", "path": "textures/a.png",
                        "message": "no ID"}),
            ),
            line(
                json!({"level": "WARN", "code": "asset.no_prefab", "scene": "scenes/b.ron",
                        "path": "/game/scenes/b.ron", "message": "b.ron:3: no prefab"}),
            ),
        ];
        assert_eq!(
            about_files(&events),
            [
                json!({"timestamp": "t", "level": "INFO", "code": "scene.applied",
                       "message": "Applied", "path": "scenes/main.ron", "operations": 2}),
                json!({"level": "INFO", "code": events::SCRIPT_RELOADED,
                       "message": "Script reloaded", "script": "scripts/report.luau"}),
                json!({"level": "WARN", "code": "script.bad", "message": "a.luau:3: expected",
                       "script": "scripts/a.luau"}),
                json!({"level": "WARN", "code": "asset.no_prefab", "message": "b.ron:3: no prefab",
                       "path": "/game/scenes/b.ron"}),
            ]
        );
        let reload = |i| {
            json!({"level": "INFO", "code": events::SCRIPT_RELOADED,
                   "script": format!("{i}.luau"), "message": "Script reloaded"})
        };
        events.extend((0..MOST_FILE_EVENTS).map(|i| line(reload(i))));
        let listed = about_files(&events);
        let latest: Vec<Value> = (0..MOST_FILE_EVENTS).map(reload).collect();
        assert_eq!(listed, latest, "the latest files'");
    }

    /// Saving twice and waiting once lists both outcomes. Save, wait, save, wait lists only the
    /// second. The cursor belongs to the run's file, and a later run's file doesn't take an earlier
    /// run's cursor.
    #[test]
    fn a_wait_lists_the_outcomes_since_the_last_answer() {
        let dir = std::env::temp_dir().join(format!("gg-answered-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a directory");
        let at = path(&dir, "shards");
        let patched = |at: u64| json!({"event": "patched", "files": ["src/main.rs"], "at": at});
        let rebuilt = json!({"event": "rebuilt", "why": "a field", "build_ms": 900, "at": 200});
        let failed = json!({"event": "patch_failed", "error": {"code": codes::GG_BUILD.as_str()}, "at": 300});
        // What the run has told so far, and what each wait answers with.
        let mut told = json!({"gg": 7, "reloads": [rebuilt, patched(250)]});
        let wait = |told: &Value| {
            let mut told = told.clone();
            let (until, logs) = answered(&at, 7, "gg");
            let shown = listed(&mut told, until);
            answer(&at, 7, "gg", shown.until.unwrap_or(until), logs.as_ref());
            let events = told["reloads"].as_array().expect("reloads").iter();
            let events = events.map(|outcome| outcome["event"].as_str().unwrap().to_owned());
            (
                events.collect::<Vec<_>>(),
                told.get("reloads_more").cloned(),
                shown,
            )
        };
        let (both, ..) = wait(&told);
        assert_eq!(both, ["rebuilt", "patched"], "oldest first");
        let (none, _, shown) = wait(&told);
        assert!(none.is_empty() && shown.until.is_none(), "answered once");
        told["reloads"].as_array_mut().unwrap().push(failed);
        let (second, ..) = wait(&told);
        assert_eq!(second, ["patch_failed"], "the second alone");
        // Another run's answer isn't this run's.
        assert_eq!(answered(&at, 8, "gg"), (0, None));
        assert_eq!(answered(&at, 7, "gg"), (300, None));
        // Where the game's log was read to, for the next wait to list file events since.
        let logs = json!({"run": 5, "from": 42});
        answer(&at, 7, "gg", 300, Some(&logs));
        assert_eq!(answered(&at, 7, "gg"), (300, Some(logs)));
        assert_eq!(answered(&at, 8, "gg"), (0, None));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Each agent sees all the outcomes and file events since its own answer, even when two
    /// finish together or a slower call by the same agent finishes last.
    #[test]
    fn waits_keep_each_agents_place_in_reloads_and_logs() {
        let dir = std::env::temp_dir().join(format!("gg-agents-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory");
        let at = path(&dir, "shards");
        let logs = |from| json!({"run": 3, "from": from});
        let old = json!({"gg": 7, "at": 10, "logs": logs(1)});
        fs::write(at.with_extension("answered"), old.to_string()).expect("plain gg");
        assert_eq!(answered(&at, 7, "art"), (0, None));
        let agents = [("art", 30), ("Art", 45), ("game", 50)];
        let together = std::sync::Barrier::new(agents.len());
        thread::scope(|scope| {
            let at = &at;
            let together = &together;
            for (client, until) in agents {
                scope.spawn(move || {
                    together.wait();
                    answer(at, 7, client, until, Some(&logs(until)));
                });
            }
        });
        answer(&at, 7, "game", 20, Some(&logs(15)));
        for (client, until) in agents {
            assert_eq!(answered(&at, 7, client), (until, Some(logs(until))));
            assert_eq!(answered(&at, 8, client), (0, None));
        }
        assert_eq!(answered(&at, 7, "gg"), (10, Some(logs(1))));
        // A restarted game gives its log new numbers even if no patch was listed.
        let next = json!({"run": 4, "from": 1});
        answer(&at, 7, "game", 50, Some(&next));
        assert_eq!(answered(&at, 7, "game"), (50, Some(next)));
        let _ = fs::remove_dir_all(&dir);
    }

    /// At most ten outcomes are listed, the latest, with how many came before. A rebuild's kept
    /// warnings join the tally.
    #[test]
    fn a_wait_lists_ten_and_tallies_the_warnings_of_every_rebuild() {
        let warning = |message: &str| json!({"code": "snapshot.changed", "message": message});
        let mut once = warning("lives added");
        once["count"] = json!(2);
        let outcomes: Vec<Value> = (1..=12)
            .map(|at| json!({"event": "patched", "files": ["a.rs"], "at": at}))
            .collect();
        let mut told = json!({"reloads": outcomes});
        let shown = listed(&mut told, 0);
        let kept = told["reloads"].as_array().unwrap();
        assert_eq!((kept.len(), &told["reloads_more"]), (10, &json!(2)));
        assert_eq!((kept[0]["at"].clone(), shown.until), (json!(3), Some(12)));
        assert!(!shown.rebuilt);
        let mut told = json!({"reloads": [
            {"event": "rebuilt", "at": 10, "warnings": [once, warning("score added")]},
            {"event": "rebuilt", "at": 20},
        ]});
        let shown = listed(&mut told, 0);
        assert!(shown.rebuilt);
        assert!(
            told["reloads"][0].get("warnings").is_none(),
            "told apart, as `warnings`"
        );
        let mut tally = shown.warnings;
        let lives = logged("WARN", "snapshot.changed", "lives added");
        tally_events(&mut tally, &[lives], None);
        let (told, more) = told_warnings(tally, MOST_WARNINGS);
        assert_eq!(more, 0);
        assert_eq!(
            told,
            [
                json!({"code": "snapshot.changed", "message": "lives added", "count": 3}),
                warning("score added"),
            ]
        );
        // Only the later rebuild, since the answer.
        let mut told = json!({"reloads": [
            {"event": "rebuilt", "at": 10},
            {"event": "rebuilt", "at": 20},
        ]});
        let shown = listed(&mut told, 10);
        assert!(shown.rebuilt && shown.until == Some(20));
        let mut told = json!({"reloads": [
            {"event": "rebuilt", "at": 10},
            {"event": "rebuilt", "at": 20},
        ]});
        let shown = listed(&mut told, 20);
        assert!(!shown.rebuilt && shown.until.is_none());
    }

    /// A wait tells what the game warned of since the last answer, besides what the listed
    /// restarts kept.
    ///
    /// An example is a script's refused write at a tick after its reload, though a later event of
    /// the script hides it from `files`. A kept warning that is in the log too counts once.
    #[test]
    fn a_wait_lists_the_warnings_since_the_last_answer() {
        let added = "Run.gold: added, at its default";
        let mut told = json!({"reloads": [
            {"event": "restarted", "at": 10, "warnings": [{"code": "snapshot.changed",
                "message": added}]},
        ]});
        let mut tally = listed(&mut told, 0).warnings;
        let refused = "can't reach `Enemy.health`: -1 is below the field's min, 0";
        let events = [
            logged("WARN", "snapshot.changed", added),
            logged("WARN", "script.error", refused),
            logged("INFO", events::SCRIPT_RELOADED, "Script reloaded"),
            logged("WARN", "script.error", refused),
        ];
        tally_since(&mut tally, &events, None);
        let (told, more) = told_warnings(tally, MOST_WARNINGS);
        assert_eq!(more, 0);
        assert_eq!(
            told,
            [
                json!({"code": "snapshot.changed", "message": added}),
                json!({"code": "script.error", "message": refused, "count": 2}),
            ]
        );
    }

    /// A wait lists each other kind of file by its latest event, like scenes and scripts.
    ///
    /// - UI and prefab files.
    /// - UIs and sounds added from their folders, sounds and music reloaded, and the actions' file
    ///   bound again or refused.
    /// - Shaders by their paths, and textures, models and fonts by their names, when they reload or
    ///   when a warning says why one didn't.
    #[test]
    fn a_wait_lists_each_kind_of_file_by_its_latest_event() {
        let actions = "/game/actions.ron";
        let shader = json!({"level": "INFO", "code": gg_api::codes::SHADER_RELOADED.as_str(), "shader": "floor",
                            "path": "shaders/floor.slang", "message": "Shader reloaded"});
        let texture = json!({"level": "INFO", "code": gg_api::codes::TEXTURE_RELOADED.as_str(), "texture": "disc.png",
                             "path": "/game/assets/disc.png", "message": "Texture reloaded"});
        let font = json!({"level": "WARN", "code": "asset.outside_root", "font": "ui.ttf",
                          "message": "outside"});
        let cases = [
            (
                "UIs and prefabs",
                vec![
                    json!({"timestamp": "t", "level": "INFO", "code": gg_api::codes::UI_RELOADED.as_str(),
                           "ui": "ui/hud.ui", "message": "UI reloaded", "target": "gg_engine"}),
                    json!({"level": "INFO", "code": gg_api::codes::PREFAB_RELOADED.as_str(),
                           "prefab": "prefabs/ship.prefab", "message": "Prefab reloaded"}),
                    json!({"level": "WARN", "code": gg_ui::codes::UI_SYNTAX.as_str(), "ui": "ui/hud.ui",
                           "message": "expected a node"}),
                    json!({"level": "INFO", "prefab": "prefabs/other.prefab", "message": "Loaded"}),
                ],
                vec![
                    json!({"level": "INFO", "code": gg_api::codes::PREFAB_RELOADED.as_str(), "message": "Prefab reloaded",
                           "prefab": "prefabs/ship.prefab"}),
                    json!({"level": "WARN", "code": gg_ui::codes::UI_SYNTAX.as_str(), "message": "expected a node",
                           "ui": "ui/hud.ui"}),
                ],
            ),
            (
                "added files, sounds and actions",
                vec![
                    json!({"level": "INFO", "code": gg_api::codes::UI_ADDED.as_str(), "ui": "ui/over.ui", "name": "over",
                           "message": "Added a UI saved to its folder"}),
                    json!({"level": "INFO", "code": gg_api::codes::SOUND_ADDED.as_str(), "sound": "sounds/dash.wav",
                           "message": "Added a sound saved to its folder"}),
                    json!({"level": "INFO", "code": gg_api::codes::SOUND_RELOADED.as_str(), "sound": "sounds/dash.wav",
                           "message": "Sound reloaded"}),
                    json!({"level": "INFO", "code": gg_api::codes::MUSIC_RELOADED.as_str(), "music": "music/day.ogg",
                           "message": "Music reloaded"}),
                    json!({"level": "WARN", "code": "asset.bad_sound", "sound": "sounds/bad.wav",
                           "message": "doesn't decode"}),
                    json!({"level": "WARN", "code": gg_core::codes::ACTIONS_BAD_FILE.as_str(), "path": actions,
                           "message": "unknown key"}),
                    json!({"level": "INFO", "code": gg_api::codes::ACTIONS_BOUND.as_str(), "path": actions,
                           "message": "Bound the actions again"}),
                ],
                vec![
                    json!({"level": "INFO", "code": gg_api::codes::UI_ADDED.as_str(), "ui": "ui/over.ui",
                           "message": "Added a UI saved to its folder"}),
                    json!({"level": "INFO", "code": gg_api::codes::SOUND_RELOADED.as_str(), "sound": "sounds/dash.wav",
                           "message": "Sound reloaded"}),
                    json!({"level": "INFO", "code": gg_api::codes::MUSIC_RELOADED.as_str(), "music": "music/day.ogg",
                           "message": "Music reloaded"}),
                    json!({"level": "WARN", "code": "asset.bad_sound", "sound": "sounds/bad.wav",
                           "message": "doesn't decode"}),
                    json!({"level": "INFO", "code": gg_api::codes::ACTIONS_BOUND.as_str(), "path": actions,
                           "message": "Bound the actions again"}),
                ],
            ),
            (
                "shaders, textures, models and fonts",
                vec![
                    json!({"level": "WARN", "code": "renderer.bad_shader", "shader": "floor",
                           "path": "shaders/floor.slang", "message": "expected ;"}),
                    shader.clone(),
                    texture.clone(),
                    json!({"level": "INFO", "texture": "other.png", "message": "Loaded"}),
                    font.clone(),
                ],
                vec![shader, texture, font],
            ),
        ];
        for (kinds, events, listed) in cases {
            let events: Vec<_> = events.into_iter().map(line).collect();
            assert_eq!(about_files(&events), listed, "{kinds}");
        }
    }

    /// `quit` ends a run that waits without a game, through a request the run takes only if it's
    /// the run's own. A run doing anything else is left to say why no game answers, whatever the
    /// grant. A grant without `quit` asks a waiting run nothing.
    #[test]
    fn quit_ends_a_run_that_waits_without_a_game() {
        // gg's directory is in the workspace, so cargo names its target directory. No project there
        // is any other run's.
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = build::target_dir(Some(here)).expect("the target directory");
        let project = here.join(format!("quit-{}.ron", std::process::id()));
        let package = format!("quit-{}", std::process::id());
        let at = path(&target, &package);
        let failed = Failure::new(codes::GG_BUILD, "error[E0308]: mismatched types");
        let waiting = State {
            error: Some(failed),
            ..State::new("waiting")
        };
        let told = Told::start(at.clone(), 4242, &package, Some(&project), true, &waiting);
        // Another run's request is left alone.
        fs::write(quit_path(&at), "4243").expect("written");
        let others = told.asked_to_quit();
        let down = || Failure::new(codes::GG_BUILD_FAILED, "its last build failed");
        let granted = |grant: &[&str]| Pick {
            grant: Some(grant.iter().map(|&given| given.to_owned()).collect()),
            ..pick(Some(project.clone()))
        };
        // Running: not asked, and why no game answers whatever the grant.
        told.tell(&State::new("running"), now_ms());
        until_told(&target, &project, "running");
        let running = quit(&pick(Some(project.clone())), down()).map_err(|failure| failure.code);
        let ungranted = quit(&granted(&["read"]), down()).map_err(|failure| failure.code);
        told.tell(&waiting, now_ms());
        until_told(&target, &project, "waiting");
        // Refused before it writes: the other run's request stays as it was.
        let refused = quit(&granted(&["read", "patch"]), down()).map_err(|failure| failure.code);
        let request = fs::read_to_string(quit_path(&at)).ok();
        // The run's side: its wait polls for the request, then ends.
        let run = thread::spawn(move || {
            let start = Instant::now();
            while !told.asked_to_quit() && start.elapsed() < PATIENCE {
                thread::sleep(Duration::from_millis(100));
            }
        });
        let ended = quit(&granted(&["read", "quit"]), down()).map_err(|failure| failure.code);
        run.join().expect("no panic");
        let left = (at.exists(), quit_path(&at).exists());
        assert!(!others, "a request for another run");
        assert_eq!(running, Err(codes::GG_BUILD_FAILED.as_str().to_owned()));
        assert_eq!(
            ungranted,
            Err(codes::GG_BUILD_FAILED.as_str().to_owned()),
            "no run waits"
        );
        assert_eq!(
            refused,
            Err(gg_api::codes::API_UNGRANTED.as_str().to_owned())
        );
        assert_eq!(request.as_deref(), Some("4243"), "nothing asked");
        assert_eq!(ended, Ok(json!({"run": 4242})));
        assert_eq!(
            left,
            (false, false),
            "the run's file and the request are gone"
        );
    }

    /// `rebuild` asks a run that builds the game, through a request the run takes only if it's the
    /// run's own. A failed rebuild answers with its errors, and one that succeeded goes on to wait
    /// like [`wait`].
    ///
    /// Each ask waits at most [`PATIENCE`], and ends as soon as the run's file says how. After a
    /// rebuild that succeeded, the run here waits without a game, so the wait ends at once.
    #[test]
    fn rebuild_asks_the_run_and_waits_for_its_answer() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = build::target_dir(Some(here)).expect("the target directory");
        let project = here.join(format!("rebuild-{}.ron", std::process::id()));
        let package = format!("rebuild-{}", std::process::id());
        let at = path(&target, &package);
        let running = State {
            pids: vec![4244],
            current: Some(true),
            ..State::new("running")
        };
        let waiting = State::new("waiting");
        let ask = |fresh, pid| {
            let pick = Pick {
                pid,
                ..pick(Some(project.clone()))
            };
            let asked = rebuild(&pick, PATIENCE, fresh, false);
            asked.map_err(|failure| (failure.code, failure.message))
        };
        // A run that doesn't build the game itself.
        let told = Told::start(at.clone(), 4242, &package, Some(&project), false, &running);
        let refused = ask(false, None).map_err(|(code, _)| code);
        drop(told);
        let told = Told::start(at.clone(), 4242, &package, Some(&project), true, &running);
        // Another run's request is left alone.
        fs::write(rebuild_path(&at, false), "4243").expect("written");
        let others = told.asked_to_rebuild();
        let _ = fs::remove_file(rebuild_path(&at, false));
        // Both kinds at once are one request, afresh.
        for fresh in [false, true] {
            fs::write(rebuild_path(&at, fresh), "4242").expect("written");
        }
        let both = told
            .asked_to_rebuild()
            .map(|asked| (asked.fresh, asked.discard));
        fs::write(at.with_extension("discard"), "4242").expect("written");
        let explicit = told.asked_to_rebuild().expect("discard");
        assert!(explicit.fresh && explicit.discard);
        assert!(told.asked_to_rebuild().is_none());
        // The run's side: it takes each request, failing the first rebuild and not the second.
        // When asked afresh, a rebuild under way that wasn't afresh lands first and fails.
        let asking = Arc::new(AtomicBool::new(true));
        let going = asking.clone();
        let run = thread::spawn(move || {
            let failed = || {
                Some(Failure::new(
                    codes::GG_BUILD,
                    "error[E0308]: mismatched types",
                ))
            };
            let mut answers = [failed(), None].into_iter();
            let mut taken = Vec::new();
            while going.load(Ordering::Relaxed) {
                if let Some(asked) = told.asked_to_rebuild() {
                    if !taken.is_empty() {
                        // The game PID is gone by the time the run answers the second request.
                        told.tell(&waiting, now_ms());
                    }
                    if asked.fresh {
                        let under_way = Asked {
                            fresh: false,
                            ..asked
                        };
                        told.answer(under_way, failed().as_ref());
                        thread::sleep(WRITE * 3);
                        told.answer(asked, None);
                    } else {
                        told.answer(asked, answers.next().flatten().as_ref());
                    }
                    taken.push(asked.fresh);
                }
                let state = if taken.len() < 2 { &running } else { &waiting };
                told.tell(state, now_ms());
                thread::sleep(Duration::from_millis(50));
            }
            taken
        });
        let failed = ask(false, None);
        // Once answered, the wait goes on, here to a run without a game.
        let rebuilt = ask(false, Some(4244));
        let fresh = ask(true, None);
        asking.store(false, Ordering::Relaxed);
        let taken = run.join().expect("no panic");
        let left = [
            at.clone(),
            rebuild_path(&at, false),
            rebuild_path(&at, true),
        ]
        .map(|at| at.exists());
        assert_eq!(refused, Err(codes::GG_NO_REBUILD.as_str().to_owned()));
        assert_eq!(others, None, "a request for another run");
        assert_eq!(both, Some((true, false)));
        assert_eq!(taken, [false, false, true]);
        let Err((code, message)) = failed else {
            panic!("a failed rebuild answers {failed:?}");
        };
        assert!(
            code == codes::GG_BUILD_FAILED.as_str() && message.contains("E0308"),
            "{message}"
        );
        for rebuilt in [rebuilt, fresh] {
            let Err((code, message)) = rebuilt else {
                panic!("no game answers here, but {rebuilt:?}");
            };
            assert!(
                code == codes::GG_WAITING.as_str() && message.starts_with("no game answers"),
                "{message}"
            );
        }
        assert_eq!(left, [false; 3], "the run's file and requests are gone");
    }

    /// `rebuild` with `fresh` and `discard` needs `scene` beside `patch`, like a game's `scene`
    /// that discards unsaved edits. Without `fresh`, `discard` drops nothing, so it needs only
    /// `patch`. Refused, it looks for no run. Here no run is there to find.
    #[test]
    fn a_rebuild_that_discards_needs_scene_too() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let project = here.join(format!("discard-{}.ron", std::process::id()));
        let ask = |grant: &[&str], fresh, discard| {
            let pick = Pick {
                grant: Some(grant.iter().map(|&given| given.to_owned()).collect()),
                ..pick(Some(project.clone()))
            };
            let asked = rebuild(&pick, Duration::from_millis(1), fresh, discard);
            asked.map_err(|failure| (failure.code, failure.message))
        };
        let refused = ask(&["read", "patch"], true, true).map_err(|(code, message)| {
            assert!(message.contains("needs `scene`"), "{message}");
            code
        });
        let kept = ask(&["read", "patch"], true, false).map_err(|(code, _)| code);
        let unfresh = ask(&["read", "patch"], false, true).map_err(|(code, _)| code);
        let discarded = ask(&["patch", "scene"], true, true).map_err(|(code, _)| code);
        assert_eq!(
            refused,
            Err(gg_api::codes::API_UNGRANTED.as_str().to_owned())
        );
        assert_eq!(kept, Err(codes::GG_NO_RUN.as_str().to_owned()));
        assert_eq!(
            unfresh,
            Err(codes::GG_NO_RUN.as_str().to_owned()),
            "not fresh"
        );
        assert_eq!(discarded, Err(codes::GG_NO_RUN.as_str().to_owned()));
    }

    /// `hold` asks a run that builds the game to hold its edits, through a request the run takes
    /// only if it's the run's own, and returns once the run holds. `wait` fails with `gg.held`
    /// meanwhile. `release` lets go, then waits like [`wait`].
    #[test]
    fn hold_holds_the_runs_edits_until_release() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = build::target_dir(Some(here)).expect("the target directory");
        let project = here.join(format!("hold-{}.ron", std::process::id()));
        let package = format!("hold-{}", std::process::id());
        let at = path(&target, &package);
        let running = State {
            pids: vec![4244],
            current: Some(true),
            ..State::new("running")
        };
        let ask = |release| {
            let asked = hold(&pick(Some(project.clone())), release, PATIENCE);
            asked.map_err(|failure| failure.code)
        };
        // A run that doesn't build the game itself.
        let told = Told::start(at.clone(), 4242, &package, Some(&project), false, &running);
        let refused = ask(false);
        drop(told);
        let told = Told::start(at.clone(), 4242, &package, Some(&project), true, &running);
        // Another run's request is left alone.
        fs::write(hold_path(&at), "4243").expect("written");
        let others = told.held();
        let _ = fs::remove_file(hold_path(&at));
        // The run's side: it holds while asked, as `Patches::state` says, then waits without a
        // game once let go.
        let asking = Arc::new(AtomicBool::new(true));
        let going = asking.clone();
        let run = thread::spawn(move || {
            while going.load(Ordering::Relaxed) {
                let state = match told.held() {
                    true => State {
                        held: true,
                        ..State::new("held")
                    },
                    false => State::new("waiting"),
                };
                told.tell(&state, now_ms());
                thread::sleep(Duration::from_millis(50));
            }
        });
        let held = ask(false).map(|told| (told["state"].clone(), told["held"].clone()));
        let waited = wait(&pick(Some(project.clone())), PATIENCE).map_err(|failure| failure.code);
        let released = ask(true);
        asking.store(false, Ordering::Relaxed);
        run.join().expect("no panic");
        assert_eq!(refused, Err(codes::GG_NO_REBUILD.as_str().to_owned()));
        assert!(!others, "a request for another run");
        assert_eq!(held, Ok((json!("held"), json!(true))));
        assert_eq!(waited, Err(codes::GG_HELD.as_str().to_owned()));
        assert_eq!(
            released,
            Err(codes::GG_WAITING.as_str().to_owned()),
            "waited like `wait`"
        );
        let left = [at.clone(), hold_path(&at)].map(|at| at.exists());
        assert_eq!(left, [false; 2], "the run's file and request are gone");
    }

    /// A `rebuild` asks after every take before it, even one in the same millisecond. It asks once
    /// its time has come, so a later take of its request is never earlier.
    #[test]
    fn a_rebuild_asks_after_every_take_before_it() {
        for _ in 0..20 {
            let taken = now_ms();
            let asked = asking();
            let written = now_ms();
            assert!(
                taken < asked && asked <= written,
                "{taken} {asked} {written}"
            );
        }
    }

    /// A game down says what its run does, with the build's errors.
    #[test]
    fn a_game_down_says_what_its_run_does() {
        let told = |phase: &str, error: Value| json!({"gg": 7, "state": phase, "why": null, "error": error});
        let failed =
            json!({"code": codes::GG_BUILD.as_str(), "message": "error[E0308]: mismatched types"});
        let seen: Vec<String> = [
            told("rebuilding", Value::Null),
            told("building", Value::Null),
            told("waiting", failed.clone()),
            told("waiting", Value::Null),
            told("starting", Value::Null),
        ]
        .iter()
        .map(|told| down_as(told).code)
        .collect();
        assert_eq!(
            seen,
            [
                codes::GG_REBUILDING.as_str(),
                codes::GG_REBUILDING.as_str(),
                codes::GG_BUILD_FAILED.as_str(),
                codes::GG_WAITING.as_str(),
                codes::GG_STARTING.as_str()
            ]
        );
        let message = down_as(&told("waiting", failed)).message;
        assert!(
            message.contains("E0308") && message.contains("gg wait"),
            "{message}"
        );
        // A pick outside any run's project finds none.
        assert!(down(&pick(Some(PathBuf::from("/nowhere/project.ron")))).is_none());
    }

    /// A run is found in any of the target directories gg looks in. Without one, `gg.no_run` names
    /// them all.
    #[test]
    fn a_run_is_found_in_any_target_directory() {
        let dir = std::env::temp_dir().join(format!("gg-targets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let targets = [dir.join("resolved"), dir.join("own")];
        for target in &targets {
            fs::create_dir_all(target).expect("a directory");
        }
        let manifest = dir.join("project.ron");
        fs::write(&manifest, "()").expect("written");
        let find = |pid: Option<u32>| {
            let pick = Pick {
                pid,
                ..pick(Some(manifest.clone()))
            };
            found(&targets, &pick, Instant::now(), READ)
        };
        let none = find(None).map(|run| run.at);
        let told = json!({"gg": 8, "package": "shards", "state": "running", "pids": [42], "updated": now_ms(),
                          "project": manifest});
        fs::write(path(&targets[1], "shards"), told.to_string()).expect("written");
        let one = find(None).map(|run| (run.at, run.gg));
        let other = find(Some(43)).map(|run| run.at);
        let _ = fs::remove_dir_all(&dir);
        let none = none.expect_err("no run");
        assert_eq!(none.code, codes::GG_NO_RUN.as_str());
        let named =
            (targets.iter()).all(|target| none.message.contains(&*target.to_string_lossy()));
        assert!(named, "{}", none.message);
        assert_eq!(one.ok(), Some((path(&targets[1], "shards"), 8)));
        assert_eq!(
            other.map_err(|failure| failure.code).err().as_deref(),
            Some(codes::GG_NO_RUN.as_str())
        );
    }

    /// The joiner's old PID can become the host's. A new supervisor using the same file
    /// cannot answer the previous run's wait.
    #[test]
    fn a_wait_follows_the_peer_through_a_restart() {
        let dir = std::env::temp_dir().join(format!("gg-follow-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory");
        let tell = |gg: u32, pids: &[u32]| {
            let told = json!({"gg": gg, "package": "shards", "pids": pids, "updated": now_ms()});
            fs::write(path(&dir, "shards"), told.to_string()).expect("written");
        };
        tell(8, &[41, 42]);
        let mut pick = pick(None);
        pick.pid = Some(42);
        let mut run =
            found(std::slice::from_ref(&dir), &pick, Instant::now(), READ).expect("the joiner");
        tell(8, &[]);
        run.refresh().expect("restarting");
        assert_eq!(run.pid(), None);
        tell(8, &[42, 43]);
        run.refresh().expect("restarted");
        assert_eq!(run.pid(), Some(43));
        tell(9, &[42, 43]);
        assert_eq!(
            run.refresh().expect_err("another run").code,
            codes::GG_NO_RUN.as_str()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A wait for a missing file gives it a moment, then fails with `gg.no_run`.
    #[test]
    fn a_wait_without_a_run_waits_for_its_file_a_moment() {
        // gg's directory holds no project, so the editor's run isn't this one. The directory is in
        // the workspace, so cargo names its target directory.
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("project.ron");
        // Two of the pauses between its looks for the file.
        let timeout = WRITE * 2;
        let start = Instant::now();
        let waited = wait(&pick(Some(project)), timeout);
        let failed = waited.err().map(|failure| failure.code);
        assert_eq!(failed.as_deref(), Some(codes::GG_NO_RUN.as_str()));
        assert!(start.elapsed() >= timeout && start.elapsed() < GRACE * 2);
    }

    /// A wait goes on until the run looks at the sources, then ends on their code or failed build.
    #[test]
    fn a_wait_ends_once_the_edits_code_runs_or_fails() {
        let told = |phase: &str, looked: u64, current: Option<bool>, error: Value| json!({"gg": 7, "state": phase, "looked": looked, "current": current, "error": error});
        let failed = json!({"code": codes::GG_BUILD.as_str(), "message": "error: expected `;`"});
        let at = |told: Value| waited(&told, 100).map(|waited| waited.map_err(|f| f.code));
        // Looked before the wait started: waits on.
        assert!(at(told("running", 99, Some(true), Value::Null)).is_none());
        // Looked since: an edit not yet acted on, patching or rebuilding still waits.
        for phase in [
            "changed",
            "patching",
            "rebuilding",
            "restarting",
            "starting",
        ] {
            assert!(
                at(told(phase, 100, Some(false), Value::Null)).is_none(),
                "{phase}"
            );
        }
        assert!(matches!(
            at(told("running", 100, Some(true), Value::Null)),
            Some(Ok(_))
        ));
        // A run that watches nothing ends when its game serves.
        assert!(matches!(
            at(told("running", 100, None, Value::Null)),
            Some(Ok(_))
        ));
        let build_failed = Some(Err(codes::GG_BUILD_FAILED.as_str().to_owned()));
        assert_eq!(
            at(told("running", 100, Some(false), failed.clone())),
            build_failed
        );
        assert_eq!(at(told("waiting", 100, Some(false), failed)), build_failed);
        assert_eq!(
            at(told("waiting", 100, Some(false), Value::Null)),
            Some(Err(codes::GG_WAITING.as_str().to_owned()))
        );
    }

    /// A crash since the last answer fails the next wait with its first error and what its
    /// restart lost. A wait that fails so answers it, so the wait after lists it no more.
    #[test]
    fn a_crash_fails_the_next_wait_once() {
        let panic = json!({"level": "ERROR", "code": gg_core::codes::LOG_PANIC.as_str(), "message": "boost 6 is too high",
                           "location": "src/main.rs:133:13"});
        let crashed = json!({
            "event": "crashed", "pid": 42, "status": 101, "log": "logs/game-42.jsonl",
            "errors": [panic],
            "restored": {"snapshot": "game-1.snapshot", "ticks": 300, "lost_ms": 2400},
            "at": 20,
        });
        let patched = json!({"event": "patched", "files": ["src/main.rs"], "at": 10});
        let told = json!({"gg": 7, "package": "crashes", "reloads": [patched, crashed]});
        let Some(failure) = crashed_since(&told, 0) else {
            panic!("a crash");
        };
        assert_eq!(failure.code, codes::GG_CRASHED.as_str());
        for said in [
            "process 42 crashed (101)",
            "log.panic: boost 6 is too high, at src/main.rs:133:13",
            "snapshot at tick 300, written 2400 ms before",
            "logs/game-42.jsonl",
        ] {
            assert!(failure.message.contains(said), "{}", failure.message);
        }
        assert!(crashed_since(&told, 20).is_none(), "answered");
        // Answered by the failing wait, up to the latest outcome.
        let dir = std::env::temp_dir().join(format!("gg-crashes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a directory");
        let at = path(&dir, "crashes");
        let nowhere = Path::new(env!("CARGO_MANIFEST_DIR")).join("project.ron");
        let mut client = pick(Some(nowhere));
        client.client = "art".to_owned();
        answer_failed(&client, &at, 7, &told, 0, None);
        let (until, _) = answered(&at, 7, "art");
        assert_eq!(answered(&at, 7, "gg"), (0, None));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(until, 20);
        // A hang tells where its stacks went, and a run that waits says why.
        let hung = json!({"event": "hung", "pid": 42, "seconds": 10, "errors": [],
                          "stacks": "hung-42.txt", "waits": "it ended before its first snapshot",
                          "at": 30});
        let told = json!({"reloads": [hung]});
        let failure = crashed_since(&told, 20).expect("a hang");
        assert_eq!(failure.code, codes::GG_HUNG.as_str());
        for said in [
            "stopped for 10 s",
            "hung-42.txt",
            "before its first snapshot",
        ] {
            assert!(failure.message.contains(said), "{}", failure.message);
        }
    }

    /// A single wait can answer several interrupted processes. Their edit ranges are local to
    /// each process and match an `apply` answer's `pid` and `edit`.
    #[test]
    fn a_wait_reports_every_unanswered_crash_s_edits() {
        let risk = |pid| {
            json!({"pid": pid, "first": 3, "last": 3, "latest": [
                {"edit": 3, "author": "one", "operation": "create an entity",
                 "count": 1, "play": false, "ticks": 50}
            ]})
        };
        let told = json!({"reloads": [
            {"event": "crashed", "pid": 7, "at": 10, "edits_at_risk": risk(7)},
            {"event": "hung", "pid": 8, "at": 20, "seconds": 10, "edits_at_risk": risk(8)}
        ]});
        for (answered, expected) in [(0, json!([risk(7), risk(8)])), (10, json!([risk(8)]))] {
            let failure = crashed_since(&told, answered).expect("a failure");
            assert_eq!(failure.code, codes::GG_HUNG.as_str());
            assert_eq!(json!(failure)["edits_at_risk"], expected);
        }
        assert!(crashed_since(&told, 20).is_none());
    }

    /// The three events that builds without gg-api log are gg-core's codes. gg-api, which doesn't
    /// use gg-core, names them as text, which this holds to gg-core's.
    #[test]
    fn the_events_of_builds_without_gg_api_are_gg_core_s() {
        assert_eq!(events::SCRIPT_RELOADED, gg_core::codes::SCRIPT_RELOADED);
        assert_eq!(events::BAD_ACTIONS, gg_core::codes::ACTIONS_BAD_FILE);
        assert_eq!(events::ENGINE_PERF, gg_core::codes::ENGINE_PERF);
    }

    /// gg's notes of its failed patches, restarts and rebuilds leave a wait's warnings, because
    /// its outcomes tell them. The game's own warnings stay.
    #[test]
    fn a_wait_leaves_out_ggs_notes_of_its_failures() {
        let mut tally = Tally::new();
        for code in [
            codes::GG_PATCH_FAILED.as_str(),
            "script.error",
            codes::GG_REBUILD_FAILED.as_str(),
            codes::GG_ATTACH_CHANGED.as_str(),
        ] {
            tally_add(&mut tally, json!(code), json!("said"), None, 1);
        }
        without_outcome_notes(&mut tally);
        let seen: Vec<&Value> = tally.iter().map(|(code, ..)| code).collect();
        assert_eq!(
            seen,
            [
                &json!("script.error"),
                &json!(codes::GG_ATTACH_CHANGED.as_str())
            ]
        );
    }

    /// A fresh start is refused while the open scene or one edited in play has unsaved edits,
    /// naming it.
    #[test]
    fn a_fresh_start_is_refused_while_the_scene_is_unsaved() {
        let status = |unsaved: bool| -> Status {
            let status = json!({"ticks": 9, "paused": false, "frames": 9, "entities": 3,
                                "view": null, "scene": "scenes/arena.ron", "unsaved": unsaved});
            serde_json::from_value(status).expect("a status")
        };
        assert!(unsaved(&status(false)).is_none());
        let refused = unsaved(&status(true)).expect("refused");
        assert_eq!(refused.code, gg_api::codes::SCENE_UNSAVED.as_str());
        assert!(
            refused
                .message
                .contains("`gg scene save` writes them to scenes/arena.ron"),
            "{}",
            refused.message
        );
        let mut played = status(false);
        played.also_unsaved = vec!["scenes/level2.ron".to_owned()];
        let refused = unsaved(&played).expect("refused");
        assert!(
            refused.message.contains("to scenes/level2.ron first"),
            "{refused}"
        );
    }
}
