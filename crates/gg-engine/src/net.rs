//! Lockstep between two peers, per [Networking](../../../ARCHITECTURE.md#networking).
//!
//! A host (player 0) listens. A joiner (player 1) connects and starts from the host's world. A
//! development build's joiner takes the host's scripts too, and one without `dev` leaves a host
//! whose scripts differ from its own. A tick's inputs are every layer's commands and the edits
//! that apply before it.
//!
//! Inputs go [`DELAY`] ticks ahead. With `--rollback` they go [`ROLLBACK_DELAY`] ticks ahead, and a
//! peer runs up to [`PREDICTED`] ticks on the other's inputs predicted empty.
//! [`Lockstep::follow_link`] and [`Lockstep::pace`] tune both. Handshakes ([`secure`]), relays
//! ([`listen`], [`connect`]) and direct packets ([`path`]) are in their own modules.
//!
//! The stream is lines of text over TCP without Nagle's delay, sealed in frames. One thread reads
//! and another writes, so a slow link never holds the main thread:
//!
//! ```text
//! hello\tgg-lockstep 16\tShards\t0.1.0 debug dev\t3f8a6c2e9b1d4057\tShards Inspector\t-\t50123
//!                                                    the joiner, as it connects: its app, engine,
//!                                                      build, layers, mods' data (its digest,
//!                                                      `-` for none) and the port its packets
//!                                                      come from; `gg-rollback 16` if rollback
//! refused <why>                                      the host, refusing it, before it closes
//! k                                                  either, after a second with nothing else to
//!                                                      write, while its frames count on or are
//!                                                      held ([`link`]'s `KEEP`)
//! at 203.0.113.7:40312 192.168.1.5:50123             either, on a relay link: where its packets'
//!                                                      socket is as the relay saw it and as
//!                                                      bound; the other probes ([`path`])
//! heard 9c41e07d3b2f8a65                             either: the challenge of the other's probe
//!                                                      that came direct, once
//! packet YSAxM...                                    either, on a relay link without working
//!                                                      UDP: a packet's payload in base64
//! world 1234 1238 2 50124 159034                     the host's world at tick 1234, the first
//! KLUv/WBGbB0...                                       tick it needs the joiner's inputs for, its
//! ...                                                  code 2 patches on, its packets' port, and
//! end                                                  the bytes of its snapshot file, whose
//!                                                      world is bytes; the file packed
//!                                                      ([`pack_world`]), to `end`
//! joined 1234                                        the joiner, once it has restored it
//! c 1238 0 Variant("Move", [...])                    a command for tick 1238, of layer 0
//! e 1238 Variant("Apply", [...])                     an edit before tick 1238, or a script's
//!                                                      reload, `Variant("Script", [...])`
//! s 1238 List([String("scenes/arena.ron"), ...])     a scene file's save before tick 1238: its
//!                                                      text, and whether the host's own save
//!                                                      wrote it
//! p 3 1238                                           the host's third patch, before tick 1238
//! t 1238                                             the inputs for tick 1238 are whole
//! h 1234 58183b6352a09a44 fb695ce29daa8479           the world's hash after tick 1234
//! parted 1234                                        the host's world after tick 1234, where
//! stream 3f8a6c2e9b1d4057                              the hashes parted, its lines as a
//! ...                                                  snapshot's world, to `end`
//! end
//! n List([String("5f3c9a1e07b2d846"), String(...)])  the name the host gave a texture it added,
//!                                                      and its path
//! ```
//!
//! A tick's inputs come whole by one of two ways.
//!
//! - On the stream, if they hold an edit or a patch, name a texture the host has just named, or
//!   are too big for a packet.
//! - Otherwise in packets with acknowledgements. UDP repeats pending ticks after a tick's time.
//!   On the stream each tick goes once, with a retry if the queue was full.
//!
//! A packet carries this peer's unacknowledged inputs that haven't gone on the stream.
//! It carries as many as fit [`MAX_PACKET_TEXT`], so a lost packet loses no inputs. It holds
//! the ticks' lines as text ([`read_batches`]):
//!
//! ```text
//! a 1234 1236 1235 3 51234 50987 4                   the tick of the host's world that last made
//!                                                      the peers' alike (a packet naming another
//!                                                      is dropped); the other's inputs whole
//!                                                      before tick 1236; this peer's next tick,
//!                                                      1235, and how far past the other's it was
//!                                                      as the other's latest packet came, or `-`;
//!                                                      its clock in ms since the link was made,
//!                                                      and the other's latest, held 4 ms, or
//!                                                      `- -`
//! c 1238 0 Variant("Move", [...])                    this peer's for tick 1238, as on the stream
//! t 1238
//! t 1239
//! ```
//!
//! A UDP packet starts with a byte sealed with its payload. Bit 0 says this end hears the
//! other direct. Bit 1 says it hears the other through the relay's socket.
//! A direct probe ([`path`]) sets bit 2 and carries an 8-byte challenge, big-endian.
//! Other direct packets go only to an address whose probe the other end answered. Without a
//! relay, that's the port the other's hello or `world` names.
//!
//! A relayed link uses the sealed stream until UDP works both ways, and again when UDP stops.
//! The stream carries only the payload, without the UDP header. The link still sends direct
//! probes and empty relay datagrams with bit 3 set, so UDP can take over again.
//!
//! Inputs for a tick that come again (from the world, or from packets sent before) are the same.
//! The first whole copy is kept. The other end is lost on:
//!
//! - a line or packet naming a tick no run reaches, [`TICKS`] or past;
//! - the other's inputs for a tick [`AHEAD`] or more past the first it hasn't had whole;
//! - the other's inputs held for ticks not yet run past [`MAX_HELD`] bytes (`net.flooded`);
//! - a link nothing has come by for [`LOST`];
//! - a host-taken link whose hello hasn't come within [`HELLO`];
//! - a text that would take what the link holds unsent past a world and [`MAX_HELD`], as an end
//!   that reads too slowly makes it ([`link`]);
//! - lines that waited for this run to take them, past [`MAX_HELD`] bytes, for [`LOST`]. Past
//!   [`MAX_HELD`], the link's reading thread reads no further, so TCP holds the other end back.
//!
//! A hello of another protocol, app, engine, build or layers is refused, and so is a command
//! naming another player than the one whose inputs carry it ([`steers_its_own`]).
//!
//! Values are written like recordings write them: entities by ID and textures by name. They are
//! read only at their tick, against the world then.
//!
//! The joiner names textures like its host does, regardless of the ID files its disk holds. It
//! takes the names the host's world gives. The host's `n` lines name the textures it adds after,
//! before the inputs that may name them.
//!
//! A peer's ticks allocate for inputs and hash lines, like recorded ticks do. Its packets reuse
//! their text.
//!
//! [`server`] and [`client`] hold a server that owns the world, and its clients. They use links
//! like a peer's, each a [`Session`].

mod client;
mod desync;
mod handshake;
mod link;
mod local;
mod lockstep;
mod path;
pub(crate) mod regions;
mod secure;
mod server;
mod states;

use crate::codes;
pub(crate) use client::Client;
pub(crate) use handshake::Build;
pub use local::LocalRelay;
#[cfg(feature = "dev")]
pub(crate) use lockstep::DueRestart;
pub(crate) use lockstep::Lockstep;
#[cfg(test)]
pub(crate) use secure::TESTED;
pub(crate) use secure::invite::{Invite, JoinCode};
#[cfg(feature = "dev")]
pub(crate) use secure::random;
pub(crate) use secure::{Code, Given, Key};
/// The build of the tests' sessions ([`Build::name`]).
#[cfg(test)]
pub(crate) const BUILD: &str = "0123456789abcdef-fedcba9876543210";
pub(crate) use server::Server;

use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gg_core::{Error, Result};
use tracing::{error, info};

use crate::args::{Conditions, Net};
use crate::assets::Asset;
use crate::cells::Seen;
use crate::edits::{Done, Edit};
use crate::layer::Commands;
use crate::layer::PLAYER_INPUT;
use crate::player_input::SCENE;
#[cfg(doc)]
use crate::recording::text;
use crate::recording::text::Text;
use crate::reflect::Value;
use crate::{Context, Rumble, Sound, World};
use handshake::{Accepted, Handshaken, Looking, connect, engine, hello, listen, port_of};
use link::Link;

/// The clock a session and its links read.
///
/// It is the OS's clock, or in a test a clock the test drives. A driven clock keeps a busy
/// machine's late frames from changing what the session measures and paces by.
#[derive(Clone, Default)]
pub(crate) struct Clock {
    /// The time it started at, and the nanoseconds a test has moved it since.
    #[cfg(test)]
    driven: Option<Arc<(Instant, std::sync::atomic::AtomicU64)>>,
}

impl Clock {
    #[inline]
    pub(crate) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some((start, nanos)) = self.driven.as_deref() {
            let nanos = nanos.load(std::sync::atomic::Ordering::Relaxed);
            return *start + Duration::from_nanos(nanos);
        }
        Instant::now()
    }

    /// A clock that stands still until [`advance`](Self::advance)d, its clones with it.
    #[cfg(test)]
    pub(crate) fn driven() -> Self {
        let driven = Arc::new((Instant::now(), std::sync::atomic::AtomicU64::new(0)));
        Self {
            driven: Some(driven),
        }
    }

    #[cfg(test)]
    pub(crate) fn is_driven(&self) -> bool {
        self.driven.is_some()
    }

    /// Moves a driven clock on by `time`.
    #[cfg(test)]
    pub(crate) fn advance(&self, time: Duration) {
        let (_, nanos) = self.driven.as_deref().expect("a driven clock");
        let time = u64::try_from(time.as_nanos()).expect("under 584 years");
        nanos.fetch_add(time, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Ticks ahead a lockstep peer sends its inputs before it knows the round trip.
///
/// That is 62.5 ms, enough across a LAN. A relay host can raise it for both peers from
/// the time between its handshake answer and the joiner's hello. Then the delay follows
/// the link ([`Lockstep::follow_link`]), from [`LEAST_DELAY`] to [`MOST_DELAY`]: 31.25 ms to
/// 250 ms.
pub(crate) const DELAY: u64 = 4;
const LEAST_DELAY: u64 = 2;
const MOST_DELAY: u64 = 16;

/// Ticks ahead a rollback peer sends its inputs: 31.25 ms from press to effect. The other peer
/// predicts them for as long as they take past that.
pub(crate) const ROLLBACK_DELAY: u64 = 2;

/// The most ticks a rollback peer runs on the other's inputs predicted: its window.
///
/// Past the window the peer waits, like a lockstep peer. So the window is also the most it reruns
/// at once. It is 125 ms until the round trip is measured. Then it is as many ticks as the link
/// needs ([`Lockstep::follow_link`]), up to [`MOST_PREDICTED`], 250 ms. The peer also waits once
/// the copies of the world its predicted ticks start from would pass their budget in bytes
/// ([`Lockstep::most_predicted`]).
pub(crate) const PREDICTED: u64 = 8;
const MOST_PREDICTED: u64 = 16;

/// A delay or window falls only to the most the link needed in the last 2 s.
///
/// So jitter doesn't move it up and down. It rises at once.
const FALLS: Duration = Duration::from_secs(2);

/// How much a peer's or client's ticks run off real time, per tick.
///
/// - A peer's ticks run this much slower per tick it's ahead of the other, past the first.
/// - A client's run this much slower or faster per tick its inputs come earlier or later than
///   [`LEAD`](client::LEAD) ticks before the server runs them.
///
/// The pace is at most [`MOST_PACE`], a tenth. That takes them back within seconds without
/// overshooting much.
const PACE: f64 = 0.02;
const MOST_PACE: f64 = 0.1;

/// The most bytes a packet may have.
///
/// A path of the internet's least MTU carries this whole, and QUIC keeps its packets to it. The
/// packet's sealed text ([`secure`]) may have this less one byte. That byte says how the link
/// hears the other end and whether the packet is a probe ([`Link::send_packet`]). A tick's
/// inputs that don't fit go on the stream.
const MAX_PACKET: usize = 1200;
const MAX_PACKET_TEXT: usize = MAX_PACKET - secure::SEALED - 1;

/// The most bytes a line may have, not counting its line break.
///
/// The reader drops the connection past it. A scene file's save is one line, and the tool API's
/// lines are kept to the same limit.
const MAX_LINE: usize = 16 << 20;

/// The most bytes of an untrusted wire line or payload logged verbatim.
///
/// A peer or server can send lines up to [`MAX_LINE`], so logging caps them before they enter
/// the event ring or log file.
pub(super) const MAX_WIRE_LOG: usize = 256;

/// Clips untrusted wire `text` to at most [`MAX_WIRE_LOG`] bytes on a UTF-8 boundary for logging.
pub(super) fn wire_preview(text: &str) -> std::borrow::Cow<'_, str> {
    crate::cut(text, MAX_WIRE_LOG)
}

/// The most bytes of the host's world, its lines together.
///
/// The joiner drops the connection past it. A mod's scripts fill the world to it at most, as the
/// world measures (`luau`'s room).
pub(crate) const MAX_WORLD: usize = 1 << 30;

/// The most bytes of a server's state whole: 64 MiB.
///
/// A server writes no state past it. It keeps its clients' states within [`MAX_WORLD`] together
/// ([`server`]).
///
/// A client holds at most this of its server's states at each stage. It bounds each of these
/// apart: the texts kept together, the parts gathered together, the state whole that waits for the
/// turn's end, a state's text decompressed, then rebuilt, and the text the reading thread reads,
/// which the texts kept may have let go. So while a state decodes, a client holds about
/// 6 × `MAX_STATE`, 384 MiB. A rebuild checks the bound after each line or kept part it copies, so
/// its text can pass the bound by a kept part, up to another `MAX_STATE`. Its buffer doubles as it
/// grows, and holds the old one meanwhile: about 8 × at most, 512 MiB.
///
/// A server is a stranger to its clients (ARCHITECTURE.md's Trust), and zstd packs a run of one
/// byte into a few packets. So past the bound, a client drops a state (`net.bad_state`), and
/// corrects toward none until one fits. No served demo nears it: a client reads each state whole
/// into its world.
const MAX_STATE: usize = 64 << 20;

// A load of a world from another run may allocate four times the most bytes of a host's world.
const _: () = assert!(crate::ecs::MOST_LOADED == 4 * MAX_WORLD as u64);

/// The bound below every tick a line or packet names.
///
/// It is some 70,000 years of ticks, past any run. It is far enough from `u64::MAX` that ticks
/// counted on from one can't overflow.
const TICKS: u64 = 1 << 47;

/// The most bytes of the other end's inputs a peer holds for ticks it hasn't run.
///
/// Past it, the peer warns `net.flooded` and drops the other end. It bounds what a peer with the
/// code makes the other hold, with [`AHEAD`]. It fits a scene file's save, one line of up to
/// [`MAX_LINE`], with room for the ticks around it. A server holds less of each client's
/// ([`MAX_CLIENT_HELD`](server::MAX_CLIENT_HELD)), because clients send only commands.
const MAX_HELD: usize = 2 * MAX_LINE;

/// How far ahead the other end's inputs may be: a second's ticks.
///
/// The bound counts from the first tick whose inputs a peer or server hasn't had whole. Past it,
/// the other end is lost. It keeps few inputs held for later. A peer runs at most [`MOST_DELAY`]
/// or [`MOST_PREDICTED`] ticks past the other. A client runs at most half a second past its
/// server's latest state.
const AHEAD: u64 = 64;

/// How long a refused joiner waits before trying again.
///
/// A host of another build refuses until one of the two is rebuilt.
const REFUSED: Duration = Duration::from_secs(5);

/// Why a host or server given only a code can't start.
const KEYLESS: &str = "a host or server holds the key that its session's code names, and was \
                       given only a code";

/// How long a link may receive nothing, line or packet, before it's lost.
///
/// Silence this long means the other end went without closing the link, or its main thread hung
/// ([`link`]'s `KEEP`). It is also the longest a write may wait, such as on an end that stopped
/// reading.
const LOST: Duration = Duration::from_secs(10);

/// How long a link accepted by a host or server waits for the other's hello before it's lost.
///
/// So a connection that never says hello doesn't hold a joiner's place. It is also how long a
/// connection's handshake and first frame may take together, before its link is made ([`listen`]).
const HELLO: Duration = Duration::from_secs(5);

/// A ticket for an offered edit or patch. Its result comes back with it ([`Lockstep::done`]).
pub(crate) type Ticket = u64;

/// What applies before a tick besides the layers' commands.
///
/// It is an edit, or in a development build a scene file's save (author and text). Each peer turns
/// a save into the operations that take its world from the file's text as last applied.
///
/// A save the host itself `wrote`, from its scenes as edited, gives how many scene changes the
/// playing world had as it last held their edits. A world that has had as many holds them, and only
/// keeps the text as last applied.
pub(crate) enum Outside {
    Edit(Edit),
    Scene {
        author: String,
        text: String,
        wrote: Option<u64>,
    },
}

/// One peer's inputs for a tick, each value as [`text::write`] writes it.
///
/// - Commands, by layer index.
/// - What applies before the tick, with the ticket of each one this peer offered.
/// - The host's patches, by number.
#[derive(Default)]
struct Inputs {
    commands: Vec<(usize, String)>,
    edits: Vec<(Option<Ticket>, String)>,
    scenes: Vec<(Option<Ticket>, String)>,
    patches: Vec<usize>,
    /// The other peer's: whether they've come whole, and the bytes they hold ([`input_bytes`]).
    whole: bool,
    bytes: usize,
    /// This peer's: whether they hold an edit or a patch, and whether they went on the stream.
    ///
    /// An edit comes from outside the layers, or from a layer whose commands edit. Edits and
    /// patches apply only at a tick run on both peers' inputs. `streamed` ticks need no resend.
    authored: bool,
    streamed: bool,
}

impl Inputs {
    /// Whether they hold anything. If the other peer's do, predicting them empty missed them.
    fn any(&self) -> bool {
        !(self.commands.is_empty()
            && self.edits.is_empty()
            && self.scenes.is_empty()
            && self.patches.is_empty())
    }
}

/// What a tick runs on: both peers' inputs merged, the host's first.
///
/// It holds what applies before the tick, each with its ticket if this peer offered it. It also
/// holds each layer's commands as text.
#[derive(Default)]
pub(crate) struct Merged {
    pub(crate) inputs: Vec<(Option<Ticket>, Outside)>,
    commands: Vec<Queued>,
    /// The patches applying before the tick, in order, with their tickets.
    #[cfg(feature = "dev")]
    pub(crate) patches: Vec<(Ticket, subsecond::JumpTable)>,
}

/// A layer's command for a tick, as text, and whose it is.
struct Queued {
    layer: usize,
    /// The player whose command it is; `None` for a server's own.
    player: Option<u8>,
    /// Whether it's a server's client's command, taken by the server or predicted by the client.
    ///
    /// A remote command's text may name only loaded assets ([`unloaded`]). So a client predicts as
    /// refused what its server refuses. A lockstep peer's and a server's own commands load what
    /// they name. Likewise each peer loads what both peers' inputs name, and a replay loads what
    /// its recording's inputs name.
    remote: bool,
    text: String,
}

impl Queued {
    fn of(
        commands: impl IntoIterator<Item = (usize, String)>,
        player: Option<u8>,
        remote: bool,
    ) -> impl Iterator<Item = Self> {
        commands.into_iter().map(move |(layer, text)| Self {
            layer,
            player,
            remote,
            text,
        })
    }
}

impl Merged {
    /// Empties `queue` and fills it with the layer's commands for the tick.
    ///
    /// `queue` is layer `layer`'s, of type `name`. Commands are read against `cx`'s world. A
    /// server's client's command that names an asset the server hasn't loaded is refused. Other
    /// commands' assets are loaded, like a run that follows another loads them.
    ///
    /// A command the layer refuses, or that isn't one, is refused alone; the rest go on. Refusals
    /// are logged once per layer and tick as `net.bad_command`, with the count, the first's player
    /// and why. They are logged once because a client may send thousands a packet.
    pub(crate) fn fill(
        &self,
        layer: usize,
        name: &str,
        queue: &mut dyn Commands,
        cx: &mut Context,
    ) {
        queue.clear();
        let mut refused = 0;
        let mut first = None;
        let commands = self.commands.iter().filter(|queued| queued.layer == layer);
        for queued in commands {
            let pushed = Text::parse(&queued.text, 1).and_then(|text| {
                if queued.remote {
                    unloaded(&text, cx.world())?;
                } else {
                    cx.load_followed(&text);
                }
                let command = text.value(cx.world());
                if let Some(player) = queued.player {
                    steers_its_own(&command, player)?;
                }
                // A server's clients and a lockstep joiner don't have the world.
                let guest = queued.remote || queued.player.is_some_and(|player| player > 0);
                if guest
                    && name == PLAYER_INPUT
                    && matches!(&command, Value::Variant(input, _) if input == SCENE)
                {
                    let message = "only the run that has the session's world changes its scene";
                    return Err(Error::new(codes::NET_BAD_COMMAND, message));
                }
                queue.push(&command)
            });
            if let Err(error) = pushed {
                refused += 1;
                first.get_or_insert((queued.player, error));
            }
        }
        if let Some((player, error)) = first {
            let whose = match player {
                Some(player) => format!("player {player}'s"),
                None => "the server's own".to_owned(),
            };
            error!(
                code = codes::NET_BAD_COMMAND.as_str(),
                layer = name,
                player,
                refused,
                "Refused {refused} commands for layer {name}, the first {whose}: {error:#}"
            );
        }
    }
}

/// Fails with `net.bad_command` if `command`, from player `player`'s inputs, names another player.
///
/// A command names a player by a field `player` that holds an integer, as Shards' commands name the
/// player they steer. The field may be at any depth: in the command, or in a struct, variant, list
/// or option the command holds, as `Act(Order { player: 1, .. })` holds it. The integer may be
/// wrapped in an option or a one-field tuple struct, as `player: Some(1)` or `player: Seat(1)`.
/// Layers queue commands only for their own player, and peers refuse alike. A server's own
/// commands steer any player, so they aren't checked.
fn steers_its_own(command: &Value, player: u8) -> Result<()> {
    let Some(named) = other_player(command, player) else {
        return Ok(());
    };
    let message = format!(
        "it names player {named}, and came in player {player}'s inputs: a player's commands steer \
         that player alone"
    );
    Err(Error::new(codes::NET_BAD_COMMAND, message))
}

/// The first player other than `player` that a field `player` in `value` names, at any depth.
///
/// Values nest at most [`MAX_DEPTH`](crate::ecs::MAX_DEPTH) deep as text reads them, so the walk
/// recurses no deeper.
fn other_player(value: &Value, player: u8) -> Option<i128> {
    match value {
        Value::Variant(_, fields) | Value::Struct(fields) => {
            fields.iter().find_map(|(name, field)| {
                let named = (name == "player").then(|| player_number(field)).flatten();
                match named {
                    Some(named) if named != i128::from(player) => Some(named),
                    _ => other_player(field, player),
                }
            })
        }
        Value::List(elements) => {
            (elements.iter()).find_map(|element| other_player(element, player))
        }
        Value::Option(Some(held)) => other_player(held, player),
        _ => None,
    }
}

/// The integer a field `player` holds: itself, or held by an option or a one-field tuple struct.
fn player_number(value: &Value) -> Option<i128> {
    match value {
        Value::UInt(number) => Some(i128::from(*number)),
        Value::Int(number) => Some(i128::from(*number)),
        Value::Option(Some(held)) => player_number(held),
        Value::Struct(fields) => match &fields[..] {
            [(name, held)] if name == "0" => player_number(held),
            _ => None,
        },
        _ => None,
    }
}

/// Fails with `net.bad_command` if `text` names a texture, model, font or prefab `world` hasn't
/// loaded.
///
/// `text` is a command from a server's client, or the client's own as it predicts it. A client
/// names only what its server has, like its state does. So a client can't make the server load
/// what it names, or stand in for it. A name the server would find in the game but hasn't loaded
/// is refused too. Once loaded, the server's states would name it, and a client that hasn't loaded
/// it can't read them.
fn unloaded(text: &Text, world: &World) -> Result<()> {
    let mut names = Vec::new();
    text.assets(&mut names);
    let assets = world.assets();
    let Some(unloaded) = names.iter().find(|named| !assets.has(named)) else {
        return Ok(());
    };
    let kind = match unloaded {
        Asset::Texture(_) => "texture",
        Asset::Model(_) => "model",
        Asset::Font(_) => "font",
        Asset::Prefab(_) => "prefab",
    };
    let message = format!(
        "it names {kind} `{}`, which the server hasn't loaded, and a client's commands name only \
         those it has",
        unloaded.name()
    );
    Err(Error::new(codes::NET_BAD_COMMAND, message))
}

/// A run's stalls: how many, their total and longest time, and when the current one started.
///
/// A stall is a run of frames that waited, with ticks owed, for what the next tick needs from the
/// link's other end. That is a lockstep peer's inputs, or a client's server states past its window.
/// `net.delay` and `net.corrected` log the count and times.
#[derive(Default)]
struct Stalls {
    count: u64,
    total: Duration,
    longest: Duration,
    since: Option<Instant>,
}

impl Stalls {
    /// Notes a tick waited at `now`. Starts a stall unless one has started.
    fn waited(&mut self, now: Instant) {
        self.since.get_or_insert(now);
    }

    /// Ends the stall going on at `now`, as a tick runs or the link is lost.
    fn end(&mut self, now: Instant) {
        if let Some(since) = self.since.take() {
            let stall = now.saturating_duration_since(since);
            self.count += 1;
            self.total += stall;
            self.longest = self.longest.max(stall);
        }
    }

    /// Count, total and longest, in milliseconds.
    fn logged(&self) -> (u64, u64, u64) {
        let millis = |time: Duration| time.as_millis() as u64;
        (self.count, millis(self.total), millis(self.longest))
    }
}

/// What [`Lockstep::turn`], [`Server::turn`] and [`Client::turn`] ask for between ticks.
pub(crate) enum Turn {
    None,
    /// The host owes its joiner its world, or the server a client its own.
    Send,
    /// The joiner has its host's world, or the client its server's: its tick and snapshot file.
    Restore((u64, Vec<u8>)),
}

/// A run's session as a game's UI shows it ([`Context::session`]): code, player and phase.
#[derive(Clone)]
pub struct SessionStatus {
    code: Arc<str>,
    inviting: bool,
    player: u8,
    phase: SessionPhase,
}

impl SessionStatus {
    /// The session's 20-symbol code or its single-use 12-symbol invitation, in fours.
    ///
    /// A regional session prefixes the region and a colon.
    ///
    /// The host's UI shows it for the player to give the joiner. Keep it private.
    /// The engine omits it from logs and this type's `Debug`.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The host's single-use invitation while registered and still accepting attempts.
    ///
    /// Use this to decide when to display or copy an invitation. Keep it private.
    pub fn invitation(&self) -> Option<&str> {
        self.inviting.then_some(&self.code)
    }

    /// The run's player: 0 for the host, 1 for the joiner.
    pub fn player(&self) -> u8 {
        self.player
    }

    /// Where the session stands for this run.
    pub fn phase(&self) -> &SessionPhase {
        &self.phase
    }
}

impl std::fmt::Debug for SessionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStatus")
            .field("player", &self.player)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

/// Where a session stands for a run ([`SessionStatus::phase`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionPhase {
    /// The host's, with no one joined, or the joiner lost: it plays on alone.
    Waiting,
    /// The joiner's, while no run hosts its code at the relay: it asks again each second.
    Unhosted,
    /// The joiner's, connected or connecting, until the host's world takes its own's place.
    Joining,
    /// Both runs play.
    Playing,
    /// The connection was refused or the invitation is no longer usable.
    ///
    /// A regular joiner retries in 5 s. A failed pairing needs a new attempt by the player.
    /// On an expired invitation the host must start a new session.
    ///
    /// A run of another build is refused like this. So is a joiner that refused a run posing as
    /// its host, one with the code but not the host's key.
    Refused { why: Arc<str> },
    /// The relay can't be reached, or refused or lost the session's room, saying why.
    ///
    /// The run retries: the host every 5 s, the joiner every second.
    Unreachable { why: Arc<str> },
    /// The joiner's, whose host is lost.
    ///
    /// The joiner freezes and reconnects. Once it does, the host's world takes its place again.
    Lost,
}

/// What the runs of a tick that may run again have played. A rerun plays only what isn't here.
#[derive(Debug, Default)]
pub(crate) struct Played {
    pub(crate) sounds: Vec<Sound>,
    pub(crate) rumbles: Vec<Rumble>,
}

/// The networked session a run takes part in: a lockstep peer, a server that owns the world, or a
/// client.
///
/// `--host`, `--join`, `--serve` or `--connect` sets it. Each is boxed because their sizes differ.
pub(crate) enum Session {
    Peer(Box<Lockstep>),
    Server(Box<Server>),
    Client(Box<Client>),
}

/// A session's numbers for the Network overlay, copied each frame.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NetStats {
    pub(crate) role: NetRole,
    /// The round trip's mean in seconds, and its deviation where it's timed, like the lockstep
    /// link's.
    ///
    /// Both are none before a trip is timed. A client's trip is from its hello to its world. A
    /// server's links time none.
    pub(crate) trip: Option<f64>,
    pub(crate) deviation: Option<f64>,
    /// The ticks a peer's inputs go ahead; none for a server or client.
    pub(crate) delay: Option<u64>,
    /// The most ticks a rollback peer runs on predictions; 0 for lockstep, which predicts none.
    pub(crate) window: u64,
    /// Ticks that waited for the other's inputs (for a client, its stalls).
    ///
    /// `rolled` holds the rollbacks, the ticks they reran, and the most reran at once.
    pub(crate) waits: u64,
    pub(crate) rolled: [u64; 3],
    /// Bytes sent and taken on every link so far.
    pub(crate) bytes: [u64; 2],
    /// The links to peers or clients.
    pub(crate) links: usize,
}

/// What a run is in its session, as [`NetStats`] says.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetRole {
    Host,
    Joiner,
    Server,
    Client,
}

/// What a run's flags give it of session `net`: its own key, or its host's code.
///
/// - A host or server takes its key from the file at `key` if given ([`Key::keep`]), or else makes
///   one for this session. It prints its code to stdout, `code 7KQ2-9XMB-4TZD-P0WH-3RNA`, for the
///   joining runs. The log says only where the key came from (`net.code`), because the code keys
///   the session's links and the key lets a run pose as the host.
/// - A joiner or client takes `code`, or the code of the key in the file at `key`, as a tool that
///   starts both ends gives it.
///
/// Fails with `net.key`, naming the file but not the key, if the key's file can't be read, holds
/// no key or can't be written. Fails with `net.start` if a host or server can't make or print its
/// code, or if a joiner or client is given neither code nor key.
pub(crate) fn given(
    net: &Net,
    code: Option<JoinCode>,
    key: Option<&Path>,
    invite: bool,
    region: Option<&str>,
) -> Result<Given> {
    let unkept = |error: io::Error, path: &Path| {
        let why = format!("can't keep the run's key in {}", path.display());
        Error::new(codes::NET_KEY, why).with_source(error)
    };
    if matches!(net, Net::Join(_) | Net::Connect(_)) {
        return match (code, key) {
            (Some(code), _) => Ok(code.into()),
            (None, Some(path)) => (Key::read(path).map(|key| Given::Code(key.code())))
                .map_err(|error| unkept(error, path)),
            (None, None) => {
                let why = "a joiner or a client is given the session's code, as its host printed \
                           it, or its host's key";
                Err(Error::new(codes::NET_START, why))
            }
        };
    }
    let failed = |why: &str, error: io::Error| {
        Error::new(codes::NET_START, format!("can't {why} the session's code")).with_source(error)
    };
    let (key, kept) = match key {
        Some(path) => {
            let (key, made) = Key::keep(path).map_err(|error| unkept(error, path))?;
            (key, Some((path, made)))
        }
        None => (Key::make().map_err(|error| failed("make", error))?, None),
    };
    let given = if invite {
        Given::Offer(key, Invite::make().map_err(|error| failed("make", error))?)
    } else {
        Given::Key(key)
    };
    let code = given.code();
    match region {
        Some(tag) => writeln!(io::stdout(), "code {tag}:{code}"),
        None => writeln!(io::stdout(), "code {code}"),
    }
    .map_err(|error| failed("print", error))?;
    match kept {
        Some((path, made)) => {
            let how = if made { "Made" } else { "Read" };
            info!(
                code = codes::NET_CODE.as_str(),
                path = %path.display(),
                "{how} the run's key in {}, and printed the session's code it names to stdout",
                path.display()
            );
        }
        None if invite => info!(
            code = codes::NET_CODE.as_str(),
            "Printed a one-use invitation to stdout. It expires in five minutes."
        ),
        None => info!(
            code = codes::NET_CODE.as_str(),
            "Made a key for this session, and printed the session's code it names to stdout, for \
             the runs that join it"
        ),
    }
    Ok(given)
}

impl Session {
    /// Starts the session `net` says, as `given` names it.
    ///
    /// The session is for app `app` of build `build` with `layers` bottom up ([`Lockstep::start`],
    /// [`Server::start`], [`Client::start`]). A host or server takes connections with its key. A
    /// joiner or client refuses a host or server that doesn't hold the key its code names.
    ///
    /// Fails with `net.build` if the run's build can't be read ([`Build::name`]). Fails with
    /// `net.start` if a host or server can't listen at its address or is given only a code, or if
    /// a server's or a client's thread can't start. An unreachable relay isn't a failure. A host or
    /// server registers once it can, and a joiner or client comes for its room once it can
    /// ([`listen`], [`connect`]).
    pub(crate) fn start(
        net: &Net,
        given: Given,
        app: &'static str,
        build: &Build,
        layers: &[&str],
    ) -> Result<Self> {
        let build = build.name()?;
        Ok(match net {
            Net::Host(_) | Net::Join(_) => {
                Self::Peer(Box::new(Lockstep::start(net, given, app, &build, layers)?))
            }
            Net::Serve(at) => {
                let Given::Key(key) = given else {
                    return Err(Error::new(codes::NET_START, KEYLESS));
                };
                Self::Server(Box::new(Server::start(at, key, app, &build, layers)?))
            }
            Net::Connect(endpoint) => {
                let JoinCode::Full(code) = given.code() else {
                    return Err(Error::new(
                        codes::NET_START,
                        "a client needs a full session code",
                    ));
                };
                Self::Client(Box::new(Client::start(
                    endpoint, code, app, &build, layers,
                )?))
            }
        })
    }

    /// Starts the session like [`start`](Self::start), then sets prediction and link conditions.
    ///
    /// Its peers predict if `rollback` ([`predict`](Self::predict)). Its links are conditioned by
    /// `link` ([`condition`](Self::condition)).
    ///
    /// Fails like `start`.
    pub(crate) fn begin(
        net: &Net,
        given: Given,
        app: &'static str,
        build: &Build,
        layers: &[&str],
        rollback: bool,
        link: Option<Conditions>,
    ) -> Result<Self> {
        let mut session = Self::start(net, given, app, build, layers)?;
        if rollback {
            session.predict();
        }
        if let Some(link) = link {
            session.condition(link);
        }
        Ok(session)
    }

    /// Keep a peer's session status in sync with the code printed at startup.
    pub(crate) fn show_region(&mut self, tag: &str) {
        if let Self::Peer(peer) = self {
            peer.code = format!("{tag}:{}", peer.code).into();
        }
    }

    /// Has the session's hellos name `data`, the run's mods' data, from now on.
    ///
    /// A run's data is frozen as its layers load mods, after the session starts, and a joiner's
    /// becomes its host's. So the stack gives it at each turn, before any hello goes.
    pub(crate) fn name_data(&mut self, data: &crate::Data) {
        let named = match self {
            Self::Peer(net) => &mut net.data,
            Self::Server(server) => &mut server.data,
            Self::Client(client) => &mut client.data,
        };
        // Compared as bytes, so a turn allocates nothing unless the data changed.
        let mut digest = [b'-'; 16];
        let digest: &[u8] = if data.is_empty() {
            &digest[..1]
        } else {
            for (at, nibble) in digest.iter_mut().enumerate() {
                let value = (data.digest() >> (60 - 4 * at)) & 0xf;
                *nibble = b"0123456789abcdef"[value as usize];
            }
            &digest
        };
        if named.as_bytes() != digest {
            *named = String::from_utf8_lossy(digest).into_owned();
        }
    }

    pub(crate) fn predict(&mut self) {
        if let Self::Peer(net) = self {
            net.predict();
        }
    }

    pub(crate) fn condition(&mut self, conditions: Conditions) {
        let random = RandomState::new().hash_one(0);
        match self {
            Self::Peer(net) => net.condition(conditions),
            Self::Server(server) => (server.conditions, server.random) = (Some(conditions), random),
            Self::Client(client) => (client.conditions, client.random) = (Some(conditions), random),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_clock(&mut self, clock: Clock) {
        match self {
            Self::Peer(net) => net.clock = clock,
            Self::Server(server) => server.time = clock,
            Self::Client(client) => {
                client.came = clock.now();
                if clock.is_driven() {
                    client.wait = tests::PATIENCE;
                }
                client.time = clock;
            }
        }
    }

    /// The session as a game's UI shows it, for a peer.
    ///
    /// `None` for a server or client, because a game's UI doesn't start those.
    pub(crate) fn status(&self) -> Option<SessionStatus> {
        match self {
            Self::Peer(net) => Some(SessionStatus {
                code: net.code.clone(),
                inviting: net.inviting(),
                player: net.player(),
                phase: net.phase(),
            }),
            Self::Server(_) | Self::Client(_) => None,
        }
    }

    /// The session's numbers for the Network overlay.
    #[cfg(feature = "dev")]
    pub(crate) fn stats(&self) -> NetStats {
        match self {
            Self::Peer(net) => net.stats(),
            Self::Server(server) => server.stats(),
            Self::Client(client) => client.stats(),
        }
    }

    pub(crate) fn app(&self) -> &'static str {
        match self {
            Self::Peer(net) => net.app(),
            Self::Server(server) => server.app,
            Self::Client(client) => client.app,
        }
    }

    pub(crate) fn player(&self) -> Option<u8> {
        match self {
            Self::Peer(net) => Some(net.player()),
            Self::Server(_) => None,
            Self::Client(client) => client.player,
        }
    }

    /// Whether the run follows another's world, like a joiner or client: that world takes its own's
    /// place.
    pub(crate) fn follows(&self) -> bool {
        match self {
            Self::Peer(net) => !net.hosts(),
            Self::Server(_) => false,
            Self::Client(_) => true,
        }
    }

    pub(crate) fn ready(&self, tick: u64) -> bool {
        match self {
            Self::Peer(net) => net.ready(tick),
            Self::Server(_) => true,
            Self::Client(client) => client.ready(tick),
        }
    }

    pub(crate) fn waited(&mut self, tick: u64) {
        match self {
            Self::Peer(net) => net.waited(tick),
            Self::Server(_) => {}
            Self::Client(client) => client.waited(),
        }
    }

    /// The time a frame `dt` after the last owes the run's ticks. A server's is `dt`.
    pub(crate) fn pace(&mut self, dt: Duration) -> Duration {
        match self {
            Self::Peer(net) => net.pace(dt),
            Self::Server(_) => dt,
            Self::Client(client) => client.pace(dt),
        }
    }

    pub(crate) fn start_tick<'q>(
        &mut self,
        tick: u64,
        queues: impl Iterator<Item = (usize, &'q mut dyn Commands)>,
        world: &World,
    ) {
        match self {
            Self::Peer(net) => net.start_tick(tick, queues, world),
            Self::Server(server) => server.start_tick(queues, world),
            Self::Client(client) => client.start_tick(tick, queues, world),
        }
    }

    /// What tick `tick` runs on.
    ///
    /// A peer keeps a world copy ([`Lockstep::keep`]) when a tick on predicted inputs starts.
    pub(crate) fn inputs(&mut self, tick: u64, cx: &mut Context) -> Merged {
        match self {
            Self::Peer(net) => {
                if !net.settled(tick) {
                    net.keep(tick, cx.world());
                }
                net.inputs(tick, cx)
            }
            Self::Server(server) => server.inputs(tick),
            Self::Client(client) => client.inputs(tick),
        }
    }

    /// Keeps the result of the edit offered with `ticket`, applied before `tick`. Only a peer's
    /// ticks apply edits.
    pub(crate) fn did(&mut self, ticket: Ticket, tick: u64, done: Result<Done>) {
        if let Self::Peer(net) = self {
            net.did(ticket, tick, done);
        }
    }

    /// What the runs of tick `tick` played, if the tick may run again.
    ///
    /// A tick may run again on a rollback peer if it ran on predicted inputs. On a client it may,
    /// because a server's state may correct it.
    pub(crate) fn played(&mut self, tick: u64) -> Option<&mut Played> {
        match self {
            Self::Peer(net) => net.played(tick),
            Self::Server(_) => None,
            Self::Client(client) => Some(client.played.entry(tick).or_default()),
        }
    }

    /// Ends tick `tick` once it has run. A peer ends it only if it ran on both peers' inputs, and
    /// otherwise measures the world for its next prediction.
    pub(crate) fn ran(&mut self, tick: u64, world: &mut World) {
        match self {
            Self::Peer(net) if net.settled(tick) => net.end_tick(tick, world),
            Self::Peer(net) => net.ran_predicted(world),
            Self::Server(server) => server.end_tick(tick, world),
            Self::Client(client) => client.end_tick(tick, world),
        }
    }

    pub(crate) fn turn(&mut self, next: u64) -> Turn {
        match self {
            Self::Peer(net) => net.turn(next),
            Self::Server(server) => server.turn(next),
            Self::Client(client) => client.turn(),
        }
    }

    /// Sends `world` at tick `next` to the joiner or clients owed it.
    ///
    /// `write` writes it as a snapshot file: whole for a joiner, and only what each sees for a
    /// client. `write` gives nothing for a world that can't be written. That world stays owed.
    pub(crate) fn send_world(
        &mut self,
        world: &World,
        write: &mut dyn FnMut(Option<&Seen>) -> Option<Vec<u8>>,
        next: u64,
    ) {
        match self {
            Self::Peer(net) => {
                if let Some(text) = write(None) {
                    net.send_world(&text, world.assets().counts(), next);
                }
            }
            Self::Server(server) => server.send_world(world, write, next),
            Self::Client(_) => {}
        }
    }

    /// Says the world of a joiner's host or a client's server is in place. Returns the tick to go
    /// on from.
    pub(crate) fn restored(&mut self, tick: u64, world: &World) -> u64 {
        match self {
            Self::Peer(net) => {
                net.restored(tick);
                tick
            }
            Self::Server(_) => tick,
            Self::Client(client) => client.restored(tick, world),
        }
    }

    pub(crate) fn lose(&mut self, why: &str) {
        match self {
            Self::Peer(net) => net.lose(why),
            Self::Server(_) => {}
            Self::Client(client) => client.lose(why),
        }
    }

    /// Leaves the other run for `why`, as a host refuses a joiner. A joiner tries again after
    /// [`REFUSED`] ([`Lockstep::refuse`]).
    pub(crate) fn refuse(&mut self, why: &str) {
        match self {
            Self::Peer(net) => net.refuse(why),
            Self::Server(_) => {}
            Self::Client(client) => client.lose(why),
        }
    }

    /// The first tick to run again from, if any, whose world [`start_of`](Self::start_of) gives.
    pub(crate) fn settle(&mut self, next: u64, world: &World) -> Option<u64> {
        match self {
            Self::Peer(net) => net.settle(next, world),
            Self::Server(_) => None,
            Self::Client(client) => client.settle(next, world),
        }
    }

    pub(crate) fn start_of(&self, tick: u64) -> &World {
        match self {
            Self::Peer(net) => net.start_of(tick),
            Self::Server(_) => unreachable!("a server runs no tick again"),
            Self::Client(client) => client.start_of(tick),
        }
    }

    pub(crate) fn rolled_back(&mut self, from: u64, next: u64) {
        match self {
            Self::Peer(net) => net.rolled_back(from, next),
            Self::Server(_) => {}
            Self::Client(client) => client.rolled_back(from, next),
        }
    }

    pub(crate) fn ended(&self) {
        match self {
            Self::Peer(net) => net.ended(),
            Self::Server(server) => server.ended(),
            Self::Client(client) => client.ended(),
        }
    }
}

/// The tick `text` names. `None` unless it's a number below [`TICKS`].
fn tick_of(text: &str) -> Option<u64> {
    text.parse().ok().filter(|&tick| tick < TICKS)
}

/// The number `text` is, or none if `-`, a packet's header number not yet had. `None` if neither.
fn optional<T: std::str::FromStr>(text: &str) -> Option<Option<T>> {
    if text == "-" {
        Some(None)
    } else {
        text.parse().ok().map(Some)
    }
}

/// Reads a packet's inputs, `lines`: each tick's `c` lines, then the `t` saying they're whole.
///
/// Each `t` line gives the tick and its commands, with their layers' indices, to `each`. Returns
/// `None` at a line that isn't one of these, after giving the ticks before it.
fn read_batches(
    lines: std::str::Lines<'_>,
    mut each: impl FnMut(u64, Vec<(usize, String)>),
) -> Option<()> {
    let mut commands = Vec::new();
    for line in lines {
        let (kind, rest) = line.split_once(' ')?;
        let mut parts = rest.splitn(3, ' ');
        let tick = tick_of(parts.next()?)?;
        match kind {
            "c" => {
                let layer = parts.next()?.parse::<usize>().ok()?;
                commands.push((tick, layer, parts.next()?.to_owned()));
            }
            "t" if parts.next().is_none() => {
                if commands.iter().any(|&(of, ..)| of != tick) {
                    return None;
                }
                each(
                    tick,
                    commands
                        .drain(..)
                        .map(|(_, layer, value)| (layer, value))
                        .collect(),
                );
            }
            _ => return None,
        }
    }
    Some(())
}

fn write_inputs(out: &mut String, tick: u64, inputs: &Inputs) {
    let written = "a string takes any text";
    for (layer, command) in &inputs.commands {
        writeln!(out, "c {tick} {layer} {command}").expect(written);
    }
    for (_, edit) in &inputs.edits {
        writeln!(out, "e {tick} {edit}").expect(written);
    }
    for (_, scene) in &inputs.scenes {
        writeln!(out, "s {tick} {scene}").expect(written);
    }
    for number in &inputs.patches {
        writeln!(out, "p {number} {tick}").expect(written);
    }
    writeln!(out, "t {tick}").expect(written);
}

/// The bytes an input of `text` holds once taken: its text and its entry.
///
/// An entry counts too, so a flood of empty inputs counts against [`MAX_HELD`].
fn input_bytes(text: &str) -> usize {
    text.len() + size_of::<(usize, String)>()
}

/// The level zstd packs a joiner's or client's world at: its quick default, like states'.
const PACKING: i32 = 3;

/// The most characters of a packed world's line: 64 KiB, a multiple of four.
const PACKED_LINE: usize = 1 << 16;

/// Packs `file`, a world's snapshot file, for the stream.
///
/// The file is compressed by zstd, then written as padded base64 (RFC 4648) in lines of at most
/// [`PACKED_LINE`] characters, each with its line break. Each line but the last holds a multiple of
/// four characters, so the lines joined are base64 too. Base64 costs a third more than the bytes,
/// and lets the stream stay lines of text.
///
/// Fails like zstd does.
pub(crate) fn pack_world(file: &[u8]) -> io::Result<String> {
    let bytes = zstd::bulk::compress(file, PACKING)?;
    let characters = bytes.len().div_ceil(3) * 4;
    let mut packed = String::with_capacity(characters + characters / PACKED_LINE + 1);
    // Three bytes make four characters, so each line but the last is whole groups of four.
    for line in bytes.chunks(PACKED_LINE / 4 * 3) {
        gg_core::base64::encode_into(&mut packed, line);
        packed.push('\n');
    }
    Ok(packed)
}

/// The snapshot file of `packed`, the lines of a world [`pack_world`] packed, given its `size`.
///
/// The file takes no more memory than its bytes unpack to, like a state's
/// ([`decompress`](client::decompress)).
///
/// Fails with `InvalidData` for lines that aren't base64, or a file that isn't `size` bytes, and
/// like zstd does.
pub(crate) fn unpack_world(packed: &str, size: usize) -> io::Result<Vec<u8>> {
    let _region = crate::hang::world(size);
    let invalid = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_owned());
    let joined: String = packed.lines().collect();
    let bytes =
        gg_core::base64::decode(&joined).ok_or_else(|| invalid("its lines aren't base64"))?;
    client::decompress(&bytes, None, size)
}

#[cfg(test)]
mod tests;
