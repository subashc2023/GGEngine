//! The running games: finding them by session file, calling them, reading their logs.

use std::collections::HashSet;
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gg_api::{Client, Failure, LogEvents, Pulse, Session, ViewMode, while_paused};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use crate::codes;
use crate::{build, runs};

/// On the loopback only an ended game's refusal takes time.
const CONNECT: Duration = Duration::from_secs(2);

/// How long each following `logs` waits for events, in milliseconds.
const FOLLOWING_MS: u64 = 1_000;

/// Which game to call, and how.
///
/// - How long to wait.
/// - The client name, the author of its edits.
/// - The capabilities to keep the connection to (`None`: all).
/// - Inside a project, its manifest's path. Only that project's games are reached.
#[derive(Clone)]
pub(crate) struct Pick {
    pub(crate) pid: Option<u32>,
    pub(crate) app: Option<String>,
    pub(crate) timeout: Duration,
    pub(crate) client: String,
    pub(crate) grant: Option<Vec<String>>,
    pub(crate) project: Option<PathBuf>,
}

/// Refuses `tool`, which gg does itself rather than call a game, unless `pick`'s grant has `need`.
///
/// A game refuses a method beyond its connection's grant alike, by the same code. `need` `None`
/// is every capability, which only a call without `--grant` has. Grants restrain a sandboxed
/// agent, which reaches gg's own tools through `gg mcp`.
///
/// Fails with `api.ungranted`.
pub(crate) fn granted(pick: &Pick, tool: &str, need: Option<&str>) -> Result<(), Failure> {
    let Some(grant) = &pick.grant else {
        return Ok(());
    };
    if need.is_some_and(|need| grant.iter().any(|given| given == need)) {
        return Ok(());
    }
    let need = match need {
        Some(need) => format!("`{need}`"),
        None => "every capability, which only a call without `--grant` has".to_owned(),
    };
    let message = format!(
        "`{tool}` needs {need}: `--grant` grants `{}`",
        grant.join(",")
    );
    Err(Failure::new(gg_api::codes::API_UNGRANTED, message))
}

fn session_files(project: Option<&Path>) -> Result<Vec<(PathBuf, Session)>, Failure> {
    let targets = targets(project)?;
    let sessions = targets
        .iter()
        .flat_map(|target| sessions_in(target))
        .collect();
    Ok(match project {
        Some(manifest) => scoped(sessions, manifest),
        None => sessions,
    })
}

/// The target directories gg looks for session files in.
///
/// The first is where cargo would build from the project's directory, or else from the current
/// one. The second is the one gg itself was built in, if it's another. A shell that lacks the
/// `CARGO_TARGET_DIR` a `gg run` had resolves another directory, and gg then still finds the games
/// of its own build.
///
/// Fails with `gg.cargo` if cargo can't say where it builds.
pub(crate) fn targets(project: Option<&Path>) -> Result<Vec<PathBuf>, Failure> {
    let mut targets = vec![build::target_dir(project.and_then(Path::parent))?];
    let exe = std::env::current_exe().ok();
    if let Some(own) = exe.as_deref().and_then(own_target) {
        let same = |target: &PathBuf| fs::canonicalize(target).is_ok_and(|target| target == own);
        if !targets.iter().any(same) {
            targets.push(own);
        }
    }
    Ok(targets)
}

/// The target directory of the cargo build `exe` is in, canonical: `<target>` for
/// `<target>/debug/gg`. `None` for an executable outside a cargo profile, as an installed one.
pub(crate) fn own_target(exe: &Path) -> Option<PathBuf> {
    let profile = exe.parent()?;
    // A cargo profile holds the dependencies' builds. A test's executable is in `deps` itself.
    if !profile.join("deps").is_dir() {
        return None;
    }
    fs::canonicalize(profile.parent()?).ok()
}

/// `targets` as a message lists them.
pub(crate) fn listed(targets: &[PathBuf]) -> String {
    let listed: Vec<String> = (targets.iter())
        .map(|target| target.display().to_string())
        .collect();
    listed.join(" and ")
}

/// The sessions naming the project manifest at `manifest`, compared by canonical path.
///
/// A game may name the manifest in another form, like Windows' `\\?\`, or through a link. A
/// session naming no project is dropped.
fn scoped(sessions: Vec<(PathBuf, Session)>, manifest: &Path) -> Vec<(PathBuf, Session)> {
    let Ok(manifest) = fs::canonicalize(manifest) else {
        return Vec::new();
    };
    let ours = |session: &Session| {
        let named = session.project.as_deref().map(fs::canonicalize);
        named.is_some_and(|named| named.is_ok_and(|named| named == manifest))
    };
    sessions
        .into_iter()
        .filter(|(_, session)| ours(session))
        .collect()
}

/// The session files of each profile of `target`: cargo's, like `target/debug`, and dx's, like
/// `target/x86_64-pc-windows-msvc/desktop-dev`.
fn sessions_in(target: &Path) -> Vec<(PathBuf, Session)> {
    let dirs = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten();
    let profiles = dirs(target).flat_map(|dir| {
        let dir = dir.path();
        dirs(&dir).map(|profile| profile.path()).chain([dir])
    });
    let sessions = profiles.flat_map(|profile| Session::list(&Session::dir(&profile)));
    sessions.collect()
}

/// Connects to `session`'s game. Removes its file at `path` if the game ended, because a crash or
/// kill leaves the file.
fn connect_to(
    path: &Path,
    session: &Session,
    client: &str,
    grant: Option<&[String]>,
) -> Result<Option<Client>, Failure> {
    match Client::connect_granted(session, client, grant.map(<[String]>::to_vec), CONNECT) {
        Ok(client) => Ok(Some(client)),
        Err(failure) if failure.code == gg_api::codes::API_CONNECT.as_str() => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a stale session file left behind is dropped next time"
            )]
            let _ = fs::remove_file(path);
            Ok(None)
        }
        Err(failure) => Err(failure),
    }
}

/// Connects to each of `sessions` ([`connect_to`]), warning of other API revisions
/// ([`warn_protocol`]).
///
/// A game that fails other than by ending is left out if another game answers, and its file is
/// kept. A kill's file may name a port another process now has, and that mustn't fail every
/// command.
///
/// If none answered, fails like the first that failed.
fn answering(
    sessions: impl IntoIterator<Item = (PathBuf, Session)>,
    client: &str,
    grant: Option<&[String]>,
) -> Result<Vec<(Session, Client)>, Failure> {
    let (mut answering, mut failed) = (Vec::new(), None);
    for (path, session) in sessions {
        match connect_to(&path, &session, client, grant) {
            Ok(Some(client)) => {
                warn_protocol(&path, &session);
                answering.push((session, client));
            }
            Ok(None) => {}
            Err(failure) => {
                failed.get_or_insert(failure);
            }
        }
    }
    match failed {
        Some(failure) if answering.is_empty() => Err(failure),
        _ => Ok(answering),
    }
}

/// Warns `gg.protocol` if the game's tool API revision isn't [`gg_api::PROTOCOL`].
pub(crate) fn warn_protocol(path: &Path, session: &Session) {
    if let Some(message) = protocol_drift(session) {
        crate::warn(codes::GG_PROTOCOL, &message, path);
    }
}

fn protocol_drift(session: &Session) -> Option<String> {
    let theirs = match session.protocol {
        Some(theirs) if theirs == gg_api::PROTOCOL => return None,
        Some(theirs) => format!("speaks revision {theirs} of the tool API"),
        None => "names no revision of the tool API, its engine older than them".to_owned(),
    };
    Some(format!(
        "{} (process {}) {theirs}, where gg speaks revision {}: gg and the game were built against \
         different revisions of the engine, so gg may misread the game, or the game refuse gg; \
         build the game again against gg's engine, or run the gg of the engine the game builds \
         against, installed with `cargo install --path <engine>/tools/gg`, or `--git <url> --rev \
         <revision> gg`",
        session.app,
        session.pid,
        gg_api::PROTOCOL
    ))
}

/// Connects to the running game that `exe` is, of `pick`'s process, by the session file it keeps
/// beside itself. So a build of another checkout is found too.
///
/// Fails with `gg.no_game` if none runs, or like [`answering`].
pub(crate) fn connect_beside(exe: &Path, pick: &Pick) -> Result<Client, Failure> {
    let folder = Session::dir(exe.parent().unwrap_or(Path::new("")));
    let sessions = Session::list(&folder).into_iter();
    let picked = sessions.filter(|(_, session)| pick.pid.is_none_or(|pid| session.pid == pid));
    let mut running = answering(picked, &pick.client, pick.grant.as_deref())?;
    let Some((_, mut client)) = running.pop() else {
        let message = format!("no game `{}` is running", exe.display());
        return Err(Failure::new(codes::GG_NO_GAME, message));
    };
    client.set_timeout(Some(pick.timeout))?;
    Ok(client)
}

/// Connects to the running game `pick` picks.
///
/// Fails with:
/// - `gg.no_game` if none runs, unless a `gg run` says why ([`runs::down`]: `gg.rebuilding`,
///   `gg.build_failed`, `gg.waiting`, `gg.starting`);
/// - `gg.which_game` if several run;
/// - like [`answering`].
pub(crate) fn connect(pick: &Pick) -> Result<Client, Failure> {
    let mut running = running(pick)?;
    let sessions: Vec<&Session> = running.iter().map(|(session, _)| session).collect();
    if let Some(host) = host_of(&sessions) {
        running = vec![running.swap_remove(host)];
    }
    let mut running: Vec<Client> = running.into_iter().map(|(_, client)| client).collect();
    let mut client = match running.len() {
        0 => {
            if let Some(down) = runs::down(pick) {
                return Err(down);
            }
            let of = (pick.project.as_ref())
                .map(|project| format!(" of the project {}", project.display()))
                .unwrap_or_default();
            let picks = pick.pid.is_some() || pick.app.is_some();
            let that = if picks {
                " that `--pid` or `--app` chooses"
            } else {
                ""
            };
            let run = match pick.project {
                Some(_) => "`gg run` runs its game",
                None => "`gg run <PACKAGE>` runs one",
            };
            let looked = targets(pick.project.as_deref())
                .map(|targets| format!(", looking for session files under {}", listed(&targets)))
                .unwrap_or_default();
            let message = format!(
                "no game{of}{that} is running{looked}; {run}, and `gg sessions` lists those \
                 running. A game built with another CARGO_TARGET_DIR is under that directory: \
                 set it for gg too"
            );
            return Err(Failure::new(codes::GG_NO_GAME, message));
        }
        1 => running.remove(0),
        _ => {
            let games: Vec<_> = (running.iter())
                .map(|client| {
                    let welcome = client.welcome();
                    format!("{} (process {})", welcome.app, welcome.pid)
                })
                .collect();
            let message = format!(
                "{} games are running, {}; `--pid` or `--app` chooses one",
                games.len(),
                games.join(", ")
            );
            return Err(Failure::new(codes::GG_WHICH_GAME, message));
        }
    };
    client.set_timeout(Some(pick.timeout))?;
    Ok(client)
}

/// Each running game that `pick` picks, connected to like [`answering`] does.
fn running(pick: &Pick) -> Result<Vec<(Session, Client)>, Failure> {
    let picked = session_files(pick.project.as_deref())?
        .into_iter()
        .filter(|(_, session)| {
            pick.pid.is_none_or(|pid| session.pid == pid)
                && (pick.app.as_ref()).is_none_or(|app| session.app.eq_ignore_ascii_case(app))
        });
    answering(picked, &pick.client, pick.grant.as_deref())
}

/// The host of two peers of one lockstep session, the host and joiner of one app. Both peers apply
/// the session's edits and patches. `None` for other sessions.
fn host_of(sessions: &[&Session]) -> Option<usize> {
    let [a, b] = sessions else {
        return None;
    };
    let players = (a.player, b.player);
    let peers = a.app == b.app && matches!(players, (Some(0), Some(1)) | (Some(1), Some(0)));
    peers.then_some(if a.player == Some(0) { 0 } else { 1 })
}

/// Sends `method` with `params` to the game `pick` picks. A `quit` that no game answers ends the
/// `gg run` that waits without a game ([`runs::quit`]).
///
/// Fails like the call. A late answer says what the game waits for ([`waits`]).
pub(crate) fn call(pick: &Pick, method: &str, params: Value) -> Result<Box<RawValue>, Failure> {
    let mut client = match connect(pick) {
        Ok(client) => client,
        Err(down)
            if method == "quit"
                && [codes::GG_BUILD_FAILED, codes::GG_WAITING]
                    .iter()
                    .any(|&code| code == *down.code) =>
        {
            let ended = runs::quit(pick, down)?;
            return serde_json::value::to_raw_value(&ended)
                .map_err(|error| Failure::new(codes::GG_RUN, error.to_string()));
        }
        Err(failure) => return Err(failure),
    };
    call_connected(pick, &mut client, method, params)
}

/// Keeps a scenario on the same game and records unanswered changes just like a single call.
pub(crate) fn call_connected(
    pick: &Pick,
    client: &mut Client,
    method: &str,
    params: Value,
) -> Result<Box<RawValue>, Failure> {
    let (pid, keys, protocol) = (
        client.welcome().pid,
        client.welcome().keys,
        client.welcome().protocol,
    );
    let params = compat_params(method, params, protocol);
    // A game of an older engine ignores keys.
    if !gg_api::changes(method) || !keys {
        let answered = client.call(method, params);
        return answered.map_err(|failure| waits(pick, method, failure));
    }
    // Keyed, so `gg retry` can send it again if no answer comes.
    let key = new_key();
    let answered = client.call_keyed(method, params.clone(), Some(&key));
    let Ok(path) = Unanswered::path(pick, pid) else {
        return answered.map_err(|failure| waits(pick, method, failure));
    };
    match answered {
        Err(failure) if unanswered(&failure) => {
            let failure = waits(pick, method, failure);
            let kept = Unanswered {
                method: method.to_owned(),
                params,
                key,
            };
            Err(match kept.keep(&path) {
                Ok(()) => Failure::new(
                    failure.code,
                    format!(
                        "{}; `gg --agent {} retry` does so",
                        failure.message, pick.client
                    ),
                ),
                Err(_) => failure,
            })
        }
        answered => answered.map_err(|failure| waits(pick, method, failure)),
    }
}

/// Strips parameters newer than the connected engine's `protocol` so older engines accept the
/// request and `gg` falls back to client-side post-processing.
fn compat_params(method: &str, mut params: Value, protocol: Option<u32>) -> Value {
    if matches!(method, "entities" | "entity")
        && protocol.is_none_or(|protocol| protocol < 9)
        && let Some(object) = params.as_object_mut()
    {
        object.remove("children");
    }
    params
}

/// Whether `failure` leaves a call unanswered. The game may still have taken such a call.
fn unanswered(failure: &Failure) -> bool {
    [gg_api::codes::API_TIMEOUT, gg_api::codes::API_CLOSED]
        .iter()
        .any(|&code| code == *failure.code)
}

/// A fresh key for a call or an MCP session, 64 bits from `RandomState` as hex.
pub(crate) fn new_key() -> String {
    format!("{:016x}", RandomState::new().hash_one(std::process::id()))
}

/// The last call that changed a game and went unanswered: the method, its parameters and its key.
/// `gg retry` sends it again.
struct Unanswered {
    method: String,
    params: Value,
    key: String,
}

impl Unanswered {
    /// The last unanswered change by this agent to the game in process `pid`.
    ///
    /// Keep the original filename for plain `gg retry`. A digest keeps names distinct even on
    /// file systems where capitals and lowercase share a path.
    fn path(pick: &Pick, pid: u32) -> Result<PathBuf, Failure> {
        let target = build::target_dir(pick.project.as_deref().and_then(Path::parent))?;
        let agent = if pick.client == "gg" {
            String::new()
        } else {
            format!(
                "-{}",
                gg_sha256::hex(&gg_sha256::digest(pick.client.as_bytes())[..16])
            )
        };
        Ok(target.join(format!("gg-retry-{pid}{agent}.json")))
    }

    /// Keeps the call at `path`, and removes the calls beside it kept for games that ended.
    fn keep(&self, path: &Path) -> Result<(), Failure> {
        let kept = json!({"method": self.method, "params": self.params, "key": self.key});
        let written = fs::write(path, kept.to_string());
        written.map_err(|error| Failure::new(codes::GG_RETRY, error.to_string()))?;
        if let Some(target) = path.parent() {
            Self::prune(target, path);
        }
        Ok(())
    }

    /// Removes from `target` the calls kept for games that ended, except the one at `kept`.
    ///
    /// A game ended if it has no session file there, and no retry reaches its call. Session files
    /// count by name, `<app>-<pid>.json`, whether they read or not, because another version of gg
    /// may not read them.
    fn prune(target: &Path, kept: &Path) {
        let names = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten();
        let profiles = names(target).flat_map(|dir| {
            let dir = dir.path();
            names(&dir).map(|profile| profile.path()).chain([dir])
        });
        let files = profiles.flat_map(|profile| names(&Session::dir(&profile)));
        let pid = |name: &str| {
            let (_, pid) = name.strip_suffix(".json")?.rsplit_once('-')?;
            pid.parse::<u32>().ok()
        };
        let live: Vec<u32> = files
            .filter_map(|file| pid(file.file_name().to_str()?))
            .collect();
        for entry in fs::read_dir(target).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name
                .to_str()
                .and_then(|name| name.strip_prefix("gg-retry-"));
            let pid = name
                .and_then(|name| name.strip_suffix(".json"))
                .and_then(|stem| match stem.split_once('-') {
                    None => Some(stem),
                    Some((pid, agent))
                        if agent.len() == 32 && agent.bytes().all(|b| b.is_ascii_hexdigit()) =>
                    {
                        Some(pid)
                    }
                    _ => None,
                });
            let ended = pid
                .and_then(|pid| pid.parse().ok())
                .is_some_and(|pid| !live.contains(&pid));
            if ended && entry.path() != kept {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a record of an ended process, dropped next time"
                )]
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// The call kept at `path`, if a whole one is kept.
    fn read(path: &Path) -> Option<Self> {
        let kept: Value = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
        Some(Self {
            method: kept["method"].as_str()?.to_owned(),
            params: kept["params"].clone(),
            key: kept["key"].as_str()?.to_owned(),
        })
    }
}

/// Sends again this agent's last call that changed the picked game and went unanswered.
///
/// The call goes with its key, so the game answers as it did instead of doing the call again
/// ([`gg_api::Request::key`]). The call is forgotten once answered. A game that ended takes the
/// call with it.
///
/// Fails with:
/// - `gg.no_retry` if none of the game's calls is kept;
/// - `gg.no_keys` for a game of an older engine, which ignores keys;
/// - `api.forgotten` if the game no longer keeps its answer, because it has answered 64 keyed
///   calls since; the game did nothing;
/// - like the call; `api.timeout` keeps the call for another retry.
pub(crate) fn retry(pick: &Pick) -> Result<Box<RawValue>, Failure> {
    let mut client = connect(pick)?;
    let (pid, app) = (client.welcome().pid, client.welcome().app.clone());
    if !client.welcome().keys {
        let message = format!(
            "{app}, process {pid}, is of an engine that ignores keys, so a retry may do the call \
             again: read what it changes before sending it again"
        );
        return Err(Failure::new(codes::GG_NO_KEYS, message));
    }
    let path = Unanswered::path(pick, pid)?;
    if let Some(target) = path.parent() {
        Unanswered::prune(target, &path);
    }
    let Some(kept) = Unanswered::read(&path) else {
        let message = format!(
            "no call by `{}` that changes {app}, process {pid}, went unanswered",
            pick.client
        );
        return Err(Failure::new(codes::GG_NO_RETRY, message));
    };
    let answered = client.call_again(&kept.method, kept.params, &kept.key);
    if !answered.as_ref().is_err_and(unanswered) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a record left behind is retried under the same key"
        )]
        let _ = fs::remove_file(&path);
    }
    answered.map_err(|failure| waits(pick, &kept.method, failure))
}

/// The API's `ViewMode` for `given`.
///
/// - A unit variant's name, like `roughness`, stays a string.
/// - Any other string is an image's debug name, like `view depth`, and becomes `{"image": NAME}`.
/// - An object of only an `image` is kept.
///
/// Fails with `gg.args` for an empty name, one over [`gg_api::MOST_IMAGE_NAME`] bytes, or
/// anything else.
pub(crate) fn view_mode(given: &Value) -> Result<Value, Failure> {
    let args = |message: String| Failure::new(codes::GG_ARGS, message);
    let name = match (given, serde_json::from_value::<ViewMode>(given.clone())) {
        (Value::String(_), Ok(_)) => return Ok(given.clone()),
        (Value::String(name), Err(_)) => name.clone(),
        (Value::Object(_), Ok(ViewMode::Image(name))) => name,
        _ => {
            return Err(args(format!(
                "`view_mode` is a name, as `roughness` or `view depth`, or \
                 `{{\"image\": NAME}}`, not {given}"
            )));
        }
    };
    if name.is_empty() || name.len() > gg_api::MOST_IMAGE_NAME {
        return Err(args(format!(
            "an image's name is 1 to {} bytes, not `{name}`",
            gg_api::MOST_IMAGE_NAME
        )));
    }
    Ok(json!({"image": name}))
}

/// Captures with `params` once per view mode of `view_modes` ([`view_mode`]'s). Each answer is a
/// `Captured`.
///
/// Several captures are all of one world: they share one connection, and the game is paused if it
/// plays and resumed after.
///
/// Fails like the call: with the first capture that fails, or else with `resume`. No capture
/// follows a failed one.
pub(crate) fn captures(
    pick: &Pick,
    params: Value,
    view_modes: &[Value],
) -> Result<Vec<Box<RawValue>>, Failure> {
    match view_modes {
        [] => call(pick, "capture", params).map(|taken| vec![taken]),
        [view_mode] => {
            let params = with_view_mode(&params, view_mode);
            call(pick, "capture", params).map(|taken| vec![taken])
        }
        _ => pausing(pick, |call| captured_together(call, &params, view_modes)),
    }
}

/// Runs `work`, which may pause the game ([`while_paused`]), with calls to the game `pick` picks on
/// one connection.
///
/// An answer that doesn't come ends that connection. A `resume` after it goes on another one, so
/// that the game doesn't stay paused.
///
/// Fails like [`connect`] and `work`. A late answer says what the game waits for ([`waits`]), and
/// a failure says if the game ended.
pub(crate) fn pausing<T>(
    pick: &Pick,
    work: impl FnOnce(
        &mut dyn FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    ) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let mut client = connect(pick)?;
    let same = Pick {
        pid: Some(client.welcome().pid),
        ..pick.clone()
    };
    let (mut broken, mut ended) = (false, false);
    let worked = work(&mut |method, params| {
        if broken && method == "resume" {
            let Some((_, again)) = running(&same)?.pop() else {
                // The game that was paused is gone.
                ended = true;
                return Ok(RawValue::NULL.to_owned());
            };
            client = again;
            client.set_timeout(Some(pick.timeout))?;
        }
        let answered = client.call(method, params);
        broken = answered.as_ref().is_err_and(unanswered);
        answered.map_err(|failure| waits(pick, method, failure))
    });
    worked.map_err(|mut failure| {
        if ended {
            failure.message = format!("the game has ended: {}", failure.message);
        }
        failure
    })
}

fn with_view_mode(params: &Value, view_mode: &Value) -> Value {
    let mut params = params.clone();
    params["view_mode"] = view_mode.clone();
    params
}

fn captured_together(
    call: impl FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    params: &Value,
    view_modes: &[Value],
) -> Result<Vec<Box<RawValue>>, Failure> {
    while_paused(call, |call| {
        (view_modes.iter())
            .map(|view_mode| call("capture", with_view_mode(params, view_mode)))
            .collect()
    })
}

/// `answers` as one JSON array, each as written.
pub(crate) fn joined(answers: &[Box<RawValue>]) -> String {
    let answers: Vec<&str> = answers.iter().map(|answer| answer.get()).collect();
    format!("[{}]", answers.join(","))
}

/// `failure`, `method`'s, saying what the game waits for when its main thread is held.
///
/// It says so only for `api.timeout`, when a stopped script, file dialog, window menu or load holds
/// the main thread, not a hang. The game's `ping`, on a new connection, says what it waits for. Any
/// other failure is returned as it is.
pub(crate) fn waits(pick: &Pick, method: &str, failure: Failure) -> Failure {
    if failure.code != gg_api::codes::API_TIMEOUT.as_str() {
        return failure;
    }
    let pulse = connect(pick).and_then(|mut client| client.call_as::<Pulse>("ping", Value::Null));
    let why = match pulse.ok().and_then(|pulse| pulse.waiting).as_deref() {
        Some("breakpoint") => {
            "a script has stopped in it, and it waits there until `gg debug continue`, or a step, \
             has it go on; `gg debug` shows where"
        }
        Some("dialog") => "it waits for a file dialog to close",
        Some("menu") => "it waits for its window menu to close",
        Some("loading") => {
            "it's loading a scene, a model or other assets, which a development build may take \
             seconds over; `gg wait` waits for it"
        }
        _ => return failure,
    };
    let message = format!(
        "the game didn't answer `{method}` in time: {why}{}",
        gg_api::unanswered(method)
    );
    Failure::new(failure.code, message)
}

/// The running games, only of the project at `project`: session fields, frames run, and what each
/// waits for.
///
/// Fails like [`answering`], and like a game's ping.
pub(crate) fn sessions(project: Option<&Path>) -> Result<Value, Failure> {
    let mut games = Vec::new();
    for (session, mut client) in answering(session_files(project)?, "gg", None)? {
        let pulse: Pulse = client.call_as("ping", Value::Null)?;
        games.push(json!({
            "app": session.app,
            "pid": session.pid,
            "address": session.address,
            "engine": session.engine,
            "player": session.player,
            "project": session.project,
            "log": session.log,
            "frames": pulse.frames,
            "waiting": pulse.waiting,
        }));
    }
    Ok(Value::Array(games))
}

/// Which of a game's events `gg logs` reads: at `level` and above, of a `code` by its start if
/// given, the `last` of those kept, and whether it then follows.
pub(crate) struct LogsAsked {
    pub(crate) level: String,
    pub(crate) code: Option<String>,
    pub(crate) last: usize,
    pub(crate) follow: bool,
}

/// The parameters of `logs` for `asked`, from `from` of run `run` if given.
///
/// `code` is left out unless given, because an older game's API refuses it.
fn logs_params(asked: &LogsAsked, from: Option<(u64, u64)>) -> Value {
    let mut params = json!({"level": asked.level});
    match from {
        Some((from, run)) => {
            params["from"] = json!(from);
            params["run"] = json!(run);
        }
        None => params["last"] = json!(asked.last),
    }
    if let Some(code) = &asked.code {
        params["code"] = json!(code);
    }
    params
}

/// Prints the game's events `asked` asks for, as JSON log lines.
///
/// It prints oldest first, up to the last event logged at the first answer. With `follow`, it then
/// prints each event as it's logged, until the game ends or stdout ends, as with `head`.
///
/// Fails like [`connect`] and the calls, except for the game ending while it follows.
pub(crate) fn logs(pick: &Pick, asked: &LogsAsked) -> Result<(), Failure> {
    let follow = asked.follow;
    let mut client = connect(pick)?;
    let mut read: LogEvents = client.call_as("logs", logs_params(asked, None))?;
    let end = read.end;
    let mut caught_up = false;
    loop {
        if !printed(&read) {
            return Ok(());
        }
        if read.next >= end && !caught_up {
            if !follow {
                return Ok(());
            }
            caught_up = true;
            client.set_timeout(Some(Duration::from_millis(FOLLOWING_MS) + pick.timeout))?;
        }
        let mut params = logs_params(asked, Some((read.next, read.run)));
        params["wait_ms"] = json!(if caught_up { FOLLOWING_MS } else { 0 });
        read = match client.call_as("logs", params) {
            Ok(read) => read,
            Err(failure)
                if follow
                    && [gg_api::codes::API_CLOSED, gg_api::codes::API_CONNECT]
                        .iter()
                        .any(|&code| code == *failure.code) =>
            {
                return Ok(());
            }
            Err(failure) => return Err(failure),
        };
    }
}

/// The most child IDs each entity of an `entities` or `entity` answer gives, unless asked for more.
///
/// A model's root or a tile map's parent may have thousands, at 19 bytes an ID.
pub(crate) const MOST_CHILDREN: usize = 16;

/// An entity's keys in the order the game writes them. Others follow, by name.
const ENTITY_KEYS: [&str; 12] = [
    "id",
    "name",
    "parent",
    "children",
    "children_more",
    "components",
    "fields",
    "space",
    "bounds",
    "box",
    "touching",
    "instance",
];

/// A JSON object whose values are kept as written, so a component's fields keep their order.
type Object = std::collections::BTreeMap<String, Box<RawValue>>;

/// `answer`, of `entities`, or of `entity` if `one`, with each entity's `children` cut to its first
/// `most`, and `children_more` counting those cut.
///
/// An answer nothing is cut from, or that doesn't read as one, is given back as it is.
pub(crate) fn fewer_children(answer: &str, one: bool, most: usize) -> String {
    let raw = |text: String| RawValue::from_string(text).expect("JSON");
    let cut = |entity: &mut Object| {
        let children = entity.get("children").map(|children| children.get());
        let ids = children.and_then(|ids| serde_json::from_str::<Vec<Box<RawValue>>>(ids).ok());
        let Some(ids) = ids.filter(|ids| ids.len() > most) else {
            return false;
        };
        let existing_more = entity
            .get("children_more")
            .and_then(|more| more.get().parse::<usize>().ok())
            .unwrap_or(0);
        let kept: Vec<&str> = ids[..most].iter().map(|id| id.get()).collect();
        entity.insert("children".to_owned(), raw(format!("[{}]", kept.join(","))));
        let more = existing_more.saturating_add(ids.len() - most).to_string();
        entity.insert("children_more".to_owned(), raw(more));
        true
    };
    if one {
        let Ok(mut entity) = serde_json::from_str::<Object>(answer) else {
            return answer.to_owned();
        };
        return if cut(&mut entity) {
            written(&entity, &ENTITY_KEYS)
        } else {
            answer.to_owned()
        };
    }
    let Ok(mut list) = serde_json::from_str::<Object>(answer) else {
        return answer.to_owned();
    };
    let entities = list.get("entities").map(|entities| entities.get());
    let Some(mut entities) = entities.and_then(|of| serde_json::from_str::<Vec<Object>>(of).ok())
    else {
        return answer.to_owned();
    };
    let mut any = false;
    for entity in &mut entities {
        any |= cut(entity);
    }
    if !any {
        return answer.to_owned();
    }
    let entities: Vec<String> = (entities.iter())
        .map(|entity| written(entity, &ENTITY_KEYS))
        .collect();
    list.insert(
        "entities".to_owned(),
        raw(format!("[{}]", entities.join(","))),
    );
    written(
        &list,
        &["total", "entities", "types", "revision", "unchanged"],
    )
}

/// `object` as JSON, the keys `order` names first, in that order.
fn written(object: &Object, order: &[&str]) -> String {
    let first = order.iter().filter_map(|&key| object.get_key_value(key));
    let rest = (object.iter()).filter(|(key, _)| !order.contains(&key.as_str()));
    let fields: Vec<String> = (first.chain(rest))
        .map(|(key, value)| format!("{}:{}", json!(key), value.get()))
        .collect();
    format!("{{{}}}", fields.join(","))
}

/// The most bytes read for one JSONL log line before skipping it.
const MAX_LOG_LINE: usize = 4 * 1024 * 1024;

/// Prints `read`'s events, and returns whether stdout took them.
///
/// Stdout stops taking lines after a `head` ends. When `read.missed` is above 0, writes a JSON
/// warning naming `missed` to stderr so stdout stays pure log event lines.
fn printed(read: &LogEvents) -> bool {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    write_events(read, &mut out, &mut err)
}

fn write_events(read: &LogEvents, out: &mut impl Write, err: &mut impl Write) -> bool {
    if read.missed > 0 {
        let noun = if read.missed == 1 { "event" } else { "events" };
        let notice = json!({
            "warning": {
                "code": codes::GG_LOGS_MISSED.as_str(),
                "missed": read.missed,
                "message": format!(
                    "{} log {noun} skipped (dropped for newer ones or over 1 MiB)",
                    read.missed
                ),
            }
        });
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a closed stderr leaves nowhere to report to"
        )]
        let _ = writeln!(err, "{notice}");
    }
    (read.events.iter()).all(|event| writeln!(out, "{}", event.get()).is_ok())
}

/// Reads one newline-terminated line up to `limit` bytes without loading whole files into memory.
///
/// Returns `None` at EOF, `Some(true)` for a complete line within `limit`, and
/// `Some(false)` for a trailing line without `\n` or a line past `limit` (draining to its `\n`).
fn read_bounded_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    limit: usize,
) -> io::Result<Option<bool>> {
    let mut any = false;
    let mut oversized = false;
    loop {
        let buf = match reader.fill_buf() {
            Ok([]) => return Ok(any.then_some(false)),
            Ok(buf) => buf,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        any = true;
        let newline = buf.iter().position(|&byte| byte == b'\n');
        let take = newline.map_or(buf.len(), |at| at + 1);
        if !oversized {
            if out.len() + take <= limit {
                out.extend_from_slice(&buf[..take]);
            } else {
                oversized = true;
                out.clear();
            }
        }
        reader.consume(take);
        if newline.is_some() {
            return Ok(Some(!oversized));
        }
    }
}

/// Streams complete JSON object lines from `log`, calling `visit` for each line matching `keep`.
///
/// Skips a trailing line without `\n` (still being written), lines past [`MAX_LOG_LINE`] bytes,
/// invalid UTF-8, and lines that aren't JSON objects. Returns false on an I/O error, a partial
/// or oversized line, invalid UTF-8, or invalid JSON among the lines kept.
pub(crate) fn each_event(
    log: &Path,
    keep: impl Fn(&str) -> bool,
    mut visit: impl FnMut(Map<String, Value>),
) -> bool {
    let Ok(file) = fs::File::open(log) else {
        return false;
    };
    let mut intact = true;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match read_bounded_line(&mut reader, &mut line, MAX_LOG_LINE) {
            Ok(Some(true)) => {}
            Ok(Some(false)) => {
                intact = false;
                continue;
            }
            Ok(None) => return intact,
            Err(_) => return false,
        }
        if line.ends_with(b"\n") {
            line.pop();
        }
        if line.ends_with(b"\r") {
            line.pop();
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            intact = false;
            continue;
        };
        if !keep(text) {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Map<String, Value>>(text) {
            visit(event);
        } else {
            intact = false;
        }
    }
}

/// `event` without where and when it was logged.
pub(crate) fn trimmed(mut event: Map<String, Value>) -> Value {
    for place in [
        "timestamp",
        "target",
        "filename",
        "line_number",
        "threadName",
        "threadId",
        "span",
        "spans",
    ] {
        event.remove(place);
    }
    Value::Object(event)
}

/// GGEngine creates a new log for each run. Remember old names before starting a check,
/// including those of a previous process whose ID the OS may reuse.
pub(crate) fn logs_in(dir: &Path) -> io::Result<HashSet<PathBuf>> {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error),
    };
    files.map(|entry| entry.map(|entry| entry.path())).collect()
}

/// Only the log of this check, even if other games ran alongside it.
pub(crate) fn new_log(
    dir: &Path,
    before: io::Result<HashSet<PathBuf>>,
    pid: u32,
) -> Result<PathBuf, String> {
    let failed = |error: io::Error| format!("can't list {}: {error}", dir.display());
    let before = before.map_err(failed)?;
    let after = logs_in(dir).map_err(failed)?;
    let ending = format!("-{pid}.jsonl");
    let mut matches = after.difference(&before).filter(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(&ending))
    });
    match (matches.next(), matches.next()) {
        (Some(path), None) => Ok(path.clone()),
        (None, _) => Err(format!("no new log for process {pid} in {}", dir.display())),
        _ => Err(format!(
            "several new logs for process {pid} in {}",
            dir.display()
        )),
    }
}

/// The latest log in `dir` of process `pid`. The latest, because the OS may reuse an ID.
pub(crate) fn log_of(dir: &Path, pid: u32) -> Option<PathBuf> {
    let ending = format!("-{pid}.jsonl");
    // App names sort before timestamps. Compare just the trailing UTC time across games.
    logs_in(dir)
        .ok()?
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.strip_suffix(&ending)?;
            let (_, time) = name.rsplit_once('-')?;
            Some((time.to_owned(), path))
        })
        .max()
        .map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use std::net::{SocketAddr, TcpListener};
    use std::sync::mpsc;
    use std::thread;

    use gg_api::{Challenge, Request};

    use super::*;

    /// A tool gg does itself needs its capability granted, or no grant for every capability.
    #[test]
    fn ggs_own_tools_need_what_they_name() {
        let pick = |grant: Option<&[&str]>| Pick {
            pid: None,
            app: None,
            timeout: Duration::from_secs(1),
            client: "gg".to_owned(),
            grant: grant.map(|grant| grant.iter().map(|&given| given.to_owned()).collect()),
            project: None,
        };
        let code = |pick: &Pick, need| granted(pick, "rebuild", need).err().map(|f| f.code);
        let ungranted = Some(gg_api::codes::API_UNGRANTED.as_str().to_owned());
        assert_eq!(code(&pick(Some(&["read", "patch"])), Some("patch")), None);
        assert_eq!(
            code(&pick(Some(&["read", "view"])), Some("patch")),
            ungranted
        );
        assert_eq!(code(&pick(None), Some("patch")), None);
        assert_eq!(code(&pick(None), None), None);
        assert_eq!(code(&pick(Some(&["patch"])), None), ungranted);
        let refused = granted(&pick(Some(&["read", "view"])), "hold", Some("patch"));
        let message = refused.expect_err("refused").message;
        assert_eq!(
            message,
            "`hold` needs `patch`: `--grant` grants `read,view`"
        );
    }

    /// An unanswered call kept for `gg retry` reads back whole, in a separate file for each game.
    /// A file that isn't one reads as none.
    #[test]
    fn an_unanswered_call_is_kept_whole() {
        let dir = std::env::temp_dir().join(format!("gg-retry-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory");
        let path = dir.join("gg-retry-42.json");
        let kept = Unanswered {
            method: "step".to_owned(),
            params: json!({"ticks": 3}),
            key: new_key(),
        };
        kept.keep(&path).expect("kept");
        let read = Unanswered::read(&path).expect("kept");
        assert_eq!(read.method, "step");
        assert_eq!((read.params, read.key), (kept.params, kept.key));
        assert_ne!(new_key(), new_key());
        fs::write(&path, "{\"method\": \"step\"}").expect("written");
        assert!(Unanswered::read(&path).is_none());
        let mut pick = Pick {
            pid: None,
            app: None,
            timeout: Duration::from_secs(1),
            client: "gg".to_owned(),
            grant: None,
            project: None,
        };
        let [one, other] = [1, 2].map(|pid| Unanswered::path(&pick, pid).expect("a path"));
        assert_ne!(one, other);
        assert!(one.ends_with("gg-retry-1.json"));
        let [art, upper, again] = ["art", "Art", "art"].map(|name| {
            pick.client = name.to_owned();
            Unanswered::path(&pick, 1).expect("a path")
        });
        assert_ne!(one, art);
        assert_ne!(art, upper);
        assert_eq!(art, again);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Keeping a call removes the calls kept for games that ended, except a running game's. A game
    /// that ended has no session file.
    #[test]
    fn keeping_a_call_removes_those_of_games_that_ended() {
        let target = std::env::temp_dir().join(format!("gg-retry-pruned-{}", std::process::id()));
        let sessions = target.join("debug").join("sessions");
        write_session(&sessions, 7, None);
        // A session file this gg can't read, like another version's, counts too.
        fs::write(sessions.join("sandbox-6.json"), "{}").expect("written");
        let kept = |pid: u32| target.join(format!("gg-retry-{pid}.json"));
        let named = |pid: u32| target.join(format!("gg-retry-{pid}-{:032x}.json", 1));
        for pid in [6, 7, 8] {
            fs::write(kept(pid), "{}").expect("written");
            fs::write(named(pid), "{}").expect("written");
        }
        let call = Unanswered {
            method: "step".to_owned(),
            params: Value::Null,
            key: new_key(),
        };
        call.keep(&kept(9)).expect("kept");
        let left = [6, 7, 8, 9].map(|pid| kept(pid).exists());
        let named = [6, 7, 8].map(|pid| named(pid).exists());
        let _ = fs::remove_dir_all(&target);
        assert_eq!(left, [true, true, false, true]);
        assert_eq!(named, [true, true, false]);
    }

    fn write_session(dir: &Path, pid: u32, project: Option<PathBuf>) {
        fs::create_dir_all(dir).expect("a directory");
        let session = Session {
            app: "Sandbox".to_owned(),
            pid,
            address: "127.0.0.1:4000".parse().expect("an address"),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0,
            player: None,
            project,
            protocol: Some(gg_api::PROTOCOL),
            hot: false,
            cold: None,
        };
        let text = serde_json::to_string(&session).expect("JSON");
        fs::write(dir.join(Session::file_name("Sandbox", pid)), text).expect("written");
    }

    fn pids(sessions: Vec<(PathBuf, Session)>) -> Vec<u32> {
        let mut pids: Vec<u32> = sessions
            .into_iter()
            .map(|(_, session)| session.pid)
            .collect();
        pids.sort();
        pids
    }

    /// gg's own build's target is searched too: an executable in a cargo profile has one, and an
    /// installed one or a test's doesn't.
    #[test]
    fn gg_finds_the_target_it_was_built_in() {
        let target = std::env::temp_dir().join(format!("gg-own-target-{}", std::process::id()));
        let _ = fs::remove_dir_all(&target);
        let profile = target.join("debug");
        fs::create_dir_all(profile.join("deps")).expect("a profile");
        let built = own_target(&profile.join("gg"));
        let tested = own_target(&profile.join("deps").join("gg-0123"));
        let installed = own_target(&target.join("bin").join("gg"));
        let canonical = fs::canonicalize(&target).ok();
        let _ = fs::remove_dir_all(&target);
        assert_eq!(built, canonical);
        assert_eq!((tested, installed), (None, None));
        let listed = listed(&[PathBuf::from("a"), PathBuf::from("b")]);
        assert_eq!(listed, "a and b");
    }

    /// Each entity's child IDs are cut to the most asked, `children_more` counting the rest, with
    /// the entity's keys in the game's order and its components' in theirs.
    #[test]
    fn an_entitys_children_are_cut_to_the_most_asked() {
        let ids: Vec<String> = (0..5).map(|n| format!("{n:016x}")).collect();
        let entity =
            json!({"id": ids[0], "name": "Level", "parent": null, "children": ids}).to_string();
        // A component's fields stay in their order, which a `Value` would sort.
        let entity = entity.replace('}', r#","components":{"Z":{"b":1,"a":2}},"touching":[]}"#);
        let cut = fewer_children(&entity, true, 2);
        let want = format!(
            r#"{{"id":"{}","name":"Level","parent":null,"children":["{}","{}"],"children_more":3,"components":{{"Z":{{"b":1,"a":2}}}},"touching":[]}}"#,
            ids[0], ids[0], ids[1]
        );
        assert_eq!(cut, want);
        assert_eq!(fewer_children(&entity, true, 5), entity, "none cut");
        let list = format!(r#"{{"total":2,"entities":[{entity},{entity}],"types":3}}"#);
        let cut: Value = serde_json::from_str(&fewer_children(&list, false, 4)).expect("JSON");
        assert_eq!(
            (cut["total"].clone(), cut["types"].clone()),
            (json!(2), json!(3))
        );
        for listed in cut["entities"].as_array().expect("entities") {
            assert_eq!(listed["children"].as_array().map(Vec::len), Some(4));
            assert_eq!(listed["children_more"], 1);
        }
        assert_eq!(fewer_children("not JSON", false, 1), "not JSON");

        // Additive on an existing `children_more` already reported by the server.
        let precapped = format!(
            r#"{{"id":"{}","name":"Level","parent":null,"children":["{}","{}","{}"],"children_more":7,"components":{{}}}}"#,
            ids[0], ids[0], ids[1], ids[2]
        );
        let recut: Value =
            serde_json::from_str(&fewer_children(&precapped, true, 1)).expect("JSON");
        assert_eq!(recut["children"], json!([ids[0]]));
        assert_eq!(recut["children_more"], json!(9));
    }

    /// `compat_params` sends `children` to protocol >= 9 engines and strips it for older engines.
    #[test]
    fn compat_params_gates_children_cap_on_protocol_9() {
        for method in ["entities", "entity"] {
            let params = json!({"id": "Hero", "children": 16});
            assert_eq!(
                compat_params(method, params.clone(), None),
                json!({"id": "Hero"})
            );
            assert_eq!(
                compat_params(method, params.clone(), Some(8)),
                json!({"id": "Hero"})
            );
            assert_eq!(compat_params(method, params.clone(), Some(9)), params);
        }
    }

    #[test]
    fn logs_ask_for_a_code_only_when_given() {
        let mut asked = LogsAsked {
            level: "info".to_owned(),
            code: None,
            last: 200,
            follow: false,
        };
        assert_eq!(
            logs_params(&asked, None),
            json!({"level": "info", "last": 200})
        );
        asked.code = Some("script.".to_owned());
        let on = json!({"level": "info", "from": 9, "run": 4, "code": "script."});
        assert_eq!(logs_params(&asked, Some((9, 4))), on);
    }

    /// Games cargo built, and one dx built for its target, are all found.
    #[test]
    fn sessions_are_found_in_cargos_profiles_and_in_those_of_dxs_target() {
        let target = std::env::temp_dir().join(format!("gg-sessions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&target);
        let profiles = ["debug", "release", "x86_64-pc-windows-msvc/desktop-dev"];
        for (pid, profile) in (1..).zip(profiles) {
            write_session(&Session::dir(&target.join(profile)), pid, None);
        }
        let pids = pids(sessions_in(&target));
        let _ = fs::remove_dir_all(&target);
        assert_eq!(pids, [1, 2, 3]);
    }

    /// Inside a project, only its games' sessions are found, by its manifest's path in any form.
    #[test]
    fn sessions_are_scoped_to_their_project() {
        let root = std::env::temp_dir().join(format!("gg-scoped-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let manifests = ["a", "b"].map(|game| root.join(game).join("project.ron"));
        for manifest in &manifests {
            fs::create_dir_all(manifest.parent().expect("a directory")).expect("a directory");
            fs::write(manifest, "").expect("written");
        }
        let dir = Session::dir(&root.join("target").join("debug"));
        let roundabout = root.join("b").join("..").join("a").join("project.ron");
        write_session(&dir, 1, Some(roundabout));
        write_session(&dir, 2, Some(manifests[1].clone()));
        write_session(&dir, 3, None);
        let found = |manifest: &Path| pids(scoped(sessions_in(&root.join("target")), manifest));
        let (a, b, none) = (
            found(&manifests[0]),
            found(&manifests[1]),
            found(&root.join("c")),
        );
        let _ = fs::remove_dir_all(&root);
        assert_eq!((a, b), (vec![1], vec![2]));
        assert!(none.is_empty());
    }

    /// Two peers of one lockstep session are reached through the host. Other games are a choice.
    #[test]
    fn a_lockstep_sessions_peers_alone_are_reached_through_the_host() {
        let session = |pid: u32, app: &str, player: Option<u8>| Session {
            app: app.to_owned(),
            pid,
            address: "127.0.0.1:4000".parse().expect("an address"),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0,
            player,
            project: None,
            protocol: Some(gg_api::PROTOCOL),
            hot: false,
            cold: None,
        };
        let host = session(1, "Shards", Some(0));
        let joiner = session(2, "Shards", Some(1));
        let other = session(3, "Foxball", Some(1));
        let alone = session(4, "Shards", None);
        let second = session(5, "Shards", Some(0));
        assert_eq!(host_of(&[&host, &joiner]), Some(0));
        assert_eq!(host_of(&[&joiner, &host]), Some(1));
        for sessions in [
            &[&host][..],
            &[&host, &other],
            &[&host, &alone],
            &[&host, &second],
            &[&host, &joiner, &other],
        ] {
            let pids: Vec<u32> = sessions.iter().map(|session| session.pid).collect();
            assert_eq!(host_of(sessions), None, "{pids:?}");
        }
    }

    /// A game of another tool API revision, or of none (an older engine), is told. The message
    /// names both revisions.
    #[test]
    fn a_game_of_another_revision_of_the_tool_api_is_told() {
        let session = |protocol| Session {
            app: "Shards".to_owned(),
            pid: 7,
            address: "127.0.0.1:4000".parse().expect("an address"),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0,
            player: None,
            project: None,
            protocol,
            hot: false,
            cold: None,
        };
        let ours = gg_api::PROTOCOL;
        assert_eq!(protocol_drift(&session(Some(ours))), None);
        let other = protocol_drift(&session(Some(ours + 1))).expect("told");
        let speaks = format!("Shards (process 7) speaks revision {}", ours + 1);
        assert!(other.starts_with(&speaks), "{other}");
        assert!(
            other.contains(&format!("where gg speaks revision {ours}:")),
            "{other}"
        );
        let older = protocol_drift(&session(None)).expect("told");
        assert!(
            older.starts_with("Shards (process 7) names no revision"),
            "{older}"
        );
    }

    /// Serves `hello` and `prove` on the loopback, proving it holds `token`. A client under
    /// another token finds the proof fails, and sends no `prove`.
    fn serving(token: &'static str) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = listener.local_addr().expect("its address");
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut writer = stream.try_clone().expect("a writer");
                    let mut reader = BufReader::new(stream);
                    while let Ok(Some(line)) = gg_api::read_line(&mut reader) {
                        let request: Request = serde_json::from_str(&line).expect("a request");
                        let answer = if request.method == "hello" {
                            let nonce = request.params["nonce"].as_str().expect("a nonce");
                            let challenge = Challenge::new(token, nonce).expect("a challenge");
                            serde_json::to_string(&challenge).expect("JSON")
                        } else {
                            r#"{"app":"Sandbox","pid":1,"engine":"0.1.0","log":null}"#.to_owned()
                        };
                        let line = gg_api::answer_line(request.id, Ok(&answer));
                        if writer.write_all(line.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        address
    }

    /// A game that fails other than by ending is left out while another answers, and its file is
    /// kept. An example is a kill's file naming another game's port. With no other game, its
    /// failure is the command's. An ended game goes, with its file.
    #[test]
    fn a_session_that_fails_fails_a_command_only_if_no_other_answers() {
        let dir = std::env::temp_dir().join(format!("gg-answering-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a directory");
        let session = |pid: u32, address: SocketAddr, token: &str| {
            let session = Session {
                app: "Sandbox".to_owned(),
                pid,
                address,
                token: token.to_owned(),
                log: None,
                engine: "0.1.0 debug".to_owned(),
                aslr_reference: 0,
                player: None,
                project: None,
                protocol: Some(gg_api::PROTOCOL),
                hot: false,
                cold: None,
            };
            let path = dir.join(Session::file_name("Sandbox", pid));
            fs::write(&path, serde_json::to_string(&session).expect("JSON")).expect("written");
            (path, session)
        };
        let address = serving("t");
        let (live, stale) = (
            session(1, address, "t"),
            session(2, address, "a stale token"),
        );
        let ended = session(3, "127.0.0.1:1".parse().expect("an address"), "t");
        let pids = |answered: Vec<(Session, Client)>| -> Vec<u32> {
            answered.iter().map(|(session, _)| session.pid).collect()
        };
        let all = [stale.clone(), live.clone(), ended.clone()];
        let answered = answering(all, "test", None).expect("one answers");
        let left = [&stale, &live, &ended].map(|(path, _)| path.exists());
        let refused = answering([stale.clone()], "test", None).err();
        let none = answering(Vec::new(), "test", None).expect("none to fail");
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(pids(answered), [1]);
        assert_eq!(left, [true, true, false]);
        let refused = refused.map(|failure| failure.code);
        assert_eq!(
            refused.as_deref(),
            Some(gg_api::codes::API_UNPROVEN.as_str())
        );
        assert!(none.is_empty());
    }

    /// A variant's name stays a string, and any other name is an image's. An empty or long name,
    /// or a non-name, is refused.
    #[test]
    fn a_view_mode_is_a_variant_or_an_images_name() {
        for (given, want) in [
            (json!("roughness"), json!("roughness")),
            (json!("vertex_normal"), json!("vertex_normal")),
            (json!("view depth"), json!({"image": "view depth"})),
            // The newtype variant's own name is a name, not a variant.
            (json!("image"), json!({"image": "image"})),
            (
                json!({"image": "view depth"}),
                json!({"image": "view depth"}),
            ),
        ] {
            assert_eq!(view_mode(&given).expect("a view mode"), want, "{given}");
        }
        let long = "x".repeat(gg_api::MOST_IMAGE_NAME + 1);
        for given in [
            json!(""),
            json!(long),
            json!({"image": ""}),
            json!({"image": 3}),
            json!({"other": "x"}),
            json!(3),
            json!(null),
            json!(["roughness"]),
        ] {
            let refused = view_mode(&given).err().map(|failure| failure.code);
            assert_eq!(refused.as_deref(), Some(codes::GG_ARGS.as_str()), "{given}");
        }
    }

    /// The requests a game gets from [`captured_together`], and the result. The game is `paused`
    /// or not, and fails its capture of `fail`.
    fn together(
        paused: bool,
        fail: Option<&str>,
    ) -> (Vec<String>, Result<Vec<Box<RawValue>>, Failure>) {
        let mut got = Vec::new();
        let result = captured_together(
            |method, params| {
                got.push(match params.get("view_mode") {
                    Some(view_mode) => format!("{method} {view_mode}"),
                    None => method.to_owned(),
                });
                if method == "capture"
                    && fail.is_some_and(|view_mode| params["view_mode"] == view_mode)
                {
                    return Err(Failure::new("renderer.no_image", "no such image"));
                }
                let answer = match method {
                    "status" => json!({
                        "ticks": 0, "paused": paused, "stopped": false, "frames": 0,
                        "entities": 0, "view": null, "scene": null, "unsaved": false,
                    }),
                    _ => json!({"path": "a.png"}),
                };
                Ok(RawValue::from_string(answer.to_string()).expect("JSON"))
            },
            &json!({"own": true}),
            &[json!("normal"), json!("roughness")],
        );
        (got, result)
    }

    /// Several captures of a playing game pause it, then resume it after they finish or after one
    /// fails. Several captures of a paused game leave it paused.
    #[test]
    fn several_captures_are_taken_paused_and_the_game_resumes_if_it_played() {
        let (got, result) = together(false, None);
        let want = [
            "status",
            "pause",
            r#"capture "normal""#,
            r#"capture "roughness""#,
            "resume",
        ];
        assert_eq!(got, want);
        assert_eq!(result.expect("taken").len(), 2);
        let (got, result) = together(true, None);
        assert_eq!(
            got,
            ["status", r#"capture "normal""#, r#"capture "roughness""#]
        );
        assert_eq!(result.expect("taken").len(), 2);
        let (got, result) = together(false, Some("normal"));
        assert_eq!(got, ["status", "pause", r#"capture "normal""#, "resume"]);
        assert_eq!(
            result.err().map(|f| f.code).as_deref(),
            Some("renderer.no_image")
        );
        let (got, _) = together(true, Some("normal"));
        assert_eq!(got, ["status", r#"capture "normal""#]);
    }

    /// A capture whose answer never comes ends gg's connection. The game that gg paused for it
    /// resumes all the same, by another one. If the game ended, the failure says so.
    #[test]
    fn a_game_paused_for_a_capture_that_goes_unanswered_resumes() {
        let root = std::env::temp_dir().join(format!("gg-resumes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("a directory");
        fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("written");
        let manifest = root.join("project.ron");
        fs::write(&manifest, "").expect("written");
        let (address, asked) = playing(false);
        let session = |address| Session {
            app: "Resumes".to_owned(),
            pid: 1,
            address,
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0,
            player: None,
            project: Some(manifest.clone()),
            protocol: Some(gg_api::PROTOCOL),
            hot: false,
            cold: None,
        };
        let target = build::target_dir(Some(&root)).expect("a target directory");
        let sessions = Session::dir(&target.join("debug"));
        fs::create_dir_all(&sessions).expect("a directory");
        let file = sessions.join(Session::file_name("Resumes", std::process::id()));
        let serves = |address| {
            let session = serde_json::to_string(&session(address)).expect("JSON");
            fs::write(&file, session).expect("written");
        };
        serves(address);
        let pick = Pick {
            pid: None,
            app: None,
            timeout: Duration::from_secs(20),
            client: "test".to_owned(),
            grant: None,
            project: Some(manifest.clone()),
        };
        let view_modes = [json!("normal"), json!("roughness")];
        let captured = captures(&pick, json!({}), &view_modes).err();
        let first: Vec<String> = asked.try_iter().collect();
        let read = crate::pixel::run(&pick, [1.0, 1.0], false).err();
        let second: Vec<String> = asked.try_iter().collect();
        let (address, asked) = playing(true);
        serves(address);
        let crashed = captures(&pick, json!({}), &view_modes).err();
        let third: Vec<String> = asked.try_iter().collect();
        let _ = fs::remove_file(&file);
        let _ = fs::remove_dir_all(&root);
        for (failure, asked) in [(captured, first), (read, second)] {
            let failure = failure.expect("no capture");
            assert_eq!(failure.code, gg_api::codes::API_CLOSED.as_str());
            assert_eq!(asked, ["status", "pause", "capture", "resume"]);
        }
        assert_eq!(third, ["status", "pause", "capture"]);
        let crashed = crashed.expect("no capture").message;
        assert!(crashed.starts_with("the game has ended: "), "{crashed}");
        assert!(!crashed.contains("paused"), "{crashed}");
    }

    /// Serves a game that plays, and hangs up on a `capture` instead of answering, or `ends` there.
    /// Sends each method it's asked.
    fn playing(ends: bool) -> (SocketAddr, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = listener.local_addr().expect("its address");
        let (ask, asked) = mpsc::channel();
        thread::spawn(move || {
            let mut listener = Some(listener);
            while let Some(Ok((stream, _))) = listener.as_ref().map(TcpListener::accept) {
                let mut writer = stream.try_clone().expect("a writer");
                let mut reader = BufReader::new(stream);
                while let Ok(Some(line)) = gg_api::read_line(&mut reader) {
                    let request: Request = serde_json::from_str(&line).expect("a request");
                    let answer = match request.method.as_str() {
                        "hello" => {
                            let nonce = request.params["nonce"].as_str().expect("a nonce");
                            let challenge = Challenge::new("t", nonce).expect("a challenge");
                            serde_json::to_value(&challenge).expect("JSON")
                        }
                        "prove" => {
                            json!({"app": "Resumes", "pid": 1, "engine": "0.1.0", "log": null})
                        }
                        method => {
                            let _ = ask.send(method.to_owned());
                            match method {
                                "status" => json!({
                                    "ticks": 0, "paused": false, "stopped": false, "frames": 0,
                                    "entities": 0, "view": null, "scene": null, "unsaved": false,
                                }),
                                "capture" => {
                                    listener = listener.filter(|_| !ends);
                                    break;
                                }
                                _ => json!({}),
                            }
                        }
                    };
                    let line = gg_api::answer_line(request.id, Ok(&answer.to_string()));
                    if writer.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                }
            }
        });
        (address, asked)
    }

    /// `write_events` writes events to stdout and surfaces `missed > 0` as a JSON warning on
    /// stderr without polluting stdout.
    #[test]
    fn write_events_surfaces_missed_count_on_stderr_only_when_nonzero() {
        let event =
            RawValue::from_string(r#"{"level":"WARN","message":"hi"}"#.to_owned()).expect("JSON");
        let clean = LogEvents {
            run: 1,
            next: 1,
            end: 1,
            missed: 0,
            events: vec![event.clone()],
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert!(write_events(&clean, &mut out, &mut err));
        assert_eq!(
            String::from_utf8(out).expect("UTF-8"),
            "{\"level\":\"WARN\",\"message\":\"hi\"}\n"
        );
        assert!(err.is_empty());

        let gapped = LogEvents {
            run: 1,
            next: 50,
            end: 50,
            missed: 42,
            events: vec![event],
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert!(write_events(&gapped, &mut out, &mut err));
        assert_eq!(
            String::from_utf8(out).expect("UTF-8"),
            "{\"level\":\"WARN\",\"message\":\"hi\"}\n"
        );
        let warning: Value =
            serde_json::from_str(std::str::from_utf8(&err).expect("UTF-8").trim()).expect("JSON");
        assert_eq!(warning["warning"]["code"], "gg.logs_missed");
        assert_eq!(warning["warning"]["missed"], 42);
        assert!(
            warning["warning"]["message"]
                .as_str()
                .is_some_and(|msg| msg.contains("42 log events skipped"))
        );

        // Even when no events match the level filter, a nonzero `missed` count is surfaced.
        let empty_gapped = LogEvents {
            run: 1,
            next: 51,
            end: 51,
            missed: 1,
            events: Vec::new(),
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert!(write_events(&empty_gapped, &mut out, &mut err));
        assert!(out.is_empty());
        let warning: Value =
            serde_json::from_str(std::str::from_utf8(&err).expect("UTF-8").trim()).expect("JSON");
        assert_eq!(warning["warning"]["code"], "gg.logs_missed");
        assert_eq!(warning["warning"]["missed"], 1);
        assert!(
            warning["warning"]["message"]
                .as_str()
                .is_some_and(|msg| msg.contains("1 log event skipped"))
        );
    }

    #[test]
    fn checks_never_read_an_old_log_or_pick_between_several_new_ones() {
        let dir = std::env::temp_dir().join(format!("gg-check-logs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let before = logs_in(&dir).expect("no logs yet");
        assert!(before.is_empty());
        fs::create_dir_all(&dir).expect("directory");
        fs::write(dir.join("zzz-20260101T010000Z-7.jsonl"), "").unwrap();
        let old = logs_in(&dir).unwrap();
        fs::write(dir.join("other-20260101T020000Z-17.jsonl"), "").unwrap();
        assert!(new_log(&dir, Ok(old.clone()), 7).is_err());
        let new = dir.join("aaa-20260101T020000Z-7.jsonl");
        fs::write(&new, "").unwrap();
        assert_eq!(new_log(&dir, Ok(old), 7), Ok(new.clone()));
        assert_eq!(log_of(&dir, 7), Some(new));
        assert!(new_log(&dir, Ok(before), 7).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// `each_event` streams JSONL lines, skips trailing incomplete lines and non-matching lines,
    /// and `read_bounded_line` skips lines past its cap without losing subsequent lines.
    #[test]
    fn each_event_streams_complete_lines_and_skips_oversized_lines() {
        let dir = std::env::temp_dir().join(format!("gg-stream-log-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory");
        let path = dir.join("run.jsonl");
        let content = concat!(
            "{\"level\":\"INFO\",\"message\":\"skip\"}\n",
            "{\"level\":\"ERROR\",\"code\":\"e.1\"}\r\n",
            "not json\n",
            "{\"level\":\"ERROR\",\"code\":\"incomplete\""
        );
        fs::write(&path, content).expect("written");
        let mut seen = Vec::new();
        each_event(
            &path,
            |line| line.contains("ERROR"),
            |event| seen.push(event),
        );
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["code"], "e.1");

        // Oversized line is drained and skipped; the line after it still parses cleanly.
        let data = format!("{}\n{{\"ok\":true}}\n", "x".repeat(64));
        let mut reader = BufReader::new(data.as_bytes());
        let mut buf = Vec::new();
        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 32).unwrap(),
            Some(false)
        );
        buf.clear();
        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 32).unwrap(),
            Some(true)
        );
        assert_eq!(buf, b"{\"ok\":true}\n");
        buf.clear();
        assert_eq!(read_bounded_line(&mut reader, &mut buf, 32).unwrap(), None);
    }
}
