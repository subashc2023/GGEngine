//! A client of a server that owns the world (`--connect`;
//! [Networking](../../../../ARCHITECTURE.md#networking)).
//!
//! It uses the lines and packets [`server`](super::server) has. It starts from the server's world,
//! as far ahead as the round trip plus [`LEAD`]. It runs its ticks only on its own inputs, and
//! sends them for the server to apply at the same ticks. So it predicts its own player exactly, and
//! the others as going on like their last commands had them.
//!
//! Each state that comes is the world after a server tick. The client reads it into a world of its
//! own (the client's types and assets), on a thread of its own, `gg-net-read`. So a state's load
//! holds a frame at most [`READ_WAIT`], though its decoding runs on the main thread. It compares
//! that world's hash and sent resources with the world after that tick as predicted.
//! Where they differ, the client takes its world back to the server's and runs the ticks after
//! again. Its inputs the server hasn't applied apply in those ticks. Inputs whose ticks have gone
//! apply at the first tick, like the server would apply them.
//!
//! Its ticks run a little faster or slower than real time, so its inputs come [`LEAD`] ticks before
//! the server runs theirs. Where they come more than [`LATE`] ticks late, it catches up at once.
//! Its frames draw the other players' entities ([`Owner`]) like the latest states have them,
//! [`INTERPOLATION`] ticks behind.
//!
//! A client's ticks allocate for inputs' text, packets, world hashes and resources that need their
//! text to compare. The states it takes allocate for their text and the other players' transforms.

use std::collections::{BTreeMap, VecDeque};
use std::io::ErrorKind;
use std::mem;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use gg_core::{Error, Result};
use tracing::{debug, error, info, trace, warn};

use super::handshake::{Hangup, Warnings};
use super::link::Reads;
use super::server::{KEPT, PART, PROTOCOL};
use super::states::rebuild;
use super::{
    Clock, Code, Handshaken, Inputs, Link, Looking, MAX_PACKET_TEXT, MAX_STATE, MAX_WORLD,
    MOST_PACE, Merged, PACE, Played, Queued, REFUSED, Stalls, Turn, connect, hello, tick_of,
    unpack_world, write_inputs,
};
use crate::args::{Conditions, Endpoint};
use crate::codes;
use crate::ecs::{Budget, WorldHash};
use crate::layer::Commands;
use crate::recording::text;
use crate::{Entity, EntityId, Owner, Tick, Transform, World, interpolation};
use gg_world::WorldInternal;

/// How many ticks before the server runs their tick the client's inputs aim to come: 31.25 ms.
///
/// So an input lost (the next packet carries it again) or held by jitter still comes in time.
pub(super) const LEAD: u64 = 2;

/// How many ticks late the client's inputs may come, as a state says, before it catches up at once.
///
/// Below this, it catches up at its pace. The bound is past the two or three ticks late a jittery
/// link has them. It is short of the second or so behind that a client joining over a slow link
/// starts. The world's age and loading aren't counted where it starts.
pub(super) const LATE: i64 = 4;

/// The most ticks a catching-up frame runs past those its time owes.
///
/// So its frames run fewer than the stepper's most at 30 frames a second. It catches up from a
/// second behind in 16 frames.
const CATCH_UP: u64 = 4;

/// The most ticks a client runs past the latest state it has: half a second's. Then it waits for
/// the next state.
///
/// A state read more than this many ticks before the next tick corrects nothing (`net.late_state`),
/// so a correction runs at most this many ticks again. The latest state read after it corrects
/// instead.
const WINDOW: u64 = 32;

/// The longest round trip from hello to world counted toward what ticks the server can have run:
/// 5 s.
///
/// A server that keeps the link alive before sending its world could otherwise raise `trip`
/// without bound, letting its later states name ticks far in the future.
const MAX_TRIP: Duration = Duration::from_secs(5);

/// The most unapplied ticks of its own inputs a client keeps: 5 s of ticks.
///
/// A server that stalls `next`, jumps far ahead without advancing it, or sends states the client
/// can't read could otherwise grow `ours` without bound and have each tick flood UDP packets.
/// Past this, the client loses the server and reconnects.
const MAX_OURS: usize = 320;

/// How long the frame that starts a state's read waits for it: 4 ms, a quarter of a tick.
///
/// So a small state's correction comes in that frame, as if read on the main thread. A larger
/// state's comes in a later frame, which doesn't wait.
const READ_WAIT: Duration = Duration::from_millis(4);

/// How many ticks behind the latest state the frames draw the other players' entities: 78.125 ms.
///
/// States come two ticks apart. So past a state lost or held by jitter, the frames draw toward the
/// one after.
const INTERPOLATION: f64 = 5.0;

/// How many of the latest states' transforms of the other players' entities the client keeps.
const SAMPLES: usize = 16;

/// How many of the latest states still coming the client gathers the parts of at once.
const GATHERED: usize = 4;

/// Bounds on post-join asset name lines (`n`) a client accepts from its server over one link.
#[cfg(feature = "dev")]
pub(super) const MAX_CLIENT_NAMES: usize = 4096;
#[cfg(feature = "dev")]
pub(super) const MAX_CLIENT_NAME_BYTES: usize = 1 << 20;

pub(crate) struct Client {
    /// Where the server is, and the session's code. The client connects by them again each time
    /// the link is lost.
    endpoint: Endpoint,
    code: Code,
    connecting: Option<Receiver<Handshaken>>,
    looking: Looking,
    pub(super) app: &'static str,
    /// The run's [build name](super::Build::name) and layers' names (bottom up). The server's must
    /// match.
    build: String,
    layers: String,
    /// The mods' data as the hello names it ([`Session::name_data`](super::Session::name_data)).
    pub(super) data: String,
    /// What `--link` has the link do, and the state of the random numbers it draws.
    pub(super) conditions: Option<Conditions>,
    pub(super) random: u64,
    pub(super) time: Clock,
    pub(super) link: Option<Link>,
    /// What shuts the link's connection ([`Hangup`]). It drops after `link`, so the link's threads
    /// end whatever the server does.
    hangup: Option<Hangup>,
    /// When the hello went, kept until the server's world came. Then the round trip, and when the
    /// world came.
    hello: Option<Instant>,
    trip: Duration,
    pub(super) came: Instant,
    /// The server's world as it comes: its tick, its text's bytes, and its packed lines so far.
    coming: Option<(u64, usize, String)>,
    pub(super) player: Option<u8>,
    /// The tick the server's world was at as it came.
    since: u64,
    /// The client's inputs by tick, kept until the server has applied them.
    ///
    /// `edits` holds the layers whose queues edit. Only the server applies their commands, because
    /// a tick run again would apply them again. `tagged` is the next tick of the client's inputs.
    ours: BTreeMap<u64, Inputs>,
    edits: Vec<usize>,
    tagged: u64,
    /// The first tick of the client's inputs that the world as it stands doesn't hold.
    local: u64,
    /// The whole text of each of the latest [`KEPT`] states, by tick. A new state is against one of
    /// them.
    ///
    /// Their bytes together stay within `most_kept`: the oldest go first, but never the latest. The
    /// reading thread shares the text it reads.
    texts: BTreeMap<u64, Arc<String>>,
    /// The most bytes of each stage [`MAX_STATE`] bounds, such as `parts` together and `texts`
    /// together: [`MAX_STATE`] but in tests.
    most_kept: usize,
    /// The parts of at most [`GATHERED`] states still coming, by tick.
    ///
    /// `whole` is the newest state whose parts all came this turn, read as the turn ends
    /// ([`read_whole`](Self::read_whole)). `dropped` is the latest state dropped before its parts
    /// gathered. Its other parts are dropped unsaid.
    parts: BTreeMap<u64, Parts>,
    whole: Option<(Header, Vec<u8>)>,
    dropped: Option<u64>,
    /// The bucket the client's `net.bad_state` warnings log by
    /// ([`WARNINGS`](super::handshake::WARNINGS)). So the states it drops warn at a bounded rate,
    /// however many a server sends.
    bad_states: Warnings,
    /// The latest state whole, until it's taken between ticks.
    state: Option<Header>,
    /// The server's world, as the latest state read has it. It's with the reading thread while a
    /// read is in flight.
    world: Option<World>,
    /// The thread that reads states, the read in flight, how many reads have started, and how long
    /// the frame that starts one waits for it ([`READ_WAIT`]).
    reader: Reader,
    reading: Option<Reading>,
    reads: u64,
    pub(super) wait: Duration,
    /// What the next read waits on before it starts, so a test sees it in flight.
    #[cfg(test)]
    gate: Option<Receiver<()>>,
    /// The client's predictions after each tick run past the latest state taken.
    hashes: BTreeMap<u64, Prediction>,
    /// What each tick's runs played, past the latest state taken.
    pub(super) played: BTreeMap<u64, Played>,
    /// The latest tick passed by an in-time server state.
    confirmed: Option<u64>,
    /// Asset names the server added after the join, kept until taken into `Context::name_also`.
    #[cfg(feature = "dev")]
    names: Vec<(Arc<str>, Arc<str>)>,
    /// Cumulative asset name lines and text bytes taken over this link, bounded by
    /// [`MAX_CLIENT_NAMES`] and [`MAX_CLIENT_NAME_BYTES`].
    #[cfg(feature = "dev")]
    names_count: usize,
    #[cfg(feature = "dev")]
    names_bytes: usize,
    /// How many ticks before the server ran their tick the client's inputs came, on average.
    ///
    /// - `behind`: how many ticks the client still owes, catching up.
    /// - `caught`: the tick of its inputs the server applies once it's there. It's set once the
    ///   client has started catching up, or its world has gone on from a state past its own ticks.
    ///   The states until then say what came before.
    pub(super) lead: f64,
    behind: u64,
    caught: Option<u64>,
    /// The transforms of the other players' entities in each of the latest states, oldest first.
    ///
    /// `arrived` is when the latest came. `clock` is where among the server's ticks the frames draw
    /// the transforms. `drawn` is what the last frame drew.
    samples: VecDeque<Sample>,
    arrived: Option<Instant>,
    clock: Option<f64>,
    drawn: Vec<(EntityId, Transform)>,
    /// Corrections of its world, ticks run again, the most at once, and states taken.
    ///
    /// Stalls past its window are counted in [`Stalls`].
    pub(super) corrected: [u64; 4],
    stalls: Stalls,
    /// Whether the latest state's world, read from its text, didn't hash as the server's did.
    desynced: bool,
    /// Whether the latest state taken couldn't be read, so a run of such states warns once.
    unread: bool,
    /// Whether the latest state read came too late to correct to, so a run of such reads warns
    /// once.
    late: bool,
    sent: Option<Instant>,
    buffer: Vec<u8>,
}

/// A state's line ([`server`](super::server)).
#[derive(Clone, Copy)]
struct Header {
    tick: u64,
    base: Option<u64>,
    next: u64,
    lead: i64,
    hash: WorldHash,
    part: usize,
    parts: usize,
    size: usize,
}

/// The parts of a state that have come, by number, how many parts it has, and their bytes together.
///
/// Parts are kept as they come. Packets are sealed, so only the server can send a state. A server
/// is a stranger, so a state's line holds no memory except what came, within [`MAX_STATE`].
struct Parts {
    of: usize,
    come: BTreeMap<usize, Vec<u8>>,
    bytes: usize,
}

/// The transforms of the other players' entities in a state, by ID, and the tick it's after.
struct Sample {
    tick: u64,
    transforms: Vec<(EntityId, Transform)>,
}

/// The thread that reads the server's states into the client's copy of its world, `gg-net-read`.
///
/// The copy goes to the thread with each state, and comes back with the read. The thread ends once
/// the `Reader` is dropped and it has finished its read.
struct Reader {
    jobs: Sender<Job>,
    done: Receiver<Done>,
}

/// A state to read: the copy to read it into, its text, its load's budget, and which read it is.
struct Job {
    copy: World,
    text: Arc<String>,
    budget: Budget,
    read: u64,
    /// What the read waits on before it starts ([`Client::gate`]).
    #[cfg(test)]
    gate: Option<Receiver<()>>,
}

/// The wire hash omits saved resources such as time scale and held actions. Compare them
/// separately on the client, keeping only their digest per tick. A failed save forces correction.
struct Prediction {
    world: WorldHash,
    resources: Option<u64>,
}

impl Prediction {
    fn of(world: &World) -> Self {
        Self {
            world: world.hash(),
            resources: world.prediction_resources().ok(),
        }
    }
}

/// A read done: the copy, which read it was, and the world's hash, or why it couldn't be read.
struct Done {
    copy: World,
    read: u64,
    hash: Result<Prediction>,
}

/// The read in flight: which it is, its state, and its load's budget.
///
/// Dropped before its read is done, as when the client joins anew, it aborts the read. The load
/// then stops within a row, and the thread drops its copy.
struct Reading {
    read: u64,
    state: Header,
    budget: Budget,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.budget.abort();
    }
}

impl Reader {
    /// Starts the thread.
    ///
    /// Fails with `net.start` if the thread can't start.
    fn start() -> Result<Self> {
        let (jobs, taken) = mpsc::channel::<Job>();
        let (gave, done) = mpsc::channel();
        thread::Builder::new()
            .name("gg-net-read".to_owned())
            .spawn(move || {
                for job in taken {
                    #[cfg(test)]
                    if let Some(gate) = &job.gate {
                        // Opened by a message, or by its sender dropped.
                        let _ = gate.recv();
                    }
                    let Job {
                        mut copy,
                        text,
                        budget,
                        read,
                        ..
                    } = job;
                    let hash = read_state(&mut copy, &text, &budget);
                    // A read no longer wanted drops its copy here, not on the main thread.
                    if budget.aborted() {
                        continue;
                    }
                    if gave.send(Done { copy, read, hash }).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| {
                let message = "can't start the thread that reads the server's states";
                Error::new(codes::NET_START, message).with_source(error)
            })?;
        Ok(Self { jobs, done })
    }
}

/// Reads the server's world after a tick from its state's `text` into `copy`, within `budget`, and
/// returns the world's hash.
///
/// It runs on the reading thread. So what a state's world needs before it's compared and taken
/// belongs here.
///
/// Fails like [`World::load_whole_keeping_vacant_within`], changing nothing.
fn read_state(copy: &mut World, text: &str, budget: &Budget) -> Result<Prediction> {
    let _zone = gg_core::zone!();
    copy.load_whole_keeping_vacant_within((1..).zip(text.lines()), true, budget)?;
    // Keeps the navmesh up to date in the copy, because no state holds it. So the copy holds the
    // resources the client's world does. A world taken back to the copy copies them all, and a
    // dropped navmesh would be baked again at the next tick.
    crate::navigation::refresh(copy);
    Ok(Prediction::of(copy))
}

impl Client {
    /// A client of the server `endpoint` finds.
    ///
    /// It is for app `app`, [build](super::Build::name) `build` and `layers` (bottom up). It tries
    /// to connect in the background until it does.
    ///
    /// Fails with `net.start` if the thread that reads its states can't start.
    pub(crate) fn start(
        endpoint: &Endpoint,
        code: Code,
        app: &'static str,
        build: &str,
        layers: &[&str],
    ) -> Result<Self> {
        let time = Clock::default();
        let came = time.now();
        Ok(Self {
            endpoint: endpoint.clone(),
            code,
            connecting: None,
            looking: Looking::default(),
            app,
            build: build.to_owned(),
            layers: layers.join(" "),
            data: "-".to_owned(),
            conditions: None,
            random: 0,
            time,
            link: None,
            hangup: None,
            hello: None,
            trip: Duration::ZERO,
            came,
            coming: None,
            player: None,
            since: 0,
            ours: BTreeMap::new(),
            edits: Vec::new(),
            tagged: 0,
            local: 0,
            texts: BTreeMap::new(),
            most_kept: MAX_STATE,
            parts: BTreeMap::new(),
            whole: None,
            dropped: None,
            bad_states: Warnings::default(),
            state: None,
            world: Some(World::default()),
            reader: Reader::start()?,
            reading: None,
            reads: 0,
            wait: READ_WAIT,
            #[cfg(test)]
            gate: None,
            hashes: BTreeMap::new(),
            played: BTreeMap::new(),
            confirmed: None,
            #[cfg(feature = "dev")]
            names: Vec::new(),
            #[cfg(feature = "dev")]
            names_count: 0,
            #[cfg(feature = "dev")]
            names_bytes: 0,
            lead: LEAD as f64,
            behind: 0,
            caught: None,
            samples: VecDeque::new(),
            arrived: None,
            clock: None,
            drawn: Vec::new(),
            corrected: [0; 4],
            stalls: Stalls::default(),
            desynced: false,
            unread: false,
            late: false,
            sent: None,
            buffer: vec![0; 1 << 16],
        })
    }

    fn joined(&self) -> bool {
        self.link.as_ref().is_some_and(|link| link.joined) && self.coming.is_none()
    }

    /// Whether tick `tick` can run.
    ///
    /// It can if the client has joined, and the tick is within [`WINDOW`] of the latest state it
    /// has, or of the server's world.
    pub(crate) fn ready(&self, tick: u64) -> bool {
        let latest = self
            .texts
            .last_key_value()
            .map_or(self.since, |(&tick, _)| tick + 1);
        self.joined() && tick < latest + WINDOW
    }

    /// Notes that a tick waited because it isn't [`ready`](Self::ready).
    ///
    /// Once joined, a wait past its window starts a stall, unless one has started. The next tick
    /// that runs ends the stall.
    pub(crate) fn waited(&mut self) {
        if self.joined() {
            self.stalls.waited(self.time.now());
        }
    }

    /// Runs the client's turn between ticks, as a frame starts.
    ///
    /// - Connects if it hasn't, saying hello.
    /// - Takes the lines and packets come since the last turn (`--link` holds them until due).
    ///   Gathers each state's parts, and reads the newest state that came whole.
    /// - Returns the server's world once it has come whole.
    /// - Sends its packets again a tick's time after it last did.
    /// - Logs the server lost or refusing.
    pub(crate) fn turn(&mut self) -> Turn {
        let now = self.time.now();
        self.find(now);
        let (lines, packets, lost) = match &mut self.link {
            Some(link) => link.take(&mut self.buffer, self.conditions, &mut self.random, now),
            None => return Turn::None,
        };
        let mut turn = Turn::None;
        for line in lines {
            if let Some(world) = self.read(&line, now) {
                turn = Turn::Restore(world);
            }
            if self.link.is_none() {
                return Turn::None;
            }
        }
        for packet in packets {
            if !self.joined() {
                break;
            }
            if self.read_packet(&packet, now).is_none() {
                self.lose("the server sent a packet that isn't one");
            }
        }
        self.read_whole(now);
        if let Some(why) = lost
            && self.link.is_some()
        {
            self.lose(&why);
        }
        if self
            .sent
            .is_some_and(|sent| now.saturating_duration_since(sent) >= Tick::DT)
        {
            self.send_packets();
        }
        turn
    }

    /// Without a link, connects in the background and says hello.
    ///
    /// Logs a handshake that didn't hold as refused, and tries again after [`REFUSED`]. Makes the
    /// link with its [`Hangup`], or logs `net.link` and connects again, such as with no
    /// descriptors left.
    fn find(&mut self, now: Instant) {
        if self.link.is_some() {
            return;
        }
        let (endpoint, code, looking) = (&self.endpoint, self.code, &self.looking);
        let made = (self.connecting).get_or_insert_with(|| {
            connect(
                endpoint.clone(),
                "the server",
                Duration::ZERO,
                code,
                looking,
            )
        });
        let Ok(handshaken) = made.try_recv() else {
            return;
        };
        self.connecting = None;
        let shaken = match handshaken {
            Ok(shaken) => shaken,
            Err(why) => {
                let again = REFUSED.as_secs();
                if why.kind() == ErrorKind::PermissionDenied {
                    error!(
                        code = codes::NET_NOT_HOST.as_str(),
                        "This client refused the run that answered for the server: {why}; it \
                         tries again in {again} s"
                    );
                } else {
                    error!(
                        code = codes::NET_REFUSED.as_str(),
                        "The server refused this client in the handshake: {why}; it tries again \
                         in {again} s"
                    );
                }
                let endpoint = self.endpoint.clone();
                let connecting = connect(endpoint, "the server", REFUSED, self.code, &self.looking);
                self.connecting = Some(connecting);
                return;
            }
        };
        let (build, layers, data) = (&self.build, &self.layers, &self.data);
        let hello = |link: &Link| hello(PROTOCOL, self.app, build, layers, data, link.port());
        let linked = Hangup::of(&shaken.stream).and_then(|hangup| {
            let mut link = Link::new(
                shaken.stream,
                shaken.first,
                shaken.keys,
                false,
                shaken.relayed,
                self.time.clone(),
                Reads::PEER,
                None,
            )?;
            link.send(hello(&link))?;
            Ok((link, hangup))
        });
        match linked {
            Ok((link, hangup)) => {
                match &self.endpoint {
                    Endpoint::Address(address) => {
                        info!(address = %address, "Connected to the server")
                    }
                    Endpoint::Relay(relay) => {
                        info!(relay = %relay, "Connected to the server through its relay");
                    }
                }
                (self.link, self.hangup) = (Some(link), Some(hangup));
                self.hello = Some(now);
            }
            Err(error) => warn!(
                code = codes::NET_LINK.as_str(),
                "Can't reach the server: {error}"
            ),
        }
    }

    /// Takes `line` from the server. Returns its world's tick and text once the last line has come
    /// and it has unpacked.
    pub(super) fn read(&mut self, line: &str, now: Instant) -> Option<(u64, Vec<u8>)> {
        if line == "end"
            && let Some((tick, size, packed)) = self.coming.take()
        {
            return match unpack_world(&packed, size) {
                Ok(text) => Some((tick, text)),
                Err(error) => {
                    self.lose(&format!("the server's world doesn't unpack: {error}"));
                    None
                }
            };
        }
        if let Some((_, _, text)) = &mut self.coming {
            if text.len() + line.len() >= MAX_WORLD {
                self.lose(&format!(
                    "the server's world is more than {MAX_WORLD} bytes"
                ));
                return None;
            }
            text.push_str(line);
            text.push('\n');
            return None;
        }
        let (kind, rest) = line.split_once(' ').unwrap_or((line, ""));
        match kind {
            // The server's writing thread, saying it's there.
            "k" => {}
            "at" => {
                let at = self.link.as_mut().map(|link| link.at(rest));
                if let Some(Err(why)) = at {
                    self.lose(&why);
                }
            }
            "heard" => {
                let echoed = self.link.as_mut().map(|link| link.echoed(rest));
                if let Some(Err(why)) = echoed {
                    self.lose(&why);
                }
            }
            "refused" => {
                let why = super::wire_preview(rest);
                error!(
                    code = codes::NET_REFUSED.as_str(),
                    "The server refused this client: {why}; it tries again in {} s",
                    REFUSED.as_secs()
                );
                self.drop_link();
                let endpoint = self.endpoint.clone();
                let connecting = connect(endpoint, "the server", REFUSED, self.code, &self.looking);
                self.connecting = Some(connecting);
            }
            "world" => {
                let mut words = rest.split(' ');
                let mut number = || words.next().and_then(tick_of);
                let world = (number(), number(), number());
                let size = words.next().and_then(|size| size.parse::<usize>().ok());
                match (world, size.filter(|&size| size < MAX_WORLD)) {
                    ((Some(tick), Some(player), Some(port)), Some(size)) => {
                        let (Ok(player), Ok(port)) = (u8::try_from(player), u16::try_from(port))
                        else {
                            self.lose("the server's world names no player or port");
                            return None;
                        };
                        // A server sends a link one world, after its hello. A client takes no more,
                        // because each can hold its main thread for long.
                        let Some(hello) = self.hello.take() else {
                            self.lose("the server sent a second world");
                            return None;
                        };
                        self.trip = now.saturating_duration_since(hello).min(MAX_TRIP);
                        self.came = now;
                        self.player = Some(player);
                        if let Some(link) = &mut self.link {
                            link.packets_from(port);
                        }
                        self.coming = Some((tick, size, String::new()));
                    }
                    _ => self.lose(&format!(
                        "the server's world names no tick, player, port, or size of its text \
                         below {MAX_WORLD} bytes"
                    )),
                }
            }
            #[cfg(feature = "dev")]
            "n" => {
                let Some((name, path)) = text::read_named(rest) else {
                    let preview = super::wire_preview(line);
                    self.lose(&format!("the server sent a line that isn't one: {preview}"));
                    return None;
                };
                let bytes = name.len().saturating_add(path.len());
                let next_count = self.names_count.saturating_add(1);
                let next_bytes = self.names_bytes.saturating_add(bytes);
                if next_count > MAX_CLIENT_NAMES || next_bytes > MAX_CLIENT_NAME_BYTES {
                    self.lose(&format!(
                        "the server sent more than {MAX_CLIENT_NAMES} asset names or \
                         {MAX_CLIENT_NAME_BYTES} bytes of them"
                    ));
                    return None;
                }
                self.names_count = next_count;
                self.names_bytes = next_bytes;
                self.names.push((name, path));
            }
            _ => {
                let preview = super::wire_preview(line);
                self.lose(&format!("the server sent a line that isn't one: {preview}"));
            }
        }
        None
    }

    /// Takes the asset names the server sent since the last turn (`n` lines), each as `(name,
    /// path)`.
    #[cfg(feature = "dev")]
    pub(crate) fn take_names(&mut self) -> Vec<(Arc<str>, Arc<str>)> {
        mem::take(&mut self.names)
    }

    /// Says the client joined, once the server's world at tick `tick` is `world`, in the client's
    /// place.
    ///
    /// Returns the tick to go on from. It's ahead by the round trip plus [`LEAD`], at most half
    /// [`WINDOW`], so the client's inputs come in time.
    ///
    /// A state's read in flight is dropped, unwaited.
    pub(crate) fn restored(&mut self, tick: u64, world: &World) -> u64 {
        self.reading = None;
        // The client's types and assets, for each state to be read into. A dropped read keeps its
        // copy.
        let copy = self.world.get_or_insert_with(World::default);
        copy.clone_from(world);
        crate::rewind::release(copy);
        self.since = tick;
        self.ours.clear();
        self.texts.clear();
        self.parts.clear();
        (self.whole, self.dropped) = (None, None);
        self.state = None;
        self.hashes.clear();
        self.played.clear();
        self.confirmed = None;
        #[cfg(feature = "dev")]
        {
            self.names.clear();
            self.names_count = 0;
            self.names_bytes = 0;
        }
        self.samples.clear();
        (self.arrived, self.clock) = (None, None);
        (self.lead, self.behind, self.caught) = (LEAD as f64, 0, None);
        let trip = (self.trip.as_secs_f64() / Tick::DT.as_secs_f64()).ceil() as u64;
        let ahead = (trip + LEAD).min(WINDOW / 2);
        (self.local, self.tagged) = (tick, tick + ahead);
        if let Some(link) = &mut self.link {
            link.joined = true;
            if let Err(error) = link.send(format!("joined {tick}\n")) {
                self.lose(&format!("can't tell the server it joined: {error}"));
            }
        }
        info!(tick, player = self.player, ahead, "Joined the server");
        tick + ahead
    }

    /// Empties the queues into the client's inputs for tick `tick`, as the tick starts.
    ///
    /// The queues are each layer's, by index. The inputs are written against `world`. Sends them
    /// with prior unacknowledged inputs over UDP. On the relay stream send each new tick once,
    /// like one too large for a packet.
    pub(crate) fn start_tick<'q>(
        &mut self,
        tick: u64,
        queues: impl Iterator<Item = (usize, &'q mut dyn Commands)>,
        world: &World,
    ) {
        self.stalls.end(self.time.now());
        let mut inputs = Inputs::default();
        self.edits.clear();
        for (layer, queue) in queues {
            if queue.edits() {
                self.edits.push(layer);
            }
            for i in 0..queue.len() {
                let mut value = String::new();
                text::write(&mut value, &queue.value(i), world);
                inputs.commands.push((layer, value));
            }
            queue.clear();
        }
        // At most: each line's tick and layer, and the packet's first line.
        let lines = inputs
            .commands
            .iter()
            .map(|(_, command)| command.len() + 32);
        inputs.streamed = 64 + lines.sum::<usize>() > MAX_PACKET_TEXT
            || self.link.as_ref().is_some_and(Link::streaming);
        if inputs.streamed
            && let Some(link) = &mut self.link
        {
            let mut text = String::new();
            write_inputs(&mut text, tick, &inputs);
            if let Err(error) = link.send(text) {
                self.lose(&format!("can't send to the server: {error}"));
            }
        }
        self.ours.insert(tick, inputs);
        self.tagged = tick + 1;
        if self.ours.len() > MAX_OURS {
            self.lose(&format!(
                "the server hasn't applied {} ticks of inputs, past the {MAX_OURS} a client keeps",
                self.ours.len()
            ));
            return;
        }
        self.send_packets();
    }

    /// What tick `tick` runs on: the client's inputs from the first the world doesn't hold to the
    /// tick's.
    ///
    /// Inputs of queues that edit are left out. So ticks run again after a correction apply the
    /// inputs the server hadn't applied, at the first of those ticks.
    pub(crate) fn inputs(&mut self, tick: u64) -> Merged {
        let mut merged = Merged::default();
        if self.local <= tick {
            for inputs in self.ours.range(self.local..=tick).map(|(_, inputs)| inputs) {
                let theirs = Queued::of(inputs.commands.iter().cloned(), self.player, true);
                let theirs = theirs.filter(|queued| !self.edits.contains(&queued.layer));
                merged.commands.extend(theirs);
            }
            self.local = tick + 1;
        }
        merged
    }

    pub(crate) fn end_tick(&mut self, tick: u64, world: &World) {
        self.hashes.insert(tick, Prediction::of(world));
    }

    /// Takes `packet`, a part of a state, and keeps the state once whole for the turn's end
    /// ([`read_whole`](Self::read_whole)).
    ///
    /// - It takes the part only if the state's tick is later than the latest whole state's, and the
    ///   server can have run it by `now`.
    /// - It drops the state if it can't be one the client takes ([`unfit`](Self::unfit)), and the
    ///   state's parts that follow.
    /// - Past `most_kept` bytes gathered together, the oldest state's parts go first.
    /// - A state past the ticks the server can have run, and an unfit one, warn `net.bad_state`.
    ///   Those warnings, and a state's that doesn't decode, all go through `bad_states`: in a burst
    ///   of up to 10, then once a second ([`WARNINGS`](super::handshake::WARNINGS)). The other
    ///   drops go unsaid.
    ///
    /// `None` for a packet that isn't one.
    fn read_packet(&mut self, packet: &[u8], now: Instant) -> Option<()> {
        let split = packet.iter().position(|&byte| byte == b'\n')?;
        let header = header(std::str::from_utf8(&packet[..split]).ok()?)?;
        let latest = self.texts.last_key_value().map(|(&tick, _)| tick);
        let latest = latest.max(self.whole.as_ref().map(|(whole, _)| whole.tick));
        if header.tick < self.since
            || latest.is_some_and(|latest| header.tick <= latest)
            || self.dropped == Some(header.tick)
        {
            return Some(());
        }
        // The server may have run at full fast-forward since sending its world, even when the
        // client hasn't learned of a scale change yet. Allow clock drift and a window of slack.
        let ran = now.saturating_duration_since(self.came) + self.trip;
        let ran =
            (ran.as_secs_f64() * f64::from(crate::MAX_TIME_SCALE) / Tick::DT.as_secs_f64()) as u64;
        let most = self.since.saturating_add(ran).saturating_add(ran / 256);
        if header.tick > most.saturating_add(WINDOW) {
            if let Some(unlogged) = self.bad_states.log(now) {
                warn!(
                    code = codes::NET_BAD_STATE.as_str(),
                    tick = header.tick,
                    unlogged,
                    "Dropped a state after tick {}, which the server can't have run yet",
                    header.tick
                );
            }
            return Some(());
        }
        let bytes = &packet[split + 1..];
        if let Some(why) = self.unfit(&header, bytes.len()) {
            let tick = header.tick;
            if let Some(unlogged) = self.bad_states.log(now) {
                warn!(
                    code = codes::NET_BAD_STATE.as_str(),
                    tick, unlogged, "Dropped the server's state after tick {tick}: {why}"
                );
            }
            self.dropped = Some(tick);
            self.parts.remove(&tick);
            return Some(());
        }
        let parts = self.parts.entry(header.tick);
        let parts = parts.or_insert_with(|| Parts {
            of: header.parts,
            come: BTreeMap::new(),
            bytes: 0,
        });
        if parts.of != header.parts {
            return None;
        }
        if let Some(again) = parts.come.insert(header.part, bytes.to_vec()) {
            parts.bytes -= again.len();
        }
        parts.bytes += bytes.len();
        if parts.come.len() == parts.of {
            let parts = self.parts.remove(&header.tick)?;
            self.parts = self.parts.split_off(&header.tick);
            self.whole = Some((header, parts.come.into_values().flatten().collect()));
        }
        let gathered = |parts: &BTreeMap<u64, Parts>| -> usize {
            parts.values().map(|parts| parts.bytes).sum()
        };
        while self.parts.len() > GATHERED || gathered(&self.parts) > self.most_kept {
            self.parts.pop_first();
        }
        Some(())
    }

    /// Why the client can't take the state `header` heads, given a part of it of `bytes` bytes.
    ///
    /// That's a part past [`PART`] bytes, a state claiming more than `most_kept` bytes, or one
    /// claiming more parts than its bytes compress into at most. A server never writes the first
    /// or the last.
    fn unfit(&self, header: &Header, bytes: usize) -> Option<String> {
        let (size, most) = (header.size, self.most_kept);
        if bytes > PART {
            return Some(format!(
                "it has a part of {bytes} bytes, past a part's {PART}"
            ));
        }
        if size > most {
            return Some(format!(
                "it claims {size} bytes, past the {most} a client takes"
            ));
        }
        let parts = zstd::compress_bound(size).div_ceil(PART);
        (header.parts > parts).then(|| {
            format!(
                "it claims {} parts, past the {parts} its {size} bytes compress into at most",
                header.parts
            )
        })
    }

    /// Reads the newest state that came whole this turn ([`decode`](Self::decode)).
    ///
    /// The states that came whole before it in the turn are dropped unread. So a turn decompresses
    /// and rebuilds at most one state, however many come.
    fn read_whole(&mut self, now: Instant) {
        if let Some((header, bytes)) = self.whole.take() {
            self.decode(header, bytes, now);
        }
    }

    /// Reads the bytes of the state `header` heads, come whole at `now`.
    ///
    /// The bytes are the text of the world after its tick, against the state it names. The text,
    /// at most `most_kept` bytes as its line claims ([`unfit`](Self::unfit)), is [rebuilt](rebuild)
    /// whole within as many, and kept as the latest whole state.
    fn decode(&mut self, header: Header, bytes: Vec<u8>, now: Instant) {
        let tick = header.tick;
        let base = match header.base {
            Some(base) => {
                let Some(base) = self.texts.get(&base) else {
                    debug!(
                        tick,
                        base, "Dropped a state against one the client let go of"
                    );
                    return;
                };
                Some(base.as_str())
            }
            None => None,
        };
        let text = decompress(&bytes, base.map(str::as_bytes), header.size)
            .map_err(|error| error.to_string())
            .and_then(|text| String::from_utf8(text).map_err(|error| error.to_string()))
            .and_then(|text| rebuild(base.unwrap_or(""), &text, self.most_kept));
        match text {
            Ok(text) => {
                self.texts.insert(tick, Arc::new(text));
                // `tick` is the latest, so it's last and never let go.
                let mut kept: usize = self.texts.values().map(|text| text.len()).sum();
                while self.texts.len() > KEPT || (kept > self.most_kept && self.texts.len() > 1) {
                    let (_, oldest) = self.texts.pop_first().expect("more than one text");
                    kept -= oldest.len();
                }
                self.state = Some(header);
                self.arrived = Some(now);
                self.corrected[3] += 1;
            }
            Err(error) => {
                if let Some(unlogged) = self.bad_states.log(now) {
                    warn!(
                        code = codes::NET_BAD_STATE.as_str(),
                        tick, unlogged, "The server's state after tick {tick} isn't one: {error}"
                    );
                }
            }
        }
    }

    /// Takes the latest whole state between ticks. `next` is the next tick to run.
    ///
    /// Without a read in flight, it has the reading thread read the server's world after the
    /// state's tick into the client's copy (of `world`'s assets), within [`Budget::another_run`]
    /// ([`read_state`]). It waits for the read up to its `wait`, and a later turn takes it once
    /// done, unwaited. A state that comes meanwhile waits for the read, and replaces any that
    /// waited before it.
    ///
    /// Once the read is done, it logs `net.desync` if the copy doesn't hash as the server's did.
    /// Such a mismatch means the state's text leaves out what the hash reads. It keeps the other
    /// players' transforms in that state.
    ///
    /// A state that can't be read is dropped. The first of a run of them warns, with the load's
    /// code.
    ///
    /// A state read more than [`WINDOW`] ticks before `next` is late. It corrects nothing, and its
    /// lead, of old timing, starts no catch-up. The first of a run of them warns
    /// `net.late_state`.
    ///
    /// Returns the tick after the state's, unless the prediction after the state's tick hashes as
    /// the server's, or the state is late. At the returned tick, the client's world is taken back
    /// to the server's ([`start_of`](Self::start_of)), and the ticks to `next` run again.
    pub(crate) fn settle(&mut self, next: u64, world: &World) -> Option<u64> {
        let wait = match self.reading {
            Some(_) => Duration::ZERO,
            None => {
                self.start_read(world)?;
                self.wait
            }
        };
        let (state, hash) = self.finished(wait)?;
        let tick = state.tick;
        let observed = match hash {
            Ok(hash) => hash,
            Err(error) => {
                if !mem::replace(&mut self.unread, true) {
                    gg_core::log_warn!(
                        error,
                        tick,
                        "Can't read the server's world after tick {tick}, which the client \
                         doesn't correct to, nor to those after until one reads: {error:#}"
                    );
                }
                return None;
            }
        };
        self.unread = false;
        if tick.saturating_sub(state.next) >= MAX_OURS as u64 {
            self.lose(&format!(
                "the server's state after tick {tick} leaves {} ticks of inputs unapplied, past \
                 the {MAX_OURS} a client keeps",
                tick - state.next
            ));
            return None;
        }
        // A read that took long would run too many ticks again, and its lead is of old timing.
        let late = tick.saturating_add(WINDOW) < next;
        if !late {
            self.late = false;
        } else if !mem::replace(&mut self.late, true) {
            warn!(
                code = codes::NET_LATE_STATE.as_str(),
                tick,
                next,
                "The server's state after tick {tick} was read {} ticks behind the client, past \
                 the {WINDOW} it corrects within: the client doesn't correct to it, nor to those \
                 after until one reads in time",
                next - tick
            );
        }
        let hash = observed.world;
        if hash == state.hash {
            self.desynced = false;
        } else if !mem::replace(&mut self.desynced, true) {
            error!(
                code = codes::NET_DESYNC.as_str(),
                tick,
                "The server's world after tick {tick}, read from its text, hashes {hash}, and the \
                 server's {}: its text leaves out what its hash reads",
                state.hash
            );
        }
        self.sample(tick);
        self.ours = self.ours.split_off(&state.next);
        if tick < next {
            if !late {
                self.follow_lead(&state);
            }
        } else {
            // The client fell behind: its world goes on from the state's, past its own ticks.
            // Those ticks' inputs go out empty, because the server ran them without any of the
            // client's. So the server doesn't wait for them, since it applies a client's inputs in
            // order. The ticks owed, catching up, are fewer by those gone past. The states until
            // the server applies the client's inputs from there say what came before.
            // `follow_lead` passes them over, unless a catch-up or a jump before already has them.
            for skipped in next.max(state.next)..=tick {
                self.ours.entry(skipped).or_default();
            }
            self.tagged = self.tagged.max(tick.saturating_add(1));
            let skipped = tick.saturating_sub(next).saturating_add(1);
            self.behind = self.behind.saturating_sub(skipped);
            self.caught.get_or_insert(tick.saturating_add(1));
        }
        if self.ours.len() > MAX_OURS {
            self.lose(&format!(
                "the server hasn't applied {} ticks of inputs, past the {MAX_OURS} a client keeps",
                self.ours.len()
            ));
            return None;
        }
        self.played = self.played.split_off(&(tick + 1));
        // The server's hash is authoritative. Its text may omit a component the copy lacks.
        let predicted = self.hashes.get(&tick).is_some_and(|ours| {
            ours.world == state.hash
                && ours.resources.is_some()
                && ours.resources == observed.resources
        });
        self.hashes = self.hashes.split_off(&(tick + 1));
        if !late {
            self.confirmed = Some(self.confirmed.map_or(tick, |was| was.max(tick)));
        }
        if late || (predicted && tick < next) {
            return None;
        }
        self.local = state.next;
        Some(tick + 1)
    }

    /// Whether an in-time server state has passed tick `tick`.
    pub(crate) fn settled(&self, tick: u64) -> bool {
        self.confirmed.is_some_and(|confirmed| tick <= confirmed)
    }

    /// Has the reading thread read the latest whole state into the copy, taking the state.
    ///
    /// `None` without a state whole, or a read in flight.
    fn start_read(&mut self, world: &World) -> Option<()> {
        if self.reading.is_some() {
            return None;
        }
        let state = self.state.take()?;
        let text = Arc::clone(self.texts.get(&state.tick)?);
        let mut copy = self
            .world
            .take()
            .expect("the copy is home without a read in flight");
        // The client's layers have added assets since, and the text may name them.
        copy.share_assets(world.shared_assets());
        self.reads += 1;
        let budget = Budget::another_run();
        let job = Job {
            copy,
            text,
            budget: budget.clone(),
            read: self.reads,
            #[cfg(test)]
            gate: self.gate.take(),
        };
        let sent = self.reader.jobs.send(job);
        sent.expect("the reading thread runs while the client does");
        self.reading = Some(Reading {
            read: self.reads,
            state,
            budget,
        });
        Some(())
    }

    /// The state read in flight was of, and its world's hash, once read, waiting up to `wait`.
    ///
    /// The copy is home again then. Reads dropped before come back first, if their thread didn't
    /// drop them, and are dropped.
    ///
    /// # Panics
    ///
    /// If the reading thread has panicked, like reading a state would have on the main thread.
    fn finished(&mut self, wait: Duration) -> Option<(Header, Result<Prediction>)> {
        let read = self.reading.as_ref()?.read;
        let until = Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let done = match self.reader.done.recv_timeout(left) {
                Ok(done) => done,
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("the thread that reads the server's states panicked")
                }
            };
            if done.read == read {
                self.world = Some(done.copy);
                let reading = self.reading.take().expect("a read in flight");
                return Some((reading.state, done.hash));
            }
        }
    }

    /// Folds how early the client's latest inputs came into the average its [pace](Self::pace)
    /// follows.
    ///
    /// `state` says how early, and is a state the client's world doesn't go on from. A client
    /// joining over a slow link starts behind, and one whose frames stopped falls behind. If the
    /// inputs came more than [`LATE`] ticks late, the client at once owes the ticks that would have
    /// them come [`LEAD`] ticks early. Its frames pay those ticks, predicted. The states after say
    /// what came before, and are passed over. That lasts until the server has applied the
    /// inputs sent once caught up, a round trip or so.
    fn follow_lead(&mut self, state: &Header) {
        if self.caught.is_some_and(|caught| state.next <= caught) {
            return;
        }
        self.caught = None;
        if state.lead >= -LATE {
            self.lead += (state.lead as f64 - self.lead) / 8.0;
            return;
        }
        // At most a window's ticks. A client further behind goes on from the states, like in
        // `settle`.
        let behind = ((LEAD as i64).saturating_sub(state.lead) as u64).min(WINDOW);
        (self.lead, self.behind, self.caught) = (LEAD as f64, behind, Some(self.tagged + behind));
        debug!(
            tick = state.tick,
            behind, "The client's inputs came late; it catches up {behind} ticks"
        );
    }

    /// The server's world as the latest state read has it, which [`settle`](Self::settle) gave a
    /// tick to take back to.
    ///
    /// # Panics
    ///
    /// While a read is in flight, which `settle` gives no tick for.
    pub(crate) fn start_of(&self, _tick: u64) -> &World {
        (self.world.as_ref()).expect("the copy is home once its read is done")
    }

    /// Whether the world holds every command the client's ticks took.
    ///
    /// It doesn't between a correction to a state at or past the client's next tick and that
    /// tick. The state's world lacks the commands the server hadn't applied, and that tick applies
    /// them ([`settle`](Self::settle)).
    pub(crate) fn holds_its_commands(&self) -> bool {
        (self.ours.range(self.local..)).all(|(_, inputs)| inputs.commands.is_empty())
    }

    pub(crate) fn rolled_back(&mut self, from: u64, next: u64) {
        let ticks = next.saturating_sub(from);
        let [corrections, again, most, _] = &mut self.corrected;
        *corrections += 1;
        *again += ticks;
        *most = (*most).max(ticks);
        trace!(tick = from, ticks, "Corrected toward the server");
    }

    /// Keeps the transforms, in the server's world after tick `tick`, of the entities of players
    /// other than the client's ([`Owner`]) and their descendants.
    fn sample(&mut self, tick: u64) {
        let world = (self.world.as_ref()).expect("the copy is home once its read is done");
        let mut theirs: Vec<Entity> = (world.query::<(Entity, &Owner)>())
            .filter(|(_, owner)| Some(owner.player) != self.player)
            .map(|(entity, _)| entity)
            .collect();
        let mut at = 0;
        while let Some(&entity) = theirs.get(at) {
            if let Ok(children) = world.children(entity) {
                let children: Vec<Entity> = children.collect();
                theirs.extend(children);
            }
            at += 1;
        }
        let transforms = theirs
            .into_iter()
            .filter_map(|entity| Some((world.id(entity)?, *world.get::<Transform>(entity)?)));
        let mut transforms: Vec<(EntityId, Transform)> = transforms.collect();
        transforms.sort_unstable_by_key(|&(id, _)| id);
        self.samples.push_back(Sample { tick, transforms });
        while self.samples.len() > SAMPLES {
            self.samples.pop_front();
        }
    }

    /// Where a frame `dt` after the last draws the other players' entities, by ID.
    ///
    /// They draw between the two states about [`INTERPOLATION`] ticks behind the latest. How far on
    /// is the time since the latest came, in the server's ticks. The point is eased from where the
    /// last frame drew, so a state's jitter doesn't show. Past the latest, they draw like the
    /// latest has them. None draw before a state has come.
    pub(crate) fn interpolate(&mut self, dt: Duration) -> &[(EntityId, Transform)] {
        let Self {
            time,
            samples,
            arrived,
            clock,
            drawn,
            ..
        } = self;
        drawn.clear();
        let (Some(latest), Some(arrived)) = (samples.back(), *arrived) else {
            return drawn.as_slice();
        };
        let ticks = |time: Duration| time.as_secs_f64() / Tick::DT.as_secs_f64();
        let since = time.now().saturating_duration_since(arrived);
        let target = latest.tick as f64 + ticks(since) - INTERPOLATION;
        let at = match *clock {
            Some(at) => {
                let on = at + ticks(dt);
                if (target - on).abs() > INTERPOLATION {
                    target
                } else {
                    on + (target - on) / 16.0
                }
            }
            None => target,
        };
        *clock = Some(at);
        let after = samples.partition_point(|sample| sample.tick as f64 <= at);
        let before = after.checked_sub(1).map(|before| &samples[before]);
        match (before, samples.get(after)) {
            (Some(from), Some(to)) => {
                let alpha = ((at - from.tick as f64) / (to.tick - from.tick) as f64) as f32;
                drawn.extend(to.transforms.iter().map(|&(id, transform)| {
                    let was = from.transforms.binary_search_by_key(&id, |&(of, _)| of);
                    let was = was.map(|was| &from.transforms[was].1);
                    (
                        id,
                        was.map_or(transform, |was| {
                            interpolation::between(was, &transform, alpha)
                        }),
                    )
                }));
            }
            (Some(only), None) | (None, Some(only)) => drawn.extend_from_slice(&only.transforms),
            (None, None) => {}
        }
        drawn.as_slice()
    }

    /// The time a frame `dt` after the last owes the client's ticks once joined.
    ///
    /// It's a little more or less as the client's inputs came, on average, later or earlier than
    /// [`LEAD`] ticks before the server's. While the client catches up
    /// ([`follow_lead`](Self::follow_lead)), it adds up to [`CATCH_UP`] ticks of those it owes.
    pub(crate) fn pace(&mut self, dt: Duration) -> Duration {
        if !self.joined() {
            return dt;
        }
        let pace = ((LEAD as f64 - self.lead) * PACE).clamp(-MOST_PACE, MOST_PACE);
        let paid = self.behind.min(CATCH_UP);
        self.behind -= paid;
        dt.mul_f64(1.0 + pace) + Tick::DT * paid as u32
    }

    /// Sends the packets once joined ([`server`](super::server)).
    ///
    /// Each packet names the latest state the client has. It carries the unapplied inputs that
    /// didn't go on the stream, oldest first, as many as fit [`MAX_PACKET_TEXT`]. A tick's inputs
    /// go in one packet.
    fn send_packets(&mut self) {
        let joined = self.joined();
        let Some(link) = self.link.as_mut().filter(|_| joined) else {
            return;
        };
        let latest = self.texts.last_key_value();
        let have = latest.map_or_else(|| "-".to_owned(), |(tick, _)| tick.to_string());
        let first = self
            .ours
            .first_key_value()
            .map_or(self.tagged, |(&tick, _)| tick);
        let header = format!("i {have} {first}\n");
        let (mut packet, mut lines) = (header.clone(), String::new());
        for (&tick, inputs) in self.ours.iter().filter(|(_, inputs)| !inputs.streamed) {
            lines.clear();
            write_inputs(&mut lines, tick, inputs);
            if packet.len() + lines.len() > MAX_PACKET_TEXT && packet.len() > header.len() {
                link.send_packet(packet.as_bytes());
                packet.clone_from(&header);
            }
            packet.push_str(&lines);
        }
        link.send_packet(packet.as_bytes());
        self.sent = Some(self.time.now());
    }

    /// Loses the server for `why`, logging the link ([`Link::ended`]) and ending any stall.
    ///
    /// It shuts the connection once the link has dropped ([`Hangup`]), so the link's threads end
    /// whatever the server does. The world stands still until it has the server's again.
    pub(crate) fn lose(&mut self, why: &str) {
        if self.link.is_some() {
            warn!(code = codes::NET_LOST.as_str(), "Lost the server: {why}");
        }
        self.drop_link();
    }

    /// Lets go of the link, logging its traffic ([`Link::ended`]) and clearing in-flight state.
    fn drop_link(&mut self) {
        if let Some(link) = self.link.take() {
            link.ended("the server", None);
        }
        self.hangup = None;
        self.stalls.end(self.time.now());
        self.coming = None;
        self.hello = None;
        self.ours.clear();
        self.confirmed = None;
        #[cfg(feature = "dev")]
        {
            self.names.clear();
            self.names_count = 0;
            self.names_bytes = 0;
        }
    }

    /// The client's numbers for the Network overlay.
    #[cfg(feature = "dev")]
    pub(super) fn stats(&self) -> super::NetStats {
        let [corrections, ticks, most, _] = self.corrected;
        super::NetStats {
            role: super::NetRole::Client,
            trip: (!self.trip.is_zero()).then_some(self.trip.as_secs_f64()),
            deviation: None,
            delay: None,
            window: 0,
            waits: self.stalls.logged().0,
            rolled: [corrections, ticks, most],
            bytes: self.link.as_ref().map_or([0; 2], Link::bytes),
            links: usize::from(self.link.is_some()),
        }
    }

    /// Logs the client's link and corrections as the run ends.
    ///
    /// Logs its link to the server, if any ([`Link::ended`]). Logs how it was corrected
    /// (`net.corrected`): times, ticks run again, the most at once, states taken, and its
    /// [`Stalls`].
    pub(crate) fn ended(&self) {
        if let Some(link) = &self.link {
            link.ended("the server", None);
        }
        let [corrections, ticks, most, states] = self.corrected;
        let (stalls, stalled_ms, longest_stall_ms) = self.stalls.logged();
        info!(
            code = codes::NET_CORRECTED.as_str(),
            corrections,
            ticks,
            most,
            states,
            stalls,
            stalled_ms,
            longest_stall_ms,
            "Took {states} states, and corrected toward the server's {corrections} times, running \
             {ticks} ticks again, at most {most} at once; past its window, it stalled {stalls} \
             times, for {stalled_ms} ms together, the longest {longest_stall_ms} ms"
        );
    }
}

/// The `size` bytes that zstd-compressed `bytes` decompress to, against the dictionary `base` if
/// given.
///
/// The bytes are read as they decompress, not into `size` bytes held at once. A hostile server may
/// write a state's line as it likes. So the line takes no more memory than its bytes decompress to.
///
/// Fails like zstd does, and for bytes that decompress to more or fewer than `size`.
pub(super) fn decompress(
    bytes: &[u8],
    base: Option<&[u8]>,
    size: usize,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;

    // Room for up to a MiB at once, which a forged line can't exceed. Past it, the text grows as
    // its bytes decompress.
    let mut text = Vec::with_capacity(size.min(1 << 20));
    match base {
        Some(base) => zstd::stream::read::Decoder::with_dictionary(bytes, base)?
            .take(size as u64 + 1)
            .read_to_end(&mut text)?,
        None => zstd::stream::read::Decoder::with_buffer(bytes)?
            .take(size as u64 + 1)
            .read_to_end(&mut text)?,
    };
    if text.len() != size {
        let message = format!("its bytes aren't the {size} its line says");
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            message,
        ));
    }
    Ok(text)
}

/// Reads a state's line ([`server`](super::server)). `None` if it isn't one.
fn header(line: &str) -> Option<Header> {
    let mut words = line.strip_prefix("s ")?.split(' ');
    let tick = words.next()?.parse().ok()?;
    let base = match words.next()? {
        "-" => None,
        base => Some(base.parse().ok()?),
    };
    let (next, lead) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
    let hex = |text: &str| u64::from_str_radix(text, 16).ok();
    let hash = WorldHash {
        content: hex(words.next()?)?,
        layout: hex(words.next()?)?,
    };
    let part = words.next()?.parse().ok()?;
    let parts = words.next()?.parse().ok()?;
    let size = words.next()?.parse().ok()?;
    let fits = part < parts && parts <= MAX_WORLD / PART && size <= MAX_WORLD;
    (words.next().is_none() && fits).then_some(Header {
        tick,
        base,
        next,
        lead,
        hash,
        part,
        parts,
        size,
    })
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Vec3};

    use super::super::{BUILD, TESTED};
    use super::*;
    use crate::testing::at;

    /// A client of tests at a server that never answers, its world come at tick 100 at `now`.
    fn tested(now: Instant) -> Client {
        let mut client = Client::start(
            &Endpoint::Address("127.0.0.1:1".to_owned()),
            TESTED.code(),
            "Tested",
            BUILD,
            &[],
        )
        .expect("started");
        (client.since, client.came) = (100, now);
        client
    }

    /// A packet of the part `part` of `parts` of a state after `tick` claiming `size` bytes,
    /// carrying `bytes`.
    fn part(tick: u64, part: usize, parts: usize, size: usize, bytes: &[u8]) -> Vec<u8> {
        let line = format!("s {tick} - 0 0 0 0 {part} {parts} {size}\n");
        [line.as_bytes(), bytes].concat()
    }

    /// The packet of a whole state after `tick` whose text is `text`.
    fn whole(tick: u64, text: &str) -> Vec<u8> {
        let bytes = zstd::bulk::compress(text.as_bytes(), 3).expect("compressed");
        part(tick, 0, 1, text.len(), &bytes)
    }

    /// Takes `packet` as a turn's only packet, reading its state if it came whole.
    fn took(client: &mut Client, packet: &[u8], now: Instant) -> Option<()> {
        let taken = client.read_packet(packet, now);
        client.read_whole(now);
        taken
    }

    /// The bytes the client holds gathered of states still coming.
    fn gathered(client: &Client) -> usize {
        let parts = client.parts.values().flat_map(|parts| parts.come.values());
        parts.map(Vec::len).sum()
    }

    /// A state after a tick the server can't have run yet is dropped, however far on.
    ///
    /// A hostile server may name such a tick. The server's states after it are taken.
    #[test]
    fn a_state_the_server_cant_have_run_yet_is_dropped() {
        let mut client = Client::start(
            &Endpoint::Address("127.0.0.1:1".to_owned()),
            TESTED.code(),
            "Tested",
            BUILD,
            &[],
        )
        .expect("started");
        let now = Instant::now();
        (client.since, client.came) = (100, now);
        let state = |tick: u64| {
            let text = "gg-snapshot 2\n";
            let bytes = zstd::bulk::compress(text.as_bytes(), 3).expect("compressed");
            let line = format!("s {tick} - 0 0 0 0 0 1 {}\n", text.len());
            [line.as_bytes(), &bytes].concat()
        };
        for forged in [100 + 10_000, u64::MAX] {
            assert_eq!(client.read_packet(&state(forged), now), Some(()));
        }
        assert!(client.texts.is_empty());
        assert!(!client.ready(101), "not joined");
        took(&mut client, &state(101), now).expect("a state");
        assert_eq!(client.texts.keys().copied().collect::<Vec<_>>(), [101]);
    }

    #[test]
    fn a_server_can_fast_forward_then_resume_normal_time() {
        let now = Instant::now();
        let mut client = tested(now);
        let mut tick = client.since;
        for (second, rate) in [(1, 2), (2, 4), (3, 1)] {
            tick += 64 * rate;
            let at = now + Duration::from_secs(second);
            took(&mut client, &whole(tick, "gg-snapshot 2\n"), at).expect("a state");
            assert_eq!(
                client.texts.last_key_value().map(|(&tick, _)| tick),
                Some(tick)
            );
        }
    }

    /// A state's line holds the client to no more memory than its packets bring.
    ///
    /// That holds however many parts and bytes the line claims, within what a client takes. Parts
    /// are kept as they come, and bytes are read as they decompress. A state whose bytes come to
    /// more or fewer than its line says is dropped.
    #[test]
    fn a_state_s_line_holds_no_memory_but_what_came() {
        let now = Instant::now();
        let mut client = tested(now);
        let text = "gg-snapshot 2\n";
        let bytes = zstd::bulk::compress(text.as_bytes(), 3).expect("compressed");
        let most = zstd::compress_bound(MAX_STATE).div_ceil(PART);
        took(&mut client, &part(101, 7, most, MAX_STATE, &bytes), now);
        assert_eq!(client.parts[&101].come.len(), 1);
        for size in [MAX_STATE, text.len() + 1, text.len() - 1] {
            took(&mut client, &part(102, 0, 1, size, &bytes), now);
            assert!(client.texts.is_empty(), "{size}");
        }
        took(&mut client, &part(103, 0, 1, text.len(), &bytes), now);
        assert_eq!(client.texts.keys().copied().collect::<Vec<_>>(), [103]);
        let base = Some(text.as_bytes());
        let against = zstd::bulk::Compressor::with_dictionary(3, text.as_bytes())
            .and_then(|mut compressor| compressor.compress(text.as_bytes()))
            .expect("compressed");
        let read = decompress(&against, base, text.len()).expect("decompressed");
        assert_eq!(read, text.as_bytes());
    }

    /// The states kept hold at most `most_kept` bytes together, and a state claiming more is
    /// dropped.
    ///
    /// The oldest go first, but the latest is kept whatever its size.
    #[test]
    fn the_states_kept_hold_a_most_in_bytes_together() {
        let mut client = Client::start(
            &Endpoint::Address("127.0.0.1:1".to_owned()),
            TESTED.code(),
            "Tested",
            BUILD,
            &[],
        )
        .expect("started");
        let now = Instant::now();
        (client.since, client.came) = (100, now);
        let state = |tick: u64, text: &str| {
            let bytes = zstd::bulk::compress(text.as_bytes(), 3).expect("compressed");
            let line = format!("s {tick} - 0 0 0 0 0 1 {}\n", text.len());
            [line.as_bytes(), &bytes].concat()
        };
        let text = "gg-snapshot 2\n";
        client.most_kept = 3 * text.len();
        for tick in 101..106 {
            took(&mut client, &state(tick, text), now);
        }
        assert_eq!(
            client.texts.keys().copied().collect::<Vec<_>>(),
            [103, 104, 105]
        );
        let long = format!("{text}{}", "x".repeat(text.len()));
        took(&mut client, &state(106, &long), now);
        assert_eq!(client.texts.keys().copied().collect::<Vec<_>>(), [105, 106]);
        let past = "x".repeat(3 * text.len() + 1);
        took(&mut client, &state(107, &past), now);
        assert!(!client.texts.contains_key(&107), "past the most");
    }

    /// A state that can't be one the client takes is dropped before its parts gather.
    ///
    /// That's a part past [`PART`] bytes, a state claiming more bytes than the client takes
    /// ([`MAX_STATE`]), and a state claiming more parts than its bytes compress into at most. Each
    /// warns `net.bad_state`, and the dropped state's next part doesn't. A fair state is taken
    /// after.
    #[test]
    fn a_state_past_what_a_client_takes_gathers_nothing() {
        let logged = crate::testing::logged();
        let now = Instant::now();
        let mut client = tested(now);
        assert_eq!(client.most_kept, MAX_STATE);
        client.most_kept = 1 << 16;
        let most = client.most_kept;
        let parts = zstd::compress_bound(most).div_ceil(PART);
        for (packet, what) in [
            (
                part(101, 0, 2, most, &[0; PART + 1]),
                "a part past the most",
            ),
            (part(102, 0, 2, most + 1, &[0; 8]), "a state past the most"),
            (
                part(103, 0, parts + 1, most, &[0; 8]),
                "more parts than it compresses into",
            ),
            (
                part(103, 1, parts + 1, most, &[0; 8]),
                "a dropped state's other part",
            ),
        ] {
            assert_eq!(client.read_packet(&packet, now), Some(()), "{what}");
            assert!(client.parts.is_empty(), "{what}");
        }
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let bad = codes.iter().filter(|&code| code == "net.bad_state");
        assert_eq!(bad.count(), 3, "{codes:?}");
        took(&mut client, &whole(104, "gg-snapshot 2\n"), now);
        assert_eq!(client.texts.keys().copied().collect::<Vec<_>>(), [104]);
    }

    /// The parts gathered of states still coming hold at most `most_kept` bytes together.
    ///
    /// The oldest state's parts go first, so states whose parts never all come hold no more. A fair
    /// state is taken after.
    #[test]
    fn the_parts_gathered_hold_a_most_in_bytes_together() {
        let now = Instant::now();
        let mut client = tested(now);
        client.most_kept = 3 * PART + PART / 2;
        for tick in 101..105 {
            took(&mut client, &part(tick, 0, 2, 2 * PART, &[0; PART]), now);
            assert!(
                gathered(&client) <= client.most_kept,
                "{}",
                gathered(&client)
            );
        }
        let ticks: Vec<u64> = client.parts.keys().copied().collect();
        assert_eq!(ticks, [102, 103, 104]);
        took(&mut client, &whole(105, "gg-snapshot 2\n"), now);
        assert_eq!(client.texts.keys().copied().collect::<Vec<_>>(), [105]);
        assert_eq!(gathered(&client), 0);
    }

    /// Of the states that come whole in a turn, the client reads only the newest.
    ///
    /// Reading a state costs its decompression and its rebuild. So a server can't make one turn
    /// read many.
    #[test]
    fn of_the_states_whole_in_a_turn_only_the_newest_is_read() {
        let now = Instant::now();
        let mut client = tested(now);
        for tick in 101..104 {
            client.read_packet(&whole(tick, "gg-snapshot 2\n"), now);
        }
        client.read_whole(now);
        assert_eq!(client.texts.keys().copied().collect::<Vec<_>>(), [103]);
    }

    /// The states a client drops warn `net.bad_state` at a bounded rate, however a server sends
    /// them.
    ///
    /// A server may send, in every packet, unfit states of two ticks in turn, each dropped anew,
    /// states after ticks it can't have run yet, and whole states that don't open. Their warnings
    /// all come from one bucket.
    #[test]
    fn the_states_a_client_drops_warn_at_a_bounded_rate() {
        use super::super::handshake::WARNING_BURST;

        let logged = crate::testing::logged();
        let now = Instant::now();
        let mut client = tested(now);
        let too_long = |tick| part(tick, 0, 2, MAX_STATE + 1, &[0; 8]);
        for _ in 0..20 {
            for packet in [
                too_long(101),
                too_long(102),
                whole(100 + 10_000, "gg-snapshot 2\n"),
                part(103, 0, 1, 14, b"not zstd's"),
            ] {
                took(&mut client, &packet, now);
            }
        }
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let bad = codes.iter().filter(|&code| code == "net.bad_state").count();
        assert_eq!(bad, WARNING_BURST as usize, "{codes:?}");
        // A second on, the bucket has a warning again.
        let later = now + Duration::from_secs(1);
        took(&mut client, &too_long(104), later);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["net.bad_state"]);
    }

    /// A server the client loses keeps none of the client's threads or sockets, however it
    /// trickles bytes.
    ///
    /// Here a hostile server answers the hello with a line that isn't one, then sends a byte now
    /// and then. The client shuts the connection as it loses the server, so those bytes draw a
    /// reset. It reconnects at once, so each link it kept would add a thread and a socket.
    #[test]
    fn a_lost_server_keeps_none_of_the_client_s_threads() {
        use super::super::tests::{resets, taken, until_closed};

        let _real_time = crate::testing::real_time();
        let (listener, mut client) = connecting();
        let (mut stream, mut sealer) = taken(&listener, || {
            client.turn();
        });
        sealer.write(&mut stream, b"x\n").expect("written");
        until_closed(&stream, || {
            client.turn();
        });
        assert!(client.link.is_none(), "the client kept the server");
        let reset = resets(&stream);
        assert!(reset, "the client kept reading a server it lost");
    }

    /// A listener for a test's own server, and a client of it.
    fn connecting() -> (std::net::TcpListener, Client) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listening");
        let at = listener.local_addr().expect("an address").to_string();
        let client = Client::start(&Endpoint::Address(at), TESTED.code(), "Tested", BUILD, &[]);
        let mut client = client.expect("started");
        // It stands still, so the client loses no server for its silence.
        client.time = Clock::driven();
        (listener, client)
    }

    /// A client that can't make its link's hangup, such as with no descriptors left, takes no
    /// link.
    ///
    /// It drops the connection with `net.link`, and connects again.
    #[test]
    fn a_client_that_can_t_make_a_hangup_takes_no_link() {
        use super::super::tests::{HangupsFail, PATIENCE, taken, until_closed};

        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let (listener, mut client) = connecting();
        let failing = HangupsFail::new();
        let (stream, _) = taken(&listener, || {
            client.turn();
        });
        until_closed(&stream, || {
            client.turn();
        });
        assert!(client.link.is_none(), "taken without a hangup");
        assert!(logged.codes.try_iter().any(|code| code == "net.link"));
        drop(failing);
        let (stream, _) = taken(&listener, || {
            client.turn();
        });
        let start = Instant::now();
        while client.link.is_none() {
            assert!(start.elapsed() < PATIENCE, "never linked");
            client.turn();
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(stream);
    }

    /// A server's `heard` that doesn't name a challenge in 16 hex digits loses the server, saying
    /// why.
    ///
    /// One naming a challenge the client's link never sent proves nothing and is no fault.
    #[test]
    fn a_server_s_bad_heard_loses_it() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let mut client = Client::start(
            &Endpoint::Address("127.0.0.1:1".to_owned()),
            TESTED.code(),
            "Tested",
            BUILD,
            &[],
        )
        .expect("started");
        let [(made, keys), _other] = super::super::secure::linked();
        let link = Link::new(
            made,
            Vec::new(),
            keys,
            false,
            None,
            Clock::default(),
            Reads::PEER,
            None,
        );
        client.link = Some(link.expect("a link"));
        let now = Instant::now();
        client.read("heard 0123456789abcdef", now);
        assert!(client.link.is_some(), "kept");
        client.read("heard 12", now);
        assert!(client.link.is_none(), "lost");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(codes.iter().any(|code| code == "net.lost"), "{codes:?}");
    }

    /// A server sends a link one world. A second loses the server before it unpacks, so a server
    /// can't hold its client with one world after another over a link.
    #[test]
    fn a_server_s_second_world_loses_it() {
        let _real_time = crate::testing::real_time();
        let mut client = Client::start(
            &Endpoint::Address("127.0.0.1:1".to_owned()),
            TESTED.code(),
            "Tested",
            BUILD,
            &[],
        )
        .expect("started");
        let [(made, keys), _other] = super::super::secure::linked();
        let link = Link::new(
            made,
            Vec::new(),
            keys,
            false,
            None,
            Clock::default(),
            Reads::PEER,
            None,
        );
        let now = Instant::now();
        (client.link, client.hello) = (Some(link.expect("a link")), Some(now));
        let packed = super::super::pack_world(b"a world").expect("packed");
        client.read("world 5 1 9 7", now);
        for line in packed.lines() {
            client.read(line, now);
        }
        assert_eq!(client.read("end", now), Some((5, b"a world".to_vec())));
        assert!(client.link.is_some(), "kept");
        client.read("world 6 1 9 7", now);
        assert!(client.link.is_none() && client.coming.is_none(), "lost");
    }

    /// A state rebuilds whole against its base, and is kept for the next.
    ///
    /// A state whose `kept` lines name more than its base holds is `net.bad_state` and dropped.
    #[test]
    fn a_state_rebuilds_against_its_base_or_is_bad() {
        let logged = crate::testing::logged();
        let mut client = Client::start(
            &Endpoint::Address("127.0.0.1:1".to_owned()),
            TESTED.code(),
            "Tested",
            BUILD,
            &[],
        )
        .expect("started");
        let now = Instant::now();
        (client.since, client.came) = (100, now);
        let state = |tick: u64, base: Option<(u64, &str)>, text: &str| {
            let bytes = match base {
                Some((_, base)) => zstd::bulk::Compressor::with_dictionary(3, base.as_bytes())
                    .and_then(|mut compressor| compressor.compress(text.as_bytes())),
                None => zstd::bulk::compress(text.as_bytes(), 3),
            };
            let against = base.map_or_else(|| "-".to_owned(), |(tick, _)| tick.to_string());
            let line = format!("s {tick} {against} 0 0 0 0 0 1 {}\n", text.len());
            [line.as_bytes(), &bytes.expect("compressed")].concat()
        };
        let base = "stream 1\ntable A\nrow 0 1 [Int(1)]\nresource Cells in\n";
        took(&mut client, &state(101, None, base), now);
        let kept = "stream 2\nkept tables 1\nkept resource Cells\n";
        took(&mut client, &state(102, Some((101, base)), kept), now);
        assert_eq!(*client.texts[&102], base.replace("stream 1", "stream 2"));
        for (tick, bad) in [(103, "kept tables 2\n"), (104, "kept resource Audio\n")] {
            took(&mut client, &state(tick, Some((101, base)), bad), now);
            assert!(!client.texts.contains_key(&tick), "{bad}");
        }
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let bad = codes.iter().filter(|&code| code == "net.bad_state");
        assert_eq!(bad.count(), 2, "{codes:?}");
    }

    /// The client draws only remote players and their descendants five ticks behind the latest.
    /// An entity new to the later sample draws at its first position.
    #[test]
    fn the_others_draw_between_the_states_behind_the_latest() {
        let mut world = World::seeded(1);
        world.spawn((Owner { player: 1 }, at(-1.0)));
        let remote = world.spawn((Owner { player: 2 }, at(0.0)));
        let arm = world.spawn(());
        let hand = world.spawn(at(20.0));
        world.set_parent(arm, Some(remote)).expect("arm");
        world.set_parent(hand, Some(arm)).expect("hand");

        let mut client = waiting();
        client.player = Some(1);
        client.time = Clock::driven();
        assert!(client.interpolate(Tick::DT).is_empty());
        let sample = |client: &mut Client, world: &World, tick| {
            client.world = Some(world.clone());
            client.sample(tick);
        };
        sample(&mut client, &world, 10);
        let newcomer = world.spawn((Owner { player: 3 }, at(7.0)));
        world.insert(remote, at(2.0)).expect("player");
        world.insert(hand, at(16.0)).expect("hand");
        sample(&mut client, &world, 12);
        world.insert(remote, at(6.0)).expect("player");
        world.insert(hand, at(8.0)).expect("hand");
        world.insert(newcomer, at(11.0)).expect("newcomer");
        sample(&mut client, &world, 16);
        client.arrived = Some(client.time.now());

        let [a, b, c] = [remote, hand, newcomer].map(|entity| world.id(entity).expect("alive"));
        let drawn = |player, hand, new| {
            let mut expected = [(a, at(player)), (b, at(hand)), (c, at(new))];
            expected.sort_unstable_by_key(|&(id, _)| id);
            expected
        };
        // Tick 11, then half a tick on.
        assert_eq!(client.interpolate(Tick::DT), drawn(1.0, 18.0, 7.0));
        let half = Tick::DT / 2;
        client.time.advance(half);
        assert_eq!(client.interpolate(half), drawn(1.5, 17.0, 7.0));
        // Ease a tick of jitter by a sixteenth. Past the latest, hold its positions.
        client.time.advance(Tick::DT);
        assert_eq!(
            client.interpolate(Duration::ZERO),
            drawn(1.5625, 16.875, 7.0)
        );
        client.time.advance(Tick::DT * 10);
        assert_eq!(client.interpolate(Tick::DT), drawn(6.0, 8.0, 11.0));
        client.restored(16, &world);
        assert!(client.interpolate(Tick::DT).is_empty());
    }

    /// A correction takes the client's world back to the server's latest state, keeping the
    /// navmesh.
    ///
    /// No state holds the navmesh, so the copy keeps its own up to date. No tick after bakes it
    /// again.
    #[test]
    fn a_correction_keeps_the_navmesh() {
        use crate::navigation::navmesh_of;
        use crate::{BodyType, BoxCollider3D, NavMeshVolume, RigidBody3D, step_navigation};

        let mut server = World::seeded(3);
        let floor = Transform {
            translation: DVec3::new(0.0, -0.5, 0.0),
            scale: Vec3::new(10.0, 1.0, 10.0),
            ..Transform::IDENTITY
        };
        let fixed = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        server.spawn((floor, fixed, BoxCollider3D::default()));
        let volume = NavMeshVolume {
            size: Vec3::new(12.0, 4.0, 12.0),
            ..NavMeshVolume::default()
        };
        server.spawn((Transform::IDENTITY, volume));
        step_navigation(&mut server);
        let mut text = String::new();
        server.save_whole(&mut text).expect("saved");
        let mut ours = World::seeded(4);
        for registered in [
            ours.register::<Transform>(),
            ours.register::<RigidBody3D>(),
            ours.register::<BoxCollider3D>(),
            ours.register::<NavMeshVolume>(),
        ] {
            registered.expect("registered");
        }
        ours.load_whole((1..).zip(text.lines()), true)
            .expect("loaded");
        let mut client = waiting();
        client.restored(0, &ours);
        step_navigation(&mut ours);
        given(&mut client, 1, &text, server.hash());
        let from = client.settle(2, &ours).expect("a correction");
        assert_eq!(from, 2);
        ours.rewind(client.start_of(from));
        assert_eq!(ours.hash(), server.hash());
        let kept = navmesh_of(&ours);
        assert!(kept.is_some(), "the copy held it");
        assert_eq!(
            kept,
            navmesh_of(client.start_of(from)),
            "shared with the copy"
        );
        step_navigation(&mut ours);
        assert_eq!(navmesh_of(&ours), kept, "not baked again");
    }

    /// The text of a world of `count` entities at x 0 to `count`, and its hash.
    fn placed(count: u32) -> (String, WorldHash) {
        let mut world = World::seeded(3);
        for x in 0..count {
            let at = DVec3::new(f64::from(x), 0.0, 0.0);
            world.spawn(Transform::from_translation(at));
        }
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        (text, world.hash())
    }

    /// Has `client` take a state after tick `tick` whose text is `text`, hashing `hash`.
    fn given(client: &mut Client, tick: u64, text: &str, hash: WorldHash) {
        client.texts.insert(tick, Arc::new(text.to_owned()));
        client.state = Some(Header {
            tick,
            base: None,
            next: tick + 1,
            lead: 0,
            hash,
            part: 0,
            parts: 1,
            size: text.len(),
        });
    }

    /// `client`'s settling before tick `next`, waited for until it gives a tick.
    fn settled(client: &mut Client, next: u64, ours: &World) -> u64 {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(from) = client.settle(next, ours) {
                return from;
            }
            assert!(Instant::now() < until, "never read");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A client whose `settle` waits for each read it starts, as if it read at once.
    fn waiting() -> Client {
        let endpoint = Endpoint::Address("127.0.0.1:1".to_owned());
        let client = Client::start(&endpoint, TESTED.code(), "Tested", BUILD, &[]);
        let mut client = client.expect("started");
        client.wait = Duration::from_secs(60);
        client
    }

    fn reading_transforms() -> (Client, World) {
        let mut ours = World::seeded(4);
        ours.register::<Transform>().expect("registered");
        let mut client = waiting();
        client.restored(0, &ours);
        (client, ours)
    }

    #[test]
    fn a_resource_only_difference_corrects_the_prediction() {
        let mut ours = World::seeded(4);
        ours.register_saved::<crate::time_scale::TimeScale>()
            .expect("registered");
        ours.set_time_scale(1.0);
        let mut client = waiting();
        client.restored(0, &ours);
        let mut server = ours.clone();
        for (tick, scale, expected) in [(1, 1.0, None), (2, 4.0, Some(3))] {
            client.end_tick(tick, &ours);
            server.set_time_scale(scale);
            assert_eq!(server.hash(), ours.hash());
            let mut text = String::new();
            server.save_whole(&mut text).expect("saved");
            given(&mut client, tick, &text, server.hash());
            assert_eq!(client.settle(tick + 2, &ours), expected);
        }
        assert_eq!(client.start_of(3).time_scale(), 4.0);
    }

    /// A client reads its server's states off the main thread, so a slow read holds no frame past
    /// its wait.
    ///
    /// With no wait, `settle` returns at once while a state is read, and the correction to it once
    /// read. A join meanwhile drops the read without waiting for it, and its world is never taken.
    /// Each read here waits on a gate the test opens, so it's in flight however fast it would be.
    #[test]
    fn a_client_reads_its_server_s_states_off_the_main_thread() {
        let (mut client, ours) = reading_transforms();
        client.wait = Duration::ZERO;
        let (text, hash) = placed(2);
        let (open, gate) = mpsc::channel();
        client.gate = Some(gate);
        given(&mut client, 1, &text, hash);
        assert_eq!(client.settle(2, &ours), None, "still reading");
        assert!(!client.settled(1));
        open.send(()).expect("the read waits");
        assert_eq!(settled(&mut client, 2, &ours), 2);
        assert_eq!(client.start_of(2).hash(), hash);
        assert!(client.settled(1) && !client.settled(2));
        let (open, gate) = mpsc::channel::<()>();
        client.gate = Some(gate);
        given(&mut client, 3, &text, hash);
        assert_eq!(client.settle(4, &ours), None, "still reading");
        client.restored(3, &ours);
        assert!(!client.settled(1));
        assert_eq!(client.start_of(3).hash(), ours.hash());
        drop(open);
        let (text, hash) = placed(3);
        given(&mut client, 4, &text, hash);
        assert_eq!(settled(&mut client, 5, &ours), 5);
        assert_eq!(client.start_of(5).hash(), hash, "the latest state's world");
        assert!(client.settled(4) && !client.settled(5));
    }

    #[track_caller]
    fn warnings(logged: &crate::testing::Logged, expected: &[&str]) {
        let codes: Vec<_> = logged
            .codes
            .try_iter()
            .filter(|code| !code.is_empty())
            .collect();
        assert_eq!(codes, expected);
    }

    /// A run of states the client can't read warns once. A state read ends the run.
    #[test]
    fn a_run_of_states_the_client_cant_read_warns_once() {
        let (mut client, ours) = reading_transforms();
        let (text, hash) = placed(2);
        let logged = crate::testing::logged();
        let bad = |client: &mut Client, tick| {
            given(client, tick, "x\n", hash);
            assert_eq!(client.settle(tick + 1, &ours), None);
            assert!(!client.settled(tick));
        };
        bad(&mut client, 1);
        warnings(&logged, &["snapshot.syntax"]);
        bad(&mut client, 2);
        warnings(&logged, &[]);
        given(&mut client, 3, &text, hash);
        assert_eq!(client.settle(4, &ours), Some(4));
        warnings(&logged, &[]);
        bad(&mut client, 4);
        warnings(&logged, &["snapshot.syntax"]);
        assert!(client.settled(3));
        assert_eq!(client.start_of(4).hash(), hash, "the last good state");
    }

    /// A late state starts no catch-up. One exactly a window behind corrects and resets the warning.
    #[test]
    fn a_run_of_late_reads_warns_once_and_follows_no_lead() {
        let (mut client, ours) = reading_transforms();
        let (text, hash) = placed(2);
        let logged = crate::testing::logged();
        let read = |client: &mut Client, tick, next| {
            given(client, tick, &text, hash);
            client.state.as_mut().expect("given").lead = -100;
            client.settle(next, &ours)
        };
        // At tick 35 the first two states are too old. Tick 3 is just in time.
        assert_eq!(read(&mut client, 1, 35), None);
        warnings(&logged, &["net.late_state"]);
        assert_eq!(read(&mut client, 2, 35), None);
        warnings(&logged, &[]);
        assert!(!client.settled(1));
        assert_eq!(client.behind, 0);
        assert_eq!(read(&mut client, 3, 35), Some(4));
        warnings(&logged, &[]);
        assert!(client.settled(3));
        assert_eq!(client.behind, 32, "catch-up capped at a window");
        assert_eq!(read(&mut client, 5, 38), None);
        warnings(&logged, &["net.late_state"]);
        assert!(client.settled(3) && !client.settled(5));
    }

    /// The client reads each state within a world from another run's budget. A state whose rows'
    /// room passes it is refused before a row is read.
    #[test]
    fn a_client_reads_its_server_s_states_within_the_budget() {
        let logged = crate::testing::logged();
        let mut client = waiting();
        let mut ours = World::seeded(4);
        ours.register::<crate::testing::Huge>().expect("registered");
        client.restored(0, &ours);
        let text = crate::testing::huge_rows();
        client.texts.insert(1, Arc::new(text.clone()));
        client.state = Some(Header {
            tick: 1,
            base: None,
            next: 2,
            lead: 0,
            hash: ours.hash(),
            part: 0,
            parts: 1,
            size: text.len(),
        });
        assert_eq!(client.settle(2, &ours), None, "not corrected to");
        let codes = logged.codes.try_iter();
        let refused: Vec<String> = codes.filter(|code| code.starts_with("snapshot.")).collect();
        assert_eq!(refused, ["snapshot.too_large"]);
    }

    /// The client's copy of the server's world, which never ticks, shares none of the ring of the
    /// world it was copied from. So that world's ring reuses its memory.
    #[test]
    fn the_client_s_copy_shares_none_of_a_rewind_s_ring() {
        let mut ours = World::seeded(4);
        let rewind = crate::Rewind {
            seconds: 4.0 * Tick::SECONDS,
            ..crate::Rewind::default()
        };
        ours.spawn((rewind,));
        for _ in 0..4 {
            assert!(!crate::step_rewind(&mut ours));
        }
        let mut client = waiting();
        client.restored(0, &ours);
        assert_eq!(crate::rewind::shared(&ours), 0);
    }

    /// A client reads its server's lines, and its states once opened, without a panic at any
    /// bytes.
    ///
    /// A world unpacks, and a state decompresses and rebuilds, into no more than what came, whatever
    /// size its line claims. The parts gathered and the texts kept stay within the bytes a client
    /// holds of states.
    #[test]
    fn hostile_lines_and_states_of_a_server_fail_without_a_panic() {
        use super::super::MAX_LINE;
        use super::super::link::read_line;

        let now = Instant::now();
        let world = "gg-snapshot 3\nthe server's world\n".repeat(40);
        let packed = super::super::pack_world(world.as_bytes()).expect("packed");
        let lines = format!(
            "k\nat 203.0.113.7:40312 192.168.1.5:50123\nheard 0123456789abcdef\n\
             world 100 1 50124 {}\n{packed}end\n",
            world.len()
        );
        let mut worlds = 0;
        // A world's unpacking makes room for up to a MiB at once, whatever its line claims.
        let most = |len: usize| (4 << 20) + 64 * len as u64;
        crate::mutation::fuzz(9, &[lines.as_bytes()], 4000, most, |input| {
            let mut client = tested(now);
            client.hello = Some(now);
            let mut reader = input;
            while let Ok(Some(line)) = read_line(&mut reader, MAX_LINE) {
                worlds += usize::from(client.read(&line, now).is_some());
            }
        });
        assert!(worlds > 50, "{worlds} worlds");

        // The base a state is against: a world's whole text, its tables, children and resources.
        let base = "stream 1\nslots 3\ntable Score\nrow 1 Struct([(\"points\", UInt(1))])\n\
                    table Score Name\nrow 2 Struct([]) String(\"a\")\nopaque 2 0 AAAA\n\
                    children 1 2\nresource Gone List([])\nresource Clock Struct([])\n";
        let state = "stream 2\nkept tables 1\ntable Name\nrow 3 String(\"b\")\nkept children\n\
                     kept resource Gone\nresource Clock Struct([(\"time\", F64(1))])\n";
        let against = zstd::bulk::Compressor::with_dictionary(3, base.as_bytes())
            .and_then(|mut compressor| compressor.compress(state.as_bytes()))
            .expect("compressed");
        let line = format!("s 101 100 103 2 0123456789abcdef 0 0 1 {}\n", state.len());
        let against = [line.as_bytes(), &against].concat();
        let bytes = zstd::bulk::compress(state.as_bytes(), 3).expect("compressed");
        let half = bytes.len() / 2;
        let corpus = [
            against,
            whole(102, base),
            part(103, 0, 2, state.len(), &bytes[..half]),
            part(103, 1, 2, state.len(), &bytes[half..]),
        ];
        let corpus: Vec<&[u8]> = corpus.iter().map(Vec::as_slice).collect();
        let mut decoded = 0;
        // A state's decompression makes room for up to a MiB at once, whatever its line claims.
        let most = |len: usize| (4 << 20) + 64 * len as u64;
        crate::mutation::fuzz(10, &corpus, 6000, most, |input| {
            let mut client = tested(now);
            client.texts.insert(100, Arc::new(base.to_owned()));
            client.most_kept = 1 << 16;
            // A packet alone, and after the corpus's first part, as the part it completes.
            for first in [None, Some(corpus[2])] {
                if let Some(first) = first {
                    client.read_packet(first, now);
                }
                let _ = client.read_packet(input, now);
                client.read_whole(now);
                decoded += usize::from(client.state.is_some());
                assert!(gathered(&client) <= client.most_kept + PART);
                let kept = client.texts.values().map(|text| text.len()).sum::<usize>();
                assert!(client.texts.len() <= KEPT && kept <= 2 * client.most_kept + base.len());
            }
        });
        assert!(decoded > 50, "{decoded} states decoded");
    }

    /// A server that delays its world can't inflate `trip` to admit states far in the future.
    #[test]
    fn a_delayed_world_caps_trip_and_drops_far_future_states() {
        let _real_time = crate::testing::real_time();
        let now = Instant::now();
        let mut client = tested(now);
        let [(made, keys), _other] = super::super::secure::linked();
        let link = Link::new(
            made,
            Vec::new(),
            keys,
            false,
            None,
            Clock::default(),
            Reads::PEER,
            None,
        );
        (client.link, client.hello) = (Some(link.expect("a link")), Some(now));
        let later = now + Duration::from_secs(3_600);
        let packed = super::super::pack_world(b"a world").expect("packed");
        client.read("world 100 1 9 7", later);
        for line in packed.lines() {
            client.read(line, later);
        }
        assert_eq!(client.read("end", later), Some((100, b"a world".to_vec())));
        assert_eq!(client.trip, MAX_TRIP);
        client.restored(100, &World::default());
        let far = whole(100 + 10_000, "gg-snapshot 2\n");
        assert_eq!(took(&mut client, &far, later), Some(()));
        assert!(client.texts.is_empty(), "far-future state dropped");
        let near = whole(101, "gg-snapshot 2\n");
        assert_eq!(took(&mut client, &near, later), Some(()));
        assert_eq!(client.texts.keys().copied().collect::<Vec<_>>(), [101]);
    }

    /// A server that stalls `state.next`, jumps far ahead, or lets unapplied inputs pile up can't
    /// grow `ours` past [`MAX_OURS`].
    #[test]
    fn a_server_that_stalls_next_or_jumps_far_ahead_bounds_ours() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let ours = World::seeded(4);
        let mut text = String::new();
        ours.save_whole(&mut text).expect("saved");
        let hash = ours.hash();
        let linked = || {
            let [(made, keys), other] = super::super::secure::linked();
            let link = Link::new(
                made,
                Vec::new(),
                keys,
                false,
                None,
                Clock::default(),
                Reads::PEER,
                None,
            );
            (link.expect("a link"), other)
        };

        // A state whose `next` stalls at 0 loses the server and clears `ours`.
        let mut client = waiting();
        let (link, _other) = linked();
        client.link = Some(link);
        client.restored(0, &ours);
        for tick in 0..50 {
            client.ours.insert(tick, Inputs::default());
        }
        let stalled = MAX_OURS as u64 + 10;
        client.texts.insert(stalled, Arc::new(text.clone()));
        client.state = Some(Header {
            tick: stalled,
            base: None,
            next: 0,
            lead: 0,
            hash,
            part: 0,
            parts: 1,
            size: text.len(),
        });
        assert_eq!(client.settle(stalled + 1, &ours), None);
        assert!(client.link.is_none(), "lost the server");
        assert!(client.ours.is_empty(), "cleared inputs");
        assert!(logged.codes.try_iter().any(|code| code == "net.lost"));

        // A jump far ahead whose `next` kept up adds no entries below `state.next`.
        let mut jumping = waiting();
        jumping.restored(0, &ours);
        let far = 10_000;
        jumping.texts.insert(far, Arc::new(text.clone()));
        jumping.state = Some(Header {
            tick: far,
            base: None,
            next: far,
            lead: 0,
            hash,
            part: 0,
            parts: 1,
            size: text.len(),
        });
        assert_eq!(jumping.settle(16, &ours), Some(far + 1));
        assert_eq!(jumping.ours.keys().copied().collect::<Vec<_>>(), [far]);
        assert_eq!(jumping.tagged, far + 1);

        // Ticks whose inputs never get acknowledged stop at `MAX_OURS` and lose the server.
        let mut unacked = waiting();
        let (link, _other) = linked();
        unacked.link = Some(link);
        unacked.restored(0, &ours);
        for tick in 0..MAX_OURS as u64 {
            unacked.start_tick(tick, std::iter::empty(), &ours);
            assert!(unacked.link.is_some(), "kept at tick {tick}");
        }
        assert_eq!(unacked.ours.len(), MAX_OURS);
        unacked.start_tick(MAX_OURS as u64, std::iter::empty(), &ours);
        assert!(unacked.link.is_none(), "lost past MAX_OURS");
        assert!(unacked.ours.is_empty(), "cleared inputs");
    }
}
