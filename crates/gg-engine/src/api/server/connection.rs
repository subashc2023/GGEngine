//! A connection's threads: its hello and grant, the requests it answers itself, and its answers.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::mem;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Aimed, Challenge, Failure, Hello, InputEvent, Prove, Pulse, Request, Side};
use serde::Serialize;
use serde_json::Value;
use tracing::{Level, debug, info, warn};

use super::parse::{Call, WorldToScreenTarget, bad_params, parse, take};
use super::{Incoming, Shared, failure};
use crate::api::Waiting;
use crate::codes;
use crate::grant::{Capability, Grant};

/// The edit author of a connection whose `hello` names no client.
const UNNAMED: &str = "api";

/// How long a connection has to deliver its whole `hello` before it's dropped.
pub(super) const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// The most connections saying hello at once. More are refused.
///
/// Any local process may open connections that never say hello. Each such connection holds a
/// thread until dropped.
pub(super) const MOST_SAYING_HELLO: usize = 8;

/// The longest, in milliseconds, a `logs` waits for an event or a `debug` waits for a script to
/// stop.
const MOST_WAIT_MS: u64 = 10_000;

/// The levels of `tracing`, in the order [`gg_api::LEVELS`] names them.
const LEVELS: [Level; 5] = [
    Level::ERROR,
    Level::WARN,
    Level::INFO,
    Level::DEBUG,
    Level::TRACE,
];

/// Where a request's answer goes: the connection's writer. The writer drops the answer once the
/// connection is gone.
pub(super) struct Reply {
    pub(super) id: u64,
    pub(super) to: Sender<Answer>,
    pub(super) flight: Flight,
    /// The request's key and the answers kept by key ([`Keyed`]).
    ///
    /// The answer goes into the kept answers, for the requests with that key waiting and to come.
    pub(super) keyed: Option<(Arc<Mutex<Keyed>>, String)>,
}

/// An answer line. Its [`Flight`] is given up once the line is written.
pub(super) type Answer = (String, Flight);

impl Reply {
    pub(super) fn send(mut self, answer: Result<String, Failure>) {
        if let Some((keyed, key)) = self.keyed.take() {
            let waiting = keyed
                .lock()
                .expect("no thread panics holding it")
                .answered(&key, &answer);
            for reply in waiting {
                reply.send(answer.clone());
            }
        }
        let line = gg_api::answer_line(self.id, answer.as_deref());
        let _ = self.to.send((line, self.flight));
    }

    pub(super) fn result(self, result: &impl Serialize) {
        self.send(Ok(
            serde_json::to_string(result).expect("a result serializes")
        ));
    }

    /// A receiver told once the answer is written, or can't be (connection gone).
    ///
    /// So a run that ends after answering ends after the client has the answer.
    pub(super) fn landing(&mut self) -> Receiver<()> {
        let (landed, landing) = mpsc::channel();
        self.flight.1 = Some(landed);
        landing
    }
}

/// The answers to the last [`gg_api::KEPT_KEYS`] requests given a key ([`Request::key`]).
///
/// Answers are kept by method and key, from any connection. The requests under way are kept too,
/// with the requests of the same method and key waiting for them. A request of a method and key
/// kept is answered like the first was, and not done again. Only answered entries are dropped,
/// the oldest first.
#[derive(Default)]
pub(super) struct Keyed {
    answers: HashMap<String, Keeping>,
    /// The keys kept, the oldest first.
    order: VecDeque<String>,
}

enum Keeping {
    Waiting(Vec<Reply>),
    Answered(Result<String, Failure>),
}

impl Keyed {
    /// Takes `reply`, to a request of `method` with `key`.
    ///
    /// - For a pair kept, it answers `reply` like the first such request was answered, or holds
    ///   it until that one is answered. It returns `None`.
    /// - For a pair not kept, it keeps the pair and returns the reply. The reply's answer goes in.
    /// - A request sent `again` for a pair not kept fails with `api.forgotten`.
    pub(super) fn take(
        this: &Arc<Mutex<Self>>,
        method: &str,
        key: &str,
        again: bool,
        mut reply: Reply,
    ) -> Option<Reply> {
        let key = format!("{method} {key}");
        let mut keyed = this.lock().expect("no thread panics holding it");
        match keyed.answers.get_mut(&key) {
            Some(Keeping::Answered(answer)) => {
                let answer = answer.clone();
                drop(keyed);
                reply.send(answer);
                None
            }
            Some(Keeping::Waiting(replies)) => {
                replies.push(reply);
                None
            }
            None if again => {
                drop(keyed);
                let message = format!(
                    "the game no longer keeps `{method}`'s answer for its key, so it did nothing: \
                     read what it changes before sending it anew"
                );
                reply.send(Err(Failure::new(codes::API_FORGOTTEN, message)));
                None
            }
            None => {
                let answered = |keyed: &Self, key: &String| {
                    matches!(keyed.answers.get(key), Some(Keeping::Answered(_)))
                };
                let kept = keyed
                    .order
                    .iter()
                    .filter(|key| answered(&keyed, key))
                    .count();
                if kept >= gg_api::KEPT_KEYS
                    && let Some(at) = keyed.order.iter().position(|key| answered(&keyed, key))
                    && let Some(oldest) = keyed.order.remove(at)
                {
                    keyed.answers.remove(&oldest);
                }
                keyed
                    .answers
                    .insert(key.clone(), Keeping::Waiting(Vec::new()));
                keyed.order.push_back(key.clone());
                reply.keyed = Some((Arc::clone(this), key));
                Some(reply)
            }
        }
    }

    /// Keeps `answer` as `key`'s answer, if `key` is kept. Returns the replies waiting for it.
    fn answered(&mut self, key: &str, answer: &Result<String, Failure>) -> Vec<Reply> {
        match self.answers.get_mut(key) {
            Some(keeping) => match mem::replace(keeping, Keeping::Answered(answer.clone())) {
                Keeping::Waiting(replies) => replies,
                Keeping::Answered(_) => Vec::new(),
            },
            None => Vec::new(),
        }
    }
}

/// Serves each connection on `listener` on its own threads ([`connection`]) until the process
/// ends.
///
/// While [`MOST_SAYING_HELLO`] connections are saying hello, it closes new ones. It warns
/// `api.too_many_hellos` once, until a connection is served again.
pub(super) fn accept(
    listener: &TcpListener,
    token: &str,
    welcome: &str,
    to_main: &Sender<Incoming>,
    shared: &Arc<Shared>,
) {
    let saying_hello = Arc::new(AtomicUsize::new(0));
    let mut refusing = false;
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                debug!(
                    code = codes::API_ACCEPT.as_str(),
                    "Can't accept a connection: {error}"
                );
                // A recurring error, such as out of handles, mustn't spin.
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        // Only this thread adds to the count, so the check can't race past the most.
        if saying_hello.load(Ordering::Relaxed) >= MOST_SAYING_HELLO {
            if !mem::replace(&mut refusing, true) {
                warn!(
                    code = codes::API_TOO_MANY_HELLOS.as_str(),
                    most = MOST_SAYING_HELLO,
                    "Refusing connections while {MOST_SAYING_HELLO} are saying hello, as one that \
                     never says it holds a thread until it's dropped"
                );
            }
            continue;
        }
        refusing = false;
        saying_hello.fetch_add(1, Ordering::Relaxed);
        let place = SayingHello(saying_hello.clone());
        let (token, welcome) = (token.to_owned(), welcome.to_owned());
        let (to_main, shared) = (to_main.clone(), shared.clone());
        let serving = thread::Builder::new()
            .name("gg-api-read".to_owned())
            .spawn(move || connection(stream, &token, &welcome, &to_main, &shared, place));
        if let Err(error) = serving {
            debug!(
                code = codes::API_ACCEPT.as_str(),
                "Can't serve a connection: {error}"
            );
        }
    }
}

/// A place among those saying hello ([`MOST_SAYING_HELLO`]), given up on drop.
struct SayingHello(Arc<AtomicUsize>);

impl Drop for SayingHello {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A connection's requests in flight (read, not yet answered on the wire), capped at
/// [`gg_api::MOST_IN_FLIGHT`].
#[derive(Default)]
pub(super) struct InFlight {
    count: Mutex<usize>,
    /// Notified as a request lands.
    landed: Condvar,
}

impl InFlight {
    /// A place in flight, once one is free.
    pub(super) fn take(self: &Arc<Self>) -> Flight {
        let mut count = self.count.lock().expect("no thread panics holding it");
        while *count >= gg_api::MOST_IN_FLIGHT {
            count = (self.landed.wait(count)).expect("no thread panics holding it");
        }
        *count += 1;
        Flight(self.clone(), None)
    }
}

/// A request's place in flight, given up on drop.
///
/// It drops once the answer is written, or unanswered because the connection is gone. Then it
/// tells [`Reply::landing`]'s receiver.
pub(super) struct Flight(Arc<InFlight>, Option<Sender<()>>);

impl Drop for Flight {
    fn drop(&mut self) {
        *self.0.count.lock().expect("no thread panics holding it") -= 1;
        self.0.landed.notify_one();
        if let Some(landed) = self.1.take() {
            let _ = landed.send(());
        }
    }
}

/// Serves connection `stream`, which holds `place` among those saying hello until it has said it.
///
/// - The first two requests must be `hello` and `prove`, proving the client holds `token`
///   ([`hello`], within [`HELLO_TIMEOUT`]). The `prove` is answered with `welcome`.
/// - Each later request is parsed and checked against the grant, then answered from the kept
///   answers if its key is kept ([`Keyed`]).
/// - [`OWN`]'s methods are answered here. The rest go to the main loop through `to_main`, waking
///   it.
/// - A thread started once the `hello` is granted writes the answers as they come.
///
/// A request is read only while fewer than [`gg_api::MOST_IN_FLIGHT`] are in flight. So a client
/// sending faster than it reads, or faster than the game answers, is held back, not buffered
/// without bound. A line that isn't a request ends the connection.
fn connection(
    stream: TcpStream,
    token: &str,
    welcome: &str,
    to_main: &Sender<Incoming>,
    shared: &Shared,
    place: SayingHello,
) {
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(stream);
    let Some((id, client, grant)) = hello(&mut reader, token, Instant::now() + HELLO_TIMEOUT)
    else {
        return;
    };
    drop(place);
    let _ = reader.get_ref().set_read_timeout(None);
    let Ok(writing) = reader.get_ref().try_clone() else {
        return;
    };
    let (to, answers) = mpsc::channel::<Answer>();
    let writer = thread::Builder::new()
        .name("gg-api-write".to_owned())
        .spawn(move || write_answers(writing, &answers));
    if writer.is_err() {
        return;
    }
    let in_flight = Arc::new(InFlight::default());
    let reply = Reply {
        id,
        to: to.clone(),
        flight: in_flight.take(),
        keyed: None,
    };
    reply.send(Ok(welcome.to_owned()));
    let names = grant.reads("Name");
    loop {
        let flight = in_flight.take();
        let Some(request) = next_request(&mut reader) else {
            break;
        };
        let reply = Reply {
            id: request.id,
            to: to.clone(),
            flight,
            keyed: None,
        };
        let method = request.method.as_str();
        // Granted before a kept answer is looked up, so a kept answer goes only to a connection
        // that may make the request. `None` is a method this thread answers.
        let checked = if OWN.contains(&method) {
            granted(&grant, method, &method_needs(method)).map(|()| None)
        } else {
            parse(&request).and_then(|call| {
                granted(&grant, method, &needs(method, &call))?;
                Ok(Some(call))
            })
        };
        let call = match checked {
            Ok(call) => call,
            Err(failure) => {
                reply.send(Err(failure));
                continue;
            }
        };
        // A request with a key already taken is answered like that one was, not done again.
        let reply = match request.key.as_deref() {
            Some(key) => match Keyed::take(&shared.keyed, method, key, request.again, reply) {
                Some(reply) => reply,
                None => continue,
            },
            None => reply,
        };
        let Some(call) = call else {
            reply.send(match method {
                "ping" => Ok(serde_json::to_string(&pulse(shared)).expect("a pulse serializes")),
                "logs" => logs(&request.params, shared),
                "note" => note(&request.params, &client),
                "debug" => debug(&request.params, shared),
                own => unreachable!("`OWN` names `{own}` without its answer"),
            });
            continue;
        };
        let client = client.clone();
        let incoming = Incoming {
            call,
            client,
            names,
            reply,
        };
        if let Err(mpsc::SendError(incoming)) = to_main.send(incoming) {
            let message = "the game is ending, and took nothing of the request";
            incoming
                .reply
                .send(Err(Failure::new(gg_api::codes::API_CLOSED, message)));
            return;
        }
        shared.passed.fetch_add(1, Ordering::Release);
        if let Some(wake) = shared
            .waker
            .lock()
            .expect("no thread panics holding it")
            .as_ref()
        {
            wake();
        }
    }
}

/// The methods a connection's own thread answers after `hello`. The main loop answers the rest.
pub(super) const OWN: [&str; 4] = ["ping", "logs", "note", "debug"];

/// What `ping` answers: frames run, and why they wait.
///
/// A stopped script comes first, because it holds the main thread even while the window's
/// minimized. Otherwise the main thread answers between frames then.
fn pulse(shared: &Shared) -> Pulse {
    let stopped = shared.debugger.stopped().then_some("breakpoint");
    let waiting = || Waiting::now().map(Waiting::name);
    let loading = || super::super::loads().then_some("loading");
    Pulse {
        frames: shared.frames.load(Ordering::Relaxed),
        waiting: stopped.or_else(waiting).or_else(loading).map(str::to_owned),
    }
}

/// The capabilities a request of `method` needs whatever its params: its
/// [`gg_api::Method::needs`]. None for an unknown method.
pub(super) fn method_needs(method: &str) -> Vec<Capability> {
    let needs = gg_api::method(method).map_or(&[][..], |method| method.needs);
    (needs.iter())
        .map(|need| need.parse().expect("gg-api's methods need capabilities"))
        .collect()
}

/// The capabilities `call`, a request of `method`, needs.
///
/// They are its method's ([`method_needs`]), with `read` or `write` narrowed to the types it names,
/// and more for what its params ask (gg-api's Grants):
///
/// - `get`: `read` of its component's type;
/// - `apply`: `write` of the type each operation on a component names, else of the whole world;
/// - `files` for a path to write at;
/// - `quit` for a snapshot that quits;
/// - `view` for an `input`'s aim, and `read` for an aim at an entity or `world_to_screen`'s entity.
pub(super) fn needs(method: &str, call: &Call) -> Vec<Capability> {
    use Capability::{Files, Quit, Read, View, Write};

    let mut needs = method_needs(method);
    let narrowed = |needs: &mut Vec<Capability>, whole: &Capability, to: Vec<Capability>| {
        if let Some(at) = needs.iter().position(|need| need == whole) {
            needs.splice(at..=at, to);
        }
    };
    match call {
        Call::Get { component, .. } => {
            narrowed(&mut needs, &Read(None), vec![Read(Some(component.clone()))]);
        }
        Call::Apply(operations, ..) if !operations.is_empty() => {
            let writes = (operations.iter()).map(|operation| match operation {
                gg_api::Operation::Add { component, .. }
                | gg_api::Operation::Remove { component, .. }
                | gg_api::Operation::Set { component, .. }
                | gg_api::Operation::Revert { component, .. } => Write(Some(component.clone())),
                _ => Write(None),
            });
            narrowed(&mut needs, &Write(None), writes.collect());
        }
        Call::Capture { path, .. } | Call::Spectrogram { path, .. } => {
            needs.extend(path.as_ref().map(|_| Files));
        }
        Call::Snapshot { path, quit } => {
            needs.extend(path.as_ref().map(|_| Files));
            needs.extend(quit.then_some(Quit));
        }
        Call::WorldToScreen(WorldToScreenTarget::Entity(_)) => needs.push(Read(None)),
        // An aim reads where its entity is, like `world_to_screen` does.
        Call::Input(events, hold) => {
            let runs = (hold.iter()).flat_map(|hold| hold.runs.iter().flat_map(|(_, run)| run));
            let aims = (events.iter().chain(runs)).filter_map(|given| match given {
                InputEvent::Aim(aimed) => Some(matches!(aimed, Aimed::Entity(_))),
                _ => None,
            });
            if let Some(entity) = aims.reduce(|entity, next| entity || next) {
                needs.push(View);
                needs.extend(entity.then_some(Read(None)));
            }
        }
        _ => {}
    }
    needs
}

/// Checks `grant` covers each of `needs` for a request of `method`.
///
/// Fails with `api.ungranted`, naming the first need `grant` doesn't cover.
pub(super) fn granted(grant: &Grant, method: &str, needs: &[Capability]) -> Result<(), Failure> {
    match needs.iter().find(|need| !grant.has(need)) {
        None => Ok(()),
        Some(need) => Err(Failure::new(
            gg_api::codes::API_UNGRANTED,
            format!(
                "`{method}` needs `{need}`, which the connection isn't granted: its `hello` \
                 granted `{grant}`"
            ),
        )),
    }
}

/// Answers `logs` (see gg-api's docs) from `shared`'s events, on the connection's thread. A wait
/// holds that thread.
///
/// Fails with `api.bad_params` for untaken parameters, an unknown `level`, or a wait over
/// [`MOST_WAIT_MS`].
fn logs(params: &Value, shared: &Shared) -> Result<String, Failure> {
    let method = "logs";
    let gg_api::Logs {
        from,
        run,
        last,
        level,
        code,
        wait_ms,
    } = take(method, params)?;
    let min = match level {
        Some(level) => {
            let at = gg_api::LEVELS.iter().position(|&name| name == level);
            let at = at.ok_or_else(|| {
                let what = format!(
                    "takes a `level` of `error`, `warn`, `info`, `debug` or `trace`, not `{level}`"
                );
                bad_params(method, what)
            })?;
            LEVELS[at]
        }
        None => Level::TRACE,
    };
    if wait_ms > MOST_WAIT_MS {
        let what = format!("waits at most {MOST_WAIT_MS} ms, not {wait_ms}");
        return Err(bad_params(method, what));
    }
    // Another run's cursor numbers that run's own events, so all of this run's events are new to
    // it.
    let from = match (from, run) {
        (Some(_), Some(run)) if run != shared.run => Some(0),
        (from, _) => from,
    };
    let wait = Duration::from_millis(wait_ms);
    let events = &shared.events;
    let read = events.read_coded(from, last, min, code.as_deref(), wait, gg_api::MAX_LINE / 2);
    // Each line is already a JSON object, the way the log wrote it.
    let mut answer = format!(
        r#"{{"run":{},"next":{},"end":{},"missed":{},"events":["#,
        shared.run, read.next, read.end, read.missed
    );
    for (i, line) in read.lines.iter().enumerate() {
        if i > 0 {
            answer.push(',');
        }
        answer.push_str(line);
    }
    answer.push_str("]}");
    Ok(answer)
}

/// Answers `note` (see gg-api's docs) by logging its event.
///
/// The event has the note's level, code, message and `client`. The note's fields go in one JSON
/// text field, `fields`, because an event's fields are flat. It runs on the connection's thread,
/// so a note comes through while frames pause.
///
/// Fails with `api.bad_params` for:
///
/// - untaken parameters, or a level other than `info` or `warn`;
/// - a code that isn't a stable code's shape ([`is_code`]) or exceeds [`gg_api::MOST_NOTE_CODE`]
///   bytes;
/// - an empty message, or a message or fields over [`gg_api::MOST_NOTE`] bytes.
pub(super) fn note(params: &Value, client: &str) -> Result<String, Failure> {
    let method = "note";
    let gg_api::Note {
        code,
        level,
        message,
        fields,
    } = take(method, params)?;
    let (most_code, most) = (gg_api::MOST_NOTE_CODE, gg_api::MOST_NOTE);
    if code.len() > most_code {
        let what = format!(
            "takes a code of at most {most_code} bytes, not {}",
            code.len()
        );
        return Err(bad_params(method, what));
    }
    if !is_code(&code) {
        let what = format!(
            "takes a stable code, dotted names of lowercase ASCII letters, digits and `_`, each \
             starting with a letter, such as `gg.patch_failed`, not `{code}`"
        );
        return Err(bad_params(method, what));
    }
    if message.is_empty() || message.len() > most {
        let what = format!(
            "takes a message of 1 to {most} bytes, not {}",
            message.len()
        );
        return Err(bad_params(method, what));
    }
    let fields = fields.map(|fields| Value::Object(fields).to_string());
    if let Some(given) = fields.as_ref().filter(|given| given.len() > most) {
        let what = format!(
            "takes fields of at most {most} bytes as JSON, not {}",
            given.len()
        );
        return Err(bad_params(method, what));
    }
    let (code, fields) = (code.as_str(), fields.as_deref());
    match level {
        gg_api::NoteLevel::Info => info!(code, client, fields, "{message}"),
        gg_api::NoteLevel::Warn => warn!(code, client, fields, "{message}"),
    }
    Ok("{}".to_owned())
}

/// Answers `debug` (see gg-api's docs) from `shared`'s debugger, on the connection's thread.
///
/// So it answers while a stopped script holds the main thread. A wait holds the connection's
/// thread. Breakpoints and a pause wake the main loop. As a frame starts, the main loop places the
/// breakpoints, or steps to the pause. Each `debug` keeps a stop waiting a while longer, as
/// [`Debugger::heard`](crate::luau::Debugger::heard) says.
///
/// Fails with:
///
/// - `api.bad_params`: untaken parameters, an empty script path, a line of 0, or a wait over
///   [`MOST_WAIT_MS`].
/// - `script.not_stopped`: a continue or step while no script has stopped.
fn debug(params: &Value, shared: &Shared) -> Result<String, Failure> {
    let method = "debug";
    let gg_api::Debug {
        breakpoints,
        action,
        wait_ms,
    } = take(method, params)?;
    if wait_ms > MOST_WAIT_MS {
        let what = format!("waits at most {MOST_WAIT_MS} ms, not {wait_ms}");
        return Err(bad_params(method, what));
    }
    if let Some(given) = &breakpoints {
        if given.script.is_empty() {
            return Err(bad_params(
                method,
                "takes a script's path from the project's root",
            ));
        }
        if given.lines.contains(&0) {
            return Err(bad_params(method, "takes lines from 1"));
        }
    }
    let debugger = &shared.debugger;
    debugger.heard();
    let wake = breakpoints.is_some() || action == Some(gg_api::DebugAction::Pause);
    if let Some(gg_api::Breakpoints { script, lines }) = breakpoints {
        debugger.set(script, lines);
    }
    if let Some(action) = action {
        debugger.act(action).map_err(|error| failure(&error))?;
    }
    if wake
        && let Some(wake) = shared
            .waker
            .lock()
            .expect("no thread panics holding it")
            .as_ref()
    {
        wake();
    }
    let answer = debugger.answer(Duration::from_millis(wait_ms));
    Ok(serde_json::to_string(&answer).expect("an answer serializes"))
}

/// Whether `code` has a stable code's shape: two or more dot-joined names of lowercase ASCII
/// letters, digits and `_`, each starting with a letter, such as `gg.patch_failed`.
fn is_code(code: &str) -> bool {
    let name = |name: &str| {
        name.starts_with(|c: char| c.is_ascii_lowercase())
            && (name.chars()).all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    code.contains('.') && code.split('.').all(name)
}

/// The `prove`'s ID, and the client and grant of the `hello` before it, read from `reader` by
/// `deadline` ([`read_hello`]), once the client proves it holds `token` (gg-api's Hello).
///
/// It answers the `hello` with the game's challenge, which proves the game holds `token`.
/// Otherwise it answers the failure and returns `None`. A failure is:
///
/// - `api.unauthorized`: a first request that isn't a `hello` with a nonce, such as an older
///   client's `hello` with the token, or a newer client's with a field the engine doesn't know; or
///   a second that isn't a `prove` with the client's proof;
/// - `api.bad_request`: a nonce that isn't one;
/// - `grant.unknown`: a grant naming an unknown capability;
/// - `api.no_random`: the OS gives no random numbers for the game's nonce.
fn hello(
    reader: &mut BufReader<TcpStream>,
    token: &str,
    deadline: Instant,
) -> Option<(u64, Arc<str>, Grant)> {
    // The lines are written here, because no writer thread exists until the client has proved
    // itself. Each line is short: the hello's bound keeps a failure to tens of KiB even escaped.
    // So loopback buffers take it without the client reading. The timeout covers buffers that
    // don't, so a client that never reads can't keep its place among those saying hello.
    let write = |reader: &BufReader<TcpStream>, line: String| {
        let _ = reader.get_ref().set_write_timeout(Some(HELLO_TIMEOUT));
        reader.get_ref().write_all(line.as_bytes()).is_ok()
    };
    let refuse = |reader: &BufReader<TcpStream>, id, failure: Failure| {
        debug!(code = %failure.code, "A tool's hello is refused: {}", failure.message);
        write(reader, gg_api::answer_line(id, Err(&failure)));
        None
    };
    let hello = read_hello(reader, deadline)?;
    let token_given = hello.params.get("token").is_some();
    let given = (hello.method == "hello").then(|| serde_json::from_value::<Hello>(hello.params));
    let (nonce, client, grant) = match given {
        Some(Ok(Hello {
            nonce,
            client,
            grant,
        })) => (nonce, client, grant),
        refused => {
            let first = "a connection's first request is `hello` with a nonce";
            let message = match refused {
                _ if token_given => format!(
                    "{first}, a challenge that never sends the token; this client sends the \
                     token, so it's older than the game's engine: rebuild it against this engine"
                ),
                // A field the engine doesn't know may be a newer client's: one it dropped might
                // limit the connection.
                Some(Err(error)) => {
                    format!("{first} (gg-api's Hello), which this one isn't: {error}")
                }
                _ => format!("{first} (gg-api's Hello)"),
            };
            return refuse(
                reader,
                hello.id,
                Failure::new(gg_api::codes::API_UNAUTHORIZED, message),
            );
        }
    };
    if !gg_api::is_nonce(&nonce) {
        let message = "`hello`'s nonce isn't 64 lowercase hex digits";
        return refuse(
            reader,
            hello.id,
            Failure::new(codes::API_BAD_REQUEST, message),
        );
    }
    let grant = match grant.map(Grant::parse) {
        None => Grant::all(),
        Some(Ok(grant)) => grant,
        Some(Err(error)) => return refuse(reader, hello.id, failure(&error)),
    };
    let challenge = match Challenge::new(token, &nonce) {
        Ok(challenge) => challenge,
        Err(error) => {
            let message = format!("the game can't draw its nonce: {error}");
            return refuse(
                reader,
                hello.id,
                Failure::new(codes::API_NO_RANDOM, message),
            );
        }
    };
    let answer = serde_json::to_string(&challenge).expect("a challenge serializes");
    if !write(reader, gg_api::answer_line(hello.id, Ok(&answer))) {
        return None;
    }
    let prove = read_hello(reader, deadline)?;
    let proof = (prove.method == "prove")
        .then(|| serde_json::from_value::<Prove>(prove.params).ok())
        .flatten();
    let proved = proof.is_some_and(|Prove { proof }| {
        gg_api::proves(token, Side::Client, &nonce, &challenge.nonce, &proof)
    });
    if !proved {
        let message = "a connection's second request is `prove`, with the proof that the client \
                       holds the session file's token";
        return refuse(
            reader,
            prove.id,
            Failure::new(gg_api::codes::API_UNAUTHORIZED, message),
        );
    }
    // The writer thread's answers may take long to write to a slow client.
    let _ = reader.get_ref().set_write_timeout(None);
    Some((prove.id, client.as_deref().unwrap_or(UNNAMED).into(), grant))
}

/// The `hello`: `reader`'s first line, at most [`gg_api::MAX_HELLO`] bytes (line break aside),
/// whole by `deadline`.
///
/// Each read waits only for the time left, so a byte-at-a-time client can't hold the connection
/// longer. `None` if the line doesn't arrive so, the connection ends or breaks first, or the line
/// isn't a request. An overlong line is refused once it's seen to be overlong, and the rest stays
/// unread.
pub(super) fn read_hello(reader: &mut BufReader<TcpStream>, deadline: Instant) -> Option<Request> {
    let mut line = Vec::new();
    loop {
        // A zero timeout is refused: it would wait forever.
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        reader.get_ref().set_read_timeout(Some(left)).ok()?;
        let read = match reader.fill_buf() {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        if read.is_empty() {
            return None;
        }
        let (taken, whole) = match read.iter().position(|&byte| byte == b'\n') {
            Some(at) => (at + 1, true),
            None => (read.len(), false),
        };
        if line.len() + taken - usize::from(whole) > gg_api::MAX_HELLO {
            debug!(
                code = codes::API_BAD_REQUEST.as_str(),
                "A tool's hello is longer than {} bytes, so its connection closes",
                gg_api::MAX_HELLO
            );
            return None;
        }
        line.extend_from_slice(&read[..taken]);
        reader.consume(taken);
        if whole {
            return request(&line);
        }
    }
}

/// The next request. `None` once the connection ends or breaks, or at a non-request line.
fn next_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let line = gg_api::read_line(reader).ok()??;
    request(line.as_bytes())
}

/// The request `line` is. `None` if it isn't one. The line may end in a line break.
fn request(line: &[u8]) -> Option<Request> {
    serde_json::from_slice(line)
        .inspect_err(|error| {
            debug!(
                code = codes::API_BAD_REQUEST.as_str(),
                "A tool sent what isn't a request, so its connection closes: {error}"
            );
        })
        .ok()
}

/// Writes `answers`' lines to `stream` until the connection breaks or no more come. Each place in
/// flight goes once its line is written.
fn write_answers(mut stream: TcpStream, answers: &Receiver<Answer>) {
    for (line, _flight) in answers {
        if stream.write_all(line.as_bytes()).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool's `hello` and `prove`, read before it has proved it holds the token, are read or
    /// refused without a panic at any bytes.
    #[test]
    fn hostile_hellos_fail_without_a_panic() {
        let nonce = "0123456789abcdef".repeat(4);
        let lines = [
            format!(
                "{{\"id\":1,\"method\":\"hello\",\"params\":{{\"nonce\":\"{nonce}\",\
                 \"client\":\"gg\",\"grant\":[\"read\",\"write:Transform\",\"input\"]}}}}\n"
            ),
            format!("{{\"id\":2,\"method\":\"prove\",\"params\":{{\"proof\":\"{nonce}\"}}}}\n"),
        ];
        let corpus: Vec<&[u8]> = lines.iter().map(|line| line.as_bytes()).collect();
        let mut granted = 0;
        let most = |len: usize| (1 << 20) + 64 * len as u64;
        crate::mutation::fuzz(15, &corpus, 4000, most, |input| {
            let Some(request) = request(input) else {
                return;
            };
            if let Ok(Hello { nonce, grant, .. }) = serde_json::from_value(request.params.clone()) {
                let _ = gg_api::is_nonce(&nonce);
                granted += usize::from(grant.map(Grant::parse).is_some_and(|grant| grant.is_ok()));
            }
            let _ = serde_json::from_value::<Prove>(request.params);
        });
        assert!(granted > 100, "{granted} grants read");
    }
}
