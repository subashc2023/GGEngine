//! A connection's threads: its hello and grant, the requests it answers itself, and its answers.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::mem;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Aimed, Challenge, Failure, Hello, InputEvent, Prove, Pulse, Request, Side};
use serde::Serialize;
use serde_json::Value;
use tracing::{Level, debug, info, warn};

use super::parse::{Call, CastAlong, WorldToScreenTarget, bad_params, parse, take};
use super::world::Subject;
use super::{Incoming, Message, Shared, failure};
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
    /// Dropping an unanswered reply removes its waiting entry.
    pub(super) keyed: Option<KeyedGuard>,
}

/// An answer line. Its [`Flight`] is given up once the line is written.
pub(super) type Answer = (String, Flight);

impl Reply {
    pub(super) fn send(mut self, answer: Result<String, Failure>) {
        if let Some(guard) = self.keyed.take() {
            guard.answer(&answer);
        }
        let line = gg_api::answer_line(self.id, answer.as_deref());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the client may have gone, and then nobody reads the answer"
        )]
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

/// A waiting entry in [`Keyed`], answered by [`Reply::send`] or removed if the reply drops first.
pub(super) struct KeyedGuard {
    keyed: Arc<Mutex<Keyed>>,
    key: Option<KeptKey>,
}

impl KeyedGuard {
    fn answer(mut self, answer: &Result<String, Failure>) {
        let Some(key) = self.key.take() else {
            return;
        };
        let waiting = self
            .keyed
            .lock()
            .expect("no thread panics holding it")
            .answered(&key, answer);
        for reply in waiting {
            reply.send(answer.clone());
        }
    }
}

impl Drop for KeyedGuard {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        let waiting = (self.keyed.lock().ok()).and_then(|mut keyed| keyed.abandon(&key));
        drop(waiting);
    }
}

/// What identifies a kept answer in [`Keyed`]: its method, client key, canonical parameters,
/// whether a method whose answer carries entity names (`pick` or `cast`) includes them, and
/// whether a caller can see peer hashes, see a frame or aim a point action.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct KeptKey {
    method: String,
    key: String,
    params: String,
    names: bool,
    peer_hashes: bool,
    view: bool,
}

impl KeptKey {
    fn new(method: &str, key: &str, params: &Value, grant: &Grant) -> Self {
        Self {
            method: method.to_owned(),
            key: key.to_owned(),
            params: canonical_params(params),
            names: matches!(method, "pick" | "cast") && grant.reads("Name"),
            peer_hashes: method == "status" && grant.has(&Capability::Read(None)),
            view: (matches!(method, "input" | "status" | "entity" | "explain")
                || (method == "get" && params.get("context") == Some(&Value::Bool(true))))
                && grant.has(&Capability::View),
        }
    }
}

/// `value` as JSON with every object's keys in sorted order, so equal requests write alike.
fn canonical_params(value: &Value) -> String {
    fn sort(value: &Value) -> Value {
        match value {
            Value::Array(items) => Value::Array(items.iter().map(sort).collect()),
            Value::Object(map) => {
                let mut pairs: Vec<_> = map.iter().collect();
                pairs.sort_by_key(|&(key, _)| key);
                let sorted = (pairs.into_iter())
                    .map(|(key, val)| (key.clone(), sort(val)))
                    .collect();
                Value::Object(sorted)
            }
            other => other.clone(),
        }
    }
    serde_json::to_string(&sort(value)).expect("a value serializes")
}

/// The answers to the last [`gg_api::KEPT_KEYS`] requests given a key ([`Request::key`]).
///
/// Answers are kept by method, key, parameters and whether entity names are shown, from any
/// connection. The requests under way are kept too, with matching requests waiting for them. A
/// matching request kept is answered like the first was, and not done again. Only answered entries
/// are evicted, the oldest first; an unanswered reply that drops cleans up its waiting entry.
#[derive(Default)]
pub(super) struct Keyed {
    answers: HashMap<KeptKey, Keeping>,
    /// The keys kept, the oldest first.
    order: VecDeque<KeptKey>,
}

enum Keeping {
    Waiting(Vec<Reply>),
    Answered(Result<String, Failure>),
}

impl Keyed {
    /// Takes `reply`, to a request of `method` with `key`, `params` and `grant`.
    ///
    /// - For an entry kept, it answers `reply` like the first such request was answered, or holds
    ///   it until that one is answered. It returns `None`.
    /// - For an entry not kept, it keeps the entry and returns the reply. The reply's answer goes
    ///   in.
    /// - A request sent `again` for an entry not kept fails with `api.forgotten`.
    pub(super) fn take(
        this: &Arc<Mutex<Self>>,
        method: &str,
        key: &str,
        params: &Value,
        grant: &Grant,
        again: bool,
        mut reply: Reply,
    ) -> Option<Reply> {
        let key = KeptKey::new(method, key, params, grant);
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
                let answered = |keyed: &Self, key: &KeptKey| {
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
                reply.keyed = Some(KeyedGuard {
                    keyed: Arc::clone(this),
                    key: Some(key),
                });
                Some(reply)
            }
        }
    }

    /// Keeps `answer` as `key`'s answer, if `key` is kept. Returns the replies waiting for it.
    fn answered(&mut self, key: &KeptKey, answer: &Result<String, Failure>) -> Vec<Reply> {
        match self.answers.get_mut(key) {
            Some(keeping) => match mem::replace(keeping, Keeping::Answered(answer.clone())) {
                Keeping::Waiting(replies) => replies,
                Keeping::Answered(_) => Vec::new(),
            },
            None => Vec::new(),
        }
    }

    /// Removes `key` if it is still waiting, returning any queued replies to drop outside the lock.
    fn abandon(&mut self, key: &KeptKey) -> Option<Vec<Reply>> {
        if !matches!(self.answers.get(key), Some(Keeping::Waiting(_))) {
            return None;
        }
        if let Some(at) = self.order.iter().position(|kept| kept == key) {
            self.order.remove(at);
        }
        match self.answers.remove(key) {
            Some(Keeping::Waiting(replies)) => Some(replies),
            _ => None,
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
    to_main: &Sender<Message>,
    shared: &Arc<Shared>,
) {
    let saying_hello = Arc::new(AtomicUsize::new(0));
    let mut refusing = false;
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                warn!(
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
            warn!(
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
        let mut count = self.0.count.lock().unwrap_or_else(PoisonError::into_inner);
        *count = count.saturating_sub(1);
        drop(count);
        self.0.landed.notify_one();
        if let Some(landed) = self.1.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the waiter may have stopped waiting"
            )]
            let _ = landed.send(());
        }
    }
}

/// Tells the main loop when a connection ends, if it asked for what ends with it: the view
/// published, or a `capture` that waits for its `paths`.
struct Leaving<'a> {
    connection: u64,
    tells: bool,
    to_main: &'a Sender<Message>,
    shared: &'a Shared,
}

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        if !self.tells {
            return;
        }
        if self.to_main.send(Message::Closed(self.connection)).is_ok() {
            self.shared.passed.fetch_add(1, Ordering::Release);
            if let Ok(waker) = self.shared.waker.lock()
                && let Some(wake) = waker.as_ref()
            {
                wake();
            }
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
    to_main: &Sender<Message>,
    shared: &Shared,
    place: SayingHello,
) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a socket without no-delay only adds latency"
    )]
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(stream);
    let Some((id, client, grant)) = hello(&mut reader, token, Instant::now() + HELLO_TIMEOUT)
    else {
        return;
    };
    drop(place);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a socket that can't take a timeout is dead, and its next I/O fails"
    )]
    let _ = reader.get_ref().set_read_timeout(None);
    let Ok(writing) = reader.get_ref().try_clone() else {
        return;
    };
    let (to, answers) = mpsc::channel::<Answer>();
    let writer = thread::Builder::new()
        .name("gg-api-write".to_owned())
        .spawn(move || write_answers(writing, &answers));
    if let Err(error) = writer {
        warn!(
            code = codes::API_ACCEPT.as_str(),
            "Can't start a connection's writer: {error}"
        );
        return;
    }
    let connection_id = shared.connections.fetch_add(1, Ordering::Relaxed) + 1;
    let in_flight = Arc::new(InFlight::default());
    let reply = Reply {
        id,
        to: to.clone(),
        flight: in_flight.take(),
        keyed: None,
    };
    reply.send(Ok(welcome.to_owned()));
    let names = grant.reads("Name");
    let mut peer = Peer {
        connection_id,
        prepared: None,
        client,
        grant: Arc::new(grant),
        names,
        leaving: Leaving {
            connection: connection_id,
            tells: false,
            to_main,
            shared,
        },
        to_main,
        shared,
    };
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
        if !peer.handle(request, reply) {
            return;
        }
    }
}

/// An authenticated connection's request handler.
struct Peer<'a> {
    connection_id: u64,
    /// Only this connection can commit its prepared snapshot. Dropping it releases the frame.
    prepared: Option<mpsc::SyncSender<Reply>>,
    client: Arc<str>,
    grant: Arc<Grant>,
    names: bool,
    leaving: Leaving<'a>,
    to_main: &'a Sender<Message>,
    shared: &'a Shared,
}

impl Peer<'_> {
    /// Checks grants and parameters, looks up any key, and answers or forwards `request`.
    ///
    /// Returns `false` if the main loop has ended and the connection should close.
    fn handle(&mut self, request: Request, reply: Reply) -> bool {
        let prepared = self.prepared.take();
        let method = request.method.as_str();
        // Checked and granted before a kept answer is looked up, so malformed or ungranted
        // requests never pollute `Keyed`, and a kept answer goes only to a connection that may
        // make the request.
        let checked = if OWN.contains(&method) {
            granted(&self.grant, method, &method_needs(method))
                .and_then(|()| parse_own(method, &request.params).map(Checked::Own))
        } else {
            parse(&request).and_then(|call| {
                granted(&self.grant, method, &needs(method, &call))?;
                Ok(Checked::Main(call))
            })
        };
        let checked = match checked {
            Ok(checked) => checked,
            Err(failure) => {
                reply.send(Err(failure));
                return true;
            }
        };
        if let Some(prepared) = prepared {
            if matches!(checked, Checked::Main(Call::Quit)) {
                if request.key.is_some() {
                    reply.send(Err(bad_params(method, "a prepared quit takes no key")));
                } else if let Err(mpsc::SendError(reply)) = prepared.send(reply) {
                    let message = "the prepared snapshot failed or expired, so the run continues";
                    reply.send(Err(Failure::new(gg_api::codes::API_RESTART, message)));
                }
                return true;
            }
            drop(prepared);
        }
        // A request with a key already taken is answered like that one was, not done again.
        let reply = match request.key.as_deref() {
            Some(key) => match Keyed::take(
                &self.shared.keyed,
                method,
                key,
                &request.params,
                &self.grant,
                request.again,
                reply,
            ) {
                Some(reply) => reply,
                None => return true,
            },
            None => reply,
        };
        let call = match checked {
            Checked::Own(own) => {
                reply.send(answer_own(own, &self.client, self.shared));
                return true;
            }
            Checked::Main(call) => call,
        };
        if matches!(
            call,
            Call::View(Some(_)) | Call::Capture { paths: Some(_), .. }
        ) {
            self.leaving.tells = true;
        }
        let decision = matches!(call, Call::Snapshot { prepare: true, .. }).then(|| {
            // A pipelined quit must learn if writing failed before the main thread took it.
            let (send, receive) = mpsc::sync_channel(0);
            self.prepared = Some(send);
            receive
        });
        let incoming = Incoming {
            decision,
            connection: self.connection_id,
            call,
            client: Arc::clone(&self.client),
            names: self.names,
            grant: Arc::clone(&self.grant),
            reply,
        };
        if let Err(mpsc::SendError(Message::Request(incoming))) =
            self.to_main.send(Message::Request(Box::new(incoming)))
        {
            self.leaving.tells = false;
            let message = "the game is ending, and took nothing of the request";
            incoming
                .reply
                .send(Err(Failure::new(gg_api::codes::API_CLOSED, message)));
            return false;
        }
        self.shared.passed.fetch_add(1, Ordering::Release);
        if let Some(wake) = self
            .shared
            .waker
            .lock()
            .expect("no thread panics holding it")
            .as_ref()
        {
            wake();
        }
        true
    }
}

/// A validated and granted request, either answered on the connection's thread or on the main loop.
enum Checked {
    Own(OwnCall),
    Main(Call),
}

/// Validated parameters for an [`OWN`] method answered on the connection's thread.
enum OwnCall {
    Ping,
    Logs(LogsCall),
    System { last: usize },
    Note(NoteCall),
    Debug(DebugCall),
}

struct LogsCall {
    from: Option<u64>,
    run: Option<u64>,
    last: Option<usize>,
    min: Level,
    code: Option<String>,
    wait: Duration,
}

struct NoteCall {
    code: String,
    level: gg_api::NoteLevel,
    message: String,
    fields: Option<String>,
}

struct DebugCall {
    breakpoints: Option<gg_api::Breakpoints>,
    action: Option<gg_api::DebugAction>,
    wait: Duration,
}

/// Checks a method that takes nothing got no parameters, `null` or `{}`.
fn none(method: &str, params: &Value) -> Result<(), Failure> {
    match params {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        _ => Err(bad_params(method, "takes nothing")),
    }
}

/// Validates `params` for an [`OWN`] method before any [`Keyed`] lookup.
fn parse_own(method: &str, params: &Value) -> Result<OwnCall, Failure> {
    match method {
        "ping" => none("ping", params).map(|()| OwnCall::Ping),
        "logs" => parse_logs(params).map(OwnCall::Logs),
        "system" => parse_system(params).map(|last| OwnCall::System { last }),
        "note" => parse_note(params).map(OwnCall::Note),
        "debug" => parse_debug(params).map(OwnCall::Debug),
        own => unreachable!("`OWN` names `{own}` without its parser"),
    }
}

/// Answers a validated [`OwnCall`] on the connection's thread.
fn answer_own(call: OwnCall, client: &str, shared: &Shared) -> Result<String, Failure> {
    match call {
        OwnCall::Ping => Ok(serde_json::to_string(&pulse(shared)).expect("a pulse serializes")),
        OwnCall::Logs(call) => Ok(answer_logs(call, shared)),
        OwnCall::System { last } => answer_system(last, shared),
        OwnCall::Note(call) => Ok(answer_note(call, client)),
        OwnCall::Debug(call) => answer_debug(call, shared),
    }
}

/// The methods a connection's own thread answers after `hello`. The main loop answers the rest.
pub(super) const OWN: [&str; 5] = ["ping", "logs", "system", "note", "debug"];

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
/// - `get` and `explain`: `read` of the component's type;
/// - `apply`: `write` of the type each operation on a component names, else of the whole world.
///   With `expect`, also `read` of the component.
/// - `read:Name` where an entity is named by its `Name` instead of its ID;
/// - `files` for a `capture` or `snapshot` given a path;
/// - `play` for `input` with waits or a hold and `press` with `ticks`;
/// - `quit` for a snapshot that quits;
/// - `view` for an `input`'s aim, and `read` for an aim at an entity or `world_to_screen`'s entity.
pub(super) fn needs(method: &str, call: &Call) -> Vec<Capability> {
    use Capability::{Files, Play, Quit, Read, View, Write};

    let mut needs = method_needs(method);
    let narrowed = |needs: &mut Vec<Capability>, whole: &Capability, to: Vec<Capability>| {
        if let Some(at) = needs.iter().position(|need| need == whole) {
            needs.splice(at..=at, to);
        }
    };
    let read_name = || Read(Some("Name".to_owned()));
    match call {
        Call::Get { id, component, .. } | Call::Explain { id, component, .. } => {
            let mut reads = vec![Read(Some(component.clone()))];
            if matches!(id, Subject::Name(_)) && component != "Name" {
                reads.push(read_name());
            }
            narrowed(&mut needs, &Read(None), reads);
        }
        Call::Apply(gg_api::Apply {
            operations,
            expect,
            if_revision,
            preview,
            ..
        }) => {
            if !operations.is_empty() {
                let writes = (operations.iter()).map(|operation| match operation {
                    gg_api::Operation::Add { component, .. }
                    | gg_api::Operation::Remove { component, .. }
                    | gg_api::Operation::Set { component, .. }
                    | gg_api::Operation::Revert { component, .. } => Write(Some(component.clone())),
                    _ => Write(None),
                });
                narrowed(&mut needs, &Write(None), writes.collect());
            }
            if if_revision.is_some() || *preview {
                needs.push(Read(None));
            }
            if expect.is_some()
                && let [gg_api::Operation::Set { component, .. }] = &operations[..]
            {
                needs.push(Read(Some(component.clone())));
            }
            let is_name = |text: &str| matches!(Subject::of(text), Subject::Name(_));
            let names_entity = operations.iter().any(|operation| match operation {
                gg_api::Operation::Create { parent, .. } => parent.as_deref().is_some_and(is_name),
                gg_api::Operation::Reparent { id, parent, .. } => {
                    is_name(id) || parent.as_deref().is_some_and(is_name)
                }
                gg_api::Operation::Duplicate { id, .. }
                | gg_api::Operation::Delete { id }
                | gg_api::Operation::Add { id, .. }
                | gg_api::Operation::Remove { id, .. }
                | gg_api::Operation::Set { id, .. }
                | gg_api::Operation::Unlink { id }
                | gg_api::Operation::Revert { id, .. } => is_name(id),
            });
            if names_entity {
                needs.push(read_name());
            }
        }
        // A line anywhere tells of every collider, seen or not, as a script's cast does.
        Call::Cast(along, exclude) => {
            needs.extend(matches!(along, CastAlong::Line(..)).then_some(Read(None)));
            needs.extend(matches!(exclude, Some(Subject::Name(_))).then(read_name));
        }
        Call::Pick(_, Some(Subject::Name(_)))
        | Call::SavePrefab {
            id: Subject::Name(_),
            ..
        } => {
            needs.push(read_name());
        }
        Call::Capture { path, .. } => {
            needs.extend(path.as_ref().map(|_| Files));
        }
        Call::Press { ticks: Some(_), .. } => {
            needs.push(Play);
        }
        Call::Observe {
            events, observe, ..
        } => {
            if events.is_some() {
                needs.push(Play);
            }
            if matches!(Subject::of(&observe.entity), Subject::Name(_)) {
                needs.push(read_name());
            }
            for field in &observe.fields {
                let component = field.split('.').next().expect("a first part");
                needs.push(Read(Some(component.to_owned())));
            }
        }
        Call::Snapshot {
            path,
            quit,
            prepare,
        } => {
            needs.extend(path.as_ref().map(|_| Files));
            needs.extend((*quit || *prepare).then_some(Quit));
        }
        Call::WorldToScreen(WorldToScreenTarget::Entity(_)) => needs.push(Read(None)),
        // An aim reads where its entity is, like `world_to_screen` does.
        Call::Input(events, hold) => {
            if hold.is_some() {
                needs.push(Play);
            }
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

/// Validates `logs` parameters (see gg-api's docs).
///
/// Fails with `api.bad_params` for untaken parameters, an unknown `level`, or a wait over
/// [`MOST_WAIT_MS`].
fn parse_logs(params: &Value) -> Result<LogsCall, Failure> {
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
    Ok(LogsCall {
        from,
        run,
        last,
        min,
        code,
        wait: Duration::from_millis(wait_ms),
    })
}

/// Answers `logs` (see gg-api's docs) from `shared`'s events, on the connection's thread. A wait
/// holds that thread.
fn answer_logs(call: LogsCall, shared: &Shared) -> String {
    let LogsCall {
        from,
        run,
        last,
        min,
        code,
        wait,
    } = call;
    // Another run's cursor numbers that run's own events, so all of this run's events are new to
    // it.
    let from = match (from, run) {
        (Some(_), Some(run)) if run != shared.run => Some(0),
        (from, _) => from,
    };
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
    answer
}

/// Validates `system` parameters (see gg-api's docs).
///
/// Fails with `api.bad_params` for untaken parameters, or a `last` past
/// [`gg_api::system::KEPT_READINGS`].
fn parse_system(params: &Value) -> Result<usize, Failure> {
    use gg_api::system::{Ask, KEPT_READINGS, RECENT_READINGS};
    let method = "system";
    let Ask { last } = take(method, params)?;
    let last = last.unwrap_or(RECENT_READINGS);
    if last > KEPT_READINGS {
        let what = format!("answers at most the last {KEPT_READINGS} readings, not {last}");
        return Err(bad_params(method, what));
    }
    Ok(last)
}

/// Answers `system` (see gg-api's docs) from the readings the run's `gg-system` thread keeps. It
/// runs on the connection's thread, so it answers while frames pause or hang.
///
/// Fails with `api.no_system` for a run that reads none of the machine.
fn answer_system(last: usize, shared: &Shared) -> Result<String, Failure> {
    let Some(system) = &shared.system else {
        let message = "the run reads none of the machine, as `--no-system` asked";
        return Err(Failure::new(codes::API_NO_SYSTEM, message));
    };
    Ok(serde_json::to_string(&system.readings(last)).expect("readings serialize"))
}

/// Validates `note` parameters (see gg-api's docs).
///
/// Fails with `api.bad_params` for:
///
/// - untaken parameters, or a level other than `info` or `warn`;
/// - a code that isn't a stable code's shape ([`is_code`]) or exceeds [`gg_api::MOST_NOTE_CODE`]
///   bytes;
/// - an empty message, or a message or fields over [`gg_api::MOST_NOTE`] bytes.
fn parse_note(params: &Value) -> Result<NoteCall, Failure> {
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
    Ok(NoteCall {
        code,
        level,
        message,
        fields,
    })
}

/// Logs a validated `note` at its level as `client`.
fn answer_note(call: NoteCall, client: &str) -> String {
    let NoteCall {
        code,
        level,
        message,
        fields,
    } = call;
    let (code, fields) = (code.as_str(), fields.as_deref());
    match level {
        gg_api::NoteLevel::Info => info!(code, client, fields, "{message}"),
        gg_api::NoteLevel::Warn => warn!(code, client, fields, "{message}"),
    }
    "{}".to_owned()
}

/// Answers `note` (see gg-api's docs) by logging its event.
///
/// The event has the note's level, code, message and `client`. The note's fields go in one JSON
/// text field, `fields`, because an event's fields are flat. It runs on the connection's thread,
/// so a note comes through while frames pause.
#[cfg(test)]
pub(super) fn note(params: &Value, client: &str) -> Result<String, Failure> {
    parse_note(params).map(|call| answer_note(call, client))
}

/// Validates `debug` parameters (see gg-api's docs).
///
/// Fails with `api.bad_params` for untaken parameters, an empty script path, a line of 0, or a
/// wait over [`MOST_WAIT_MS`].
fn parse_debug(params: &Value) -> Result<DebugCall, Failure> {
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
    Ok(DebugCall {
        breakpoints,
        action,
        wait: Duration::from_millis(wait_ms),
    })
}

/// Answers `debug` (see gg-api's docs) from `shared`'s debugger, on the connection's thread.
///
/// So it answers while a stopped script holds the main thread. A wait holds the connection's
/// thread. Breakpoints and a pause wake the main loop. As a frame starts, the main loop places the
/// breakpoints, or steps to the pause. Each `debug` keeps a stop waiting a while longer, as
/// [`Debugger::heard`](crate::luau::Debugger::heard) says.
///
/// Fails with `script.not_stopped` for a continue or step while no script has stopped.
fn answer_debug(call: DebugCall, shared: &Shared) -> Result<String, Failure> {
    let DebugCall {
        breakpoints,
        action,
        wait,
    } = call;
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
    let answer = debugger.answer(wait);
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
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a socket that can't take a timeout is dead, and its next I/O fails"
        )]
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
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a socket that can't take a timeout is dead, and its next I/O fails"
    )]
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
        reader
            .get_ref()
            .set_read_timeout(Some(left.max(Duration::from_millis(1))))
            .ok()?;
        let read = match reader.fill_buf() {
            Ok(read) => read,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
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

    fn test_reply(id: u64, to: &Sender<Answer>, in_flight: &Arc<InFlight>) -> Reply {
        Reply {
            id,
            to: to.clone(),
            flight: in_flight.take(),
            keyed: None,
        }
    }

    /// Kept answers distinguish parameters, so a client granted `read:Transform` cannot read a
    /// cached `get` of another component by reusing its key with allowed parameters. Identical
    /// parameters with keys in another JSON order still hit the kept answer.
    #[test]
    fn kept_get_answers_do_not_cross_parameters() {
        use serde_json::json;

        let keyed = Arc::new(Mutex::new(Keyed::default()));
        let (to, answers) = mpsc::channel();
        let in_flight = Arc::new(InFlight::default());

        let full = Grant::all();
        let none = Grant::default();
        let secret = json!({"id": "00000000000000ff", "component": "Secret"});
        let first = Keyed::take(
            &keyed,
            "get",
            "k1",
            &secret,
            &full,
            false,
            test_reply(1, &to, &in_flight),
        )
        .expect("not kept yet");
        first.send(Ok("\"top-secret\"".to_owned()));
        let _ = answers.try_recv().expect("first answered");

        let allowed = json!({"id": "00000000000000ff", "component": "Transform"});
        let narrow = Keyed::take(
            &keyed,
            "get",
            "k1",
            &allowed,
            &none,
            false,
            test_reply(2, &to, &in_flight),
        );
        assert!(
            narrow.is_some(),
            "different params miss the privileged cache"
        );
        drop(narrow);

        let reordered = json!({"component": "Secret", "id": "00000000000000ff"});
        let retry = Keyed::take(
            &keyed,
            "get",
            "k1",
            &reordered,
            &none,
            true,
            test_reply(3, &to, &in_flight),
        );
        assert!(retry.is_none(), "canonical params match on reconnect");
        let (line, _) = answers.try_recv().expect("cached answer sent");
        assert!(line.contains("top-secret"), "{line}");
    }

    /// Kept `pick` and `cast` answers distinguish whether the caller may read `Name`, so a client
    /// without `read:Name` cannot read unredacted entity names from a shared key.
    #[test]
    fn kept_pick_answers_do_not_leak_entity_names_without_read_name() {
        use serde_json::json;

        let keyed = Arc::new(Mutex::new(Keyed::default()));
        let (to, answers) = mpsc::channel();
        let in_flight = Arc::new(InFlight::default());
        let params = json!({"at": [10.0, 20.0]});
        let full = Grant::all();
        let none = Grant::default();

        let named = Keyed::take(
            &keyed,
            "pick",
            "p1",
            &params,
            &full,
            false,
            test_reply(1, &to, &in_flight),
        )
        .expect("not kept yet");
        named.send(Ok(
            r#"{"id":"00000000000000ff","name":"SecretHero"}"#.to_owned()
        ));
        let _ = answers.try_recv().expect("named pick answered");

        let unnamed_again = Keyed::take(
            &keyed,
            "pick",
            "p1",
            &params,
            &none,
            true,
            test_reply(2, &to, &in_flight),
        );
        assert!(unnamed_again.is_none());
        let (refused, _) = answers.try_recv().expect("forgotten without read:Name");
        assert!(refused.contains("api.forgotten"), "{refused}");

        let unnamed = Keyed::take(
            &keyed,
            "pick",
            "p1",
            &params,
            &none,
            false,
            test_reply(3, &to, &in_flight),
        );
        assert!(unnamed.is_some(), "ungranted read:Name runs redacted pick");
    }

    /// Dropping an unanswered [`Reply`] removes its [`Keeping::Waiting`] entry and frees queued
    /// waiters' places in flight.
    #[test]
    fn dropping_an_unanswered_reply_cleans_up_waiting_key() {
        let keyed = Arc::new(Mutex::new(Keyed::default()));
        let (to, answers) = mpsc::channel();
        let in_flight = Arc::new(InFlight::default());
        let none = Grant::default();

        let leader = Keyed::take(
            &keyed,
            "step",
            "drop-me",
            &Value::Null,
            &none,
            false,
            test_reply(1, &to, &in_flight),
        )
        .expect("not kept yet");
        let waiter = Keyed::take(
            &keyed,
            "step",
            "drop-me",
            &Value::Null,
            &none,
            false,
            test_reply(2, &to, &in_flight),
        );
        assert!(waiter.is_none(), "queued behind leader");
        assert_eq!(*in_flight.count.lock().unwrap(), 2);

        drop(leader);
        assert!(answers.try_recv().is_err());
        assert_eq!(*in_flight.count.lock().unwrap(), 0);
        {
            let guard = keyed.lock().unwrap();
            assert!(guard.answers.is_empty());
            assert!(guard.order.is_empty());
        }

        let fresh = Keyed::take(
            &keyed,
            "step",
            "drop-me",
            &Value::Null,
            &none,
            false,
            test_reply(3, &to, &in_flight),
        );
        assert!(fresh.is_some(), "key can be taken anew after drop");
    }

    /// Naming an entity by `Subject::Name` requires `read:Name`, while naming by `Subject::Id`
    /// requires only the narrowed capability.
    #[test]
    fn subject_name_requires_read_name_grant() {
        use serde_json::json;

        let read_transform = Grant::parse(["read:Transform"]).expect("a grant");
        let with_name = Grant::parse(["read:Transform", "read:Name"]).expect("a grant");

        let by_id = Request {
            id: 1,
            method: "get".to_owned(),
            params: json!({"id": "00000000000000ff", "component": "Transform"}),
            key: None,
            again: false,
        };
        let by_name = Request {
            id: 2,
            method: "get".to_owned(),
            params: json!({"id": "SecretBoss", "component": "Transform"}),
            key: None,
            again: false,
        };

        let id_needs = needs("get", &parse(&by_id).expect("valid get by id"));
        assert!(granted(&read_transform, "get", &id_needs).is_ok());

        let name_needs = needs("get", &parse(&by_name).expect("valid get by name"));
        let denied = granted(&read_transform, "get", &name_needs).expect_err("denied");
        assert_eq!(denied.code, gg_api::codes::API_UNGRANTED);
        assert!(denied.message.contains("read:Name"), "{}", denied.message);
        assert!(granted(&with_name, "get", &name_needs).is_ok());

        let without_name = Grant::parse(["view", "write", "scene"]).expect("a grant");
        for (method, params) in [
            ("pick", json!({"at": [0, 0], "within": "SecretBoss"})),
            ("cast", json!({"exclude": "SecretBoss"})),
            (
                "apply",
                json!({"operations": [{"set": {
                    "id": "SecretBoss", "component": "Transform", "path": "", "value": {}
                }}]}),
            ),
            ("save_prefab", json!({"id": "SecretBoss"})),
        ] {
            let req = Request {
                id: 3,
                method: method.to_owned(),
                params,
                key: None,
                again: false,
            };
            let call_needs = needs(method, &parse(&req).expect("valid call"));
            let denied = granted(&without_name, method, &call_needs).expect_err("denied");
            assert_eq!(denied.code, gg_api::codes::API_UNGRANTED, "{method}");
            assert!(
                denied.message.contains("read:Name"),
                "{method}: {}",
                denied.message
            );
        }
    }

    /// A cast through the view needs `view` alone. A line through the world needs `read` of it all,
    /// because it finds colliders the view doesn't show.
    #[test]
    fn a_cast_of_a_line_needs_read() {
        use serde_json::json;

        let needs_of = |params| {
            let request = Request {
                id: 1,
                method: "cast".to_owned(),
                params,
                key: None,
                again: false,
            };
            needs("cast", &parse(&request).expect("a valid cast"))
        };
        let view = Grant::parse(["view", "read:Transform"]).expect("a grant");
        assert!(granted(&view, "cast", &needs_of(json!({}))).is_ok());
        let line = needs_of(json!({"from": [0, 0], "to": [9, 0]}));
        let denied = granted(&view, "cast", &line).expect_err("denied");
        assert_eq!(denied.code, gg_api::codes::API_UNGRANTED);
        let reads = Grant::parse(["view", "read"]).expect("a grant");
        assert!(granted(&reads, "cast", &line).is_ok());
    }

    fn test_shared() -> Shared {
        use std::sync::atomic::AtomicU64;

        Shared {
            frames: AtomicU64::new(0),
            connections: AtomicU64::new(0),
            passed: AtomicU64::new(0),
            waker: Mutex::new(None),
            events: &gg_core::log::EVENTS,
            run: 1,
            debugger: Arc::new(crate::luau::Debugger::default()),
            keyed: Arc::new(Mutex::new(Keyed::default())),
            system: None,
        }
    }

    /// `ping` accepts `null` and `{}` and rejects any unexpected parameters with `api.bad_params`.
    #[test]
    fn ping_rejects_unexpected_params() {
        use serde_json::json;

        assert!(parse_own("ping", &Value::Null).is_ok());
        assert!(parse_own("ping", &json!({})).is_ok());
        for bad in [json!({"extra": 1}), json!([]), json!("now"), json!(42)] {
            let failure = parse_own("ping", &bad).err().expect("rejected");
            assert_eq!(failure.code, gg_api::codes::API_BAD_PARAMS, "{bad}");
            assert!(
                failure.message.contains("takes nothing"),
                "{}",
                failure.message
            );
        }
    }

    /// Malformed keyed `OWN` requests fail parameter validation before [`Keyed::take`], so they
    /// never pollute [`Keyed`] or evict existing kept answers.
    #[test]
    fn bad_keyed_own_params_do_not_pollute_or_evict_kept_keys() {
        use serde_json::json;

        let shared = test_shared();
        let (to_main, _from_peer) = mpsc::channel();
        let (to_writer, answers) = mpsc::channel();
        let in_flight = Arc::new(InFlight::default());
        let grant = Arc::new(Grant::all());

        // Fill `Keyed` to capacity with valid entries.
        for i in 0..gg_api::KEPT_KEYS {
            let reply = Keyed::take(
                &shared.keyed,
                "ping",
                &format!("valid-{i}"),
                &Value::Null,
                &grant,
                false,
                test_reply(i as u64, &to_writer, &in_flight),
            )
            .expect("not kept yet");
            reply.send(Ok(format!(r#"{{"frames":{i}}}"#)));
            let _ = answers.try_recv().expect("answered");
        }

        let mut peer = Peer {
            connection_id: 1,
            prepared: None,
            client: "test".into(),
            grant: Arc::clone(&grant),
            names: true,
            leaving: Leaving {
                connection: 1,
                tells: false,
                to_main: &to_main,
                shared: &shared,
            },
            to_main: &to_main,
            shared: &shared,
        };

        let malformed = [
            ("ping", "bad-ping", json!({"extra": 1})),
            ("logs", "bad-logs", json!({"wait_ms": MOST_WAIT_MS + 1})),
            (
                "system",
                "bad-system",
                json!({"last": gg_api::system::KEPT_READINGS + 1}),
            ),
            (
                "note",
                "bad-note",
                json!({"code": "gg.test", "level": "info", "message": ""}),
            ),
            (
                "debug",
                "bad-debug",
                json!({"breakpoints": {"script": "", "lines": [1]}}),
            ),
        ];

        for (idx, (method, key, params)) in malformed.into_iter().enumerate() {
            let request = Request {
                id: 1000 + idx as u64,
                method: method.to_owned(),
                params,
                key: Some(key.to_owned()),
                again: false,
            };
            assert!(peer.handle(
                request,
                test_reply(1000 + idx as u64, &to_writer, &in_flight)
            ));
            let (line, _) = answers.try_recv().expect("bad_params answer sent");
            assert!(line.contains("api.bad_params"), "{method}: {line}");
        }

        // Cache size is unchanged and the oldest valid entry was NOT evicted.
        {
            let guard = shared.keyed.lock().unwrap();
            assert_eq!(guard.answers.len(), gg_api::KEPT_KEYS);
            assert_eq!(guard.order.len(), gg_api::KEPT_KEYS);
        }
        let replay = Keyed::take(
            &shared.keyed,
            "ping",
            "valid-0",
            &Value::Null,
            &grant,
            true,
            test_reply(2000, &to_writer, &in_flight),
        );
        assert!(replay.is_none(), "oldest valid key still kept");
        let (line, _) = answers.try_recv().expect("cached answer sent");
        assert!(line.contains(r#""frames":0"#), "{line}");
    }

    /// Dropping a [`Flight`] recovers cleanly from a poisoned mutex and saturates at zero instead
    /// of double-panicking.
    #[test]
    fn flight_drop_survives_a_poisoned_mutex() {
        let in_flight = Arc::new(InFlight::default());
        let mut flight = in_flight.take();
        let (landed, landing) = mpsc::channel();
        flight.1 = Some(landed);

        let poison = Arc::clone(&in_flight);
        let joined = thread::spawn(move || {
            let mut guard = poison.count.lock().expect("not poisoned yet");
            *guard = 0;
            panic!("poison in_flight mutex");
        })
        .join();
        assert!(joined.is_err());
        assert!(in_flight.count.is_poisoned());

        drop(flight);
        assert_eq!(
            *in_flight
                .count
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            0
        );
        assert_eq!(landing.try_recv(), Ok(()));
    }
}
