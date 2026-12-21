//! A server that owns the world (`--serve`; [Networking](../../../../ARCHITECTURE.md#networking))
//! and serves it to [`Client`](super::Client)s (`--connect`).
//!
//! The server runs ticks in real time on its own layers' commands and the clients' inputs. A
//! client's inputs apply in tick order. Each tick's inputs apply at the first tick the server runs
//! that is their tick or later, once the earlier ticks' inputs have applied.
//!
//! After every [`STATES`]th tick, the server sends each client its state, with its hash. The state
//! is the text of what the client sees: the world except the cells near none of its streaming
//! sources (`World::seen_by`). The text holds what changed since the latest state the client says
//! it has, and names the rest as kept. The text is compressed against that state's text
//! ([`states`](super::states)). A thread of the server's writes it from a copy of the world taken
//! as the tick ends.
//!
//! A client's stream is lines like [a lockstep session's](super), except for these:
//!
//! ```text
//! hello\tgg-server 11\tShards\t0.1.0 debug dev\t3f8a6c2e9b1d4057\tShards Inspector\t-\t50123
//!                                                    the client: its app, engine, build, layers,
//!                                                      mods' data (its digest, `-` for none)
//!                                                      and the port its packets come from
//! refused <why>                                      the server, refusing it, before it closes
//! world 1234 1 50124 159034                          the server's world at tick 1234, with the
//! KLUv/WBGbB0...                                       client's player, the port the server's
//! ...                                                  packets come from, and the bytes of its
//! end                                                  snapshot file, whose world is bytes; the
//!                                                      file packed
//!                                                      ([`pack_world`](super::pack_world)), to
//!                                                      `end`
//! joined 1234                                        the client, once it has restored it
//! n List([String("5f3c9a1e07b2d846"), String(...)])  the name the server gave an asset it added
//!                                                      after the join, and its path (dev builds)
//! ```
//!
//! A client sends its packets at each tick it runs, and again a tick's time after the last one.
//! They carry its inputs from the first tick the server hasn't said it applied, as many as fit
//! [`MAX_PACKET_TEXT`]. So a lost packet loses no inputs:
//!
//! ```text
//! i 1238 1240                                        the latest tick the client has the state
//!                                                      after, `-` for none; the first tick of
//!                                                      the inputs it holds (all before it
//!                                                      applied), or none
//! c 1241 0 Variant("Steer", [...])                   its inputs for tick 1241, as a peer's are
//! t 1241
//! ```
//!
//! The server's packets carry the client's state. They go after every [`STATES`]th tick at whose
//! end the states thread was idle. Each packet is a line, then its part of the state's bytes. The
//! bytes are the state's text compressed by zstd, with the whole text of the state it's against as
//! the dictionary:
//!
//! ```text
//! s 1240 1238 1241 2 58183b6352a09a44 fb695ce29daa8479 0 1 34183
//!     the world after tick 1240, against the client's state after tick 1238 (`-` for none: its
//!     text whole); the first tick of the client's inputs not applied; how many ticks before the
//!     server ran theirs the client's latest inputs came; the world's hash; the part, of how many;
//!     and the bytes of its text
//! ```
//!
//! Each packet starts with the byte a peer's packets start with, and links probe as a peer's do
//! ([`net`](super)).
//!
//! A server holds at most [`MAX_CLIENT_HELD`] bytes of a client's inputs for ticks it hasn't
//! applied. Past that, it warns `net.flooded` and drops the client.
//!
//! What a server holds for its clients is bounded in bytes:
//!
//! - The states it keeps for their next states to be against: [`MAX_WORLD`] together, each
//!   state shared by clients counted once ([`Server::most_kept`]). Past it, the oldest go, and
//!   their clients' next states come whole. A state whole past [`MAX_STATE`] isn't written: no
//!   client takes one (`net.state_too_large`).
//! - The worlds sent to joining clients that their links haven't written yet: [`MAX_WORLD`]
//!   together ([`Server::most_flying`]). A world that would pass it waits until it fits, unless
//!   none is in flight. Clients that see alike share one. A world past [`MAX_WORLD`] is refused,
//!   because no client takes it. A client whose link hasn't written its world within [`JOIN`],
//!   and [`JOIN_PER_MIB`] more for each MiB of it packed, is lost, and its link lets go of the
//!   world.
//!
//! A server's ticks allocate, for their states.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::mem;
#[cfg(test)]
use std::net::SocketAddr;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use gg_core::Result;
use gg_world::WorldInternal;
use tracing::{info, warn};

use super::handshake::{Hangup, RefusalBucket, Slot, Warnings};
use super::link::Reads;
use super::states::{Base, Limits, States, Wanted, Written, Wrote};
use super::{
    AHEAD, Accepted, Clock, Key, Link, MAX_PACKET_TEXT, MAX_STATE, MAX_WORLD, Merged, Queued, Turn,
    engine, input_bytes, listen, pack_world, port_of, read_batches, tick_of,
};
use crate::World;
use crate::args::{Conditions, Listen};
#[cfg(feature = "dev")]
use crate::assets::Counts;
use crate::cells::{Cell, Seen, WorldCellsInternal};
use crate::codes;
use crate::layer::Commands;
use crate::recording::text;

/// The hello's first part: the protocol and its version.
///
/// A client's must match it. A change to the lines or the packets takes it to the next version.
pub(super) const PROTOCOL: &str = "gg-server 11";

/// The most bytes of a client's inputs a server holds for ticks it hasn't applied: 1 MiB.
///
/// That is 16 KiB of commands for each tick up to [`AHEAD`] on, far past what a client's player
/// sends. Inputs count as [`input_bytes`] counts them, with a tick's lines on the stream as they
/// come.
pub(super) const MAX_CLIENT_HELD: usize = 1 << 20;

/// How a server's links to its clients read: lines of up to [`MAX_CLIENT_HELD`], and as many bytes
/// waiting for the main thread. A longer line would flood the inputs the server holds anyway.
const CLIENT_READS: Reads = Reads {
    line: MAX_CLIENT_HELD,
    waiting: MAX_CLIENT_HELD,
};

/// How many of the latest ticks the server keeps the world's text after: half a second.
///
/// A client keeps its states for as many ticks. Past that, a client's state is sent whole.
pub(super) const KEPT: usize = 32;

/// How long a client has to take its world once it has gone, besides [`JOIN_PER_MIB`]: 10 s.
///
/// The time ends once the client's link has written the world. So a client must read a large world
/// at about 100 KiB a second at least, and its restore takes as long as it needs. One that reads
/// slower is lost, and its link lets go of the world, so a slow stranger holds a place among the
/// worlds in flight for a while at most.
const JOIN: Duration = Duration::from_secs(10);

/// How much longer than [`JOIN`] a client has to take its world, for each MiB of it packed: 10 s.
///
/// A relay passes a stream at 128 KiB a second by default, past its burst
/// ([`gg_relay::Limits`]), so a relayed client takes 8 s for each MiB, however fast its own link
/// is.
const JOIN_PER_MIB: Duration = Duration::from_secs(10);

/// The most bytes of a state a packet carries, past its line.
pub(super) const PART: usize = MAX_PACKET_TEXT - 128;

/// Ticks between the clients' states: two, so 32 states a second.
///
/// That takes a client's download to about half of a state each tick's, because a state holds about
/// as many bytes whichever tick it's against. Corrections come up to a tick later,
/// and the other players draw further behind ([`Client`](super::Client)).
const STATES: u64 = 2;

pub(crate) struct Server {
    accepted: Accepted,
    /// Where the server listens, for tests. Tests listen where the OS picks.
    #[cfg(test)]
    pub(super) listening: Option<SocketAddr>,
    pub(super) app: &'static str,
    /// The run's [build name](super::Build::name). A client's must match it.
    build: String,
    /// The layers' names, bottom up. A client's must match them.
    layers: String,
    /// The mods' data as the hello names it ([`Session::name_data`](super::Session::name_data)).
    pub(super) data: String,
    /// What `--link` has the links do, and the state of the random numbers it draws.
    pub(super) conditions: Option<Conditions>,
    pub(super) random: u64,
    pub(super) time: Clock,
    clients: Vec<Remote>,
    /// How many clients have connected. It numbers each client.
    numbered: u64,
    /// The server's own commands for the tick about to run, each with its layer's index.
    ours: Vec<(usize, String)>,
    states: States,
    /// The most bytes the clients' kept states hold together ([`Base::bytes`]), a state shared by
    /// clients counted once: [`MAX_WORLD`], or less in a test. The states a job writes stop there
    /// too.
    ///
    /// `most_state` is the most bytes of a state whole: [`MAX_STATE`], or less in a test.
    pub(super) most_kept: usize,
    pub(super) most_state: usize,
    /// Where among the joined clients the next job's clients start, so the clients a job skips
    /// past `most_kept` are others each time.
    first: usize,
    /// The clients' states the thread skipped, warned of at a bounded rate (`net.state_too_large`).
    skips: Warnings,
    /// The worlds sent to joining clients, live while a link holds one unsent.
    ///
    /// They hold at most `most_flying` bytes together, or one world alone: [`MAX_WORLD`], or less
    /// in a test. `held_back` is the bytes of the last world packed that didn't fit, 0 once one
    /// goes: no world is written again until it would fit. A client has `join` to take its world
    /// once it has gone, and `join_per_mib` more for each MiB of it packed: [`JOIN`] and
    /// [`JOIN_PER_MIB`], or less in a test.
    flying: Vec<Weak<String>>,
    pub(super) most_flying: usize,
    held_back: usize,
    pub(super) join: Duration,
    pub(super) join_per_mib: Duration,
    /// How many views of the world [`send_world`](Self::send_world) has found, each a walk of the
    /// world's slots, for tests of what a call costs.
    #[cfg(test)]
    seens: u64,
    buffer: Vec<u8>,
    /// What [`Server::ended`] logs, in its order.
    served: [u64; 8],
    /// Whether the world couldn't be written as a state. It is warned of once.
    unsaved: bool,
}

struct Remote {
    /// Which client this is among those that connected. The states thread names it by this number.
    number: u64,
    /// The link, and what shuts its connection once it has dropped, so its threads end whatever the
    /// client does. `hangup` drops after `link`, as declared.
    link: Link,
    hangup: Hangup,
    /// Whether the client's hello has been taken.
    ///
    /// After the hello, the client has a player, unless the server has none left. It is also owed
    /// its world.
    hello: bool,
    /// The connection's place among the handshakes under way, kept until the hello comes. So links
    /// before their hellos count against the caps ([`DIRECT`](super::handshake::DIRECT)).
    slot: Option<Slot>,
    /// Shared refusal token bucket for pre-hello warnings from this connection.
    refusals: Option<RefusalBucket>,
    /// How many assets the server had when it last sent this client `n` lines.
    #[cfg(feature = "dev")]
    named: Counts,
    player: Option<u8>,
    owed: bool,
    /// Once its world has gone: when its link must have written the world by, and the time it was
    /// given. `None` once it has.
    due: Option<(Instant, Duration)>,
    /// The client's inputs that came whole, by tick, from `next`, the first tick not applied.
    ///
    /// `stream` holds the lines so far of a tick's inputs that come on the stream. `held` is the
    /// bytes `inputs` hold ([`input_bytes`]). With `stream`'s, they're at most
    /// [`MAX_CLIENT_HELD`].
    inputs: BTreeMap<u64, Vec<(usize, String)>>,
    next: u64,
    stream: String,
    held: usize,
    /// The latest tick of the client's inputs that came, and how many ticks before the server ran
    /// that tick they came.
    newest: Option<u64>,
    lead: i64,
    /// The latest tick the client has said it has the state after.
    have: Option<u64>,
    /// The cells the client saw as its last state was written
    /// ([`World::seen_by`](WorldCellsInternal::seen_by)).
    ///
    /// `texts` holds each of the client's latest [`KEPT`] states whole, by tick, from its `have`
    /// on, within the server's `most_kept` bytes. The client's next state is against one of them.
    /// Each is shared with the clients that saw the world alike against the same state.
    cells: BTreeSet<Cell>,
    texts: BTreeMap<u64, Arc<Base>>,
}

/// Why a client connection is dropped during [`Server::turn`].
#[derive(Debug, PartialEq, Eq)]
enum DropClient {
    /// Lost or protocol error with a reason to log as `net.lost`.
    Lost(String),
    /// Already logged; carries the single refusal-bucket decision for `Remote::ended` (`Some(None)`
    /// for post-hello unthrottled, `Some(Some(u))` for pre-hello granted with `u` unlogged, `None`
    /// for pre-hello throttled).
    Logged(Option<Option<u64>>),
}

impl Server {
    /// Starts taking clients of app `app`, [build](super::Build::name) `build` and `layers`
    /// (bottom up).
    ///
    /// It listens where `at` says ([`listen`]), with its `key`, which the session's code names.
    ///
    /// Fails with `net.start` if it can't listen at its address or start the states thread.
    pub(crate) fn start(
        at: &Listen,
        key: Key,
        app: &'static str,
        build: &str,
        layers: &[&str],
    ) -> Result<Self> {
        let states = States::start()?;
        let (accepted, at) = listen(at, "clients", key)?;
        match at {
            Some(at) => info!(address = %at, "Serving the world"),
            None => info!("Serving the world at its relay alone"),
        }
        Ok(Self {
            accepted,
            #[cfg(test)]
            listening: at,
            app,
            build: build.to_owned(),
            layers: layers.join(" "),
            data: "-".to_owned(),
            conditions: None,
            random: 0,
            time: Clock::default(),
            clients: Vec::new(),
            numbered: 0,
            ours: Vec::new(),
            states,
            most_kept: MAX_WORLD,
            most_state: MAX_STATE,
            first: 0,
            skips: Warnings::default(),
            flying: Vec::new(),
            most_flying: MAX_WORLD,
            held_back: 0,
            join: JOIN,
            join_per_mib: JOIN_PER_MIB,
            #[cfg(test)]
            seens: 0,
            buffer: vec![0; 1 << 16],
            served: [0; 8],
            unsaved: false,
        })
    }

    /// Runs between ticks, as a frame starts; `next` is the next tick to run.
    ///
    /// - First sends the states the states thread has written since.
    /// - Takes the connections whose handshakes held, and refuses the rest, logging them at a
    ///   bounded rate ([`Accepted::refused`]).
    /// - Takes the lines and packets each link has, as `--link` holds them.
    /// - Refuses a hello of another protocol, app, engine, build or layers. Gives a client whose
    ///   hello it took the least player no other client has.
    ///
    /// Returns whether a client is owed its world that may go now ([`may_send`](Self::may_send)).
    /// Logs a client lost when its connection closed, nothing came from it for
    /// [`LOST`](super::LOST), no hello came within [`HELLO`](super::HELLO), or it didn't take its
    /// world in its time ([`JOIN`]).
    pub(crate) fn turn(&mut self, next: u64) -> Turn {
        self.send_written(None);
        let now = self.time.now();
        while let Some(handshaken) = self.accepted.handshaken() {
            let shaken = match handshaken {
                Ok(shaken) => shaken,
                Err(why) => {
                    if let Some(unlogged) = self.accepted.refused() {
                        warn!(
                            code = codes::NET_REFUSED.as_str(),
                            unlogged, "Refused a client: {why}"
                        );
                    }
                    continue;
                }
            };
            // A client's commands, which the ticks apply, are a stranger's.
            crate::hang::stranger();
            let number = self.numbered;
            self.numbered += 1;
            let clock = self.time.clone();
            let bucket = self.accepted.bucket();
            let made = Hangup::of(&shaken.stream).and_then(|hangup| {
                let link = Link::new(
                    shaken.stream,
                    shaken.first,
                    shaken.keys,
                    true,
                    shaken.relayed,
                    clock,
                    CLIENT_READS,
                    Some(bucket.clone()),
                )?;
                Ok((link, hangup))
            });
            match made {
                Ok((link, hangup)) => self.clients.push(Remote {
                    number,
                    link,
                    hangup,
                    hello: false,
                    slot: shaken.slot,
                    refusals: Some(bucket),
                    #[cfg(feature = "dev")]
                    named: (0, 0, 0, 0),
                    player: None,
                    owed: false,
                    due: None,
                    inputs: BTreeMap::new(),
                    next,
                    stream: String::new(),
                    held: 0,
                    newest: None,
                    lead: 0,
                    have: None,
                    cells: BTreeSet::new(),
                    texts: BTreeMap::new(),
                }),
                Err(error) => warn!(
                    code = codes::NET_LINK.as_str(),
                    "Can't take a client: {error}"
                ),
            }
        }
        let engine = engine();
        let ours = [
            PROTOCOL,
            self.app,
            &engine,
            &self.build,
            &self.layers,
            &self.data,
        ];
        let Self {
            accepted,
            clients,
            buffer,
            conditions,
            random,
            ..
        } = self;
        clients.retain_mut(|client| {
            let (lines, packets, gone) = client.link.take(buffer, *conditions, random, now);
            let mut lost = Ok(());
            for line in &lines {
                lost = lost.and_then(|()| client.read(line, ours, next));
            }
            for packet in &packets {
                if lost.is_ok() && client.link.joined {
                    lost = match client.read_packet(packet, next) {
                        Some(()) => client.flooded(client.held + client.stream.len()),
                        None => Err(DropClient::Lost(
                            "the client sent a packet that isn't one".to_owned(),
                        )),
                    };
                }
            }
            if let (Ok(()), Some(why)) = (&lost, gone) {
                lost = Err(DropClient::Lost(why));
            }
            // A client has taken its world once its link holds nothing unsent, whatever it says:
            // then the link holds none of the world, and the client restores in its own time.
            if let (Ok(()), Some((due, time))) = (&lost, client.due) {
                if client.link.unsent() == 0 {
                    client.due = None;
                } else if now >= due {
                    let time = time.as_secs_f64();
                    lost = Err(DropClient::Lost(format!(
                        "it didn't take its world within {time:.1} s of the world going"
                    )));
                }
            }
            match lost {
                Ok(()) => return true,
                Err(DropClient::Lost(why)) => {
                    let log = if client.hello {
                        Some(None)
                    } else {
                        accepted.refused().map(Some)
                    };
                    if let Some(unlogged) = log {
                        warn!(
                            code = codes::NET_LOST.as_str(),
                            player = client.player,
                            unlogged,
                            "Lost a client: {why}"
                        );
                        client.ended(unlogged);
                    }
                }
                Err(DropClient::Logged(log)) => {
                    if let Some(unlogged) = log {
                        client.ended(unlogged);
                    }
                }
            }
            false
        });
        for at in 0..clients.len() {
            if clients[at].hello && clients[at].player.is_none() {
                let taken = |player: u8| clients.iter().any(|client| client.player == Some(player));
                match (0..=u8::MAX).find(|&player| !taken(player)) {
                    Some(player) => {
                        clients[at].player = Some(player);
                        clients[at].slot = None;
                    }
                    None => {
                        let why = "the server has as many players as it can";
                        let log = accepted.refused();
                        if let Some(unlogged) = log {
                            warn!(
                                code = codes::NET_REFUSED.as_str(),
                                unlogged, "Refused a client: {why}"
                            );
                        }
                        let client = &mut clients[at];
                        let slot = client.slot.take();
                        client.link.refuse_with_slot(why, &mut client.hangup, slot);
                        client.owed = false;
                        if let Some(unlogged) = log {
                            client.ended(Some(unlogged));
                        }
                    }
                }
            }
        }
        clients.retain(|client| !client.hello || client.player.is_some());
        let owed = clients.iter().any(|client| client.owed);
        if owed && self.may_send() {
            Turn::Send
        } else {
            Turn::None
        }
    }

    /// Whether another world may go to joining clients: none is in flight, or the last world held
    /// back would fit beside those in flight within `most_flying`.
    fn may_send(&mut self) -> bool {
        let (flying, most) = (self.flying(), self.most_flying);
        flying == 0 || (flying < most && flying.saturating_add(self.held_back) <= most)
    }

    /// The bytes of the worlds sent to joining clients that a link still holds unsent.
    fn flying(&mut self) -> usize {
        self.flying.retain(|world| world.strong_count() > 0);
        let worlds = self.flying.iter().filter_map(Weak::upgrade);
        worlds.map(|world| world.len()).sum()
    }

    /// Sends the first client owed its world, and those owed that see alike, what `write` gives
    /// of `world`; runs between ticks.
    ///
    /// `next` is the next tick to run. `write` gives a snapshot file's text of what the clients see
    /// ([`World::seen_by`](WorldCellsInternal::seen_by)), which goes packed ([`pack_world`]), one
    /// packed text for them all. Each client also gets its player, where the server's packets come
    /// from, and the text's bytes. The client's inputs are then needed from `next` on, and it has
    /// [`JOIN`], and [`JOIN_PER_MIB`] for each MiB packed, to take its world.
    ///
    /// It sends at most one world a turn, and only within `most_flying` ([`may_send`]). A world
    /// packed that doesn't fit beside those in flight stays owed, and no world is written again
    /// until it would fit. Clients whose world `write` doesn't give, or that can't be packed, stay
    /// owed it, and the next clients owed are tried. A world whose text or packed text is
    /// [`MAX_WORLD`] bytes or more is refused (`net.refused`), and so are its clients, because no
    /// client takes it.
    ///
    /// It finds each owed client's view once a call, a walk of the world's slots, and groups the
    /// clients by it, holding a view of each group meanwhile.
    ///
    /// [`may_send`]: Self::may_send
    pub(crate) fn send_world(
        &mut self,
        world: &World,
        write: &mut dyn FnMut(Option<&Seen>) -> Option<Vec<u8>>,
        next: u64,
    ) {
        if !self.may_send() {
            return;
        }
        // Each view the owed clients see, the first's player, and the clients that see it, in the
        // clients' order.
        let mut views: Vec<(Seen, u8, Vec<u64>)> = Vec::new();
        for client in &self.clients {
            let Some(player) = client.player.filter(|_| client.owed) else {
                continue;
            };
            let seen = world.seen_by(player, &BTreeSet::new());
            #[cfg(test)]
            {
                self.seens += 1;
            }
            match views.iter_mut().find(|(found, ..)| *found == seen) {
                Some((.., alike)) => alike.push(client.number),
                None => views.push((seen, player, vec![client.number])),
            }
        }
        for (seen, player, alike) in views {
            let Some(text) = write(Some(&seen)) else {
                continue;
            };
            let packed = match (text.len() < MAX_WORLD).then(|| pack_world(&text)) {
                Some(Ok(packed)) if packed.len() < MAX_WORLD => packed,
                Some(Ok(packed)) => {
                    self.refuse(&alike, packed.len(), "packed");
                    continue;
                }
                None => {
                    self.refuse(&alike, text.len(), "as text");
                    continue;
                }
                Some(Err(error)) => {
                    warn!(
                        code = codes::NET_LINK.as_str(),
                        player, "Can't pack the world for a client: {error}"
                    );
                    continue;
                }
            };
            let size = text.len();
            drop(text);
            let flying = self.flying();
            if flying > 0 && flying.saturating_add(packed.len()) > self.most_flying {
                self.held_back = packed.len();
                return;
            }
            self.held_back = 0;
            #[cfg(feature = "dev")]
            let assets = world.assets().counts();
            self.send_packed(
                &alike,
                &seen,
                size,
                packed,
                next,
                #[cfg(feature = "dev")]
                assets,
            );
            return;
        }
    }

    /// Sends the clients numbered `alike`, which see `seen`, the world `packed`, whose text has
    /// `size` bytes, and gives them their time to take it ([`send_world`](Self::send_world)).
    fn send_packed(
        &mut self,
        alike: &[u64],
        seen: &Seen,
        size: usize,
        packed: String,
        next: u64,
        #[cfg(feature = "dev")] assets: Counts,
    ) {
        let packed = Arc::new(packed);
        let mebibytes = packed.len() as f64 / f64::from(1 << 20);
        let time = self.join + self.join_per_mib.mul_f64(mebibytes);
        let now = self.time.now();
        let sent = (self.clients.iter_mut()).filter(|client| alike.contains(&client.number));
        for client in sent {
            let player = client.player.expect("an owed client's");
            client.owed = false;
            client.link.joined = false;
            client.inputs.clear();
            client.stream.clear();
            client.held = 0;
            client.texts.clear();
            client.cells.clone_from(&seen.cells.cells_in);
            (client.next, client.newest, client.lead, client.have) = (next, None, 0, None);
            #[cfg(feature = "dev")]
            {
                client.named = assets;
            }
            let port = client.link.port();
            let link = &mut client.link;
            let sent = (link.send(format!("world {next} {player} {port} {size}\n")))
                .and_then(|()| link.send_shared(Arc::clone(&packed)))
                .and_then(|()| link.send("end\n".to_owned()));
            match sent {
                Ok(()) => {
                    info!(player, tick = next, "Sent a client the world");
                    client.due = Some((now + time, time));
                    self.served[0] += 1;
                }
                // The client is lost at the next turn: the link's stopped writing thread closed
                // the connection, or the link would hold too much unsent.
                Err(error) => {
                    warn!(
                        code = codes::NET_LINK.as_str(),
                        player, "Can't send a client the world: {error}"
                    );
                }
            }
        }
        self.flying.push(Arc::downgrade(&packed));
    }

    /// Refuses the clients numbered `refused`, owed a world of `size` bytes `how` (as text, or
    /// packed), [`MAX_WORLD`] or more (`net.refused`).
    ///
    /// Each client is sent why, then dropped. Its connection shuts once that is written.
    fn refuse(&mut self, refused: &[u64], size: usize, how: &str) {
        let why = format!(
            "the world it sees is {size} bytes {how}, past the most a client takes, {MAX_WORLD}"
        );
        self.clients.retain_mut(|client| {
            if !refused.contains(&client.number) {
                return true;
            }
            warn!(
                code = codes::NET_REFUSED.as_str(),
                player = client.player,
                "Refused a client: {why}"
            );
            client.link.refuse(&why, &mut client.hangup);
            client.ended(None);
            false
        });
    }

    /// Empties each layer's queue into the server's own commands for the tick, as the tick starts.
    pub(crate) fn start_tick<'q>(
        &mut self,
        queues: impl Iterator<Item = (usize, &'q mut dyn Commands)>,
        world: &World,
    ) {
        for (layer, queue) in queues {
            for i in 0..queue.len() {
                let mut value = String::new();
                text::write(&mut value, &queue.value(i), world);
                self.ours.push((layer, value));
            }
            queue.clear();
        }
    }

    /// What tick `tick` runs on: the server's own commands, then each joined client's, by player.
    ///
    /// A client's commands are its inputs that have come, from the first tick not applied, tick by
    /// tick until a tick's inputs haven't come. So they apply in order. Inputs that came late apply
    /// at the first tick after theirs, and are counted.
    pub(crate) fn inputs(&mut self, tick: u64) -> Merged {
        let mut merged = Merged {
            commands: Queued::of(mem::take(&mut self.ours), None, false).collect(),
            ..Merged::default()
        };
        let mut joined: Vec<&mut Remote> = (self.clients.iter_mut())
            .filter(|client| client.link.joined)
            .collect();
        joined.sort_by_key(|client| client.player);
        for client in joined {
            while client.next <= tick
                && let Some(commands) = client.inputs.remove(&client.next)
            {
                let bytes = commands.iter().map(|(_, command)| input_bytes(command));
                client.held -= bytes.sum::<usize>();
                let player = client.player;
                merged.commands.extend(Queued::of(commands, player, true));
                if client.next < tick {
                    self.served[6] += 1;
                    self.served[7] = self.served[7].max(tick - client.next);
                }
                client.next += 1;
            }
        }
        merged
    }

    /// Runs once tick `tick` has run, leaving `world`.
    ///
    /// - Sends the states the states thread has written since.
    /// - At every [`STATES`]th tick, if the thread is idle, gives it a copy of the world. The
    ///   thread writes each joined client's state from it ([`states`](super::states)).
    /// - Moves the world's change tick on, like a run that draws does as each tick starts. So what
    ///   changes after, between ticks too, is marked as changed since the tick.
    ///
    /// A client's state is against the latest state the client has said it has, if the server
    /// still keeps that state. Otherwise the state is whole. It carries the first tick of the
    /// client's inputs not applied, and how early its latest inputs came. If the thread isn't idle,
    /// the tick sends no states, and each client's next state is against its latest, as always.
    ///
    /// The thread writes no state past `most_state`, nor new states past `most_kept` together. It
    /// takes the clients from another place each time, so those it skips are others each time.
    pub(crate) fn end_tick(&mut self, tick: u64, world: &mut World) {
        self.send_written(None);
        #[cfg(feature = "dev")]
        {
            let counts = world.assets().counts();
            for client in &mut self.clients {
                if !(client.link.joined && client.player.is_some()) || client.named == counts {
                    continue;
                }
                let mut text = String::new();
                for (name, path) in world.assets().named_from(client.named) {
                    text.push_str("n ");
                    text::write_named(&mut text, name, path);
                    text.push('\n');
                }
                client.named = counts;
                if !text.is_empty() {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a failed write loses the client at the next turn"
                    )]
                    let _ = client.link.send(text);
                }
            }
        }
        let joined = |client: &&Remote| client.link.joined && client.player.is_some();
        if tick.is_multiple_of(STATES) && self.clients.iter().any(|client| joined(&client)) {
            if self.states.idle() {
                let joined: Vec<&Remote> = self.clients.iter().filter(joined).collect();
                let first = self.first % joined.len();
                self.first = first + 1;
                let (before, from) = joined.split_at(first);
                let wanted = (from.iter().chain(before))
                    .map(|client| Wanted {
                        client: client.number,
                        player: client.player.expect("a joined client's"),
                        had: client.cells.clone(),
                        base: (client.have)
                            .and_then(|have| Some((have, Arc::clone(client.texts.get(&have)?)))),
                        next: client.next,
                        lead: client.lead,
                    })
                    .collect();
                let limits = Limits {
                    state: self.most_state,
                    new: self.most_kept,
                };
                self.states.give(world, tick, wanted, limits);
            } else {
                self.served[3] += 1;
            }
        }
        world.advance();
    }

    /// Sends the states as the thread writes them, between frames, until `until`.
    pub(crate) fn wait(&mut self, until: Instant) {
        self.send_written(Some(until));
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
    }

    /// Sends each client the state the thread has written for it.
    ///
    /// It waits for the states until `until`, or not at all for `None`. It keeps each state whole,
    /// for the client's next state to be against, within `most_kept` ([`keep_within`]). Warns once
    /// if the world can't be written as a state (`net.link` and the codes `World::save_seen` fails
    /// with). Warns of the clients the thread skipped at a bounded rate (`net.state_too_large`).
    ///
    /// [`keep_within`]: Self::keep_within
    fn send_written(&mut self, until: Option<Instant>) {
        let Some((tick, wrote)) = self.states.take(until) else {
            return;
        };
        let Wrote {
            written,
            skipped,
            first,
        } = match wrote {
            Ok(wrote) => wrote,
            Err(error) => {
                if !mem::replace(&mut self.unsaved, true) {
                    gg_core::log_warn!(
                        error,
                        "Can't send the clients the world, which they don't correct to: {error:#}"
                    );
                }
                return;
            }
        };
        let served = &mut self.served;
        for Written {
            client,
            base,
            next,
            lead,
            hash,
            cells,
            state,
        } in written
        {
            // The client may have been lost since.
            let Some(client) = self
                .clients
                .iter_mut()
                .find(|remote| remote.number == client)
            else {
                continue;
            };
            client.cells = cells;
            let base = base.map_or_else(|| "-".to_owned(), |base| base.to_string());
            let (parts, size) = (state.bytes.len().div_ceil(PART), state.size);
            for (part, bytes) in state.bytes.chunks(PART).enumerate() {
                let mut line = String::new();
                writeln!(
                    line,
                    "s {tick} {base} {next} {lead} {hash} {part} {parts} {size}"
                )
                .expect("a string takes any text");
                let mut packet = line.into_bytes();
                packet.extend_from_slice(bytes);
                client.link.send_packet(&packet);
            }
            served[1] += 1;
            served[2] += state.bytes.len() as u64;
            served[4] += state.tables[0];
            served[5] += state.tables[1];
            client.texts.insert(tick, Arc::clone(&state.whole));
            // Those before the latest it has are never a base again.
            if let Some(have) = client.have.filter(|have| client.texts.contains_key(have)) {
                client.texts = client.texts.split_off(&have);
            }
            while client.texts.len() > KEPT {
                client.texts.pop_first();
            }
        }
        self.keep_within();
        let [large, over] = skipped;
        // A job that skipped a client names the first's player.
        if let Some(player) = first
            && let Some(unlogged) = self.skips.log(self.time.now())
        {
            let (state, kept) = (self.most_state, self.most_kept);
            warn!(
                code = codes::NET_STATE_TOO_LARGE.as_str(),
                tick,
                player,
                large,
                over,
                unlogged,
                "Sent no state after tick {tick} to {large} clients that see more of the world than \
                 a state holds, {state} bytes, which no client takes, nor to {over} past what the \
                 states written together hold, {kept} bytes, the first of them player {player}; \
                 they get later states that fit"
            );
        }
    }

    /// Lets go of the clients' oldest kept states, whoever's they are, while they hold more than
    /// `most_kept` bytes together ([`Base::bytes`]), a state shared by clients counted once.
    ///
    /// A client whose state it's against goes gets its next state whole. Only the clients' texts
    /// hold the states as it runs: the thread lets go of its job's before it gives the states.
    fn keep_within(&mut self) {
        let mut kept: Vec<(*const Base, usize)> = (self.clients.iter())
            .flat_map(|client| client.texts.values())
            .map(|text| (Arc::as_ptr(text), text.bytes()))
            .collect();
        kept.sort_unstable();
        kept.dedup();
        let mut kept: usize = kept.iter().map(|&(_, bytes)| bytes).sum();
        while kept > self.most_kept {
            let oldest = (self.clients.iter_mut())
                .filter_map(|client| Some((*client.texts.first_key_value()?.0, client)))
                .min_by_key(|&(tick, _)| tick);
            let Some((_, client)) = oldest else { break };
            let (_, text) = client.texts.pop_first().expect("it has a first");
            if Arc::strong_count(&text) == 1 {
                kept = kept.saturating_sub(text.bytes());
            }
        }
    }

    /// The server's numbers for the Network overlay.
    #[cfg(feature = "dev")]
    pub(super) fn stats(&self) -> super::NetStats {
        let bytes = self.clients.iter().map(|client| client.link.bytes());
        super::NetStats {
            role: super::NetRole::Server,
            trip: None,
            deviation: None,
            delay: None,
            window: 0,
            waits: 0,
            rolled: [0; 3],
            bytes: bytes.fold([0; 2], |sum, [sent, taken]| [sum[0] + sent, sum[1] + taken]),
            links: self.clients.len(),
        }
    }

    #[cfg(test)]
    pub(super) fn client_count(&self) -> usize {
        self.clients.len()
    }

    #[cfg(test)]
    pub(super) fn refusals_logged(&self) -> u64 {
        self.accepted.refusals_logged()
    }

    /// Logs, as the run ends, each client's link ([`Link::ended`]) and what the server sent.
    ///
    /// What the server sent is logged as `net.served`:
    ///
    /// - worlds, states and their bytes;
    /// - ticks that sent no states, because the states thread was still writing;
    /// - tables the states wrote, and tables kept because the client's base had them;
    /// - ticks of the clients' inputs that came late and applied after their tick, and the most
    ///   ticks after.
    pub(crate) fn ended(&self) {
        for client in &self.clients {
            if client.hello {
                client.ended(None);
            } else if let Some(unlogged) = self.accepted.refused() {
                client.ended(Some(unlogged));
            }
        }
        let [
            worlds,
            states,
            bytes,
            skipped,
            written,
            kept,
            late,
            most_late,
        ] = self.served;
        let mean = bytes.checked_div(states).unwrap_or(0);
        info!(
            code = codes::NET_SERVED.as_str(),
            worlds,
            states,
            bytes,
            mean,
            skipped,
            written,
            kept,
            late,
            most_late,
            "Sent clients the world {worlds} times, and {states} states, {mean} bytes each on \
             average; {skipped} ticks sent none, as the last tick's were still being written; the \
             states wrote {written} tables and kept {kept}; {late} ticks of the clients' inputs \
             came late, applying up to {most_late} ticks after theirs"
        );
    }
}

impl Remote {
    fn ended(&self, unlogged: Option<u64>) {
        let whose = match self.player {
            Some(player) => format!("player {player}'s client"),
            None => "a client".to_owned(),
        };
        self.link.ended(&whose, unlogged);
    }

    /// Takes `line` from the client; `next` is the next tick to run.
    ///
    /// The line is the client's hello, `k`, where its socket is (`at`), a probe's challenge that
    /// came (`heard`), a line saying it joined, or a line of a tick's inputs. A hello's protocol,
    /// app, engine, build and layers must be `ours`.
    ///
    /// Fails with `None` for a hello refused, and for inputs past [`MAX_CLIENT_HELD`] bytes held
    /// ([`flooded`](Self::flooded)), and logs each. Fails with why for any other line, and for
    /// inputs past [`AHEAD`].
    fn read(
        &mut self,
        line: &str,
        ours: [&str; 6],
        next: u64,
    ) -> std::result::Result<(), DropClient> {
        let (kind, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
        match kind {
            // The client's writing thread says it's there.
            "k" => Ok(()),
            "at" => self.link.at(rest).map_err(DropClient::Lost),
            "heard" => self.link.echoed(rest).map_err(DropClient::Lost),
            "hello" if !self.hello => match port_of(line, ours, "the server") {
                Ok(port) => {
                    self.link.hello_came();
                    self.link.packets_from(port);
                    self.hello = true;
                    self.owed = true;
                    Ok(())
                }
                Err(why) => {
                    let log = match &self.refusals {
                        Some(bucket) => bucket.log().map(Some),
                        None => Some(None),
                    };
                    if let Some(unlogged) = log {
                        warn!(
                            code = codes::NET_REFUSED.as_str(),
                            unlogged, "Refused a client: {why}"
                        );
                    }
                    let slot = self.slot.take();
                    self.link.refuse_with_slot(&why, &mut self.hangup, slot);
                    Err(DropClient::Logged(log))
                }
            },
            "joined" => {
                let ready = self.hello && !self.owed && self.player.is_some();
                let Some(tick) = tick_of(rest).filter(|_| ready && !self.link.joined) else {
                    return Err(DropClient::Lost(
                        "the client sent a `joined` that isn't one".to_owned(),
                    ));
                };
                self.link.joined = true;
                info!(player = self.player, tick, "A client joined");
                Ok(())
            }
            // A tick's inputs too large for a packet come on the stream instead.
            "c" | "t" if self.link.joined => {
                self.flooded(self.held + self.stream.len() + input_bytes(line))?;
                self.stream.push_str(line);
                self.stream.push('\n');
                if kind == "t" {
                    let stream = mem::take(&mut self.stream);
                    let (inputs, applied) = (&mut self.inputs, self.next);
                    let (mut near, mut bytes) = (true, 0);
                    let read = read_batches(stream.lines(), |tick, commands| {
                        near &= tick < next + AHEAD;
                        if tick >= applied
                            && near
                            && let Entry::Vacant(entry) = inputs.entry(tick)
                        {
                            bytes += commands
                                .iter()
                                .map(|(_, text)| input_bytes(text))
                                .sum::<usize>();
                            entry.insert(commands);
                        }
                    });
                    self.held += bytes;
                    if read.is_none() || !near {
                        let preview = super::wire_preview(&stream);
                        return Err(DropClient::Lost(format!(
                            "the client sent inputs that aren't, or for a tick too far on: \
                             {preview}"
                        )));
                    }
                }
                Ok(())
            }
            _ => {
                let preview = super::wire_preview(line);
                Err(DropClient::Lost(format!(
                    "the client sent a line that isn't one: {preview}"
                )))
            }
        }
    }

    /// Takes `packet` from the client once it has joined; `next` is the next tick to run.
    ///
    /// The packet holds the latest state the client has, and its inputs that haven't come. The
    /// ticks the server hasn't applied before the first tick the packet holds had no inputs. Those
    /// ticks are like the ticks before the one the client went on from once its world came.
    ///
    /// Returns `None` for a packet that isn't one, or that holds inputs past [`AHEAD`]. The inputs
    /// before those are still taken.
    fn read_packet(&mut self, packet: &[u8], next: u64) -> Option<()> {
        let mut lines = std::str::from_utf8(packet).ok()?.lines();
        let (have, first) = lines.next()?.strip_prefix("i ")?.split_once(' ')?;
        let have = match have {
            "-" => None,
            have => Some(tick_of(have)?).filter(|tick| self.texts.contains_key(tick)),
        };
        self.have = self.have.max(have);
        let first = tick_of(first).filter(|&first| first < next + AHEAD)?;
        if first > self.next {
            self.next = first;
            self.inputs = self.inputs.split_off(&first);
            let commands = self.inputs.values().flatten();
            self.held = commands.map(|(_, command)| input_bytes(command)).sum();
        }
        let Self {
            inputs,
            next: applied,
            held: holds,
            newest,
            lead,
            ..
        } = self;
        let mut near = true;
        read_batches(lines, |tick, commands| {
            near &= tick < next + AHEAD;
            if tick < *applied || !near {
                return;
            }
            if let Entry::Vacant(entry) = inputs.entry(tick) {
                *holds += commands
                    .iter()
                    .map(|(_, text)| input_bytes(text))
                    .sum::<usize>();
                entry.insert(commands);
            }
            if newest.is_none_or(|newest| tick > newest) {
                *newest = Some(tick);
                *lead = tick as i64 - next as i64;
            }
        })?;
        near.then_some(())
    }

    /// Fails with `None` if the client's inputs, held for ticks not applied, come to `holds`
    /// bytes, past [`MAX_CLIENT_HELD`]. Warns `net.flooded` then.
    ///
    /// A client with the session's code could otherwise make the server hold what it likes, for
    /// ticks up to [`AHEAD`] on.
    fn flooded(&self, holds: usize) -> std::result::Result<(), DropClient> {
        if holds <= MAX_CLIENT_HELD {
            return Ok(());
        }
        warn!(
            code = codes::NET_FLOODED.as_str(),
            player = self.player,
            held = holds,
            most = MAX_CLIENT_HELD,
            "Dropping a client: it sent {holds} bytes of inputs for ticks the server hasn't \
             applied, past the most it holds, {MAX_CLIENT_HELD}"
        );
        Err(DropClient::Logged(Some(None)))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::Duration;

    use gg_core::math::{DVec3, Vec3};

    use super::super::client::{LATE, LEAD};
    use super::super::link::PROBE_BYTES;
    use super::super::path::{PUNCH, REPROBE};
    use super::super::secure::{self, End::Makes};
    use super::super::tests::{
        Command, Game, MOST_PROBES, Rewinding, SLOW, Score, UNPUNCHED, Unpunched, bystander,
        came_to, until_refused_and_after,
    };
    use super::super::{BUILD, Build, Client, Session, TESTED};
    use super::*;
    use crate::args::Net;
    use crate::dirs::tests::Scratch;
    use crate::ecs::WorldHash;
    use crate::layer::Stack;
    use crate::main_loop::Stepper;
    use crate::reflect::Reflect;
    use crate::testing::{Shared, applying};
    use crate::{
        AnimationParam, AnimationState, AnimationStates, BlendPoint, BodyType, BoxCollider3D,
        CapsuleCollider3D, CharacterController3D, Entity, Model, NavAgent, NavMeshVolume, Owner,
        ParamCondition, ParamTest, ParamValue, Parent, ParticleEmitter, Playback, RigidBody3D,
        SphereCollider3D, StateMotion, StateTransition, Tick, Ticks, Transform, step_animation,
        step_navigation, step_physics,
    };
    use crate::{Context, WorldCells};

    // A game's own code, as `Gate` stands in for a game's resource.
    gg_diag::codes! {
        /// A gate held shut past its wait.
        TEST_GATE = "test.gate";
    }

    /// A run of a [`Game`] over [`SLOW`], stepping ticks by its clock.
    struct Node {
        stack: Stack,
        cx: Context,
        stepper: Stepper,
        clock: Clock,
        last: Instant,
    }

    impl Node {
        fn new(net: &Net, cx: Context) -> Self {
            Self::of(net, cx, Game::default())
        }

        fn of(net: &Net, cx: Context, layer: impl crate::Layer + 'static) -> Self {
            Self::driven(net, cx, layer, Clock::default())
        }

        fn driven(
            net: &Net,
            mut cx: Context,
            layer: impl crate::Layer + 'static,
            clock: Clock,
        ) -> Self {
            let mut stack = Stack::default();
            stack.push_layer(layer);
            let names = stack.names();
            let mut session =
                Session::start(net, TESTED.into(), "Tested", &Build::default(), names)
                    .expect("started");
            session.condition(SLOW);
            session.set_clock(clock.clone());
            stack.session(session);
            stack.attach(&mut cx).expect("loaded");
            let stepper = Stepper::default();
            let last = clock.now();
            Self {
                stack,
                cx,
                stepper,
                clock,
                last,
            }
        }

        fn turn(&mut self) {
            let now = self.clock.now();
            let dt = now - mem::replace(&mut self.last, now);
            if let Some(ticks) = self.stack.net_turn(&mut self.cx, self.stepper.ticks) {
                self.stepper.jump_to(ticks);
            }
            let mut owed = self.stack.paced(dt);
            if self.stack.client_needs_tick(self.stepper.ticks)
                && self.stepper.owed().saturating_add(owed) < Tick::DT
            {
                owed = Tick::DT.saturating_sub(self.stepper.owed());
            }
            let Self {
                stack,
                cx,
                stepper,
                clock,
                ..
            } = self;
            let tick = |tick: crate::Tick| !stack.net_waits(tick.number) && stack.tick(cx, tick);
            stepper.step(owed, tick, || clock.now().saturating_duration_since(now));
            if self.clock.is_driven()
                && let Some(Session::Server(server)) = self.stack.session_mut()
                && !server.states.idle()
            {
                server.send_written(Some(Instant::now() + Duration::from_secs(5)));
            }
        }

        fn queue(&mut self, command: Command) {
            let queue = self.stack.commands_of(0).expect("the game queues commands");
            let queued = queue.push(&command.to_value());
            queued.expect("the game takes its commands");
        }

        fn score(&self) -> [u32; 2] {
            let mut scores = self.cx.world().query::<&Score>();
            scores.next().expect("a score").points
        }

        fn joined(&self) -> bool {
            self.cx.player().is_some() && !self.stack.net_waits(self.stepper.ticks)
        }

        fn client(&mut self) -> &mut super::super::Client {
            match self.stack.session_mut() {
                Some(Session::Client(client)) => client.as_mut(),
                _ => panic!("a client"),
            }
        }

        fn server(&mut self) -> &mut Server {
            match self.stack.session_mut() {
                Some(Session::Server(server)) => server.as_mut(),
                _ => panic!("a server"),
            }
        }
    }

    /// A client numbered `number`, of player `player`, that said hello and is owed its world.
    ///
    /// Its link's other end is returned, with what seals that end's lines, and reads nothing.
    fn owed(number: u64, player: u8) -> (Remote, (std::net::TcpStream, secure::Sealer)) {
        let [(other, other_keys), (stream, keys)] = secure::linked();
        let hangup = Hangup::of(&stream).expect("a hangup");
        let mut link = Link::new(
            stream,
            Vec::new(),
            keys,
            true,
            None,
            Clock::default(),
            CLIENT_READS,
            None,
        )
        .expect("a link");
        link.hello_came();
        let client = Remote {
            number,
            link,
            hangup,
            hello: true,
            slot: None,
            refusals: None,
            #[cfg(feature = "dev")]
            named: (0, 0, 0, 0),
            player: Some(player),
            owed: true,
            due: None,
            inputs: BTreeMap::new(),
            next: 0,
            stream: String::new(),
            held: 0,
            newest: None,
            lead: 0,
            have: None,
            cells: BTreeSet::new(),
            texts: BTreeMap::new(),
        };
        (client, (other, secure::Sealer::new(Arc::new(other_keys))))
    }

    /// Inert clients' other ends, each saying `k` every [`KEEP`](super::super::link::KEEP) as a
    /// live client's writing thread does, until [`end`](Self::end) or a drop.
    ///
    /// So the server hears from each within [`LOST`](super::super::LOST) however slowly the test
    /// runs. Otherwise it loses them for silence, and a player frees for the client meant to be
    /// refused.
    struct Alive {
        stop: std::sync::mpsc::Sender<()>,
        thread: thread::JoinHandle<std::io::Result<()>>,
    }

    impl Alive {
        fn new(mut peers: Vec<(std::net::TcpStream, secure::Sealer)>) -> Self {
            use std::sync::mpsc::{self, RecvTimeoutError};

            use super::super::link::KEEP;

            let (stop, stopped) = mpsc::channel();
            // At once, then each KEEP: setup may have taken longer than the links' silence allows.
            let thread = thread::spawn(move || {
                loop {
                    for (stream, sealer) in &mut peers {
                        sealer.write(stream, b"k\n")?;
                    }
                    if !matches!(stopped.recv_timeout(KEEP), Err(RecvTimeoutError::Timeout)) {
                        return Ok(());
                    }
                }
            });
            Self { stop, thread }
        }

        /// Stops saying `k` and closes the other ends. Fails if the server closed one first.
        fn end(self) -> std::io::Result<()> {
            drop(self.stop);
            self.thread.join().expect("the thread saying k")
        }
    }

    /// Clients owed their worlds that see alike get one world, written and packed once, and
    /// shared by their links.
    #[test]
    fn clients_that_see_alike_share_one_packed_world() {
        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let ([first, second], _others) = {
            let ((first, a), (second, b)) = (owed(0, 0), owed(1, 1));
            ([first, second], [a, b])
        };
        server.clients.extend([first, second]);
        let world = World::default();
        let mut writes = 0;
        let mut write = |_: Option<&Seen>| {
            writes += 1;
            Some(b"gg-snapshot 2\nend\n".to_vec())
        };
        for next in 10..14 {
            server.send_world(&world, &mut write, next);
        }
        assert_eq!(writes, 1, "one world for both");
        let sent = |client: &Remote| !client.owed && client.due.is_some();
        assert!(server.clients.iter().all(sent));
        assert_eq!(server.served[0], 2);
    }

    /// Clients whose world `write` doesn't give stay owed it, and clients owed after them, who see
    /// otherwise, get theirs in the same turn.
    ///
    /// Here player 1 doesn't see player 0's streamed streaming source, and only player 1's world
    /// is written.
    #[test]
    fn a_world_not_written_holds_back_no_other_view_s() {
        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let ((first, _first), (second, _second)) = (owed(0, 0), owed(1, 1));
        server.clients.extend([first, second]);
        let mut world = World::default();
        world.spawn(crate::Cells {
            folder: "cells".to_owned(),
            size: 10.0,
        });
        let source = crate::StreamingSource { radius: 10.0 };
        let owner = crate::Owner { player: 0 };
        world.spawn((Transform::IDENTITY, source, owner, crate::cells::Streamed));
        let hides = |seen: &Seen| seen.hidden.iter().any(|&hidden| hidden);
        let mut writes = 0;
        let mut write = |seen: Option<&Seen>| {
            writes += 1;
            (seen.is_some_and(hides)).then(|| b"gg-snapshot 2\nend\n".to_vec())
        };
        server.send_world(&world, &mut write, 10);
        assert_eq!(writes, 2, "a write for each view");
        let owed: Vec<bool> = server.clients.iter().map(|client| client.owed).collect();
        assert_eq!(owed, [true, false], "only the view written goes");
        assert!(server.clients[1].due.is_some());
    }

    /// A call finds each owed client's view once, however many of the views' worlds aren't
    /// written.
    ///
    /// Here each of 8 clients sees the world otherwise: its player's own streamed source shown,
    /// and the others' hidden. No view's world is written. Finding the clients' views again after
    /// each view not written would walk the world's slots 36 times.
    #[test]
    fn a_call_finds_each_owed_client_s_view_once() {
        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let mut world = World::default();
        world.spawn(crate::Cells {
            folder: "cells".to_owned(),
            size: 10.0,
        });
        let mut ends = Vec::new();
        for player in 0..8u8 {
            let (client, end) = owed(u64::from(player), player);
            server.clients.push(client);
            ends.push(end);
            let at = Transform::from_xyz(f64::from(player) * 100.0, 0.0, 0.0);
            let source = crate::StreamingSource { radius: 10.0 };
            let owner = crate::Owner { player };
            world.spawn((at, source, owner, crate::cells::Streamed));
        }
        let mut views = Vec::new();
        let mut write = |seen: Option<&Seen>| {
            views.push(seen.map(|seen| seen.hidden.clone()));
            None
        };
        server.send_world(&world, &mut write, 10);
        views.sort();
        views.dedup();
        assert_eq!(views.len(), 8, "a write for each view");
        assert_eq!(server.seens, 8, "a walk for each client");
        assert!(server.clients.iter().all(|client| client.owed));
    }

    /// A client has time to take its world through a relay of the default rate, which passes a
    /// stream slower than the client's own link may.
    #[test]
    fn a_relayed_client_has_time_to_take_its_world() {
        let rate = gg_relay::Limits::default().stream.per_second;
        let relayed = Duration::from_secs_f64(f64::from(1 << 20) / rate as f64);
        assert!(relayed < JOIN_PER_MIB, "{relayed:?} for each MiB");
    }

    /// A client whose link doesn't write its world in its time is lost (`net.lost`), and its link
    /// lets go of its world. Meanwhile the next client's world, which wouldn't fit beside it
    /// within the most in flight, is held back.
    ///
    /// Here the slow client's world is random bytes packed to 64 MiB, past what any OS's buffers
    /// take. So its link holds it unsent, as its other end reads nothing. That end says it's there
    /// each 100 ms, so only its time to take its world can lose it before a write's timeout,
    /// [`LOST`](super::super::LOST), and the test fails at half that. Once it's lost, the next
    /// gets its world.
    #[test]
    fn a_client_that_doesn_t_take_its_world_in_its_time_is_lost_and_the_next_gets_its_world() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        // Made first, so only the server's work is timed.
        let mut random = 1u64;
        let text: Vec<u8> = (0..6 << 20)
            .flat_map(|_| crate::ecs::splitmix64(&mut random).to_le_bytes())
            .collect();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        (server.join, server.join_per_mib) = (Duration::from_millis(200), Duration::ZERO);
        let (slow, (mut slow_end, mut sealer)) = owed(0, 0);
        server.clients.push(slow);
        // The slow client's world, then the next's, which is small.
        let mut writes = 0;
        let mut write = |_: Option<&Seen>| {
            writes += 1;
            let small = b"gg-snapshot 2\nend\n";
            Some(if writes == 1 {
                text.clone()
            } else {
                small.to_vec()
            })
        };
        let world = World::default();
        server.send_world(&world, &mut write, 10);
        let sent = Instant::now();
        assert!(server.clients[0].due.is_some(), "sent");
        let flying = server.flying();
        assert!(flying > 64 << 20, "{flying}");
        // It holds the slow client's world, and no other beside it.
        server.most_flying = flying + 1;
        let (next, _next) = owed(1, 1);
        server.clients.push(next);
        let has = |server: &Server, number: u64| {
            let mut clients = server.clients.iter();
            clients
                .find(|client| client.number == number)
                .map(|client| client.owed)
        };
        let (mut tick, mut said) = (11, sent);
        while has(&server, 1) != Some(false) {
            assert!(
                sent.elapsed() < super::super::LOST / 2,
                "the next never got its world"
            );
            if said.elapsed() >= Duration::from_millis(100) {
                // It fails once the slow client is lost, and its connection shut.
                let _ = sealer.write(&mut slow_end, b"k\n");
                said = Instant::now();
            }
            if has(&server, 0).is_some() {
                assert_eq!(has(&server, 1), Some(true), "held back meanwhile");
                assert!(server.flying() <= server.most_flying);
            }
            if let Turn::Send = server.turn(tick) {
                server.send_world(&world, &mut write, tick);
            }
            tick += 1;
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            has(&server, 0),
            None,
            "the next got its world only once the slow one was lost"
        );
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(codes.iter().any(|code| code == "net.lost"), "{codes:?}");
    }

    /// A server keeps its clients' states within its budget in bytes, each state shared by
    /// clients counted once, and its clients play on.
    ///
    /// Here the budget holds two states whole. The oldest go first, and a client whose latest
    /// state went gets its next one whole. Each client goes on taking states, with no desync.
    #[test]
    fn a_server_keeps_its_clients_states_within_their_budget() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let mut cx = Context::seeded(1);
        for _ in 0..4 {
            cx.world_mut().spawn(crate::Name("x".repeat(1 << 12)));
        }
        let mut server = Node::new(&Net::Serve(crate::args::Listen::at("127.0.0.1:0")), cx);
        let address = server.server().listening.expect("listening").to_string();
        let connect = |seed| {
            Node::new(
                &Net::Connect(crate::args::Endpoint::Address(address.clone())),
                Context::seeded(seed),
            )
        };
        let mut clients: Vec<Node> = (2..5).map(connect).collect();
        let kept = |server: &mut Node| {
            let clients = server.server().clients.iter();
            let mut texts: Vec<(*const Base, usize)> = (clients.flat_map(|c| c.texts.values()))
                .map(|text| (Arc::as_ptr(text), text.bytes()))
                .collect();
            texts.sort_unstable();
            texts.dedup();
            texts.iter().map(|&(_, bytes)| bytes).sum::<usize>()
        };
        until(&mut server, &mut clients, |server, clients| {
            clients.iter().all(Node::joined) && kept(server) > 0
        });
        let whole = (server.server().clients.iter())
            .flat_map(|client| client.texts.values())
            .map(|text| text.bytes())
            .max()
            .expect("a state kept");
        let most = 2 * whole;
        server.server().most_kept = most;
        let taken = |clients: &mut [Node]| -> Vec<u64> {
            (clients.iter_mut())
                .map(|client| client.client().corrected[3])
                .collect()
        };
        let before = taken(&mut clients);
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "clients never took enough states: {:?} -> {:?}",
                before,
                taken(&mut clients),
            );
            server.turn();
            for client in &mut clients {
                client.turn();
            }
            let kept = kept(&mut server);
            assert!(kept <= most, "{kept} kept, past {most}");
            let after = taken(&mut clients);
            if before.iter().zip(&after).all(|(b, a)| a - b >= 12) {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let parted = ["net.desync", "net.bad_state", "net.lost"];
        assert!(
            !codes.iter().any(|code| parted.contains(&code.as_str())),
            "{codes:?}"
        );
    }

    /// Turns the server and its clients until `done` holds, failing after 10 seconds.
    fn until(
        server: &mut Node,
        clients: &mut [Node],
        mut done: impl FnMut(&mut Node, &mut [Node]) -> bool,
    ) {
        let start = server.clock.now();
        let wall = Instant::now();
        while !done(server, clients) {
            assert!(
                server.clock.now().saturating_duration_since(start) < Duration::from_secs(10)
                    && wall.elapsed() < Duration::from_secs(30),
                "they never got there"
            );
            if server.clock.is_driven() {
                let direct = clients.iter().all(Node::joined)
                    && (server.server().clients.iter()).all(|c| c.link.path.hears_direct())
                    && clients.iter_mut().all(|c| {
                        (c.client().link.as_ref()).is_some_and(|link| link.path.hears_direct())
                    });
                let step = if direct { 2 } else { 1 };
                server.clock.advance(Duration::from_millis(step));
                server.turn();
                for client in &mut *clients {
                    client.turn();
                }
                if direct {
                    thread::yield_now();
                } else {
                    thread::sleep(Duration::from_millis(1));
                }
            } else {
                server.turn();
                for client in &mut *clients {
                    client.turn();
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// A client's inputs stay within a second of ticks past the server's next tick.
    ///
    /// The inputs held stay within [`MAX_CLIENT_HELD`] bytes, a tick's stream lines among them. A
    /// client is lost at inputs past those limits: ticks however far on, a tick's lines without
    /// end, inputs past the bytes held, or a tick no run reaches. A flood is warned of as
    /// `net.flooded`.
    #[test]
    fn a_client_s_inputs_are_kept_to_a_second_and_their_bytes() {
        let logged = crate::testing::logged();
        let _real_time = crate::testing::real_time();
        let [_other, (stream, keys)] = secure::linked();
        let hangup = Hangup::of(&stream).expect("a hangup");
        let mut link = Link::new(
            stream,
            Vec::new(),
            keys,
            true,
            None,
            Clock::default(),
            CLIENT_READS,
            None,
        )
        .expect("a link");
        link.joined = true;
        let mut client = Remote {
            number: 0,
            link,
            hangup,
            hello: true,
            slot: None,
            refusals: None,
            #[cfg(feature = "dev")]
            named: (0, 0, 0, 0),
            player: Some(0),
            owed: false,
            due: None,
            inputs: BTreeMap::new(),
            next: 10,
            stream: String::new(),
            held: 0,
            newest: None,
            lead: 0,
            have: None,
            cells: BTreeSet::new(),
            texts: BTreeMap::new(),
        };
        let next = 10;
        let packet = |text: &str| text.as_bytes().to_vec();
        assert!(
            client
                .read_packet(&packet("i - 10\nt 10\nt 73\n"), next)
                .is_some()
        );
        assert_eq!(client.inputs.keys().copied().collect::<Vec<_>>(), [10, 73]);
        for far in [
            "i - 10\nt 74\n",
            "i - 74\n",
            "i - 10\nt 9223372036854775808\n",
        ] {
            assert!(client.read_packet(&packet(far), next).is_none(), "{far}");
        }
        assert_eq!(client.inputs.len(), 2);
        let ours = [""; 6];
        assert!(client.read("t 11", ours, next).is_ok());
        assert!(client.read("t 74", ours, next).is_err());
        client.stream.clear();
        let half = format!("c 12 0 String(\"{}\")", "x".repeat(MAX_CLIENT_HELD / 2));
        assert!(client.read(&half, ours, next).is_ok());
        assert_eq!(
            client.read(&half, ours, next),
            Err(DropClient::Logged(Some(None)))
        );
        assert!(logged.codes.try_iter().any(|code| code == "net.flooded"));

        // Whole ticks' inputs count until they apply.
        client.stream.clear();
        let third = format!("c 13 0 String(\"{}\")", "x".repeat(MAX_CLIENT_HELD / 3));
        for line in [third.as_str(), "t 13"] {
            assert!(client.read(line, ours, next).is_ok());
        }
        assert!(client.held > MAX_CLIENT_HELD / 3, "{}", client.held);
        let more = third.replace("c 13", "c 14");
        for line in [more.as_str(), "t 14"] {
            assert!(client.read(line, ours, next).is_ok());
        }
        assert_eq!(
            client.read(&more.replace("c 14", "c 15"), ours, next),
            Err(DropClient::Logged(Some(None)))
        );
        let commands = |client: &Remote| client.inputs.values().flatten().count();
        assert_eq!(commands(&client), 2);
        // In packets too: those whole as the packet came are counted, and the flood is found
        // after.
        let mut flooded = client;
        flooded.held = MAX_CLIENT_HELD;
        let packet = packet("i - 10\nc 20 0 String(\"x\")\nt 20\n");
        assert!(flooded.read_packet(&packet, next).is_some());
        let holds = flooded.held + flooded.stream.len();
        assert_eq!(flooded.flooded(holds), Err(DropClient::Logged(Some(None))));
    }

    /// A server reads its client's lines, and its packets once opened, without a panic at any
    /// bytes.
    ///
    /// It holds the inputs of no tick [`AHEAD`] or more past its next, and its client's stream
    /// within [`MAX_CLIENT_HELD`].
    #[test]
    fn hostile_lines_and_packets_of_a_client_fail_without_a_panic() {
        use super::super::MAX_LINE;
        use super::super::link::read_line;

        let _real_time = crate::testing::real_time();
        let [_other, (stream, keys)] = secure::linked();
        let hangup = Hangup::of(&stream).expect("a hangup");
        let mut link = Link::new(
            stream,
            Vec::new(),
            keys,
            true,
            None,
            Clock::default(),
            CLIENT_READS,
            None,
        )
        .expect("a link");
        link.joined = true;
        let mut client = Remote {
            number: 0,
            link,
            hangup,
            hello: true,
            slot: None,
            refusals: None,
            #[cfg(feature = "dev")]
            named: (0, 0, 0, 0),
            player: Some(1),
            owed: false,
            due: None,
            inputs: BTreeMap::new(),
            next: 10,
            stream: String::new(),
            held: 0,
            newest: None,
            lead: 0,
            have: None,
            cells: BTreeSet::new(),
            texts: BTreeMap::new(),
        };
        let next = 10;
        let add = "Variant(\"Add\", [(\"player\", UInt(1)), (\"points\", UInt(3))])";
        let lines = format!(
            "k\nat 203.0.113.7:40312 192.168.1.5:50123\nheard 0123456789abcdef\njoined 9\n\
             c 12 0 {add}\nc 12 1 UInt(4)\nt 12\nt 13\n"
        );
        let packet = format!("i 8 10\nc 10 0 {add}\nt 10\nt 11\nc 73 0 {add}\nt 73\n");
        let corpus = [lines.as_bytes(), packet.as_bytes(), b"i - 11\n"];
        let ours = [""; 6];
        let (mut taken, mut read) = (0, 0);
        let most = |len: usize| (1 << 20) + 64 * len as u64;
        crate::mutation::fuzz(11, &corpus, 4_000, most, |input| {
            client.link.joined = false;
            (client.inputs, client.stream) = (BTreeMap::new(), String::new());
            (client.next, client.held, client.newest, client.have) = (10, 0, None, None);
            let mut reader = input;
            while let Ok(Some(line)) = read_line(&mut reader, MAX_LINE) {
                match client.read(&line, ours, next) {
                    Ok(()) => taken += 1,
                    Err(_) => break,
                }
                assert!(client.held + client.stream.len() <= MAX_CLIENT_HELD + MAX_LINE);
            }
            read += usize::from(client.read_packet(input, next).is_some());
            let ticks = client.inputs.keys();
            assert!(ticks.max().is_none_or(|&tick| tick < next + AHEAD));
        });
        assert!(taken > 1000 && read > 100, "{taken} lines, {read} packets");
    }

    /// A first handshake message played again makes no client.
    ///
    /// The server answers it, because it holds nothing fresh. A connection becomes a client only
    /// once a frame sealed under the handshake's keys opens.
    #[test]
    fn a_first_handshake_message_played_again_makes_no_client() {
        use super::super::tests::{played_again, recorded_first_message};
        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let address = server.listening.expect("listening");
        let _replayed = played_again(address, &recorded_first_message());
        for next in 0..30 {
            server.turn(next);
            assert!(server.clients.is_empty(), "a replay became a client");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// A server's links keep their places among the handshakes under way until their hellos come.
    ///
    /// Clients hold the code, and are strangers. So the links they make without saying hello hold
    /// no more than handshakes do. A connection past the cap finds itself closed in its handshake.
    #[test]
    fn a_server_s_links_hold_their_places_until_their_hellos() {
        use std::io::{ErrorKind, Write as _};
        use std::net::TcpStream;

        use super::super::handshake::PER_ADDRESS;
        use super::super::secure::Sealer;

        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let address = server.listening.expect("listening");
        // Each says it's there, as its first frame, and nothing more.
        let mut unhello: Vec<(TcpStream, Sealer)> = (0..PER_ADDRESS)
            .map(|_| {
                let mut stream = TcpStream::connect(address).expect("connected");
                let keys =
                    secure::handshake(&mut stream, Makes(&TESTED.code())).expect("a handshake");
                let mut sealer = Sealer::new(Arc::new(keys));
                sealer.write(&mut stream, b"k\n").expect("said it's there");
                (stream, sealer)
            })
            .collect();
        let start = Instant::now();
        let mut next = 0;
        while server.clients.len() < PER_ADDRESS {
            assert!(start.elapsed() < Duration::from_secs(5), "never taken");
            server.turn(next);
            next += 1;
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(server.accepted.under_way(), [PER_ADDRESS, 0]);
        let mut past = TcpStream::connect(address).expect("connected");
        let refused =
            secure::handshake(&mut past, Makes(&TESTED.code())).expect_err("past the cap");
        // Closing a connection with its first message unread resets it on some OSes.
        let closed = matches!(
            refused.kind(),
            ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
        );
        assert!(closed, "{refused}");
        // A hello gives its link's place back.
        let (stream, sealer) = &mut unhello[0];
        let said = super::super::hello(PROTOCOL, "Tested", BUILD, "", "-", 1);
        sealer.write(stream, said.as_bytes()).expect("said hello");
        stream.flush().expect("flushed");
        while !server.clients.iter().any(|client| client.hello) {
            assert!(start.elapsed() < Duration::from_secs(5), "no hello came");
            server.turn(next);
            next += 1;
            thread::sleep(Duration::from_millis(1));
        }
        let hello = server.clients.iter().find(|client| client.hello);
        assert!(hello.is_some_and(|client| client.slot.is_none()));
        assert!(server.accepted.under_way()[0] < PER_ADDRESS);
    }

    /// A client the server drops keeps none of its threads or sockets, however it trickles bytes.
    ///
    /// A dropped link's reading thread reads until the other end closes, or until nothing comes for
    /// twice [`LOST`](super::super::LOST). The server shuts each connection as it drops its client.
    /// So a client that sends a line that isn't one, then a byte now and then, draws a reset
    /// instead of keeping a thread and a socket of the server's, once each time it connects.
    #[test]
    fn a_dropped_client_keeps_none_of_the_server_s_threads() {
        use std::net::TcpStream;

        use super::super::secure::Sealer;
        use super::super::tests::{resets, until_closed};

        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let address = server.listening.expect("listening");
        let mut stream = TcpStream::connect(address).expect("connected");
        let keys = secure::handshake(&mut stream, Makes(&TESTED.code())).expect("a handshake");
        // Its first frame, a line that isn't one, has the server drop it.
        let mut sealer = Sealer::new(Arc::new(keys));
        sealer.write(&mut stream, b"x\n").expect("written");
        let mut next = 0;
        until_closed(&stream, || {
            server.turn(next);
            next += 1;
        });
        let reset = resets(&stream, Duration::from_secs(2));
        assert!(reset, "the server kept reading a client it dropped");
    }

    /// A client whose hello the server refuses reads why, and keeps none of the server's threads.
    ///
    /// The server shuts only the reading side of a client it refuses. Its link's writing thread
    /// writes what was sent before, then the refusal, then shuts the sending side. Here 16 MiB were
    /// sent before the hello, more than the connection holds unread. So the writing thread is still
    /// writing as the server refuses the client, and shutting both sides would lose the refusal.
    #[test]
    fn a_refused_client_reads_why_and_keeps_none_of_the_server_s_threads() {
        use std::io::BufReader;
        use std::net::TcpStream;

        use super::super::MAX_LINE;
        use super::super::link::read_line;
        use super::super::secure::{Opened, Sealer};
        use super::super::tests::resets;

        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let address = server.listening.expect("listening");
        let mut stream = TcpStream::connect(address).expect("connected");
        let keys = secure::handshake(&mut stream, Makes(&TESTED.code())).expect("a handshake");
        let keys = Arc::new(keys);
        let mut sealer = Sealer::new(Arc::clone(&keys));
        sealer.write(&mut stream, b"k\n").expect("said it's there");
        let start = Instant::now();
        let mut next = 0;
        let mut turn = |server: &mut Server| {
            server.turn(next);
            next += 1;
            thread::sleep(Duration::from_millis(1));
        };
        while server.clients.is_empty() {
            assert!(start.elapsed() < Duration::from_secs(5), "never taken");
            turn(&mut server);
        }
        let line = format!("{}\n", "x".repeat((1 << 16) - 1));
        for _ in 0..256 {
            server.clients[0].link.send(line.clone()).expect("sent");
        }
        let said = super::super::hello(PROTOCOL, "Tested", "another-build", "", "-", 1);
        sealer
            .write(&mut stream, said.as_bytes())
            .expect("said hello");
        while !server.clients.is_empty() {
            assert!(start.elapsed() < Duration::from_secs(5), "never refused");
            turn(&mut server);
        }
        stream
            .set_read_timeout(Some(super::super::LOST))
            .expect("a timeout");
        let mut reading = Opened::new(BufReader::new(&stream), keys);
        let mut last = String::new();
        while let Ok(Some(line)) = read_line(&mut reading, MAX_LINE) {
            last = line;
        }
        let shown = &last[..last.len().min(40)];
        assert!(last.starts_with("refused "), "the last line came: {shown}");
        let reset = resets(&stream, Duration::from_secs(2));
        assert!(reset, "the server kept reading a client it refused");
    }

    /// The server counts a client's inputs that apply after their tick, and the most ticks after.
    ///
    /// Inputs applied at their tick aren't late.
    #[test]
    fn a_server_counts_the_inputs_that_came_late() {
        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let [_other, (stream, keys)] = secure::linked();
        let hangup = Hangup::of(&stream).expect("a hangup");
        let mut link = Link::new(
            stream,
            Vec::new(),
            keys,
            true,
            None,
            Clock::default(),
            CLIENT_READS,
            None,
        )
        .expect("a link");
        link.joined = true;
        let inputs = (10..14).map(|tick| (tick, Vec::new()));
        server.clients.push(Remote {
            number: 0,
            link,
            hangup,
            hello: true,
            slot: None,
            refusals: None,
            #[cfg(feature = "dev")]
            named: (0, 0, 0, 0),
            player: Some(0),
            owed: false,
            due: None,
            inputs: inputs.collect(),
            next: 10,
            stream: String::new(),
            held: 0,
            newest: None,
            lead: 0,
            have: None,
            cells: BTreeSet::new(),
            texts: BTreeMap::new(),
        });
        // Ticks 10 and 11's inputs apply at tick 12, 2 and 1 ticks late. 12's and 13's apply at
        // their own ticks.
        for tick in 12..14 {
            server.inputs(tick);
        }
        assert_eq!(server.served[6..], [2, 2]);
        assert!(server.clients[0].inputs.is_empty());
    }

    /// A server and three clients play over a link that slows.
    ///
    /// - Each client predicts its own player exactly once its ticks have applied its commands,
    ///   though the server applies them late.
    /// - Each command applies once, though commands come late, lost and out of order.
    /// - A client's ticks go ahead as the link slows, so inputs come in time again.
    /// - Each client, corrected toward the server's states, comes to the server's world. There is
    ///   no desync, bad command, bad state or client lost.
    #[test]
    fn clients_predict_their_own_player_and_correct_toward_the_server_s_world() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let mut server = Node::new(
            &Net::Serve(crate::args::Listen::at("127.0.0.1:0")),
            Context::seeded(1),
        );
        // A server plays no player but is networked.
        assert_eq!((server.cx.player(), server.cx.networked()), (None, true));
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = |seed| {
            Node::new(
                &Net::Connect(crate::args::Endpoint::Address(address.clone())),
                Context::seeded(seed),
            )
        };
        let mut clients: Vec<Node> = (2..5).map(connect).collect();
        until(&mut server, &mut clients, |_, clients| {
            clients.iter().all(Node::joined)
        });
        let mut players: Vec<u8> = clients
            .iter()
            .filter_map(|client| client.cx.player())
            .collect();
        players.sort_unstable();
        assert_eq!(players, [0, 1, 2]);
        assert!(clients.iter().all(|client| client.cx.networked()));

        // A client's own command runs at its next tick, before the server has the command.
        let first = clients
            .iter()
            .position(|client| client.cx.player() == Some(0));
        let first = &mut clients[first.expect("player 0's")];
        first.queue(Command::Add {
            player: 0,
            points: 1,
        });
        let at = first.stepper.ticks;
        while first.stepper.ticks == at {
            first.turn();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!((first.score(), server.score()), ([1, 0], [0, 0]));

        let mut queued = [1, 0];
        let start = Instant::now();
        let mut slowed = false;
        for turn in 0.. {
            if start.elapsed() >= Duration::from_secs(2) {
                break;
            }
            // The link slows: inputs come late until the clients' ticks have gone ahead.
            if !slowed && start.elapsed() >= Duration::from_secs(1) {
                slowed = true;
                if let Some(Session::Server(server)) = server.stack.session_mut() {
                    let latency = Duration::from_millis(80);
                    server.conditions = Some(Conditions { latency, ..SLOW });
                }
            }
            for client in &mut clients {
                match client.cx.player() {
                    Some(0) => {
                        client.queue(Command::Add {
                            player: 0,
                            points: 1,
                        });
                        queued[0] += 1;
                    }
                    Some(1) if turn % 3 == 0 => {
                        client.queue(Command::Add {
                            player: 1,
                            points: 10,
                        });
                        queued[1] += 10;
                    }
                    _ => {}
                }
                client.turn();
                // Once the client's ticks took all it queued, and its world holds what they took,
                // its own player's points are all it queued. A correction to a state at or past
                // its next tick leaves out the commands the server hadn't applied, until that tick
                // applies them. A turn shorter than a tick may end first. Such states come once the
                // client drops ticks, as when its corrections take longer than a tick on a loaded
                // runner.
                let mine = client.cx.player().map(usize::from).filter(|&mine| mine < 2);
                let taken = client
                    .stack
                    .commands_of(0)
                    .is_some_and(|queue| queue.is_empty());
                let holds = client.client().holds_its_commands();
                if let Some(mine) = mine.filter(|_| taken && holds) {
                    assert_eq!(client.score()[mine], queued[mine], "player {mine}'s");
                }
            }
            server.turn();
            thread::sleep(Duration::from_millis(2));
        }
        until(&mut server, &mut clients, |server, clients| {
            let hash = server.cx.world().hash();
            server.score() == queued
                && clients
                    .iter()
                    .all(|client| client.cx.world().hash() == hash)
        });
        for client in &mut clients {
            assert_eq!(client.score(), queued);
            let [corrections, ..] = client.client().corrected;
            assert!(corrections > 1, "corrected {corrections} times");
        }
        // Ticks go ahead again until inputs come `LEAD` ticks before their ticks run. At real
        // time's pace that is 2 or 3 late, and longer where turns come late, like on a loaded
        // runner.
        until(&mut server, &mut clients, |_, clients| {
            let near = |client: &mut Node| (client.client().lead - LEAD as f64).abs() < 1.0;
            clients.iter_mut().all(near)
        });
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let parted = ["net.desync", "net.bad_command", "net.bad_state", "net.lost"];
        assert!(
            !codes.iter().any(|code| parted.contains(&code.as_str())),
            "{codes:?}"
        );
    }

    /// A client whose world comes a second after the server wrote it starts behind and catches up
    /// at once.
    ///
    /// Within 2.5 s of joining, a second begins in which none of its inputs come more than a few
    /// ticks late. Catching up at its own pace, its inputs would come later than that for some
    /// 3.5 s.
    #[test]
    fn a_client_that_starts_behind_catches_up_at_once() {
        let _real_time = crate::testing::real_time();
        let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
        let mut server = Node::new(&serve, Context::seeded(1));
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let mut clients = [Node::new(&connect, Context::seeded(2))];
        // 150 ms each way, so some 20 ticks there and back.
        let link = Conditions {
            latency: Duration::from_millis(150),
            ..SLOW
        };
        match server.stack.session_mut() {
            Some(Session::Server(server)) => server.conditions = Some(link),
            _ => panic!("a server"),
        }
        clients[0].client().conditions = Some(link);
        fn served(server: &mut Node) -> &mut [u64; 8] {
            match server.stack.session_mut() {
                Some(Session::Server(server)) => &mut server.served,
                _ => panic!("a server"),
            }
        }
        until(&mut server, &mut clients, |server, _| {
            served(server)[0] == 1
        });
        // The world is held a second before the client takes it.
        let held = Instant::now();
        while held.elapsed() < Duration::from_secs(1) {
            server.turn();
            thread::sleep(Duration::from_millis(2));
        }
        until(&mut server, &mut clients, |_, clients| clients[0].joined());
        let joined = Instant::now();
        // Jitter and lost packets make inputs 2 ticks late at most. A stall, like on a loaded
        // runner, makes them later and restarts the second. Caught up at the client's own pace,
        // inputs would be more than `LATE` late for 3.5 s.
        let (mut last, mut late, mut most_late) = (joined, 0, 0);
        let within = Duration::from_millis(2500);
        until(&mut server, &mut clients, |server, _| {
            let served = served(server);
            if served[7] > LATE as u64 {
                (last, late, most_late) = (Instant::now(), late + served[6], served[7]);
                served[6..].fill(0);
            }
            last.elapsed() >= Duration::from_secs(1) || last - joined > within
        });
        let caught_up = last - joined;
        assert!(
            caught_up <= within,
            "{late} ticks' inputs late, the last of them up to {most_late} ticks, {caught_up:?} \
             after it joined"
        );
    }

    /// A server registered only at a relay meets two clients there and plays.
    ///
    /// The clients are given the relay and the code. Each client's command applies everywhere. The
    /// packets go through the relay until each link goes direct.
    #[test]
    fn a_server_and_its_clients_meet_through_a_relay() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let relay = gg_relay::serve("127.0.0.1:0", gg_relay::Limits::default()).expect("a relay");
        let at = relay.address().to_string();
        let listen = crate::args::Listen {
            address: None,
            relay: Some(at.clone()),
        };
        let mut server = Node::new(&Net::Serve(listen), Context::seeded(1));
        let connect = |seed| {
            let endpoint = crate::args::Endpoint::Relay(at.clone());
            Node::new(&Net::Connect(endpoint), Context::seeded(seed))
        };
        let mut clients: Vec<Node> = (2..4).map(connect).collect();
        until(&mut server, &mut clients, |_, clients| {
            clients.iter().all(Node::joined)
        });
        let mut players: Vec<u8> = clients
            .iter()
            .filter_map(|client| client.cx.player())
            .collect();
        players.sort_unstable();
        assert_eq!(players, [0, 1]);
        for client in &mut clients {
            let player = client.cx.player().expect("a player");
            let points = if player == 0 { 1 } else { 10 };
            client.queue(Command::Add { player, points });
        }
        until(&mut server, &mut clients, |server, clients| {
            let hash = server.cx.world().hash();
            server.score() == [1, 10]
                && clients
                    .iter()
                    .all(|client| client.cx.world().hash() == hash)
        });
        assert!(relay.forwarded() > 0);
        // Each link's packets go direct (the server's two and each client's), because no router
        // stands on the loopback.
        let mut direct = 0;
        until(&mut server, &mut clients, |_, _| {
            direct += logged
                .codes
                .try_iter()
                .filter(|code| code == "net.direct")
                .count();
            direct >= 4
        });
        assert_eq!(direct, 4);
        relay.stop();
    }

    /// A client's `at` aims nothing but probes at an address that never answers them.
    ///
    /// Here the server's link to a client is given an `at` naming a third party's socket, as a
    /// client with the code could send. The socket gets only probes, [`PROBE_BYTES`] each, at
    /// most [`MOST_PROBES`]. The client's states go through the relay.
    #[test]
    fn a_client_s_at_aims_only_probes_at_an_address_that_never_answers() {
        let _real_time = crate::testing::real_time();
        let _unpunched = Unpunched::new();
        let relay = gg_relay::serve("127.0.0.1:0", gg_relay::Limits::default()).expect("a relay");
        let at = relay.address().to_string();
        let listen = crate::args::Listen {
            address: None,
            relay: Some(at.clone()),
        };
        let mut server = Node::new(&Net::Serve(listen), Context::seeded(1));
        let endpoint = crate::args::Endpoint::Relay(at);
        let mut clients = [Node::new(&Net::Connect(endpoint), Context::seeded(2))];
        until(&mut server, &mut clients, |_, clients| clients[0].joined());
        let (bystander, aimed) = bystander();
        let Some(Session::Server(serving)) = server.stack.session_mut() else {
            panic!("a server");
        };
        // This test's links ignore the `at`s the other ends send, so packets stay on the relay.
        UNPUNCHED.set(false);
        let link = &mut serving.clients[0].link;
        link.at(&format!("{aimed} {aimed}")).expect("an `at`");
        UNPUNCHED.set(true);
        let start = Instant::now();
        let mut sizes = Vec::new();
        while start.elapsed() < PUNCH + Duration::from_millis(500)
            || sizes.is_empty()
            || server.server().served[1] == 0
        {
            let states = server.server().served[1];
            let late = start.elapsed() >= Duration::from_secs(10);
            assert!(!late, "probes {sizes:?}, {states} states sent");
            server.turn();
            clients[0].turn();
            thread::sleep(Duration::from_millis(2));
            came_to(&bystander, &mut sizes);
        }
        assert!(sizes.iter().all(|&size| size == PROBE_BYTES), "{sizes:?}");
        assert!(sizes.len() <= MOST_PROBES, "{sizes:?}");
        relay.stop();
    }

    /// A client's hello aims nothing but probes at a port that never answers them.
    ///
    /// Here the server's link to a client not through a relay is told the client's packets come
    /// from a third party's port at the client's IP, as a hello naming that port would. The port
    /// gets only probes, [`PROBE_BYTES`] each, one each [`REPROBE`] at most, and none of the
    /// states the server sends the client.
    #[test]
    fn a_client_s_hello_aims_only_probes_at_a_port_that_never_answers() {
        let _real_time = crate::testing::real_time();
        let mut server = Node::new(
            &Net::Serve(crate::args::Listen::at("127.0.0.1:0")),
            Context::seeded(1),
        );
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let endpoint = crate::args::Endpoint::Address(address);
        let mut clients = [Node::new(&Net::Connect(endpoint), Context::seeded(2))];
        until(&mut server, &mut clients, |_, clients| clients[0].joined());
        let (bystander, aimed) = bystander();
        let Some(Session::Server(serving)) = server.stack.session_mut() else {
            panic!("a server");
        };
        serving.clients[0].link.packets_from(aimed.port());
        let states = serving.served[1];
        let start = Instant::now();
        let mut sizes = Vec::new();
        while start.elapsed() < Duration::from_secs(1)
            || sizes.is_empty()
            || server.server().served[1] == states
        {
            let sent = server.server().served[1] - states;
            let late = start.elapsed() >= Duration::from_secs(10);
            assert!(!late, "probes {sizes:?}, {sent} states sent");
            server.turn();
            clients[0].turn();
            thread::sleep(Duration::from_millis(2));
            came_to(&bystander, &mut sizes);
        }
        let most = start.elapsed().as_millis() / REPROBE.as_millis() + 1;
        came_to(&bystander, &mut sizes);
        assert!(sizes.iter().all(|&size| size == PROBE_BYTES), "{sizes:?}");
        assert!(sizes.len() as u128 <= most, "{sizes:?}");
    }

    /// A client's `heard` that doesn't name a challenge in 16 hex digits drops the client, saying
    /// why.
    ///
    /// One naming a challenge the server's link never sent proves nothing and is no fault.
    #[test]
    fn a_client_s_bad_heard_drops_it() {
        let _real_time = crate::testing::real_time();
        let [_other, (stream, keys)] = secure::linked();
        let hangup = Hangup::of(&stream).expect("a hangup");
        let link = Link::new(
            stream,
            Vec::new(),
            keys,
            true,
            None,
            Clock::default(),
            CLIENT_READS,
            None,
        )
        .expect("a link");
        let mut client = Remote {
            number: 0,
            link,
            hangup,
            hello: true,
            slot: None,
            refusals: None,
            #[cfg(feature = "dev")]
            named: (0, 0, 0, 0),
            player: Some(0),
            owed: false,
            due: None,
            inputs: BTreeMap::new(),
            next: 10,
            stream: String::new(),
            held: 0,
            newest: None,
            lead: 0,
            have: None,
            cells: BTreeSet::new(),
            texts: BTreeMap::new(),
        };
        let ours = [""; 6];
        assert_eq!(client.read("heard 0123456789abcdef", ours, 10), Ok(()));
        let why = "the other end's `heard` isn't one: heard 12".to_owned();
        assert_eq!(
            client.read("heard 12", ours, 10),
            Err(DropClient::Lost(why))
        );
    }

    /// A client's `joined` is taken only once after its world has gone, with a valid tick.
    ///
    /// Premature, duplicate, malformed, and oversized `joined` lines are rejected without setting
    /// `joined` or interpolating the line's payload into logs.
    #[test]
    fn a_client_s_premature_duplicate_or_malformed_joined_is_rejected() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct MaxField(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for MaxField {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                struct Measure<'a>(&'a AtomicUsize);
                impl tracing::field::Visit for Measure<'_> {
                    fn record_str(&mut self, _: &tracing::field::Field, value: &str) {
                        self.0.fetch_max(value.len(), Ordering::Relaxed);
                    }
                    fn record_debug(
                        &mut self,
                        _: &tracing::field::Field,
                        value: &dyn std::fmt::Debug,
                    ) {
                        let len = format!("{value:?}").len();
                        self.0.fetch_max(len, Ordering::Relaxed);
                    }
                }
                event.record(&mut Measure(&self.0));
            }
        }

        let _real_time = crate::testing::real_time();
        let max_logged = Arc::new(AtomicUsize::new(0));
        let _logged = crate::testing::logged_with(MaxField(Arc::clone(&max_logged)));
        let [_other, (stream, keys)] = secure::linked();
        let hangup = Hangup::of(&stream).expect("a hangup");
        let link = Link::new(
            stream,
            Vec::new(),
            keys,
            true,
            None,
            Clock::default(),
            CLIENT_READS,
            None,
        )
        .expect("a link");
        let mut client = Remote {
            number: 0,
            link,
            hangup,
            hello: false,
            slot: None,
            refusals: None,
            #[cfg(feature = "dev")]
            named: (0, 0, 0, 0),
            player: None,
            owed: false,
            due: None,
            inputs: BTreeMap::new(),
            next: 10,
            stream: String::new(),
            held: 0,
            newest: None,
            lead: 0,
            have: None,
            cells: BTreeSet::new(),
            texts: BTreeMap::new(),
        };
        let ours = [""; 6];
        let huge = format!("joined {}", "x".repeat(64 << 10));

        // Pre-hello: rejected.
        assert!(client.read("joined 10", ours, 10).is_err());
        assert!(!client.link.joined);

        // Post-hello, before world is sent (both before and after player assignment): rejected.
        client.hello = true;
        client.owed = true;
        assert!(client.read("joined 10", ours, 10).is_err());
        assert!(!client.link.joined);
        client.player = Some(0);
        assert!(client.read("joined 10", ours, 10).is_err());
        assert!(!client.link.joined);

        // After world is sent: malformed and oversized lines are rejected cleanly.
        client.owed = false;
        for bad in ["joined", "joined abc", "joined 9223372036854775808", &huge] {
            let Err(DropClient::Lost(why)) = client.read(bad, ours, 10) else {
                panic!("accepted bad joined");
            };
            assert!(why.len() < 256, "bounded reason: {}", why.len());
            assert!(!client.link.joined);
        }

        // Valid `joined` transitions once.
        assert_eq!(client.read("joined 10", ours, 10), Ok(()));
        assert!(client.link.joined);

        // Duplicate `joined` (normal or oversized) is rejected.
        for dup in ["joined 10", &huge] {
            let Err(DropClient::Lost(why)) = client.read(dup, ours, 10) else {
                panic!("accepted duplicate joined");
            };
            assert!(why.len() < 256, "bounded reason: {}", why.len());
        }
        assert!(
            max_logged.load(Ordering::Relaxed) < 1024,
            "oversized payload reached logs: {}",
            max_logged.load(Ordering::Relaxed)
        );
    }

    /// A packet claiming a `have` tick the server doesn't keep for the client is ignored, leaving
    /// its saved base snapshots and later delta compression intact.
    #[test]
    fn a_forged_have_tick_leaves_delta_compression_intact() {
        let _real_time = crate::testing::real_time();
        let mut server = Node::new(
            &Net::Serve(crate::args::Listen::at("127.0.0.1:0")),
            Context::seeded(1),
        );
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let endpoint = crate::args::Endpoint::Address(address);
        let mut clients = [Node::new(&Net::Connect(endpoint), Context::seeded(2))];

        // Run until the client has acknowledged at least one state and delta compression keeps
        // unchanged tables (`served[5] > 0`).
        until(&mut server, &mut clients, |server, clients| {
            clients[0].joined()
                && matches!(
                    server.stack.session_mut(),
                    Some(Session::Server(s))
                        if s.clients[0].have.is_some() && s.served[5] > 0
                )
        });

        let (before_have, before_kept) = match server.stack.session_mut() {
            Some(Session::Server(serving)) => {
                let remote = &mut serving.clients[0];
                let before_have = remote.have.expect("acknowledged a state");
                assert!(remote.texts.contains_key(&before_have));
                let forged = format!("i {} {}\n", (1u64 << 47) - 1, remote.next);
                assert_eq!(
                    remote.read_packet(forged.as_bytes(), serving.served[1] * STATES + remote.next),
                    Some(())
                );
                assert_eq!(remote.have, Some(before_have), "forged have ignored");
                assert!(
                    remote.texts.contains_key(&before_have),
                    "saved base snapshot retained"
                );
                (before_have, serving.served[5])
            }
            _ => panic!("a server"),
        };

        // Subsequent states and valid `have` packets advance `have` and continue delta compression.
        until(&mut server, &mut clients, |server, _| {
            matches!(
                server.stack.session_mut(),
                Some(Session::Server(s))
                    if s.clients[0].have.is_some_and(|have| have > before_have)
                        && s.served[5] > before_kept
            )
        });
    }

    /// A client's command naming another client's player is refused.
    ///
    /// The server refuses it, and so does the client as it predicts it. The client's command for
    /// its own player applies.
    #[test]
    fn a_client_s_command_for_another_s_player_is_refused() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let mut server = Node::new(
            &Net::Serve(crate::args::Listen::at("127.0.0.1:0")),
            Context::seeded(1),
        );
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = |seed| {
            Node::new(
                &Net::Connect(crate::args::Endpoint::Address(address.clone())),
                Context::seeded(seed),
            )
        };
        let mut clients: Vec<Node> = (2..4).map(connect).collect();
        until(&mut server, &mut clients, |_, clients| {
            clients.iter().all(Node::joined)
        });
        let second = clients
            .iter()
            .position(|client| client.cx.player() == Some(1));
        let second = &mut clients[second.expect("player 1's")];
        second.queue(Command::Add {
            player: 0,
            points: 100,
        });
        second.queue(Command::Add {
            player: 1,
            points: 10,
        });
        until(&mut server, &mut clients, |server, clients| {
            let hash = server.cx.world().hash();
            server.score() == [0, 10]
                && clients
                    .iter()
                    .all(|client| client.cx.world().hash() == hash)
        });
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(
            codes.iter().any(|code| code == "net.bad_command"),
            "{codes:?}"
        );
        assert!(!codes.iter().any(|code| code == "net.lost"), "{codes:?}");
    }

    /// A scene is the server's to choose. A client's input that chooses one is refused, whichever
    /// player the client is, and changes nothing.
    #[test]
    fn a_client_s_scene_is_refused() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let mut server = Node::new(
            &Net::Serve(crate::args::Listen::at("127.0.0.1:0")),
            Context::seeded(1),
        );
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let mut clients = vec![Node::new(&connect, Context::seeded(2))];
        until(&mut server, &mut clients, |_, clients| clients[0].joined());
        assert_eq!(clients[0].cx.player(), Some(0));
        let scene = crate::Event::OpenScene("scenes/next.ron");
        let client = &mut clients[0];
        let _ = client.stack.event(&mut client.cx, &scene);
        client.queue(Command::Add {
            player: 0,
            points: 10,
        });
        until(&mut server, &mut clients, |server, _| {
            server.score() == [10, 0]
        });
        assert_eq!(server.cx.world().scenes_refused(), 0, "none was looked for");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(
            codes.iter().any(|code| code == "net.bad_command"),
            "{codes:?}"
        );
    }

    /// A client given a code other than the server's is refused in its handshake.
    ///
    /// Both the server and the client itself refuse. The client tries again only after
    /// [`REFUSED`](super::super::REFUSED). A client given the server's code joins.
    #[test]
    fn a_client_given_another_code_is_refused() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let mut server = Node::new(
            &Net::Serve(crate::args::Listen::at("127.0.0.1:0")),
            Context::seeded(1),
        );
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        // The server's app and layers, so only the code differs.
        let (other, layers) = (
            "0000-0000-0000-0000-0000".parse(),
            server.stack.names().to_vec(),
        );
        let other = other.expect("a code");
        let endpoint = crate::args::Endpoint::Address(address.clone());
        let stranger = Client::start(&endpoint, other, "Tested", BUILD, &layers);
        let mut stranger = stranger.expect("started");
        let mut refused = 0;
        until_refused_and_after(|| {
            server.turn();
            assert!(matches!(stranger.turn(), Turn::None));
            let codes = logged.codes.try_iter();
            refused += codes.filter(|code| code == "net.refused").count();
            refused
        });
        // One refusal from each side.
        assert_eq!(refused, 2);
        let mut clients = [Node::new(
            &Net::Connect(crate::args::Endpoint::Address(address)),
            Context::seeded(2),
        )];
        until(&mut server, &mut clients, |_, clients| clients[0].joined());
    }

    /// A server of `game`, rooted at `dir`, and where its clients connect.
    fn serving(dir: &Path, game: Game) -> (Node, Net) {
        let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
        let mut server = Node::of(&serve, Context::seeded(1).root(dir), game);
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        (server, connect)
    }

    /// A client's world takes its server's saves, so its scripts load what the server's do. The
    /// client writes no saves file, though: its own file stays as it was, and it says so once
    /// (`script.unsaved`).
    #[test]
    fn a_client_writes_no_saves_file_while_its_world_takes_its_server_s_saves() {
        use super::super::tests::{OWN_SAVES, spin};
        use crate::luau::saves;

        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        // The server's scripts save as `served`, which the client's never do.
        let served = spin(1, true).replace("\"spun\"", "\"served\"");
        let (server_dir, game) = Game::scripted("net-client-saves-server", &served);
        let (mut server, connect) = serving(&server_dir.0, game);
        let (client_dir, game) = Game::scripted("net-client-saves-client", &spin(1, true));
        let state = client_dir.0.join("state");
        fs::create_dir_all(&state).expect("a directory");
        let file = state.join(saves::FILE);
        fs::write(&file, OWN_SAVES).expect("written");
        let mut cx = Context::seeded(2).root(&client_dir.0);
        cx.keep_state_in(state);
        let mut clients = [Node::of(&connect, cx, game)];
        until(&mut server, &mut clients, |_, clients| clients[0].joined());
        let took = saves::line(clients[0].cx.world()).unwrap_or_default();
        assert!(took.contains("served"), "the server's saves: {took}");
        let joined = clients[0].stepper.ticks;
        until(&mut server, &mut clients, |_, clients| {
            clients[0].stepper.ticks > joined + 10
        });
        let read = fs::read_to_string(&file).expect("a file");
        assert_eq!(read, OWN_SAVES, "the client's own, as it was");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let unsaved = codes.iter().filter(|code| *code == "script.unsaved");
        assert_eq!(unsaved.count(), 1, "the client's, once: {codes:?}");
    }

    /// A server whose clock turns a mod off plays on without it, and so does a client. Neither
    /// leaves its session. The server's states correct a client that runs a mod its server doesn't,
    /// or the other way round, so its count stays near the server's.
    #[test]
    fn a_server_or_client_past_a_mod_s_deadline_plays_on_in_its_session() {
        use super::super::tests::{installed_tally, modded, tallied};

        let _real_time = crate::testing::real_time();
        let installed = installed_tally("net-served-deadline");
        for served in [true, false] {
            let logged = crate::testing::logged();
            let (cx, game) = modded(&installed, 1);
            let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
            let mut server = Node::of(&serve, cx, game);
            let address = server.server().listening.expect("listening").to_string();
            let connect = Net::Connect(crate::args::Endpoint::Address(address));
            let (cx, game) = modded(&installed, 2);
            let mut clients = [Node::of(&connect, cx, game)];
            until(&mut server, &mut clients, |_, clients| clients[0].joined());
            let late = match served {
                true => &server,
                false => &clients[0],
            };
            late.cx.script.mods.limit_deadline(Some(Duration::ZERO));
            let at = server.stepper.ticks;
            until(&mut server, &mut clients, |server, _| {
                server.stepper.ticks > at + 150
            });
            let off = [&server, &clients[0]].map(|run| run.cx.script.mods.any_off());
            assert_eq!(off, [served, !served]);
            // Panics if the client left its session.
            clients[0].client();
            let (ours, theirs) = (tallied(&server.cx), tallied(&clients[0].cx));
            let apart = (ours - theirs).abs();
            assert!(apart < 75.0, "{ours} and {theirs}, after 150 ticks");
            let codes: Vec<String> = logged.codes.try_iter().collect();
            let count = |code: &str| codes.iter().filter(|logged| *logged == code).count();
            assert_eq!(count("mod.deadline"), 1, "{codes:?}");
            for code in ["net.mod_deadline", "net.desync", "net.lost"] {
                assert_eq!(count(code), 0, "{codes:?}");
            }
        }
    }

    /// A client runs its own scripts, never its server's text, which a stranger may have written.
    /// It warns `net.scripts_differ` where they differ.
    #[test]
    fn a_client_runs_its_own_scripts_whatever_its_server_s_hold() {
        use super::super::tests::spin;

        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let (server_dir, game) = Game::scripted("net-own-scripts-server", &spin(1, false));
        let (mut server, connect) = serving(&server_dir.0, game);
        let (client_dir, game) = Game::scripted("net-own-scripts-client", &spin(100, false));
        let cx = Context::seeded(2).root(&client_dir.0);
        let mut clients = [Node::of(&connect, cx, game)];
        let own = clients[0].cx.script.hosts.applied();
        assert_ne!(own, server.cx.script.hosts.applied());
        until(&mut server, &mut clients, |_, clients| clients[0].joined());
        assert_eq!(
            clients[0].cx.script.hosts.applied(),
            own,
            "the client's own"
        );
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let differ = codes.iter().filter(|code| *code == "net.scripts_differ");
        assert_eq!(differ.count(), 1, "{codes:?}");
    }

    /// A server's full ring reuses its memory: the copy it writes states from shares none of the
    /// ring, so no tick copies the world afresh.
    #[test]
    fn a_server_s_full_ring_reuses_its_memory() {
        let _real_time = crate::testing::real_time();
        let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
        let mut server = Node::of(&serve, Context::seeded(1), Rewinding(6));
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let mut clients = [Node::of(&connect, Context::seeded(2), Rewinding(6))];
        until(&mut server, &mut clients, |_, clients| clients[0].joined());
        let at = server.stepper.ticks + 20;
        until(&mut server, &mut clients, |server, _| {
            let shared = crate::rewind::shared(server.cx.world());
            assert_eq!(shared, 0, "tick {}", server.stepper.ticks);
            server.stepper.ticks >= at
        });
    }

    /// A [`Players`] command: moves player `player`'s streaming source to x `x`.
    #[derive(Clone, Copy, Debug, Reflect)]
    struct Move {
        player: u8,
        x: f32,
    }

    /// The cells [`project`](crate::cells::tests::project) makes, 10 units on a side, with a
    /// streaming source for each of players 0 and 1.
    ///
    /// The streaming sources have radius 10, start at x 5 and 35, and are moved by commands. With
    /// each move, cell 0's entity, if it's in, moves a unit up, so cell 0 keeps it as it goes out.
    struct Players;

    impl crate::Layer for Players {
        fn attach(&mut self, cx: &mut Context) {
            let world = cx.world_mut();
            world.spawn(crate::Cells {
                folder: "cells".to_owned(),
                size: 10.0,
            });
            for (player, x) in [(0, 5.0), (1, 35.0)] {
                let at = crate::Transform {
                    translation: (gg_core::math::Vec3::new(x, 0.0, 0.0)).as_dvec3(),
                    ..crate::Transform::IDENTITY
                };
                let source = crate::StreamingSource { radius: 10.0 };
                world.spawn((at, source, crate::Owner { player }));
            }
        }

        fn ticks(&mut self) -> Option<Ticks> {
            Some(applying(Vec::new(), |world, _, moves| {
                for Move { player, x } in moves.drain(..) {
                    let mut owned = world.query::<(crate::Entity, &crate::Owner)>();
                    let source = owned.find(|(_, owner)| owner.player == player);
                    let Some(source) = source.map(|(source, _)| source) else {
                        continue;
                    };
                    let at = world.get_mut::<crate::Transform>(source).expect("placed");
                    at.translation.x = f64::from(x);
                    if let Some(zero) = world.entity(crate::cells::tests::id_of(0)) {
                        let at = world.get_mut::<crate::Transform>(zero).expect("placed");
                        at.translation.y += 1.0;
                    }
                }
            }))
        }
    }

    /// A server brings cells in and out around its clients' streaming sources and sends each client
    /// only what it sees.
    ///
    /// Each client also gets its cells' state. What the cells that are out keep stays on the
    /// server. Each client hashes like the server's view for it, though its own ticks bring no cell
    /// in. A client joining late has no cell's entities or file while it has no streaming source.
    #[test]
    fn a_server_s_clients_get_their_own_cells() {
        use crate::cells::CellState;
        use crate::cells::tests::{id_of, project, xs};
        use crate::dirs::tests::Scratch;

        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let dir = Scratch::new("server-cells");
        let root = project(&dir.0);
        let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
        let mut server = Node::of(&serve, Context::seeded(1).root(&root), Players);
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let node = |seed| Node::of(&connect, Context::seeded(seed).root(&root), Players);
        let mut clients = vec![node(2), node(3)];
        until(&mut server, &mut clients, |_, clients| {
            clients.iter().all(Node::joined)
        });
        clients.sort_by_key(|client| client.cx.player());
        assert_eq!(clients[1].cx.player(), Some(1));
        // Whether each client holds the cells it sees, and hashes like the server's view for it.
        let viewing = |server: &Node, clients: &[Node], cells: &[&[i32]]| {
            let world = server.cx.world();
            clients.iter().zip(cells).all(|(client, &cells)| {
                let theirs = client.cx.world();
                let had = theirs.cells_in().collect();
                let player = client.cx.player().expect("a player");
                let seen = world.seen_by(player, &had);
                xs(theirs) == cells && theirs.hash() == world.hash_seen(Some(&seen))
            })
        };
        // Each step holds its move, the server's cells in, and the cells players 0 and 1 see.
        // Player 1's streaming source, at x 35, keeps cell 1 in on the server (within its radius
        // and half a cell) but doesn't see it. Player 0's streaming source, at x 24, still sees
        // cell 0.
        type Step = (Option<Move>, &'static [i32], [&'static [i32]; 2]);
        let walk: [Step; 4] = [
            (None, &[0, 1, 2, 3], [&[0, 1], &[2, 3]]),
            (
                Some(Move {
                    player: 0,
                    x: 100.0,
                }),
                &[1, 2, 3],
                [&[], &[2, 3]],
            ),
            (
                Some(Move { player: 0, x: 5.0 }),
                &[0, 1, 2, 3],
                [&[0, 1], &[2, 3]],
            ),
            (
                Some(Move { player: 0, x: 24.0 }),
                &[0, 1, 2, 3],
                [&[0, 1, 2, 3], &[2, 3]],
            ),
        ];
        let mut walk = walk.into_iter();
        let mut step = |server: &mut Node, clients: &mut [Node]| {
            let (moved, all, cells) = walk.next().expect("a step");
            if let Some(moved) = moved {
                let queue = clients[0].stack.commands_of(0).expect("a queue");
                queue.push(&moved.to_value()).expect("queued");
            }
            until(server, clients, |server, clients| {
                xs(server.cx.world()) == all && viewing(server, clients, &cells)
            });
            for client in &*clients {
                let world = client.cx.world();
                let state = world.resource::<CellState>().expect("streamed");
                assert!(state.kept.is_empty() && state.files.is_empty(), "{state:?}");
                for cell in 0..4 {
                    let shown = world.entity(id_of(cell)).is_some();
                    assert_eq!(shown, xs(world).contains(&cell), "cell {cell}'s entity");
                }
            }
        };
        step(&mut server, &mut clients[..]);
        step(&mut server, &mut clients[..]);
        let state = server.cx.world().resource::<CellState>().expect("streamed");
        assert_eq!(state.kept.len(), 1, "cell 0's, kept on the server");

        // A third client, without a streaming source.
        clients.push(node(4));
        until(&mut server, &mut clients, |_, clients| clients[2].joined());
        let late = &clients[2];
        assert_eq!(late.cx.player(), Some(2));
        assert!((0..4).all(|cell| late.cx.world().entity(id_of(cell)).is_none()));
        let cell_file = |file: &crate::scene_files::SceneFile| file.author.starts_with("cells/");
        assert!(server.cx.scene.scenes.cached.iter().any(cell_file));
        assert!(!late.cx.scene.scenes.cached.iter().any(cell_file));
        let state = late.cx.world().resource::<CellState>();
        assert_eq!(state, Some(&CellState::default()));
        step(&mut server, &mut clients[..]);
        step(&mut server, &mut clients[..]);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let parted = [
            "net.desync",
            "net.bad_command",
            "net.bad_state",
            "net.lost",
            "snapshot.hash",
        ];
        assert!(
            !codes.iter().any(|code| parted.contains(&code.as_str())),
            "{codes:?}"
        );
    }

    /// A resource that saves once its lock is free.
    ///
    /// It waits while the test holds the lock, for at most 5 s.
    #[derive(Clone, Default)]
    struct Gate(Arc<std::sync::Mutex<()>>);

    impl crate::ecs::Saved for Gate {
        const NAME: &'static str = "Gate";

        fn save(&self, _: &World) -> Result<String> {
            let start = Instant::now();
            while self.0.try_lock().is_err() {
                if start.elapsed() > Duration::from_secs(5) {
                    return Err(gg_core::Error::new(TEST_GATE, "held for 5 s"));
                }
                thread::sleep(Duration::from_millis(1));
            }
            Ok("open".to_owned())
        }

        fn load(_: &str, _: &World) -> Result<Self> {
            Ok(Self::default())
        }
    }

    /// A world of a [`Gate`], an entity that moves each tick, and one that stays.
    struct Gated(Gate);

    impl crate::Layer for Gated {
        fn attach(&mut self, cx: &mut Context) {
            let world = cx.world_mut();
            world.register_saved::<Gate>().expect("registered");
            world.insert_resource(self.0.clone());
            world.spawn(crate::Transform::IDENTITY);
            world.spawn(crate::Owner { player: 7 });
        }

        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::each(|world, _| {
                for at in world.query_mut::<&mut crate::Transform>() {
                    at.translation.x += 1.0;
                }
            }))
        }
    }

    /// States are written on a thread of the server's own.
    ///
    /// While the thread waits, ticks send no states, and the server counts those ticks. Once the
    /// thread is done, states go on after every [`STATES`]th tick. Each is against the latest
    /// state the client has, without a desync or bad state.
    #[test]
    fn states_are_written_on_a_thread_of_the_server_s_own() {
        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let gate = Gate::default();
        let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
        let mut server = Node::of(&serve, Context::seeded(1), Gated(gate.clone()));
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let mut clients = [Node::of(
            &connect,
            Context::seeded(2),
            Gated(Gate::default()),
        )];
        let served = |server: &mut Node| match server.stack.session_mut() {
            Some(Session::Server(server)) => server.served,
            _ => panic!("a server"),
        };
        let taken = |client: &mut Node| client.client().corrected[3];
        until(&mut server, &mut clients, |_, clients| {
            clients[0].joined() && taken(&mut clients[0]) > 0
        });
        let held = gate.0.lock().expect("unpoisoned");
        let (ticks, [_, sent, _, skipped, ..]) = (server.stepper.ticks, served(&mut server));
        until(&mut server, &mut clients, |server, _| {
            server.stepper.ticks >= ticks + 16
        });
        let [_, held_sent, _, held_skipped, ..] = served(&mut server);
        // At most the states of the tick the thread was given are sent. The 8 or so of 16 ticks
        // that would have sent states are skipped.
        assert!(held_sent <= sent + 1, "sent {held_sent} for {sent}");
        assert!(
            held_skipped >= skipped + 7,
            "skipped {held_skipped} for {skipped}"
        );
        drop(held);
        let had = taken(&mut clients[0]);
        until(&mut server, &mut clients, |_, clients| {
            taken(&mut clients[0]) >= had + 16
        });
        let [_, _, _, _, written, kept, ..] = served(&mut server);
        assert!(
            kept > 0 && written > 0,
            "wrote {written} tables, kept {kept}"
        );
        // States come only after every second tick. The server keeps those from the latest the
        // client has on.
        let sent: Vec<u64> = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.clients[0].texts.keys().copied().collect(),
            _ => panic!("a server"),
        };
        assert!(
            !sent.is_empty() && sent.iter().all(|tick| tick.is_multiple_of(STATES)),
            "{sent:?}"
        );
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let parted = ["net.desync", "net.bad_state", "net.lost", "test.gate"];
        assert!(
            !codes.iter().any(|code| parted.contains(&code.as_str())),
            "{codes:?}"
        );
    }

    /// An [`Arena`] command: player `player`'s fox walks at `x` and `z` units a second.
    #[derive(Reflect)]
    struct Walk {
        player: u8,
        x: f32,
        z: f32,
    }

    /// A networked 3D world of three foxes pushing a ball on a floor.
    ///
    /// Two foxes walk by their players' [`Walk`]s, and a third is steered over the navmesh. A state
    /// machine plays each skinned model: standing, or walking blended with running by speed. An
    /// emitter bursts every half second.
    struct Arena {
        root: PathBuf,
        fox: Option<Model>,
        /// What each tick's latest run left.
        hashes: Hashes,
    }

    type Hashes = Shared<BTreeMap<u64, Ticked>>;

    /// What a tick's run of an [`Arena`] left: the world's hash, where the foxes are (player 0's,
    /// player 1's, then the steered one's), and where the ball is.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Ticked {
        hash: WorldHash,
        foxes: [Vec3; 3],
        ball: Vec3,
    }

    impl Arena {
        /// Makes an arena of the Fox's files in `root` ([`fox_files`]) that keeps its hashes in
        /// `hashes`.
        fn new(root: &Path, hashes: Hashes) -> Self {
            let (root, fox) = (root.to_owned(), None);
            Self { root, fox, hashes }
        }
    }

    impl crate::Layer for Arena {
        fn load(&mut self, cx: &mut Context) -> Result<()> {
            let fox = cx.add_model("fox", self.root.join("Fox.gltf"));
            self.fox = Some(fox.expect("the Fox reads"));
            Ok(())
        }

        fn attach(&mut self, cx: &mut Context) {
            let fox = self.fox.expect("loaded");
            let world = cx.world_mut();
            let floor = Transform {
                translation: DVec3::new(0.0, -0.5, 0.0),
                scale: Vec3::new(16.0, 1.0, 16.0),
                ..Transform::IDENTITY
            };
            let fixed = RigidBody3D {
                body_type: BodyType::Static,
                ..RigidBody3D::default()
            };
            world.spawn((floor, fixed, BoxCollider3D::default()));
            let volume = NavMeshVolume {
                size: Vec3::new(16.0, 4.0, 16.0),
                ..NavMeshVolume::default()
            };
            world.spawn((Transform::IDENTITY, volume));
            let ball = SphereCollider3D {
                radius: 0.4,
                ..SphereCollider3D::default()
            };
            world.spawn((at(0.0, 0.4, 0.0), RigidBody3D::default(), ball));
            for (i, x) in [0.0, 3.0, -3.0].into_iter().enumerate() {
                let capsule = CapsuleCollider3D {
                    height: 1.0,
                    radius: 0.35,
                    friction: 0.0,
                    ..CapsuleCollider3D::default()
                };
                let character = CharacterController3D::default();
                let body = world.spawn((at(x, 0.5, -3.0), capsule, character));
                let steered = if i < 2 {
                    world.insert(body, Owner { player: i as u8 })
                } else {
                    let agent = NavAgent {
                        speed: 3.0,
                        radius: 0.35,
                        ..NavAgent::default()
                    };
                    world.insert(body, agent)
                };
                // The model's units are centimeters, and its feet go at the capsule's foot.
                let feet = Transform {
                    translation: DVec3::new(0.0, -0.5, 0.0),
                    scale: Vec3::splat(0.02),
                    ..Transform::IDENTITY
                };
                let model = fox.spawn(world, feet);
                let driven = steered.and_then(|()| world.insert(model, fox_states()));
                driven
                    .and_then(|()| world.set_parent(model, Some(body)))
                    .expect("just spawned");
            }
            let emitter = ParticleEmitter {
                rate: 0.0,
                burst_size: 8,
                ..ParticleEmitter::default()
            };
            world.spawn((Transform::IDENTITY, emitter));
        }

        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::new(Playing {
                walks: Vec::new(),
                hashes: self.hashes.clone(),
            }))
        }
    }

    /// [`Arena`]'s ticker, whose walks the run's sessions fill.
    struct Playing {
        walks: Vec<Walk>,
        hashes: Hashes,
    }

    impl crate::Ticker for Playing {
        fn tick(&mut self, world: &mut World, tick: Tick) {
            for walk in self.walks.drain(..) {
                let foxes = world.query_mut::<(&Owner, &mut CharacterController3D)>();
                for (owner, character) in foxes {
                    if owner.player == walk.player {
                        (character.velocity.x, character.velocity.z) = (walk.x, walk.z);
                    }
                }
            }
            if tick.number.is_multiple_of(15) {
                let ball = ball_at(world);
                for agent in world.query_mut::<&mut NavAgent>() {
                    agent.destination = Some(ball);
                }
            }
            if tick.number.is_multiple_of(30) {
                for emitter in world.query_mut::<&mut ParticleEmitter>() {
                    emitter.burst_count += 1;
                }
            }
            step_navigation(world);
            let speeds: Vec<(Entity, f32)> = (world.query::<(Entity, &CharacterController3D)>())
                .map(|(body, character)| (body, character.velocity.with_y(0.0).length()))
                .collect();
            for (&Parent(body), machine) in world.query_mut::<(&Parent, &mut AnimationStates)>() {
                let speed = speeds.iter().find(|&&(fox, _)| fox == body);
                let speed = speed.map_or(0.0, |&(_, speed)| speed);
                machine.set_param("speed", speed).expect("a float");
            }
            step_animation(world);
            step_physics(world);
            let mut foxes = [Vec3::ZERO; 3];
            for (owner, at) in world.query::<(&Owner, &Transform)>() {
                foxes[usize::from(owner.player)] = at.translation.as_vec3();
            }
            if let Some((_, at)) = world.query::<(&NavAgent, &Transform)>().next() {
                foxes[2] = at.translation.as_vec3();
            }
            let ticked = Ticked {
                hash: world.hash(),
                foxes,
                ball: ball_at(world),
            };
            self.hashes.borrow_mut().insert(tick.number, ticked);
        }

        fn commands(&mut self) -> Option<&mut dyn Commands> {
            Some(&mut self.walks)
        }
    }

    /// A fox's state machine: Survey while standing, and Walk blended with Run by `speed`.
    fn fox_states() -> AnimationStates {
        let state = |name: &str, motion| AnimationState {
            name: name.to_owned(),
            motion,
            speed: 1.0,
            playback: Playback::Loop,
        };
        let point = |clip: &str, at| BlendPoint {
            clip: clip.to_owned(),
            at,
        };
        let moving = StateMotion::Blend {
            param: "speed".to_owned(),
            points: vec![point("Walk", 1.6), point("Run", 5.0)],
        };
        let transition = |from: &str, to: &str, test| StateTransition {
            from: Some(from.to_owned()),
            to: to.to_owned(),
            conditions: vec![ParamCondition {
                param: "speed".to_owned(),
                test,
            }],
            exit_time: None,
            fade: 0.25,
        };
        AnimationStates {
            params: vec![AnimationParam {
                name: "speed".to_owned(),
                value: ParamValue::Float(0.0),
            }],
            states: vec![
                state("Idle", StateMotion::Clip("Survey".to_owned())),
                state("Move", moving),
            ],
            transitions: vec![
                transition("Idle", "Move", ParamTest::Above(0.2)),
                transition("Move", "Idle", ParamTest::Below(0.2)),
            ],
            ..AnimationStates::default()
        }
    }

    /// The Fox's files, without its ID file, under a root of their own.
    fn fox_files(name: &str) -> Scratch {
        let scratch = Scratch::new(name);
        fs::create_dir_all(&scratch.0).expect("a directory");
        let files = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
        for file in ["Fox.gltf", "Fox.bin", "Texture.png"] {
            fs::copy(files.join(file), scratch.0.join(file)).expect("copied");
        }
        scratch
    }

    fn at(x: f64, y: f64, z: f64) -> Transform {
        Transform {
            translation: DVec3::new(x, y, z),
            ..Transform::IDENTITY
        }
    }

    fn ball_at(world: &World) -> Vec3 {
        let mut balls = world.query::<(&SphereCollider3D, &Transform)>();
        balls.next().expect("a ball").1.translation.as_vec3()
    }

    /// Queues `walk` for the [`Arena`] `node` runs.
    fn walk(node: &mut Node, walk: Walk) {
        let queue = node.stack.commands_of(0).expect("the arena queues walks");
        queue.push(&walk.to_value()).expect("the arena takes walks");
    }

    /// An [`Arena`]'s ticks, each run again on a copy of the world (a SyncTest), leave the copy
    /// like the world.
    ///
    /// Rollback needs this. It holds while the foxes walk and push the ball.
    #[test]
    fn a_3d_world_s_ticks_run_again_alike_as_a_sync_test() {
        let scratch = fox_files("sync-test-3d");
        let mut cx = Context::seeded(1).root(scratch.0.clone());
        let mut stack = Stack::default();
        stack.push_layer(Arena::new(&scratch.0, Hashes::default()));
        stack.sync_test();
        stack.attach(&mut cx).expect("loaded");
        let (ball, agent) = (ball_at(cx.world()), Vec3::new(-3.0, 0.5, -3.0));
        // Player 0's fox walks into the ball, player 1's walks about, and both stand from tick 120.
        let walks = [(0, 0, 0.0, 3.0), (1, 1, -2.0, 1.0), (60, 1, 2.0, 1.0)];
        let stand = [(120, 0, 0.0, 0.0), (120, 1, 0.0, 0.0)];
        let mut moved = [false; 3];
        for number in 0..240 {
            let due = walks.iter().chain(&stand).filter(|walk| walk.0 == number);
            for &(_, player, x, z) in due {
                let queue = stack.commands_of(0).expect("the arena queues walks");
                queue
                    .push(&Walk { player, x, z }.to_value())
                    .expect("queued");
            }
            assert!(stack.tick(&mut cx, Tick { number }));
            assert!(!cx.exiting(), "tick {number}");
            let machines = cx.world().query::<&AnimationStates>();
            for (moved, machine) in moved.iter_mut().zip(machines) {
                *moved |= machine.state == "Move";
            }
        }
        assert_eq!(stack.sync_test_mut().map(|sync| sync.matched()), Some(240));
        let world = cx.world();
        assert!(ball_at(world).distance(ball) > 0.5, "the ball pushed");
        let mut agents = world.query::<(&NavAgent, &Transform)>();
        let (_, steered) = agents.next().expect("an agent");
        assert!(
            steered.translation.as_vec3().distance(agent) > 1.0,
            "the agent walked"
        );
        assert_eq!(moved, [true; 3], "each fox walked");
        let mut emitters = world.query::<&ParticleEmitter>();
        assert_eq!(emitters.next().expect("an emitter").burst_count, 8);
        stack.detach(&mut cx);
        assert!(!stack.failed());
    }

    /// A server's [`Arena`] and two clients over a slow link come to the same 3D world.
    ///
    /// Each client walks its fox, predicts the other's fox, and corrects toward the server's
    /// states. Once both foxes stand, each client's ticks over two seconds leave the standing
    /// foxes where the server's did, and the steered fox (across) and the rolling ball within a
    /// millimeter (the steered fox's height may dip up to one gravity step, ~2.7 mm, inside its
    /// 10 mm floor gap on a single tick when a sub-micrometer horizontal shift from a cold physics
    /// rebuild varies parry's GJK shape cast against the 16 m floor box).
    /// They leave the world's layout hash as the server's too: its entities, tables and parents.
    /// A client makes its physics again from each state, so its ball parts from the server's by
    /// what rapier carried between steps, and the next state corrects it. So a 3D world read from
    /// a state steps as the server's does, navmesh and all, except for that. A debug build's
    /// client may catch up past some ticks, reading each state whole.
    ///
    /// The content hash isn't compared. The steered fox heads for the ball, so the ball's bits
    /// reach its path, its pose and its model's nodes too, and no hash leaves out only those.
    #[test]
    fn a_server_s_clients_come_to_its_3d_world() {
        let _alone = crate::testing::alone();
        let logged = crate::testing::logged();
        let scratch = fox_files("server-3d");
        let clock = Clock::driven();
        // The server's hashes, then each client's, by seed.
        let hashes: [Hashes; 3] = Default::default();
        let node = |net: &Net, seed: u64| {
            let cx = Context::seeded(seed).root(scratch.0.clone());
            let kept = hashes[seed as usize - 1].clone();
            Node::driven(net, cx, Arena::new(&scratch.0, kept), clock.clone())
        };
        let mut server = node(&Net::Serve(crate::args::Listen::at("127.0.0.1:0")), 1);
        let address = match server.stack.session_mut() {
            Some(Session::Server(server)) => server.listening.expect("listening").to_string(),
            _ => panic!("a server"),
        };
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let mut clients = [node(&connect, 2), node(&connect, 3)];
        until(&mut server, &mut clients, |_, clients| {
            clients.iter().all(Node::joined)
        });
        let ball = ball_at(server.cx.world());
        // For 1.5 s, player 0's fox walks into the ball and player 1's turns about every quarter
        // second. The other client can't predict the turns.
        let start = clock.now();
        let mut next = 0;
        until(&mut server, &mut clients, |_, clients| {
            let elapsed = clock.now().saturating_duration_since(start);
            let turn = elapsed.as_millis() / 250;
            if turn >= next {
                for client in clients.iter_mut() {
                    let player = client.cx.player().expect("a player");
                    let x = if turn.is_multiple_of(2) { 2.0 } else { -2.0 };
                    let (x, z) = if player == 0 { (0.0, 3.0) } else { (x, 1.0) };
                    walk(client, Walk { player, x, z });
                }
                next = turn + 1;
            }
            elapsed >= Duration::from_millis(1500)
        });
        for client in &mut clients {
            let player = client.cx.player().expect("a player");
            walk(
                client,
                Walk {
                    player,
                    x: 0.0,
                    z: 0.0,
                },
            );
        }
        until(&mut server, &mut clients, |server, _| {
            let mut foxes = server
                .cx
                .world()
                .query::<(&Owner, &CharacterController3D)>();
            foxes.all(|(_, fox)| fox.velocity.x == 0.0 && fox.velocity.z == 0.0)
        });
        // Checks from half a second after both stand on the server, when each client knows it. At
        // least a quarter of the ticks run. A client on a loaded runner may catch up past many.
        let from = server.stepper.ticks + 30;
        let to = from + 120;
        until(&mut server, &mut clients, |server, clients| {
            let past = |node: &Node| node.stepper.ticks > to;
            past(server) && clients.iter().all(past)
        });
        let served = hashes[0].borrow();
        for (client, hashes) in clients.iter_mut().zip(&hashes[1..]) {
            let player = client.cx.player();
            let hashes = hashes.borrow();
            let ran: Vec<u64> = (from..to)
                .filter(|tick| hashes.contains_key(tick))
                .collect();
            assert!(
                ran.len() >= 30,
                "player {player:?}'s ran {} ticks",
                ran.len()
            );
            let parted = ran.iter().filter(|&t| {
                let (ours, theirs) = (hashes[t], served[t]);
                let near = |a: Vec3, b: Vec3| a.distance(b) < 1e-3;
                let near_steered = |a: Vec3, b: Vec3| {
                    let d = a - b;
                    d.x * d.x + d.z * d.z < 1e-6 && d.y.abs() < 3e-3
                };
                ours.foxes[..2] != theirs.foxes[..2]
                    || !near_steered(ours.foxes[2], theirs.foxes[2])
                    || !near(ours.ball, theirs.ball)
                    || ours.hash.layout != theirs.hash.layout
            });
            let parted: Vec<(u64, Ticked, Ticked)> =
                parted.map(|&t| (t, hashes[&t], served[&t])).collect();
            assert!(parted.is_empty(), "player {player:?}'s parted: {parted:?}");
            let [corrections, ..] = client.client().corrected;
            assert!(corrections > 0, "player {player:?}'s never corrected");
        }
        assert!(
            ball_at(server.cx.world()).distance(ball) > 0.5,
            "the ball pushed"
        );
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let parted = ["net.desync", "net.bad_command", "net.bad_state", "net.lost"];
        assert!(
            !codes.iter().any(|code| parted.contains(&code.as_str())),
            "{codes:?}"
        );
    }

    /// A full server (256 players) refuses additional clients and keeps both `net.refused` and
    /// `net.traffic` within its refusal token bucket.
    #[test]
    fn a_full_server_rate_limits_refusals_within_the_bucket() {
        use std::io::BufReader;
        use std::net::TcpStream;

        use super::super::MAX_LINE;
        use super::super::handshake::WARNING_BURST;
        use super::super::link::read_line;
        use super::super::secure::{Opened, Sealer};

        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let address = server.listening.expect("listening");

        // Occupy all 256 player slots (0..=255) with inert joined remotes.
        let mut peers = Vec::with_capacity(256);
        for player in 0..=u8::MAX {
            let [(other, other_keys), (stream, keys)] = secure::linked();
            let hangup = Hangup::of(&stream).expect("a hangup");
            let mut link = Link::new(
                stream,
                Vec::new(),
                keys,
                true,
                None,
                Clock::default(),
                CLIENT_READS,
                None,
            )
            .expect("a link");
            link.hello_came();
            link.joined = true;
            server.clients.push(Remote {
                number: u64::from(player),
                link,
                hangup,
                hello: true,
                slot: None,
                refusals: None,
                #[cfg(feature = "dev")]
                named: (0, 0, 0, 0),
                player: Some(player),
                owed: false,
                due: None,
                inputs: BTreeMap::new(),
                next: 0,
                stream: String::new(),
                held: 0,
                newest: None,
                lead: 0,
                have: None,
                cells: BTreeSet::new(),
                texts: BTreeMap::new(),
            });
            peers.push((other, Sealer::new(Arc::new(other_keys))));
        }
        let peers = Alive::new(peers);

        let valid_hello = super::super::hello(PROTOCOL, "Tested", BUILD, "", "-", 1);
        let start = Instant::now();
        let mut next = 0u64;
        for _ in 0..20 {
            let mut stream = TcpStream::connect(address).expect("connected");
            let keys = Arc::new(
                secure::handshake(&mut stream, Makes(&TESTED.code())).expect("a handshake"),
            );
            let mut sealer = Sealer::new(Arc::clone(&keys));
            stream
                .set_read_timeout(Some(super::super::LOST))
                .expect("a timeout");
            sealer
                .write(&mut stream, valid_hello.as_bytes())
                .expect("said hello");
            let reader = thread::spawn(move || {
                let mut reading = Opened::new(BufReader::new(&stream), keys);
                let mut last = String::new();
                while let Ok(Some(line)) = read_line(&mut reading, MAX_LINE) {
                    last = line;
                    if last.starts_with("refused ") {
                        break;
                    }
                }
                last
            });
            let wait = Instant::now();
            while !reader.is_finished() {
                assert!(wait.elapsed() < Duration::from_secs(5), "never refused");
                let _ = server.turn(next);
                next += 1;
                thread::sleep(Duration::from_millis(1));
            }
            let last = reader.join().expect("reader thread");
            assert!(
                last.starts_with("refused ") && last.contains("as many players"),
                "expected server-full refusal, got {last:?}"
            );
        }
        peers.end().expect("the server kept every player");

        let elapsed = start.elapsed().as_secs() as usize;
        let bucket_logged = server.refusals_logged() as usize;
        let codes: Vec<_> = logged.codes.try_iter().collect();
        let warnings = codes
            .iter()
            .filter(|code| matches!(code.as_str(), "net.refused" | "net.lost" | "net.bad_line"))
            .count();
        let traffic = codes
            .iter()
            .filter(|code| code.as_str() == "net.traffic")
            .count();
        let cap = WARNING_BURST as usize + elapsed + 2;
        assert!(
            bucket_logged >= WARNING_BURST as usize && bucket_logged <= cap,
            "server-full flood consumed {bucket_logged} bucket tokens (expected {}..={cap})",
            WARNING_BURST
        );
        assert!(
            warnings <= cap && traffic <= cap,
            "server-full flood logged {warnings} warnings and {traffic} traffic lines (cap {cap} each)"
        );
    }

    /// Each pre-hello lost, bad-hello refused, or server-full refused client consumes exactly 1
    /// token from the shared `RefusalBucket` (reused for both its warning and `ended` traffic log).
    #[test]
    fn a_pre_hello_lost_or_refused_client_consumes_one_refusal_token() {
        use std::io::BufReader;
        use std::net::TcpStream;

        use super::super::MAX_LINE;
        use super::super::link::read_line;
        use super::super::secure::{Opened, Sealer};

        let _real_time = crate::testing::real_time();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let address = server.listening.expect("listening");
        let mut next = 0u64;

        let connect_and_send = |payload: &[u8]| {
            let mut stream = TcpStream::connect(address).expect("connected");
            let keys = Arc::new(
                secure::handshake(&mut stream, Makes(&TESTED.code())).expect("a handshake"),
            );
            let mut sealer = Sealer::new(Arc::clone(&keys));
            stream
                .set_read_timeout(Some(super::super::LOST))
                .expect("a timeout");
            sealer.write(&mut stream, payload).expect("sent");
            (stream, keys)
        };

        // 1. Pre-hello lost (bogus line): consumes exactly 1 token.
        {
            let (stream, keys) = connect_and_send(b"junk-pre-hello\n");
            let reader = thread::spawn(move || {
                let mut reading = Opened::new(BufReader::new(&stream), keys);
                while let Ok(Some(_)) = read_line(&mut reading, MAX_LINE) {}
            });
            let wait = Instant::now();
            while !reader.is_finished() || server.client_count() > 0 {
                assert!(wait.elapsed() < Duration::from_secs(5), "never dropped");
                let _ = server.turn(next);
                next += 1;
                thread::sleep(Duration::from_millis(1));
            }
            reader.join().expect("reader finished");
            assert_eq!(
                server.refusals_logged(),
                1,
                "pre-hello lost client must consume exactly 1 token"
            );
        }

        // 2. Pre-hello bad hello refusal: consumes exactly 1 token (total = 2).
        {
            let bad_hello = super::super::hello(PROTOCOL, "Tested", "other-build", "", "-", 1);
            let (stream, keys) = connect_and_send(bad_hello.as_bytes());
            let reader = thread::spawn(move || {
                let mut reading = Opened::new(BufReader::new(&stream), keys);
                let mut last = String::new();
                while let Ok(Some(line)) = read_line(&mut reading, MAX_LINE) {
                    last = line;
                    if last.starts_with("refused ") {
                        break;
                    }
                }
                last
            });
            let wait = Instant::now();
            while !reader.is_finished() || server.client_count() > 0 {
                assert!(wait.elapsed() < Duration::from_secs(5), "never refused");
                let _ = server.turn(next);
                next += 1;
                thread::sleep(Duration::from_millis(1));
            }
            let last = reader.join().expect("reader finished");
            assert!(last.starts_with("refused "), "got {last:?}");
            assert_eq!(
                server.refusals_logged(),
                2,
                "pre-hello bad-hello refusal must consume exactly 1 token"
            );
        }

        // 3. Server-full refusal: fill all 256 player slots, then refuse 1 client -> exactly +1.
        let mut peers = Vec::with_capacity(256);
        for player in 0..=u8::MAX {
            let (client, peer) = owed(u64::from(player) + 1000, player);
            server.clients.push(client);
            peers.push(peer);
        }
        let peers = Alive::new(peers);
        {
            let valid_hello = super::super::hello(PROTOCOL, "Tested", BUILD, "", "-", 1);
            let (stream, keys) = connect_and_send(valid_hello.as_bytes());
            let reader = thread::spawn(move || {
                let mut reading = Opened::new(BufReader::new(&stream), keys);
                let mut last = String::new();
                while let Ok(Some(line)) = read_line(&mut reading, MAX_LINE) {
                    last = line;
                    if last.starts_with("refused ") {
                        break;
                    }
                }
                last
            });
            let wait = Instant::now();
            while !reader.is_finished() || server.client_count() > 256 {
                assert!(
                    wait.elapsed() < Duration::from_secs(5),
                    "never refused full"
                );
                let _ = server.turn(next);
                next += 1;
                thread::sleep(Duration::from_millis(1));
            }
            let last = reader.join().expect("reader finished");
            assert!(last.contains("as many players"), "got {last:?}");
            assert_eq!(
                server.refusals_logged(),
                3,
                "server-full refusal must consume exactly 1 token"
            );
        }
        peers.end().expect("the server kept every player");
    }

    /// A client reading a server state keeps log-vacant entity slots out of the free list so its
    /// predicted spawns take the exact same slots as the server's without misprediction.
    #[test]
    fn a_client_spawns_into_the_same_slots_as_a_server_with_log_vacant_slots() {
        #[derive(Clone, Copy, Debug, Reflect)]
        struct SpawnOne {
            player: u8,
            marker: u32,
        }

        struct Spawner;
        impl crate::Layer for Spawner {
            fn ticks(&mut self) -> Option<Ticks> {
                Some(applying(
                    Vec::new(),
                    |world, _, commands: &mut Vec<SpawnOne>| {
                        for SpawnOne { marker, .. } in commands.drain(..) {
                            world.spawn((
                                Transform {
                                    translation: DVec3::new(f64::from(marker), 0.0, 0.0),
                                    ..Transform::IDENTITY
                                },
                                Score {
                                    points: [marker, 0],
                                },
                            ));
                        }
                    },
                ))
            }
        }

        let _real_time = crate::testing::real_time();
        let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
        let mut server = Node::of(&serve, Context::seeded(1), Spawner);
        let address = server.server().listening.expect("listening").to_string();
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let mut clients = [Node::of(&connect, Context::seeded(2), Spawner)];
        until(&mut server, &mut clients, |_, clients| clients[0].joined());

        // After join, create four entities (the fourth carrying a Transform so state hashes
        // change) and delete the first three through `apply_edit` so the server holds three
        // log-vacant slots.
        let create = || crate::ecs::Operation::Create {
            entity: None,
            parent: None,
            components: Vec::new(),
        };
        let keeper_op = crate::ecs::Operation::Create {
            entity: None,
            parent: None,
            components: vec![(
                "Transform".into(),
                Transform {
                    translation: DVec3::new(9.0, 0.0, 0.0),
                    ..Transform::IDENTITY
                }
                .to_value(),
            )],
        };
        let made = match server
            .cx
            .apply_edit(super::super::Edit::Apply {
                author: "editor".to_owned(),
                operations: vec![create(), create(), create(), keeper_op],
            })
            .expect("created")
        {
            super::super::Done::Applied(ids) => ids,
            super::super::Done::Stepped(_) => panic!("an apply"),
        };
        let deletes = made[..3]
            .iter()
            .copied()
            .map(|entity| crate::ecs::Operation::Delete { entity })
            .collect();
        server
            .cx
            .apply_edit(super::super::Edit::Apply {
                author: "editor".to_owned(),
                operations: deletes,
            })
            .expect("deleted");
        assert!(
            server.cx.world().keeps_ids(),
            "server world holds log-vacant slots"
        );

        // Wait until the client corrects from a server state via `read_state`
        // (`load_whole_keeping_vacant_within`) and mirrors the surviving keeper entity.
        until(&mut server, &mut clients, |_, clients| {
            clients[0]
                .cx
                .world()
                .query::<&Transform>()
                .any(|at| at.translation.x == 9.0)
                && clients[0].client().corrected[0] > 0
        });
        let settled_after = server.stepper.ticks + 12;
        until(&mut server, &mut clients, |server, clients| {
            server.stepper.ticks >= settled_after && clients[0].client().settled(settled_after - 6)
        });
        let before_corrections = clients[0].client().corrected[0];

        // Queue a spawn command on the client and let both server and client execute and settle it.
        let queue = clients[0].stack.commands_of(0).expect("spawner commands");
        queue
            .push(
                &SpawnOne {
                    player: 0,
                    marker: 42,
                }
                .to_value(),
            )
            .expect("queued");
        let spawned_on = |node: &Node| -> Option<Entity> {
            node.cx
                .world()
                .query::<(Entity, &Score)>()
                .find(|(_, score)| score.points[0] == 42)
                .map(|(entity, _)| entity)
        };
        until(&mut server, &mut clients, |server, clients| {
            spawned_on(server).is_some() && spawned_on(&clients[0]).is_some()
        });
        let settle_at = server.stepper.ticks + 12;
        until(&mut server, &mut clients, |server, clients| {
            server.stepper.ticks >= settle_at && clients[0].client().settled(settle_at - 6)
        });

        let server_entity = spawned_on(&server).expect("server spawned");
        let client_entity = spawned_on(&clients[0]).expect("client spawned");
        assert!(
            server_entity.slot() >= 4,
            "expected spawn past the 3 log-vacant slots + keeper, got slot {}",
            server_entity.slot()
        );
        assert_eq!(
            client_entity, server_entity,
            "client predicted spawn took a different slot than server"
        );
        assert_eq!(
            clients[0].client().corrected[0],
            before_corrections,
            "client mispredicted spawn slot and needed a server correction"
        );
    }

    /// A client joining a server that already holds undo-vacant slots preserves those vacant slots
    /// during its initial `snapshot::restore_keeping_vacant` so its very first predicted spawn
    /// picks the exact same slot as the server even before the first server state tick arrives.
    #[test]
    fn a_client_keeps_undo_vacant_slots_on_initial_join_before_first_state() {
        #[derive(Clone, Copy, Debug, Reflect)]
        struct SpawnOne {
            player: u8,
            marker: u32,
        }

        struct Spawner;
        impl crate::Layer for Spawner {
            fn ticks(&mut self) -> Option<Ticks> {
                Some(applying(
                    Vec::new(),
                    |world, _, commands: &mut Vec<SpawnOne>| {
                        for SpawnOne { marker, .. } in commands.drain(..) {
                            world.spawn((
                                Transform {
                                    translation: DVec3::new(f64::from(marker), 0.0, 0.0),
                                    ..Transform::IDENTITY
                                },
                                Score {
                                    points: [marker, 0],
                                },
                            ));
                        }
                    },
                ))
            }
        }

        let _real_time = crate::testing::real_time();
        let clock = Clock::driven();
        let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
        let mut server = Node::driven(&serve, Context::seeded(1), Spawner, clock.clone());
        server.server().conditions = None;
        let address = server.server().listening.expect("listening").to_string();

        // Create four entities and delete the first three BEFORE the client connects so the
        // server's initial joined world carries 3 log-vacant slots.
        let create = || crate::ecs::Operation::Create {
            entity: None,
            parent: None,
            components: Vec::new(),
        };
        let keeper_op = crate::ecs::Operation::Create {
            entity: None,
            parent: None,
            components: vec![(
                "Transform".into(),
                Transform {
                    translation: DVec3::new(9.0, 0.0, 0.0),
                    ..Transform::IDENTITY
                }
                .to_value(),
            )],
        };
        let made = match server
            .cx
            .apply_edit(super::super::Edit::Apply {
                author: "editor".to_owned(),
                operations: vec![create(), create(), create(), keeper_op],
            })
            .expect("created")
        {
            super::super::Done::Applied(ids) => ids,
            super::super::Done::Stepped(_) => panic!("an apply"),
        };
        let deletes = made[..3]
            .iter()
            .copied()
            .map(|entity| crate::ecs::Operation::Delete { entity })
            .collect();
        server
            .cx
            .apply_edit(super::super::Edit::Apply {
                author: "editor".to_owned(),
                operations: deletes,
            })
            .expect("deleted");
        assert!(
            server.cx.world().keeps_ids(),
            "server world holds log-vacant slots before client joins"
        );

        // Connect and join without ticking the server so ZERO server states have been sent yet.
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let mut client = Node::driven(&connect, Context::seeded(2), Spawner, clock.clone());
        client.client().conditions = None;
        let start = Instant::now();
        while !client.joined() {
            assert!(start.elapsed() < Duration::from_secs(5), "never joined");
            clock.advance(Tick::DT);
            if let Some(ticks) = server.stack.net_turn(&mut server.cx, server.stepper.ticks) {
                server.stepper.jump_to(ticks);
            }
            if let Some(ticks) = client.stack.net_turn(&mut client.cx, client.stepper.ticks) {
                client.stepper.jump_to(ticks);
            }
            thread::sleep(Duration::from_millis(1));
        }
        server.last = clock.now();
        client.last = clock.now();
        assert_eq!(
            client.client().corrected[3],
            0,
            "must have taken 0 server states so far"
        );

        // Queue a spawn on the client right away and step 1 predicted client tick (still 0 states).
        let queue = client.stack.commands_of(0).expect("spawner commands");
        queue
            .push(
                &SpawnOne {
                    player: 0,
                    marker: 77,
                }
                .to_value(),
            )
            .expect("queued");
        clock.advance(Tick::DT);
        client.turn();
        assert_eq!(
            client.client().corrected[3],
            0,
            "still before any server state tick"
        );

        let spawned_on = |node: &Node| -> Option<Entity> {
            node.cx
                .world()
                .query::<(Entity, &Score)>()
                .find(|(_, score)| score.points[0] == 77)
                .map(|(entity, _)| entity)
        };
        let predicted = spawned_on(&client).expect("client spawned immediately on tick 0");
        assert!(
            predicted.slot() >= 4,
            "initial join must preserve the 3 log-vacant slots + keeper, got slot {}",
            predicted.slot()
        );

        // Now run both server and client until the server executes and confirms the spawn:
        // server must assign the exact same slot with zero corrections!
        let start = Instant::now();
        let mut spawned_at = None;
        while spawned_at.is_none_or(|tick| !client.client().settled(tick)) {
            assert!(start.elapsed() < Duration::from_secs(5), "never settled");
            clock.advance(Tick::DT);
            server.turn();
            client.turn();
            if spawned_at.is_none() && spawned_on(&server).is_some() {
                spawned_at = Some(server.stepper.ticks);
            }
            thread::sleep(Duration::from_millis(1));
        }
        let server_entity = spawned_on(&server).expect("server spawned");
        assert_eq!(
            predicted, server_entity,
            "client's first spawn before any state must match server's slot and generation"
        );
        assert_eq!(
            spawned_on(&client),
            Some(server_entity),
            "client kept the exact predicted entity after server state settled"
        );
    }

    /// A client behind a server state with unapplied client commands catches up on both a short
    /// (< Tick::DT) frame and a 60 Hz frame (~16.67 ms, leaving non-zero `stepper.owed`) via
    /// `main_loop::run_frame`, presenting the post-catch-up world at `alpha == 1.0`.
    #[test]
    fn a_client_catches_up_behind_a_server_state_on_a_short_frame() {
        struct MovingSprite;
        impl crate::Layer for MovingSprite {
            fn attach(&mut self, cx: &mut Context) {
                cx.world_mut().spawn((
                    Transform::IDENTITY,
                    crate::Sprite::default(),
                    Score { points: [0; 2] },
                ));
            }

            fn ticks(&mut self) -> Option<Ticks> {
                Some(applying(
                    Vec::new(),
                    |world, _, commands: &mut Vec<Command>| {
                        for Command::Add { player, points } in commands.drain(..) {
                            for (transform, score) in
                                world.query_mut::<(&mut Transform, &mut Score)>()
                            {
                                score.points[usize::from(player)] += points;
                                transform.translation.x += f64::from(points);
                            }
                        }
                    },
                ))
            }
        }

        let drawn_x = |cx: &mut Context| -> f32 {
            let mut extracted = crate::render_thread::Extracted::default();
            let viewport = gg_renderer::Viewport {
                origin: [0, 0],
                size: [640, 360],
            };
            cx.extract(&mut extracted, viewport);
            let transforms = extracted.draws.transforms();
            assert_eq!(transforms.len(), 1, "one moving sprite");
            transforms[0].w_axis.x
        };

        for (label, frame_dt, expect_nonzero_owed) in [
            ("short 1 ms frame", Duration::from_millis(1), false),
            ("60 Hz frame", Duration::from_nanos(16_666_667), true),
        ] {
            let _real_time = crate::testing::real_time();
            let clock = Clock::driven();
            let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
            let mut server = Node::driven(&serve, Context::seeded(1), MovingSprite, clock.clone());
            let address = server.server().listening.expect("listening").to_string();
            let connect = Net::Connect(crate::args::Endpoint::Address(address));
            let mut clients = [Node::driven(
                &connect,
                Context::seeded(2),
                MovingSprite,
                clock.clone(),
            )];
            until(&mut server, &mut clients, |_, clients| clients[0].joined());

            // Queue a command on the client and step one tick so the command moves into
            // `client.ours` and moves the sprite locally to x = 17.
            clients[0].queue(Command::Add {
                player: 0,
                points: 17,
            });
            let start = Instant::now();
            while clients[0].score() != [17, 0] {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "{label}: command never ticked"
                );
                clock.advance(Tick::DT);
                clients[0].turn();
            }
            // Drop client->server input packets so the server advances past `client.stepper.ticks`
            // without applying the client's command, while the server's states still reach client.
            server.server().conditions = Some(Conditions { loss: 1.0, ..SLOW });
            let start = Instant::now();
            while !clients[0].stack.client_needs_tick(clients[0].stepper.ticks) {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "{label}: client never entered behind-state-with-commands condition"
                );
                clock.advance(Tick::DT);
                server.turn();
                if let Some(ticks) = clients[0]
                    .stack
                    .net_turn(&mut clients[0].cx, clients[0].stepper.ticks)
                {
                    clients[0].stepper.jump_to(ticks);
                }
                thread::sleep(Duration::from_millis(1));
            }
            assert!(
                !clients[0].client().holds_its_commands(),
                "{label}: server state overwrote unapplied client command"
            );
            assert_eq!(clients[0].score(), [0, 0]);
            assert!(clients[0].stack.client_needs_tick(clients[0].stepper.ticks));

            // Stop any further server states from arriving during the single `run_frame` call.
            clients[0].client().conditions = Some(Conditions { loss: 1.0, ..SLOW });
            let client = &mut clients[0];
            let before = client.stepper.ticks;
            let before_ran = client.stepper.ran();
            assert!(
                crate::main_loop::run_frame(
                    &mut client.stack,
                    &mut client.cx,
                    frame_dt,
                    &mut client.stepper,
                    None,
                )
                .is_none()
            );
            assert_eq!(
                client.stepper.ticks,
                before + 1,
                "{label}: ran 1 catch-up tick"
            );
            assert_eq!(
                client.stepper.ran(),
                before_ran + 1,
                "{label}: ran monotonic"
            );
            assert_eq!(
                !client.stepper.owed().is_zero(),
                expect_nonzero_owed,
                "{label}: residual owed mismatch ({:?})",
                client.stepper.owed()
            );
            assert!(
                client.client().holds_its_commands(),
                "{label}: commands reapplied"
            );
            assert_eq!(client.score(), [17, 0], "{label}: score restored");
            assert_eq!(
                drawn_x(&mut client.cx),
                17.0,
                "{label}: catch-up frame must draw at alpha == 1.0 (not interpolated toward uncorrected state)"
            );
        }
    }

    /// A client speaking the previous protocol (`gg-server 10`) is refused by a `gg-server 11`
    /// server.
    #[test]
    fn a_client_on_gg_server_10_is_refused() {
        use std::io::BufReader;
        use std::net::TcpStream;

        use super::super::MAX_LINE;
        use super::super::link::read_line;
        use super::super::secure::{Opened, Sealer};

        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let listen = crate::args::Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let address = server.listening.expect("listening");
        let mut stream = TcpStream::connect(address).expect("connected");
        let keys =
            Arc::new(secure::handshake(&mut stream, Makes(&TESTED.code())).expect("a handshake"));
        let mut sealer = Sealer::new(Arc::clone(&keys));
        stream
            .set_read_timeout(Some(super::super::LOST))
            .expect("a timeout");
        let old = super::super::hello("gg-server 10", "Tested", BUILD, "", "-", 1);
        sealer
            .write(&mut stream, old.as_bytes())
            .expect("said hello");

        let start = Instant::now();
        let mut next = 0u64;
        let mut reading = Opened::new(BufReader::new(&stream), keys);
        // Pump the server until the old-protocol client is refused and reads the refusal line.
        let server_thread = {
            let mut refused = false;
            while !refused {
                assert!(start.elapsed() < Duration::from_secs(5), "never refused");
                let _ = server.turn(next);
                next += 1;
                if logged.codes.try_iter().any(|c| c == "net.refused") {
                    refused = true;
                }
                thread::sleep(Duration::from_millis(1));
            }
            refused
        };
        assert!(server_thread);
        let mut last = String::new();
        while let Ok(Some(line)) = read_line(&mut reading, MAX_LINE) {
            last = line;
            if last.starts_with("refused ") {
                break;
            }
        }
        assert!(
            last.starts_with("refused ")
                && last.contains("gg-server 10")
                && last.contains(PROTOCOL),
            "expected protocol refusal mentioning gg-server 10 and {PROTOCOL}, got {last:?}"
        );
    }

    /// A client takes asset names the server adds after the client joins (`n` lines), renames its
    /// local texture table via `Context::name_also`, and reads subsequent server states referencing
    /// that asset without warnings or desync.
    #[cfg(feature = "dev")]
    #[test]
    fn a_client_takes_names_the_server_adds_after_it_joins() {
        #[derive(Default)]
        struct ServerPainter {
            stone: Option<crate::Texture>,
        }

        impl crate::Layer for ServerPainter {
            fn load(&mut self, cx: &mut Context) -> Result<()> {
                let root = cx.project.root.clone().expect("a root");
                self.stone = Some(cx.add_texture("stone", root.join("assets/stone.png"))?);
                Ok(())
            }

            fn attach(&mut self, cx: &mut Context) {
                cx.world_mut().spawn(crate::Sprite {
                    texture: self.stone,
                    ..crate::Sprite::default()
                });
            }
        }

        let _real_time = crate::testing::real_time();
        let logged = crate::testing::logged();
        let dir = Scratch::new("server-post-join-names");
        let png =
            crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
        let [ours, theirs] = ["server", "client"].map(|end| dir.0.join(end));
        for root in [&ours, &theirs] {
            fs::create_dir_all(root.join("assets")).expect("a directory");
            for name in ["stone.png", "late.png"] {
                fs::write(root.join("assets").join(name), &png).expect("a PNG");
            }
        }
        let (stone, late) = ("5f3c9a1e07b2d846", "0a1b2c3d4e5f6071");
        for (name, id) in [("stone", stone), ("late", late)] {
            let meta = gg_api::asset::Meta::new(id.parse().expect("an ID"));
            let file = ours.join("assets").join(format!("{name}.png.meta"));
            fs::write(file, meta.text()).expect("its ID file");
        }

        let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
        let mut server = Node::of(
            &serve,
            Context::seeded(1).root(&ours),
            ServerPainter::default(),
        );
        let address = server.server().listening.expect("listening").to_string();
        let connect = Net::Connect(crate::args::Endpoint::Address(address));
        let mut cx = Context::seeded(2).root(&theirs);
        cx.name_as([]);
        let mut clients = [Node::of(&connect, cx, ServerPainter::default())];
        until(&mut server, &mut clients, |_, clients| clients[0].joined());

        let textured = |node: &Node, path: &str| {
            let assets = node.cx.world().assets();
            let texture = assets.texture(path)?;
            assets.name(texture).map(str::to_owned)
        };
        assert_eq!(
            textured(&clients[0], "assets/stone.png").as_deref(),
            Some(stone)
        );

        // Add `late.png` on both ends AFTER join: server names it by `.meta` ID, client starts
        // naming it by path. Server spawns a sprite referencing `late` so subsequent states name it.
        let late_tex = server
            .cx
            .add_texture("late", ours.join("assets/late.png"))
            .expect("server late texture");
        clients[0]
            .cx
            .add_texture("late", theirs.join("assets/late.png"))
            .expect("client late texture");
        assert_eq!(
            textured(&clients[0], "assets/late.png").as_deref(),
            Some("assets/late.png")
        );
        server
            .cx
            .apply_edit(super::super::Edit::Apply {
                author: "editor".to_owned(),
                operations: vec![crate::ecs::Operation::Create {
                    entity: None,
                    parent: None,
                    components: vec![(
                        "Sprite".into(),
                        crate::Sprite {
                            texture: Some(late_tex),
                            ..crate::Sprite::default()
                        }
                        .to_value(),
                    )],
                }],
            })
            .expect("spawned late sprite");

        // Wait until the client takes the `n` rename and mirrors the new sprite cleanly.
        until(&mut server, &mut clients, |_, clients| {
            textured(&clients[0], "assets/late.png").as_deref() == Some(late)
                && clients[0].cx.world().query::<&crate::Sprite>().count() == 2
        });
        assert_eq!(
            clients[0].cx.world().hash(),
            server.cx.world().hash(),
            "client and server hashes match after post-join asset rename"
        );
        let codes: Vec<_> = logged.codes.try_iter().collect();
        let bad = ["net.desync", "net.bad_state", "net.lost"];
        assert!(
            !codes.iter().any(|c| bad.contains(&c.as_str())),
            "unexpected warnings: {codes:?}"
        );
    }

    /// Hostile `n` lines (malformed, exceeding `MAX_CLIENT_NAMES`, or exceeding
    /// `MAX_CLIENT_NAME_BYTES`) drop the client link cleanly.
    #[cfg(feature = "dev")]
    #[test]
    fn a_hostile_names_line_drops_the_client() {
        use super::super::client::{MAX_CLIENT_NAME_BYTES, MAX_CLIENT_NAMES};
        use super::super::link::Reads;

        let _real_time = crate::testing::real_time();
        let make_client = || {
            let endpoint = crate::args::Endpoint::Address("127.0.0.1:1".to_owned());
            let mut client =
                Client::start(&endpoint, TESTED.code(), "Tested", BUILD, &[]).expect("started");
            let [_other, (stream, keys)] = secure::linked();
            let link = Link::new(
                stream,
                Vec::new(),
                keys,
                false,
                None,
                Clock::default(),
                Reads::PEER,
                None,
            )
            .expect("a link");
            client.link = Some(link);
            (client, _other)
        };
        let now = Instant::now();

        // 1. Malformed `n` line drops the link.
        {
            let (mut client, _other) = make_client();
            let _ = client.read("n not-a-quoted-pair", now);
            assert!(client.link.is_none(), "malformed n line must drop client");
        }

        // 2. Exceeding `MAX_CLIENT_NAMES` across `n` lines drops the link.
        {
            let (mut client, _other) = make_client();
            for i in 0..MAX_CLIENT_NAMES {
                let mut line = String::from("n ");
                text::write_named(&mut line, &format!("id{i}"), &format!("a/{i}.png"));
                let _ = client.read(&line, now);
                assert!(client.link.is_some(), "dropped early at {i}");
            }
            let _ = client.take_names();
            let mut extra = String::from("n ");
            text::write_named(&mut extra, "overflow", "a/overflow.png");
            let _ = client.read(&extra, now);
            assert!(
                client.link.is_none(),
                "exceeding MAX_CLIENT_NAMES must drop client"
            );
        }

        // 3. Exceeding `MAX_CLIENT_NAME_BYTES` drops the link.
        {
            let (mut client, _other) = make_client();
            let big_path = "p".repeat(16_384);
            let mut dropped = false;
            for i in 0..=(MAX_CLIENT_NAME_BYTES / big_path.len() + 2) {
                let mut line = String::from("n ");
                text::write_named(&mut line, &format!("id{i}"), &big_path);
                let _ = client.read(&line, now);
                if client.link.is_none() {
                    dropped = true;
                    break;
                }
            }
            assert!(dropped, "exceeding MAX_CLIENT_NAME_BYTES must drop client");
        }
    }

    /// A client defers tick asks (`quit`, `set_unsaved`) until an in-time server state passes
    /// their tick, drops retracted asks when rollback re-execution no longer asks for them, and
    /// still settles legitimate asks when unrelated remote-peer state changes cause non-matching
    /// server hashes.
    #[test]
    fn a_client_follows_script_asks_only_once_its_predicted_tick_is_confirmed() {
        use std::sync::atomic::Ordering;

        /// Shared simulation: at `ask_at`, asks `quit` + `set_unsaved(true)` when `score.points[0]
        /// == 0`. Optionally sets `score.points[0] = 1` at `block_at` (to retract the prediction on
        /// server rollback) or increments `score.points[1]` every tick (modeling a moving remote
        /// peer whose changes cause every server state hash to diverge from the client's).
        struct Asking {
            ask_at: Arc<std::sync::atomic::AtomicU64>,
            block_at: Option<Arc<std::sync::atomic::AtomicU64>>,
            remote_moves: bool,
        }

        impl crate::Layer for Asking {
            fn attach(&mut self, cx: &mut Context) {
                cx.world_mut().spawn(Score { points: [0; 2] });
            }

            fn ticks(&mut self) -> Option<Ticks> {
                let ask_at = Arc::clone(&self.ask_at);
                let block_at = self.block_at.clone();
                let remote_moves = self.remote_moves;
                Some(applying(Vec::<Command>::new(), move |world, tick, _| {
                    if let Some(block_at) = &block_at
                        && tick.number == block_at.load(Ordering::Acquire)
                    {
                        for score in world.query_mut::<&mut Score>() {
                            score.points[0] = 1;
                        }
                    }
                    if remote_moves {
                        for score in world.query_mut::<&mut Score>() {
                            score.points[1] += 1;
                        }
                    }
                    if tick.number == ask_at.load(Ordering::Acquire) {
                        let allowed = world
                            .query::<&Score>()
                            .next()
                            .is_some_and(|score| score.points[0] == 0);
                        if allowed {
                            world.asks().quit = true;
                            world.set_unsaved(true);
                        }
                    }
                }))
            }
        }

        let _real_time = crate::testing::real_time();

        // Subcase A (Retracted): client predicts `quit` + `set_unsaved(true)` at `target` seeing
        // `points[0] == 0`, then receives a server state from `block_at < target` setting
        // `points[0] = 1`; rollback drops and re-runs `target` without asking, so neither fires.
        {
            let clock = Clock::driven();
            let ask_at = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
            let block_at = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
            let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
            let mut server = Node::driven(
                &serve,
                Context::seeded(1),
                Asking {
                    ask_at: Arc::clone(&ask_at),
                    block_at: Some(Arc::clone(&block_at)),
                    remote_moves: false,
                },
                clock.clone(),
            );
            server.server().conditions = None;
            let address = server.server().listening.expect("listening").to_string();
            let connect = Net::Connect(crate::args::Endpoint::Address(address));
            let mut clients = [Node::driven(
                &connect,
                Context::seeded(2),
                Asking {
                    ask_at: Arc::clone(&ask_at),
                    block_at: None,
                    remote_moves: false,
                },
                clock.clone(),
            )];
            clients[0].client().conditions = None;
            // Wait until the client has joined and taken at least one state so the direct UDP
            // path is already proven before we schedule `block` and `target`.
            until(&mut server, &mut clients, |_, clients| {
                clients[0].joined() && clients[0].client().corrected[3] > 0
            });

            let block = server.stepper.ticks.max(clients[0].stepper.ticks) + 4;
            // Make `block` even so the server sends a state right after `block` (< `target`).
            let block = block + (block % 2);
            let target = block + 4;
            block_at.store(block, Ordering::Release);
            ask_at.store(target, Ordering::Release);

            // Step ONLY the client past `target` while server stays behind `block`.
            let start = Instant::now();
            while clients[0].stepper.ticks <= target {
                assert!(start.elapsed() < Duration::from_secs(5), "client stalled");
                clock.advance(Tick::DT);
                clients[0].turn();
            }
            assert!(
                !clients[0].cx.exiting(),
                "predicted quit must not fire eagerly"
            );
            assert!(
                !clients[0].cx.unsaved(),
                "predicted unsaved must not fire eagerly"
            );

            // Advance server just through `block` (1 tick per step) so state `S_{block}` arrives
            // and rolls client back across `target` (`from = block + 1 <= target`).
            let corrections_before = clients[0].client().corrected[0];
            server.last = clock.now();
            let start = Instant::now();
            while clients[0].client().corrected[0] == corrections_before {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "client never corrected to blocking state"
                );
                clock.advance(Tick::DT);
                if server.stepper.ticks <= block {
                    server.turn();
                } else {
                    if let Some(ticks) = server.stack.net_turn(&mut server.cx, server.stepper.ticks)
                    {
                        server.stepper.jump_to(ticks);
                    }
                    server.last = clock.now();
                }
                if let Some(ticks) = clients[0]
                    .stack
                    .net_turn(&mut clients[0].cx, clients[0].stepper.ticks)
                {
                    clients[0].stepper.jump_to(ticks);
                }
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(clients[0].score()[0], 1, "rollback applied server block");

            // Now let both run well past `target` so `settled(target)` becomes true.
            server.last = clock.now();
            clients[0].last = clock.now();
            let done = target + 8;
            let start = Instant::now();
            while !clients[0].client().settled(done) {
                assert!(start.elapsed() < Duration::from_secs(5), "never settled");
                clock.advance(Tick::DT);
                server.turn();
                clients[0].turn();
                thread::sleep(Duration::from_millis(1));
            }
            assert!(
                !clients[0].cx.exiting(),
                "retracted predicted quit must stay dropped after server correction"
            );
            assert!(
                !clients[0].cx.unsaved(),
                "retracted predicted unsaved must stay dropped after server correction"
            );
        }

        // Subcase B (Confirmed on matching state): server and client agree on `target`; asks
        // stay deferred until an in-time server state passes `target`, then both apply.
        {
            let ask_at = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
            let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
            let mut server = Node::of(
                &serve,
                Context::seeded(1),
                Asking {
                    ask_at: Arc::clone(&ask_at),
                    block_at: None,
                    remote_moves: false,
                },
            );
            let address = server.server().listening.expect("listening").to_string();
            let connect = Net::Connect(crate::args::Endpoint::Address(address));
            let mut clients = [Node::of(
                &connect,
                Context::seeded(2),
                Asking {
                    ask_at: Arc::clone(&ask_at),
                    block_at: None,
                    remote_moves: false,
                },
            )];
            until(&mut server, &mut clients, |_, clients| clients[0].joined());

            let target = clients[0].stepper.ticks.max(server.stepper.ticks) + 12;
            ask_at.store(target, Ordering::Release);

            until(&mut server, &mut clients, |_, clients| {
                clients[0].stepper.ticks > target
            });
            if !clients[0].client().settled(target) {
                assert!(!clients[0].cx.exiting(), "unconfirmed quit must wait");
                assert!(!clients[0].cx.unsaved(), "unconfirmed unsaved must wait");
            }

            until(&mut server, &mut clients, |_, clients| {
                clients[0].client().settled(target)
            });
            assert!(clients[0].cx.exiting(), "confirmed quit must apply");
            assert!(clients[0].cx.unsaved(), "confirmed unsaved must apply");
        }

        // Subcase C (Confirmed while remote peer moves): server mutates `points[1]` every tick so
        // every server state hash differs from client prediction (`predicted == false`, triggering
        // corrections continuously). Legitimate local asks at `target` must NOT be dropped and
        // must apply once an in-time server state passes `target`.
        {
            let ask_at = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
            let serve = Net::Serve(crate::args::Listen::at("127.0.0.1:0"));
            let mut server = Node::of(
                &serve,
                Context::seeded(1),
                Asking {
                    ask_at: Arc::clone(&ask_at),
                    block_at: None,
                    remote_moves: true,
                },
            );
            let address = server.server().listening.expect("listening").to_string();
            let connect = Net::Connect(crate::args::Endpoint::Address(address));
            let mut clients = [Node::of(
                &connect,
                Context::seeded(2),
                Asking {
                    ask_at: Arc::clone(&ask_at),
                    block_at: None,
                    remote_moves: false,
                },
            )];
            until(&mut server, &mut clients, |_, clients| {
                clients[0].joined() && clients[0].client().corrected[0] > 0
            });

            let target = clients[0].stepper.ticks.max(server.stepper.ticks) + 12;
            let corrections_before = clients[0].client().corrected[0];
            ask_at.store(target, Ordering::Release);

            until(&mut server, &mut clients, |_, clients| {
                clients[0].stepper.ticks > target
            });
            if !clients[0].client().settled(target) {
                assert!(!clients[0].cx.exiting(), "unsettled quit must wait");
                assert!(!clients[0].cx.unsaved(), "unsettled unsaved must wait");
            }

            until(&mut server, &mut clients, |_, clients| {
                clients[0].client().settled(target)
            });
            assert!(
                clients[0].client().corrected[0] > corrections_before,
                "remote peer movement must have caused non-matching states across target"
            );
            assert!(
                clients[0].cx.exiting(),
                "legitimate quit must settle despite non-matching remote-peer states"
            );
            assert!(
                clients[0].cx.unsaved(),
                "legitimate unsaved must settle despite non-matching remote-peer states"
            );
        }
    }
}
