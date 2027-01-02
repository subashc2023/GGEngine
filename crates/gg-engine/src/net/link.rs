//! A session's link to the other end: its stream's threads, its packets, and what it counts.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, ErrorKind, Read as _};
use std::mem;
use std::net::{Shutdown, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use gg_core::base64;
use tracing::{info, warn};

#[cfg(doc)]
use super::Lockstep;
use super::handshake::{Hangup, RefusalBucket, Relayed, Slot};
use super::path::{self, Change, Path};
use super::secure::{self, Keys, Opened, Replays, Sealer};
#[cfg(test)]
use super::tests;
use super::{
    Clock, HELLO, Inputs, LOST, MAX_HELD, MAX_LINE, MAX_PACKET, MAX_PACKET_TEXT, MAX_WORLD,
    write_inputs,
};
use crate::args::Conditions;
use crate::codes;
use crate::{Tick, api};

/// How long a link through a relay waits for the relay to answer its socket's bind before binding
/// again.
///
/// `BOUND` is how long, once answered, before it binds anyway. The router's mapping may change,
/// and binding keeps the mapping alive while the link sends nothing else.
const BIND: Duration = Duration::from_millis(250);
const BOUND: Duration = Duration::from_secs(1);

/// A relay's UDP path has to work both ways. Each end says whether it heard the other's
/// datagrams through the relay within this time. A newer negative report ends confirmation
/// immediately, so one-way loss costs one timeout instead of two.
const RELAY_QUIET: Duration = Duration::from_millis(500);

/// The bits of the byte that starts each packet's text, sealed.
///
/// - `HEARS`: whether this end hears the other direct ([`Path::hears_direct`]).
/// - `VIA_RELAY`: whether it hears the other through the relay's socket.
/// - `PROBE`: whether the packet is a probe ([`path`]). A probe's text is its challenge, 8 bytes
///   big-endian, and nothing else.
/// - `PULSE`: a relay datagram without a payload, sent while the stream carries packets.
const HEARS: u8 = 1;
const VIA_RELAY: u8 = 1 << 1;
const PROBE: u8 = 1 << 2;
const PULSE: u8 = 1 << 3;

/// While the relay's socket isn't proven both ways, send payloads on the sealed stream alone.
/// Keep probing over UDP every [`path::REPROBE`] so a returning path takes over.
#[derive(Default)]
struct RelayPath {
    heard: Option<Instant>,
    confirmed: Option<Instant>,
    report_nonce: Option<u64>,
    pulse: Option<Instant>,
    streaming: bool,
}

impl RelayPath {
    /// Only the newest report can change the return path. A reordered datagram still
    /// proves this direction, but mustn't undo a switch to the stream or back to UDP.
    fn received(&mut self, nonce: u64, via_relay: bool, now: Instant) {
        self.heard = Some(now);
        if self.report_nonce.is_none_or(|last| nonce > last) {
            self.report_nonce = Some(nonce);
            self.confirmed = via_relay.then_some(now);
        }
    }

    fn hears(&self, now: Instant) -> bool {
        self.heard
            .is_some_and(|at| now.saturating_duration_since(at) < RELAY_QUIET)
    }

    fn datagrams(&self, now: Instant) -> bool {
        self.confirmed
            .is_some_and(|at| now.saturating_duration_since(at) < RELAY_QUIET)
    }

    fn probe(&mut self, now: Instant) -> bool {
        if self
            .pulse
            .is_some_and(|at| now.saturating_duration_since(at) < path::REPROBE)
        {
            return false;
        }
        self.pulse = Some(now);
        true
    }
}

/// Loss in just one direction takes effect at the first negative report. A packet still
/// in flight from before a loss or recovery can't reverse that change.
#[test]
fn one_way_loss_and_recovery_follow_the_newest_relay_report() {
    let mut path = RelayPath::default();
    let now = Instant::now();
    path.received(1, true, now);
    assert!(path.datagrams(now));
    path.received(3, false, now);
    path.received(2, true, now);
    assert!(path.hears(now) && !path.datagrams(now));
    path.received(5, true, now);
    path.received(4, false, now);
    assert!(path.datagrams(now));
    assert!(!path.datagrams(now + RELAY_QUIET));
}

/// A probe's bytes, sealed: 33. Tests tell probes by it.
#[cfg(test)]
pub(super) const PROBE_BYTES: usize = secure::SEALED + 1 + 8;

/// How long the writing thread goes with nothing to write before it writes `k`, a line that says
/// only that this end is there.
///
/// It writes `k` only while the run goes on ([`write_from`]). So a run whose main thread hangs is
/// lost after [`LOST`], like one that stopped.
pub(super) const KEEP: Duration = Duration::from_secs(1);

/// How much a link's reading thread reads before the main thread takes it.
///
/// - `line`: the most bytes a line may have, not counting its line break. The reader drops the
///   connection past it.
/// - `waiting`: the most bytes waiting for the main thread ([`Received::held`]). Past it, the
///   reader reads no more until the main thread takes them, so TCP holds the other end back. A
///   reader that waits so for [`LOST`] stops, and the link is lost.
#[derive(Clone, Copy)]
pub(super) struct Reads {
    pub(super) line: usize,
    pub(super) waiting: usize,
}

impl Reads {
    /// A lockstep peer's, and a client's of its server: lines of up to [`MAX_LINE`], and
    /// [`MAX_HELD`] waiting, which holds a scene file's save and the inputs around it.
    pub(super) const PEER: Self = Self {
        line: MAX_LINE,
        waiting: MAX_HELD,
    };
}

/// The most bytes a link holds unsent: a world, and [`MAX_HELD`] of other lines.
///
/// A text that would take the link past it isn't sent, and the send fails ([`Link::send`]). A
/// lockstep peer then loses the link at once. Otherwise, the link is lost at its next
/// [`take`](Link::take), as a server's link to a client is. So an end that keeps its link alive
/// but reads at a trickle holds at most this of the other's memory: a server's client, or a
/// lockstep peer that says it joined and then desyncs again and again, each desync queuing its
/// host's world.
const MOST_UNSENT: usize = MAX_WORLD + MAX_HELD;

/// The most packets a link takes from its socket at a [`take`](Link::take). The rest wait in the
/// OS's buffer for the next.
///
/// So a flood of packets holds a take to a few megabytes, however fast it comes.
const MOST_PACKETS: usize = 4096;

/// A second of the relay's default stream rate. Past this, drop packets as UDP would, so
/// repeating the same unacknowledged inputs can't crowd a world or an edit out of the queue.
const STREAM_BACKLOG: usize = 128 << 10;
const PACKET: &str = "packet ";

/// How long a link's reading thread waits at a time while its lines wait past
/// [`Reads::waiting`]. The main thread wakes it as it takes them.
const PARKED: Duration = Duration::from_millis(10);

/// Recycled text buffers kept in [`Outbox::spares`], and the largest capacity kept for reuse.
const MAX_SPARE_STRINGS: usize = 16;
const MAX_SPARE_CAPACITY: usize = 4096;

/// Recycled packet buffers kept on [`Link`] for [`secure::open_packet_into`].
const MAX_SPARE_PACKETS: usize = 32;

/// Bounded wait and byte cap for draining trailing peer bytes after `Shutdown::Write` on a
/// refused link, preventing a Windows TCP RST before the peer reads the refusal line.
const REFUSE_LINGER: Duration = Duration::from_millis(500);
const REFUSE_DRAIN: usize = 64 << 10;
/// How often [`drain`] looks for bytes.
const DRAIN_POLL: Duration = Duration::from_millis(5);

/// Shared outbound queue and recycled string buffers between the main thread and `gg-net-write`.
struct Outbox {
    queue: VecDeque<Sent>,
    spares: Vec<String>,
    closed: bool,
    refused: bool,
    stopped: bool,
    /// Handshake slot held until a refused link finishes its [`REFUSE_LINGER`] teardown.
    slot: Option<Slot>,
}

/// What a link's writing thread writes: a text of its own, or one it shares with other links, such
/// as a world a server sends clients that see alike.
pub(super) enum Sent {
    Text(String),
    Shared(Arc<String>),
}

impl Sent {
    fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Shared(text) => text,
        }
    }
}

/// What a link's reading thread and the main thread share of the lines read and not yet taken.
///
/// - `bytes`: what they hold ([`Received::held`]).
/// - `stalled`: set once the reading thread waited [`LOST`] for the main thread to take them, and
///   stopped.
#[derive(Default)]
struct Waiting {
    bytes: AtomicUsize,
    stalled: AtomicBool,
}

/// A sealed stream line, decoded on the reading thread. A packet carries game data only.
/// It never proves a route or elicits an answer to a probe.
enum Received {
    Line(String),
    Packet(Vec<u8>),
}

impl Received {
    fn read(reader: &mut impl BufRead, most: usize, relayed: bool) -> io::Result<Option<Self>> {
        let Some(line) = read_line(reader, most)? else {
            return Ok(None);
        };
        if relayed && let Some(text) = line.strip_prefix(PACKET) {
            let packet = base64::decoded_len(text)
                .filter(|size| (1..=MAX_PACKET_TEXT).contains(size))
                .and_then(|_| base64::decode(text))
                .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "invalid stream packet"))?;
            return Ok(Some(Self::Packet(packet)));
        }
        Ok(Some(Self::Line(line)))
    }

    /// Count entries too, so a flood of empty lines counts against [`Reads::waiting`].
    fn held(&self) -> usize {
        let bytes = match self {
            Self::Line(line) => line.len(),
            Self::Packet(packet) => packet.len(),
        };
        bytes + size_of::<(Instant, Self)>()
    }
}

/// A stream packet can hold a full binary payload. No larger, empty or malformed payload
/// reaches the game, and a direct-only link never takes a packet off its stream.
#[test]
fn relay_stream_packets_are_bounded() {
    let wire = |packet: &[u8]| format!("{PACKET}{}\n", base64::encode(packet));
    let read = |line: &str, relay| Received::read(&mut line.as_bytes(), MAX_LINE, relay);
    let payload = [0xff; MAX_PACKET_TEXT];
    let line = wire(&payload);
    assert!(matches!(read(&line, true), Ok(Some(Received::Packet(bytes))) if bytes == payload));
    assert!(matches!(read(&line, false), Ok(Some(Received::Line(_)))));
    for invalid in [
        wire(&[]),
        wire(&[1; MAX_PACKET_TEXT + 1]),
        "packet Z!==\n".to_owned(),
    ] {
        assert!(matches!(read(&invalid, true), Err(e) if e.kind() == ErrorKind::InvalidData));
    }
}

/// Shared outbox queue and condvar between the main thread and `gg-net-write`.
type SharedOutbox = Arc<(Mutex<Outbox>, Condvar)>;

/// A connection to the other peer.
///
/// It has a thread each to write and read its stream, so a slow link never holds the main thread.
/// It also has the socket its packets come and go by.
pub(super) struct Link {
    /// What the writing thread writes, and why it stopped, if it did.
    ///
    /// `unsent` is the bytes sent that it hasn't written yet, at most `most_unsent`:
    /// [`MOST_UNSENT`] but in tests. `overfull` is the bytes a text refused for passing it would
    /// have taken there.
    outbox: SharedOutbox,
    unwritten: Receiver<io::Error>,
    unsent: Arc<AtomicUsize>,
    pub(super) most_unsent: usize,
    overfull: Option<usize>,
    /// The lines read, and the reading thread, which [`take`](Self::take) wakes as it takes them.
    ///
    /// `reader_refused` silences the reading thread during refusal teardown, and `hello_came`
    /// switches its `net.bad_line` warning out of the pre-hello refusal rate bucket once the
    /// hello succeeds.
    from: Receiver<Received>,
    waiting: Arc<Waiting>,
    reads: Reads,
    reader: Thread,
    reader_refused: Arc<AtomicBool>,
    hello_came: Arc<AtomicBool>,
    peer: Option<SocketAddr>,
    /// When a line or packet last came. Past [`Link::silence`], the link is lost.
    ///
    /// `unhello` is when the link was made, on an accepted link whose hello hasn't come. Past
    /// [`HELLO`], the link is lost.
    heard: Instant,
    pub(super) unhello: Option<Instant>,
    pub(super) silence: Duration,
    /// Set once the link counts.
    ///
    /// - For the host: once the joiner has said it joined. What the joiner sends before was sent
    ///   against a world it no longer has.
    /// - For the joiner: once it has the host's world.
    ///
    /// An `accepted` link, a host's or server's, doesn't look for direct packets while unjoined
    /// ([`Path::look`]). The other end then restores the world sent, and sends none meanwhile.
    pub(super) joined: bool,
    accepted: bool,
    /// How many times the main thread took what came. The writing thread writes `k` only while it
    /// moves, or while frames are held ([`write_from`]).
    turns: Arc<AtomicU64>,
    /// The socket, at the connection's local IP and a port the OS picks.
    ///
    /// `other` is the other peer's socket, once its hello or world has said, or the relay's from
    /// the start. It is the only address packets are taken from.
    pub(super) udp: UdpSocket,
    pub(super) other: Option<SocketAddr>,
    /// Through a relay: the relay and the socket's bind token.
    ///
    /// - `reflexive`: where the relay last said the bind came from (the socket as its router maps
    ///   it).
    /// - `said`: where this end last told the other its socket is (`at`, on the stream).
    /// - `bind_sent`: when it last sent a bind.
    /// - `proof`: the relay's last proof that the socket receives at its address, which binds echo
    ///   until the relay answers that it's bound ([`gg_relay::proof`]).
    /// - `bind`: the bind's buffer.
    pub(super) relayed: Option<Relayed>,
    relay_path: RelayPath,
    pub(super) reflexive: Option<SocketAddr>,
    said: Option<SocketAddr>,
    bind_sent: Option<Instant>,
    proof: Option<gg_relay::Proof>,
    bind: Vec<u8>,
    /// Which way packets go, and the probes that prove where ([`Path`]).
    ///
    /// `undrawn` is whether a probe's challenge couldn't be drawn, warned once a link.
    pub(super) path: Path,
    undrawn: bool,
    pub(super) traffic: Traffic,
    /// The bytes of text sent on the stream, and of those come by it, without the `k`s that the
    /// writing threads add.
    #[cfg(test)]
    pub(super) texts: [u64; 2],
    /// The handshake's keys, for the threads' stream frames and the main thread's packets.
    ///
    /// - `nonce`: the nonce of this end's next packet, from [`PACKETS`](secure::PACKETS).
    /// - `replays`: the nonces taken.
    /// - `plain`: a packet's text after its byte saying whether this end hears the other direct.
    /// - `sealed`: that packet's sealed form.
    /// - `forged`: whether a packet from the other end's address was dropped as forged or
    ///   replayed. It is warned once a link.
    pub(super) keys: Arc<Keys>,
    pub(super) nonce: u64,
    replays: Replays,
    plain: Vec<u8>,
    pub(super) sealed: Vec<u8>,
    forged: bool,
    /// What came, each held until due (`--link`), and recycled packet buffers.
    lines: VecDeque<(Instant, Received)>,
    packets: Vec<(Instant, Vec<u8>)>,
    spare_packets: Vec<Vec<u8>>,
    /// When this peer last sent its packets.
    pub(super) sent: Option<Instant>,
    /// Whether a packet couldn't be sent or read, each warned once a link.
    unsendable: bool,
    unreadable: bool,
    /// When the link was made: the epoch of this end's packet clock.
    ///
    /// `echo` is the other end's clock from its latest packet, and when that came. This end's
    /// packets echo it, so the other end times the round trip. `trip` is the round trip, timed by
    /// the echoes of this end's clock.
    made: Instant,
    echo: Option<(u64, Instant)>,
    /// What it reads the time from: its session's clock.
    clock: Clock,
    pub(super) trip: Trip,
    /// The shortest time the packets taken this turn timed.
    ///
    /// Packets that waited while this end's frames stopped timed the wait too.
    fastest: Option<Duration>,
    /// A peer's: how many ticks this one was past the other's next as the other's latest packet
    /// came.
    ///
    /// This peer's packets tell the other `past`. `ahead` is how far ahead of the other this peer
    /// is: its count less the other's, halved like GGPO's time sync so the way's length cancels,
    /// then smoothed. See [`Lockstep::pace`].
    pub(super) past: Option<i64>,
    pub(super) ahead: f64,
}

impl Drop for Link {
    fn drop(&mut self) {
        {
            let mut outbox = self.outbox.0.lock().unwrap_or_else(PoisonError::into_inner);
            outbox.closed = true;
        }
        self.outbox.1.notify_one();
        self.reader.unpark();
    }
}

impl Link {
    /// Starts a link on `stream`, with its threads and socket.
    ///
    /// - One thread reads `stream`'s lines, in frames the handshake's `keys` open, as `reads` lets
    ///   it. It ends at an invalid line (such as one past `reads.line`), a frame that doesn't open,
    ///   the connection's end, twice [`LOST`] with nothing come, and [`LOST`] waiting for the main
    ///   thread to take its lines. Pre-hello `net.bad_line` warnings share `refusals` when given.
    /// - Another thread runs [`write_from`]. It says the run is there while [`take`](Self::take)
    ///   runs, or while frames are held for what isn't a hang ([`api::frames_held`]).
    /// - It binds the socket. The main thread reads the socket each frame without waiting.
    ///
    /// An `accepted` link is lost unless the other end's hello comes within [`HELLO`]
    /// ([`hello_came`](Self::hello_came)). A `relayed` link sends its packets through the relay.
    /// The link reads the time from `clock`. The reading thread reads `first` before `stream`:
    /// what the handshake already read ([`secure::first_frame`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is an independent link configuration owned by the caller"
    )]
    pub(super) fn new(
        stream: TcpStream,
        first: Vec<u8>,
        keys: Keys,
        accepted: bool,
        relayed: Option<Relayed>,
        clock: Clock,
        reads: Reads,
        refusals: Option<RefusalBucket>,
    ) -> std::io::Result<Self> {
        let udp = UdpSocket::bind(SocketAddr::new(stream.local_addr()?.ip(), 0))?;
        udp.set_nonblocking(true)?;
        stream.set_nodelay(true)?;
        // The handshake runs on the OS clock. A driven test supplies its own elapsed time.
        #[cfg(test)]
        let relayed = relayed.map(|mut relay| {
            if clock.is_driven() {
                relay.first_trip = Duration::ZERO;
            }
            relay
        });
        #[cfg(not(test))]
        let lost = LOST;
        // The threads go by the OS's clock. On one a test drives, they give up only after the test
        // would, so nothing but what the test does ends the link.
        #[cfg(test)]
        let lost = match clock.is_driven() {
            true => super::tests::PATIENCE * 2,
            false => LOST,
        };
        stream.set_write_timeout(Some(lost))?;
        // Past the link's silence, so the link is lost for silence first. A dropped link's reading
        // thread ends as the run's hangup shuts the connection (handshake.rs's `Hangup`). Without
        // one, it reads until the other end closes, and the timeout ends it once nothing comes.
        stream.set_read_timeout(Some(lost * 2))?;
        let peer = stream.peer_addr().ok();
        let keys = Arc::new(keys);
        let traffic = Traffic::default();
        let written = Arc::clone(&traffic.written);
        let turns = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let held = tests::HELD.get().unwrap_or(api::frames_held);
        #[cfg(not(test))]
        let held = api::frames_held;
        let presence = Presence {
            turns: Arc::clone(&turns),
            held,
        };
        let unsent = Arc::new(AtomicUsize::new(0));
        let (outbox, unwritten) = write_from(
            stream.try_clone()?,
            Arc::clone(&keys),
            written,
            Arc::clone(&unsent),
            presence,
        )?;
        let read = Counted {
            stream: io::Cursor::new(first).chain(stream),
            bytes: Arc::clone(&traffic.read),
        };
        let mut reader = Opened::new(BufReader::new(read), Arc::clone(&keys));
        let (lines, from) = mpsc::channel();
        let waiting = Arc::new(Waiting::default());
        let shared = Arc::clone(&waiting);
        let reader_refused = Arc::new(AtomicBool::new(false));
        let hello_came = Arc::new(AtomicBool::new(!accepted));
        let refused_flag = Arc::clone(&reader_refused);
        let hello_flag = Arc::clone(&hello_came);
        let reader = thread::Builder::new()
            .name("gg-net".to_owned())
            .spawn(move || {
                loop {
                    if refused_flag.load(Ordering::Acquire) {
                        break;
                    }
                    match Received::read(&mut reader, reads.line, relayed.is_some()) {
                        Ok(Some(line)) => {
                            if refused_flag.load(Ordering::Acquire) {
                                break;
                            }
                            shared.bytes.fetch_add(line.held(), Ordering::AcqRel);
                            if lines.send(line).is_err() || !room(&shared, reads.waiting, lost) {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            if !refused_flag.load(Ordering::Acquire)
                                && error.kind() == ErrorKind::InvalidData
                            {
                                let log = if hello_flag.load(Ordering::Acquire) {
                                    Some(None)
                                } else if let Some(refusals) = &refusals {
                                    refusals.log().map(Some)
                                } else {
                                    Some(None)
                                };
                                if let Some(unlogged) = log {
                                    warn!(
                                        code = codes::NET_BAD_LINE.as_str(),
                                        peer = peer.map(tracing::field::display),
                                        unlogged,
                                        "Dropping the connection of a peer, client or server: \
                                         {error}"
                                    );
                                }
                            }
                            break;
                        }
                    }
                }
            })?;
        let reader = reader.thread().clone();
        let mut spare_packets = Vec::with_capacity(MAX_SPARE_PACKETS);
        for _ in 0..8 {
            spare_packets.push(Vec::with_capacity(MAX_PACKET));
        }
        let now = clock.now();
        Ok(Self {
            outbox,
            unwritten,
            unsent,
            most_unsent: MOST_UNSENT,
            overfull: None,
            from,
            waiting,
            reads,
            reader,
            reader_refused,
            hello_came,
            peer,
            heard: now,
            unhello: accepted.then_some(now),
            silence: LOST,
            joined: false,
            accepted,
            turns,
            udp,
            other: relayed.map(|relayed| relayed.relay),
            relayed,
            relay_path: RelayPath::default(),
            reflexive: None,
            said: None,
            bind_sent: None,
            proof: None,
            bind: Vec::new(),
            path: Path::default(),
            undrawn: false,
            traffic,
            #[cfg(test)]
            texts: [0; 2],
            keys,
            nonce: secure::PACKETS,
            replays: Replays::default(),
            plain: Vec::with_capacity(MAX_PACKET),
            sealed: Vec::with_capacity(MAX_PACKET),
            forged: false,
            lines: VecDeque::with_capacity(16),
            packets: Vec::with_capacity(16),
            spare_packets,
            sent: None,
            unsendable: false,
            unreadable: false,
            made: now,
            clock,
            echo: None,
            trip: Trip::default(),
            fastest: None,
            past: None,
            ahead: 0.0,
        })
    }

    /// Sends `text`, whole lines, for the writing thread.
    ///
    /// Fails once that thread has stopped, or if the text would take what the link holds unsent
    /// past [`MOST_UNSENT`]. Then the text isn't sent, and the link's next [`take`](Self::take)
    /// says it's lost, unless the caller has let go of it first.
    pub(super) fn send(&mut self, text: String) -> std::io::Result<()> {
        self.queue(Sent::Text(text))
    }

    /// Formats whole lines into a recycled buffer and queues them for the writing thread, like
    /// [`send`](Self::send).
    pub(super) fn send_with(&mut self, write: impl FnOnce(&mut String)) -> std::io::Result<()> {
        let mut text = {
            let mut outbox = self.outbox.0.lock().unwrap_or_else(PoisonError::into_inner);
            outbox.spares.pop().unwrap_or_default()
        };
        text.clear();
        write(&mut text);
        self.queue(Sent::Text(text))
    }

    /// Sends `text`, whole lines it shares with other links, like [`send`](Self::send).
    pub(super) fn send_shared(&mut self, text: Arc<String>) -> std::io::Result<()> {
        self.queue(Sent::Shared(text))
    }

    /// Queues a refusal line and hands connection teardown to the writing thread.
    ///
    /// Marks `hangup` refused so dropping it skips `Shutdown::Read`, silences the reading thread,
    /// and instructs `gg-net-write` to flush the refusal, call `Shutdown::Write`, drain trailing
    /// bytes within a short cap, and finish with `Shutdown::Both`.
    pub(super) fn refuse(&mut self, why: &str, hangup: &mut Hangup) {
        self.refuse_with_slot(why, hangup, None);
    }

    /// Like [`refuse`](Self::refuse), retaining `slot` in the writing thread until its
    /// [`REFUSE_LINGER`] teardown finishes so lingering sockets count against handshake caps.
    pub(super) fn refuse_with_slot(&mut self, why: &str, hangup: &mut Hangup, slot: Option<Slot>) {
        hangup.refused = true;
        self.reader_refused.store(true, Ordering::Release);
        let text = format!("refused {why}\n");
        let bytes = text.len();
        let mut outbox = self.outbox.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !outbox.stopped {
            let unsent = self.unsent.load(Ordering::Acquire);
            if unsent.saturating_add(bytes) <= self.most_unsent {
                self.unsent.fetch_add(bytes, Ordering::AcqRel);
                outbox.queue.push_back(Sent::Text(text));
            }
            outbox.slot = slot;
        }
        outbox.refused = true;
        outbox.closed = true;
        drop(outbox);
        self.outbox.1.notify_one();
    }

    fn queue(&mut self, sent: Sent) -> std::io::Result<()> {
        let (bytes, most) = (sent.text().len(), self.most_unsent);
        let unsent = self.unsent.load(Ordering::Acquire);
        let holds = unsent.saturating_add(bytes);
        if holds > most {
            self.overfull.get_or_insert(holds);
            let why = format!(
                "the link holds {unsent} bytes unsent, which {bytes} more would take past the most \
                 it holds, {most}"
            );
            return Err(io::Error::other(why));
        }
        let mut outbox = self.outbox.0.lock().unwrap_or_else(PoisonError::into_inner);
        if outbox.stopped {
            return Err(io::Error::new(
                ErrorKind::BrokenPipe,
                "the link no longer writes to it",
            ));
        }
        self.unsent.fetch_add(bytes, Ordering::AcqRel);
        #[cfg(test)]
        {
            self.texts[0] += bytes as u64;
        }
        outbox.queue.push_back(sent);
        drop(outbox);
        self.outbox.1.notify_one();
        Ok(())
    }

    /// The bytes sent that the writing thread hasn't written yet.
    pub(super) fn unsent(&self) -> usize {
        self.unsent.load(Ordering::Acquire)
    }

    /// The strings the writing thread has written and given back, for the next lines sent.
    #[cfg(test)]
    pub(super) fn spares(&self) -> usize {
        let outbox = self.outbox.0.lock();
        outbox.unwrap_or_else(PoisonError::into_inner).spares.len()
    }

    /// The bytes of the lines read that the main thread hasn't taken yet ([`Received::held`]).
    #[cfg(test)]
    pub(super) fn waiting(&self) -> usize {
        self.waiting.bytes.load(Ordering::Acquire)
    }

    /// Whether the most recent packet used the relay stream.
    pub(super) fn streaming(&self) -> bool {
        self.relay_path.streaming
    }

    /// Whether gameplay still uses the relay, by stream or datagram.
    pub(super) fn via_relay(&self) -> bool {
        self.relayed.is_some() && !self.path.direct()
    }

    /// Takes the other peer's packets from `port` at the connection's address.
    ///
    /// This end's packets go there only once the other end has answered a probe there
    /// ([`Path::only`]). Through a relay, packets are already taken from the relay's address.
    pub(super) fn packets_from(&mut self, port: u16) {
        if self.relayed.is_none() {
            self.other = self.peer.map(|at| SocketAddr::new(at.ip(), port));
            if let Some(other) = self.other {
                self.path.only(other);
            }
        }
    }

    /// Through a relay: binds the socket there ([`gg_relay::bind`]) every [`BIND`] until the relay
    /// answers that it's bound, then every [`BOUND`]. A bind echoes the relay's proof, if any, and
    /// goes at once after a new proof comes ([`receive`](Self::receive)).
    fn bind(&mut self, now: Instant) {
        let Some(relayed) = self.relayed else { return };
        let every = if self.reflexive.is_some() {
            BOUND
        } else {
            BIND
        };
        if self
            .bind_sent
            .is_some_and(|sent| now.saturating_duration_since(sent) < every)
        {
            return;
        }
        self.bind_sent = Some(now);
        gg_relay::bind(&relayed.token, self.proof.as_ref(), &mut self.bind);
        match self.udp.send_to(&self.bind, relayed.relay) {
            Ok(_) => self.traffic.sent[RELAYED].add(self.bind.len()),
            Err(error) if !mem::replace(&mut self.unsendable, true) => warn!(
                code = codes::NET_LINK.as_str(),
                "Can't bind the link's socket at the relay, as its packets go: {error}"
            ),
            Err(_) => {}
        }
    }

    /// Through a relay: tells the other end where the socket is, whenever the relay's answer
    /// changes.
    ///
    /// The line is `at <reflexive> <local>`: as the relay saw the socket, and as bound. The other
    /// end probes both, for direct packets ([`Path`]).
    fn say_where(&mut self) {
        let Some(reflexive) = self.reflexive.filter(|&at| self.said != Some(at)) else {
            return;
        };
        let Ok(local) = self.udp.local_addr() else {
            return;
        };
        self.said = Some(reflexive);
        // A failure loses the link at its next take, because the writing thread has stopped.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a failed write loses the link at its next take"
        )]
        let _ = self.send(format!("at {reflexive} {local}\n"));
    }

    /// Takes the other end's `at` line's words, `rest`: where its socket is.
    ///
    /// A relayed link then probes that socket ([`Path::at`]).
    ///
    /// Fails, saying why, if it isn't one.
    pub(super) fn at(&mut self, rest: &str) -> std::result::Result<(), String> {
        let mut words = rest.split(' ').map(str::parse::<SocketAddr>);
        let (Some(Ok(reflexive)), Some(Ok(local)), None) =
            (words.next(), words.next(), words.next())
        else {
            return Err(format!("the other end's `at` isn't one: at {rest}"));
        };
        #[cfg(test)]
        if tests::UNPUNCHED.get() {
            return Ok(());
        }
        if self.relayed.is_some()
            && let Ok(ours) = self.udp.local_addr()
        {
            self.path.at([reflexive, local], ours);
        }
        Ok(())
    }

    /// Takes the other end's `heard` line's word, `rest`: the challenge of a probe of this end's
    /// that came.
    ///
    /// The address that probe went to is then proven ([`Path::echoed`]).
    ///
    /// Fails, saying why, if it isn't one: 16 hex digits.
    pub(super) fn echoed(&mut self, rest: &str) -> std::result::Result<(), String> {
        let hex = rest.len() == 16 && rest.bytes().all(|byte| byte.is_ascii_hexdigit());
        let Some(challenge) = hex.then(|| u64::from_str_radix(rest, 16).ok()).flatten() else {
            return Err(format!("the other end's `heard` isn't one: heard {rest}"));
        };
        self.path.echoed(challenge, self.clock.now());
        Ok(())
    }

    /// Logs a change of way ([`Path::step`]), with the packets sent and taken each way, and the
    /// round trip if timed.
    fn log_way(&self, change: &Change) {
        let [relayed_sent, direct_sent] = self.traffic.sent.map(|count| count.packets);
        let [relayed_came, direct_came] = self.traffic.taken.map(|count| count.packets);
        let trip_ms = self.trip.millis().map(|[mean, _]| mean);
        match change {
            Change::Direct(at) => info!(
                code = codes::NET_DIRECT.as_str(),
                address = %at,
                relayed_sent,
                direct_sent,
                relayed_came,
                direct_came,
                trip_ms,
                "The link's packets go direct to the other end, at {at}, past the relay"
            ),
            Change::Stopped if self.relayed.is_none() => warn!(
                code = codes::NET_LINK.as_str(),
                direct_sent,
                direct_came,
                trip_ms,
                "Stopped sending packets to the other end until it answers a probe: its address \
                 didn't confirm consent within {} s",
                path::CONSENT_EXPIRY.as_secs()
            ),
            Change::Stopped => info!(
                code = codes::NET_RELAYED.as_str(),
                relayed_sent,
                direct_sent,
                relayed_came,
                direct_came,
                trip_ms,
                "The link's packets go through the relay again: none came direct from an address \
                 the other end proved for {} ms, or the other end had none; probing again for {} s, \
                 then each {} s",
                self.path.quiet().as_millis(),
                path::PUNCH.as_secs(),
                path::CONSENT.as_secs()
            ),
            Change::Unpunched if self.relayed.is_none() => warn!(
                code = codes::NET_LINK.as_str(),
                direct_sent,
                direct_came,
                trip_ms,
                "The other end's packet port hasn't answered a probe within {} s. No other packet \
                 goes there until it does; probing it each {} s",
                path::PUNCH.as_secs(),
                path::CONSENT.as_secs()
            ),
            Change::Unpunched => info!(
                code = codes::NET_RELAYED.as_str(),
                relayed_sent,
                direct_sent,
                relayed_came,
                direct_came,
                trip_ms,
                "The link's packets go through the relay: no way direct to the other end worked \
                 both ways within {} s, as routers that map each destination their own way have \
                 it. A link that went direct before goes on probing each {} s",
                path::PUNCH.as_secs(),
                path::CONSENT.as_secs()
            ),
        }
    }

    pub(super) fn hello_came(&mut self) {
        self.unhello = None;
        self.hello_came.store(true, Ordering::Release);
    }

    pub(super) fn port(&self) -> u16 {
        self.udp.local_addr().map_or(0, |at| at.port())
    }

    /// This end's clock, in milliseconds.
    fn clock(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.made).as_millis() as u64
    }

    /// Writes the times a packet sent at `now` carries.
    ///
    /// They are this end's clock, then the other end's latest clock and the milliseconds since it
    /// came. The last two are `-` while no packet has come.
    pub(super) fn write_times(&self, out: &mut String, now: Instant) {
        let clock = self.clock(now);
        let written = "a string takes any text";
        match self.echo {
            Some((echo, came)) => {
                let held = now.saturating_duration_since(came).as_millis();
                write!(out, "{clock} {echo} {held}").expect(written);
            }
            None => write!(out, "{clock} - -").expect(written),
        }
    }

    /// The round trip's mean and deviation in seconds, once timed.
    #[cfg(feature = "dev")]
    pub(super) fn trip(&self) -> Option<(f64, f64)> {
        Some((self.trip.mean?, self.trip.deviation))
    }

    /// The bytes sent and taken so far, as `net.traffic` logs them.
    #[cfg(feature = "dev")]
    pub(super) fn bytes(&self) -> [u64; 2] {
        self.traffic.bytes()
    }

    /// Takes the times ([`write_times`](Self::write_times)) of a packet that came at `now`.
    ///
    /// - `clock`: this end's packets echo it, unless a later one has come.
    /// - `echoed`: if the packet echoes this end's clock, that clock and the milliseconds the other
    ///   held it. The time since, less the hold, is the round trip ([`took`](Self::took)).
    pub(super) fn timed(&mut self, clock: u64, echoed: Option<(u64, u64)>, now: Instant) {
        if self.echo.is_none_or(|(latest, _)| clock >= latest) {
            self.echo = Some((clock, now));
        }
        if let Some((echo, held)) = echoed {
            let trip = self.clock(now).saturating_sub(echo).saturating_sub(held);
            let trip = Duration::from_millis(trip);
            self.fastest = Some(self.fastest.map_or(trip, |fastest| fastest.min(trip)));
        }
    }

    /// Samples the round trip at the shortest time a turn's packets timed, after they're taken.
    pub(super) fn took(&mut self, lockstep: bool) {
        if let Some(fastest) = self.fastest.take() {
            self.trip.sample(fastest, lockstep && self.via_relay());
        }
    }

    /// Takes the lines (`k`s among them) and packets come since the last take.
    ///
    /// Each is taken once due under `conditions` ([`receive`](Self::receive)). The reading thread
    /// reads on once the lines waiting are back within [`Reads::waiting`]. Also returns why the
    /// link is lost, if it is, once what came before is taken:
    ///
    /// - its connection closed, a write failed, or a text sent would have passed what the link
    ///   holds unsent ([`send`](Self::send));
    /// - the reading thread waited [`LOST`] for the main thread to take its lines;
    /// - nothing came for [`Link::silence`];
    /// - an accepted link's hello hasn't come within [`HELLO`].
    pub(super) fn take(
        &mut self,
        buffer: &mut [u8],
        conditions: Option<Conditions>,
        random: &mut u64,
        now: Instant,
    ) -> (Vec<String>, Vec<Vec<u8>>, Option<String>) {
        let (mut lines, mut packets) = (Vec::new(), Vec::new());
        let lost = self.take_into(buffer, conditions, random, now, &mut lines, &mut packets);
        (lines, packets, lost)
    }

    /// Like [`take`](Self::take), appending into caller-owned `lines` and `packets` buffers so
    /// steady-state turns reuse their allocations. Return `packets` via
    /// [`recycle_packets`](Self::recycle_packets) once processed.
    pub(super) fn take_into(
        &mut self,
        buffer: &mut [u8],
        conditions: Option<Conditions>,
        random: &mut u64,
        now: Instant,
        lines: &mut Vec<String>,
        packets: &mut Vec<Vec<u8>>,
    ) -> Option<String> {
        let mut closed = false;
        let latency = conditions.map_or(Duration::ZERO, |link| link.latency);
        self.turns.fetch_add(1, Ordering::Relaxed);
        loop {
            match self.from.try_recv() {
                Ok(line) => {
                    self.heard = now;
                    #[cfg(test)]
                    {
                        self.texts[1] += match &line {
                            Received::Line(text) if text == "k" => 0,
                            Received::Line(text) => text.len() + 1,
                            Received::Packet(bytes) => {
                                PACKET.len() + bytes.len().div_ceil(3) * 4 + 1
                            }
                        } as u64;
                    }
                    self.lines.push_back((now + latency, line));
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    closed = true;
                    break;
                }
            }
        }
        let mut took = false;
        let mut budget = MOST_PACKETS;
        // Leave room to hear UDP again even with a full stream. Both share the turn's budget.
        while budget > MOST_PACKETS / 2
            && let Some((_, line)) = self.lines.pop_front_if(|(due, _)| *due <= now)
        {
            self.waiting.bytes.fetch_sub(line.held(), Ordering::AcqRel);
            took = true;
            match line {
                Received::Line(text) => lines.push(text),
                Received::Packet(packet) => {
                    budget -= 1;
                    self.traffic.streamed_taken += 1;
                    packets.push(packet);
                }
            }
        }
        if took {
            self.reader.unpark();
        }
        self.bind(now);
        self.receive(buffer, conditions, random, now, budget);
        self.traffic.count(self.clock(now) / 1000);
        self.say_where();
        if !self.packets.is_sorted_by_key(|(due, _)| *due) {
            self.packets.sort_by_key(|(due, _)| *due);
        }
        let due = self.packets.partition_point(|(due, _)| *due <= now);
        packets.extend(self.packets.drain(..due).map(|(_, packet)| packet));
        // Lost once what came before has been read.
        if !self.lines.is_empty() {
            None
        } else if let Ok(error) = self.unwritten.try_recv() {
            Some(format!("can't write to it: {error}"))
        } else if let Some(holds) = self.overfull {
            Some(format!(
                "it reads too slowly: what was sent it would hold {holds} bytes unsent, past the \
                 most a link holds, {}",
                self.most_unsent
            ))
        } else if closed && self.waiting.stalled.load(Ordering::Acquire) {
            Some(format!(
                "its lines waited for this run to take them, past {} bytes, for {} s",
                self.reads.waiting,
                LOST.as_secs()
            ))
        } else if closed {
            Some("the connection closed".to_owned())
        } else if now.saturating_duration_since(self.heard) >= self.silence {
            let silence = self.silence.as_secs_f64();
            Some(format!("nothing came from it for {silence} s"))
        } else if self
            .unhello
            .is_some_and(|made| now.saturating_duration_since(made) >= HELLO)
        {
            Some(format!("it said no hello within {} s", HELLO.as_secs()))
        } else {
            None
        }
    }

    /// Returns processed packet buffers to this link's spare pool for reuse by
    /// [`receive`](Self::receive).
    pub(super) fn recycle_packets(&mut self, packets: &mut Vec<Vec<u8>>) {
        for packet in packets.drain(..) {
            self.recycle_packet(packet);
        }
    }

    fn recycle_packet(&mut self, mut packet: Vec<u8>) {
        if self.spare_packets.len() < MAX_SPARE_PACKETS && packet.capacity() <= MAX_PACKET {
            packet.clear();
            self.spare_packets.push(packet);
        }
    }

    /// Takes the packets from the other peer's socket, read through `buffer`.
    ///
    /// It keeps each packet's text once it opens and its nonce is fresh ([`Replays`]). The text is
    /// held or lost under `conditions`, drawing on `random`. Through a relay, it also takes the
    /// relay's answers to binds, and the other's packets that came direct, from any address. Only
    /// the other end seals packets so. Those that don't open are dropped unsaid, because anyone can
    /// send the socket anything. The [`Path`] takes each.
    ///
    /// A probe that came direct goes to no reader. The link answers its challenge on the stream
    /// (`heard`), as [`Path::answer`] allows. A probe that came another way is dropped unsaid.
    ///
    /// It takes at most `budget` of [`MOST_PACKETS`], leaving the rest in the OS's buffer.
    fn receive(
        &mut self,
        buffer: &mut [u8],
        conditions: Option<Conditions>,
        random: &mut u64,
        now: Instant,
        budget: usize,
    ) {
        if self.joined || !self.accepted {
            self.path.look(now);
        }
        for _ in 0..budget {
            match self.udp.recv_from(buffer) {
                Ok((size, from)) => {
                    let relayed = self.relayed.is_some();
                    let usual = Some(from) == self.other;
                    if !usual && !relayed {
                        continue;
                    }
                    if relayed
                        && usual
                        && let Some(at) = gg_relay::bound(&buffer[..size])
                    {
                        self.reflexive = Some(at);
                        self.proof = None;
                        self.traffic.taken[RELAYED].add(size);
                        continue;
                    }
                    if relayed
                        && usual
                        && let Some(proof) = gg_relay::proof(&buffer[..size])
                    {
                        // A new proof is echoed at the next take. Proofs that come at once, as
                        // forged ones could, send one bind a take at most.
                        if self.proof != Some(proof) {
                            self.proof = Some(proof);
                            self.bind_sent = None;
                        }
                        self.traffic.taken[RELAYED].add(size);
                        continue;
                    }
                    let mut text = self
                        .spare_packets
                        .pop()
                        .unwrap_or_else(|| Vec::with_capacity(MAX_PACKET));
                    let opened = secure::open_packet_into(&self.keys, &buffer[..size], &mut text);
                    let fresh = opened.filter(|nonce| self.replays.fresh(*nonce));
                    // Each packet's text follows its byte.
                    let Some(nonce) = fresh.filter(|_| !text.is_empty()) else {
                        self.recycle_packet(text);
                        if usual && !mem::replace(&mut self.forged, true) {
                            warn!(
                                code = codes::NET_FORGED.as_str(),
                                peer = %from,
                                "Dropped a packet from the other end's address that doesn't \
                                 open under the link's keys, or came before: forged, changed on \
                                 the way or played again; those after are dropped unsaid"
                            );
                        }
                        continue;
                    };
                    let byte = text.remove(0);
                    let hears_direct = byte & HEARS != 0;
                    let mut due = now;
                    if let Some(conditions) = conditions {
                        if unit(random) < conditions.loss {
                            self.traffic.lost += 1;
                            self.recycle_packet(text);
                            continue;
                        }
                        due += conditions.latency + conditions.jitter.mul_f64(unit(random));
                    }
                    if byte & PULSE != 0
                        && !(relayed && usual && text.is_empty() && byte & PROBE == 0)
                    {
                        self.recycle_packet(text);
                        continue;
                    }
                    if !relayed {
                        self.path.called();
                    }
                    if byte & PROBE != 0 {
                        let challenge = <[u8; 8]>::try_from(text.as_slice()).ok();
                        // Without a relay, every packet taken came direct.
                        if let Some(challenge) = challenge.filter(|_| !(relayed && usual)) {
                            let challenge = u64::from_be_bytes(challenge);
                            if relayed {
                                self.path.came(Some(from), hears_direct, now);
                            }
                            self.traffic.taken[DIRECT].add(size);
                            self.heard = now;
                            if self.path.answer(challenge, now) {
                                // A failure loses the link at its next take, because the writing
                                // thread has stopped.
                                #[expect(
                                    clippy::let_underscore_must_use,
                                    reason = "a failed write loses the link at its next take"
                                )]
                                let _ = self.send_with(|out| {
                                    writeln!(out, "heard {challenge:016x}")
                                        .expect("a string takes any text");
                                });
                            }
                        }
                        self.recycle_packet(text);
                        continue;
                    }
                    if relayed {
                        let direct = (!usual).then_some(from);
                        self.path.came(direct, hears_direct, now);
                        if usual {
                            self.relay_path.received(nonce, byte & VIA_RELAY != 0, now);
                        }
                    }
                    let way = if relayed && usual { RELAYED } else { DIRECT };
                    self.traffic.taken[way].add(size);
                    self.heard = now;
                    if byte & PULSE != 0 {
                        self.recycle_packet(text);
                    } else {
                        self.packets.push((due, text));
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                // Windows' answer to a packet sent to a port nothing listens at.
                Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
                Err(error) => {
                    if !mem::replace(&mut self.unreadable, true) {
                        warn!(
                            code = codes::NET_LINK.as_str(),
                            peer = self.peer.map(tracing::field::display),
                            "Can't read the peer's packets, which are lost, as those after may \
                             be: {error}"
                        );
                    }
                    break;
                }
            }
        }
    }

    /// Sends pending ticks with the acknowledgement. Returns the last tick of the prefix
    /// queued reliably. A UDP send or a full stream leaves that tick and later ones due.
    pub(super) fn send_inputs<'a>(
        &mut self,
        header: &str,
        packet: &mut String,
        lines: &mut String,
        inputs: impl Iterator<Item = (&'a u64, &'a Inputs)>,
    ) -> Option<u64> {
        let now = self.clock.now();
        packet.clear();
        packet.push_str(header);
        let mut last = None;
        let mut through = None;
        let mut reliable = true;
        for (&tick, inputs) in inputs.filter(|(_, inputs)| !inputs.streamed) {
            lines.clear();
            write_inputs(lines, tick, inputs);
            if packet.len() + lines.len() > MAX_PACKET_TEXT && packet.len() > header.len() {
                if !self.send_packet(packet.as_bytes()) {
                    // Leave the tail for the retry too. Otherwise a smaller packet could
                    // fill the queue while the earlier ticks still can't get through.
                    if self.streaming() {
                        self.sent = Some(now);
                        return through;
                    }
                    reliable = false;
                }
                if reliable {
                    through = last;
                }
                packet.truncate(header.len());
            }
            packet.push_str(lines);
            last = Some(tick);
        }
        // A frame can ask to repeat the last tick just before the next tick sends.
        // Allow two ticks between empty headers on TCP. Never wait to send an input.
        if last.is_none()
            && self.streaming()
            && self
                .sent
                .is_some_and(|sent| now.saturating_duration_since(sent) < Tick::DT * 2)
        {
            return None;
        }
        self.sent = Some(now);
        if self.send_packet(packet.as_bytes()) && reliable {
            last
        } else {
            through
        }
    }

    /// Sends `packet` and returns whether it was queued on the reliable stream.
    ///
    /// The packet is its text of at most [`MAX_PACKET_TEXT`] bytes, after a byte saying whether
    /// this end hears the other direct ([`HEARS`]). A packet that can't be sent is lost, like any
    /// packet may be, and warned of once a link. It goes where [`Path::step`] says: direct to a
    /// proven address, or else through the relay. A link without a relay loses it until the other
    /// end proves its address. The probes due go with it, each under its own nonce. A change of
    /// way is logged.
    pub(super) fn send_packet(&mut self, packet: &[u8]) -> bool {
        let Some(other) = self.other else {
            return false;
        };
        let now = self.clock.now();
        let hears = if self.path.hears_direct() { HEARS } else { 0 };
        let undrawn = &mut self.undrawn;
        let (ways, change) = self.path.step(now, || draw(undrawn));
        if let Some(change) = change {
            self.log_way(&change);
        }
        let streaming =
            self.relayed.is_some() && ways.direct.is_none() && !self.relay_path.datagrams(now);
        if mem::replace(&mut self.relay_path.streaming, streaming) != streaming {
            info!(
                code = codes::NET_STREAM.as_str(),
                streaming,
                "Sending packets over {}",
                if streaming { "the relay stream" } else { "UDP" }
            );
        }
        self.plain.clear();
        let via = if self.relay_path.hears(now) {
            VIA_RELAY
        } else {
            0
        };
        let queued = streaming && self.stream_packet(packet);
        if streaming {
            if self.reflexive.is_some() && self.relay_path.probe(now) {
                self.plain.push(PULSE | hears | via);
                self.send_sealed(other, RELAYED, false);
            }
        } else if let Some(to) = ways.direct {
            self.plain.push(hears);
            self.plain.extend_from_slice(packet);
            self.send_sealed(to, DIRECT, true);
        } else if self.relayed.is_some() {
            self.plain.push(hears | via);
            self.plain.extend_from_slice(packet);
            self.send_sealed(other, RELAYED, true);
        }
        for probe in ways.probes.into_iter().flatten() {
            self.plain.clear();
            self.plain.push(PROBE | hears);
            self.plain.extend_from_slice(&probe.challenge.to_be_bytes());
            // A probe that doesn't reach the other goes unsaid.
            self.send_sealed(probe.to, DIRECT, false);
        }
        queued
    }

    /// Each packet goes by exactly one transport. The stream's frames already authenticate
    /// their contents and order. Carry only the payload, with base64 for binary state parts.
    fn stream_packet(&mut self, packet: &[u8]) -> bool {
        let bytes = PACKET.len() + packet.len().div_ceil(3) * 4 + 1;
        if self.unsent().saturating_add(bytes) > STREAM_BACKLOG.min(self.most_unsent) {
            self.traffic.streamed_dropped += 1;
            return false;
        }
        let sent = self.send_with(|text| {
            text.push_str(PACKET);
            base64::encode_into(text, packet);
            text.push('\n');
        });
        if sent.is_ok() {
            self.traffic.streamed_sent += 1;
        }
        sent.is_ok()
    }

    /// Seals what [`send_packet`](Self::send_packet) wrote under the next nonce, and sends it to
    /// `to`.
    ///
    /// It's counted as gone `way`. A failure warns once a link if `warned`.
    fn send_sealed(&mut self, to: SocketAddr, way: usize, warned: bool) {
        secure::seal_packet(&self.keys, self.nonce, &self.plain, &mut self.sealed);
        self.nonce += 1;
        match self.udp.send_to(&self.sealed, to) {
            Ok(_) => self.traffic.sent[way].add(self.sealed.len()),
            Err(error) if warned && !mem::replace(&mut self.unsendable, true) => warn!(
                code = codes::NET_LINK.as_str(),
                peer = %to,
                "Can't send the peer a packet, which is lost, as those after may be: {error}"
            ),
            Err(_) => {}
        }
    }

    /// Logs what the link `whose` sent and took, as it ends (`net.traffic`).
    ///
    /// - Each way: the bytes, their mean a second, and the most in one second.
    /// - The stream's and packets' bytes, the packets' count, and how many went through the relay.
    /// - The smoothed round trip and its deviation, if timed.
    ///
    /// IP and UDP headers aren't counted: some 28 bytes a packet over IPv4.
    pub(super) fn ended(&self, whose: &str, unlogged: Option<u64>) {
        let seconds = (self.clock.now()).saturating_duration_since(self.made);
        let seconds = seconds.as_secs_f64();
        let traffic = &self.traffic;
        // Each counter is read once, because the threads count on meanwhile.
        let [stream_sent, stream_taken] =
            [&traffic.written, &traffic.read].map(|bytes| bytes.load(Ordering::Relaxed));
        let [packet_bytes_sent, packet_bytes_taken] =
            [traffic.sent, traffic.taken].map(|[relayed, direct]| relayed.bytes + direct.bytes);
        let [packets_sent, packets_taken] =
            [traffic.sent, traffic.taken].map(|[relayed, direct]| relayed.packets + direct.packets);
        let [relayed_sent, relayed_taken] =
            [traffic.sent, traffic.taken].map(|[relayed, _]| relayed.packets);
        let (bytes_sent, bytes_taken) = (
            stream_sent + packet_bytes_sent,
            stream_taken + packet_bytes_taken,
        );
        let [busiest_sent, busiest_taken] = traffic.busiest([bytes_sent, bytes_taken]);
        let a_second = |bytes: u64| {
            if seconds > 0.0 {
                (bytes as f64 / seconds).round() as u64
            } else {
                0
            }
        };
        let (per_second_sent, per_second_taken) = (a_second(bytes_sent), a_second(bytes_taken));
        let trip = self.trip.millis();
        let (trip_ms, trip_deviation_ms) = (trip.map(|[mean, _]| mean), trip.map(|[_, dev]| dev));
        info!(
            code = codes::NET_TRAFFIC.as_str(),
            seconds,
            bytes_sent,
            bytes_taken,
            per_second_sent,
            per_second_taken,
            busiest_sent,
            busiest_taken,
            stream_sent,
            stream_taken,
            packet_bytes_sent,
            packet_bytes_taken,
            packets_sent,
            packets_taken,
            relayed_sent,
            relayed_taken,
            streamed_sent = traffic.streamed_sent,
            streamed_taken = traffic.streamed_taken,
            streamed_dropped = traffic.streamed_dropped,
            trip_ms,
            trip_deviation_ms,
            unlogged,
            "The link to {whose} ended after {seconds:.1} s. It sent {bytes_sent} bytes, \
             {per_second_sent} a second on average and {busiest_sent} in its busiest second: \
             {stream_sent} on the stream, and {packet_bytes_sent} in {packets_sent} packets, \
             {relayed_sent} of them through the relay. It took {bytes_taken} bytes, \
             {per_second_taken} a second on average and {busiest_taken} in its busiest second: \
             {stream_taken} on the stream, and {packet_bytes_taken} in {packets_taken} packets, \
             {relayed_taken} of them through the relay"
        );
    }
}

/// What tells a link's writing thread the run is there.
///
/// - `turns`: how many times the main thread took what came ([`Link::take`]).
/// - `held`: whether frames are held for what isn't a hang ([`api::frames_held`]), or a test's
///   stand-in for it.
struct Presence {
    turns: Arc<AtomicU64>,
    held: fn() -> bool,
}

/// Starts the thread that writes to `stream` what's queued in the returned [`Outbox`].
///
/// Each text is written whole and in order, sealed under `keys` ([`Sealer`]), and its bytes are
/// added to `written`. Once written, its bytes leave `unsent`, a shared text is let go of, and a
/// small owned `String` is recycled into [`Outbox::spares`]. The thread writes `k` after [`KEEP`]
/// with nothing else, if the main thread took what came since the last `k` or frames are held
/// ([`Presence`]). So the other end hears from this one while the main thread is busy for less
/// than [`LOST`] (restoring a world), or held (stopped at a breakpoint, loading). It loses this one
/// once the main thread hangs, also in a minimized window, whose frames go on in a session. Also
/// returns where the error that stopped the thread comes.
///
/// Once the outbox closes (the link dropped) and its queue drains, the thread calls
/// `Shutdown::Write` so the peer reads what was sent before EOF. When the link was refused, it
/// drains incoming bytes within [`REFUSE_LINGER`] and [`REFUSE_DRAIN`] so trailing peer bytes
/// (such as a relayed joiner's `at` line) don't trigger a Windows TCP reset before the peer reads
/// the refusal, then finishes with `Shutdown::Both`. At a failed write, it shuts both sides.
fn write_from(
    stream: TcpStream,
    keys: Arc<Keys>,
    written: Arc<AtomicU64>,
    unsent: Arc<AtomicUsize>,
    presence: Presence,
) -> io::Result<(SharedOutbox, Receiver<io::Error>)> {
    let mut spares = Vec::with_capacity(MAX_SPARE_STRINGS);
    for _ in 0..4 {
        spares.push(String::with_capacity(64));
    }
    let outbox = Arc::new((
        Mutex::new(Outbox {
            queue: VecDeque::with_capacity(16),
            spares,
            closed: false,
            refused: false,
            stopped: false,
            slot: None,
        }),
        Condvar::new(),
    ));
    let shared = Arc::clone(&outbox);
    let (failed, unwritten) = mpsc::channel();
    enum Next {
        Send(Sent),
        Keep,
        Close { refused: bool, slot: Option<Slot> },
    }
    thread::Builder::new()
        .name("gg-net-write".to_owned())
        .spawn(move || {
            let mut sealer = Sealer::new(keys);
            let mut out = Counted {
                stream,
                bytes: written,
            };
            let mut turns = presence.turns.load(Ordering::Relaxed);
            loop {
                let next = {
                    let mut guard = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut deadline = Instant::now() + KEEP;
                    loop {
                        if let Some(sent) = guard.queue.pop_front() {
                            break Next::Send(sent);
                        }
                        if guard.closed {
                            break Next::Close {
                                refused: guard.refused,
                                slot: guard.slot.take(),
                            };
                        }
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            let now = presence.turns.load(Ordering::Relaxed);
                            if mem::replace(&mut turns, now) != now || (presence.held)() {
                                break Next::Keep;
                            }
                            deadline = Instant::now() + KEEP;
                            continue;
                        }
                        let (g, _) = shared
                            .1
                            .wait_timeout(guard, left)
                            .unwrap_or_else(PoisonError::into_inner);
                        guard = g;
                    }
                };
                let wrote = match next {
                    Next::Send(sent) => {
                        let text = sent.text().as_bytes();
                        let len = text.len();
                        let wrote = sealer.write(&mut out, text);
                        unsent.fetch_sub(len, Ordering::AcqRel);
                        if let Sent::Text(mut text) = sent
                            && text.capacity() <= MAX_SPARE_CAPACITY
                        {
                            text.clear();
                            let mut guard = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
                            if !guard.closed && guard.spares.len() < MAX_SPARE_STRINGS {
                                guard.spares.push(text);
                            }
                        }
                        wrote
                    }
                    Next::Keep => sealer.write(&mut out, b"k\n"),
                    Next::Close { refused, slot } => {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the connection is being closed, and may have gone"
                        )]
                        let _ = out.stream.shutdown(Shutdown::Write);
                        if refused {
                            drain(&mut out.stream, REFUSE_LINGER, REFUSE_DRAIN);
                            #[expect(
                                clippy::let_underscore_must_use,
                                reason = "the connection is being closed, and may have gone"
                            )]
                            let _ = out.stream.shutdown(Shutdown::Both);
                        }
                        drop(slot);
                        return;
                    }
                };
                if let Err(error) = wrote {
                    {
                        let mut guard = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.stopped = true;
                        guard.queue.clear();
                        guard.spares.clear();
                        guard.slot = None;
                    }
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the link may have been dropped, and then nothing reads the error"
                    )]
                    let _ = failed.send(error);
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the connection is being closed, and may have gone"
                    )]
                    let _ = out.stream.shutdown(Shutdown::Both);
                    return;
                }
            }
        })?;
    Ok((outbox, unwritten))
}

/// Drains incoming bytes from `stream` after `Shutdown::Write` on a refused link, bounded by
/// `linger` and `limit`, so trailing bytes do not elicit a TCP RST before the peer reads the
/// refusal line.
///
/// It never waits in a read, because the link's reading thread may still read the connection. On
/// macOS, a thread waiting to read starts its timeout afresh each time another takes the bytes that
/// woke it, so a peer that trickles them would hold the drain past `linger`. The reading thread
/// shares the connection's mode, so its next read ends it.
pub(super) fn drain(stream: &mut TcpStream, linger: Duration, limit: usize) {
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let start = Instant::now();
    let mut buf = [0u8; 4096];
    let mut drained = 0usize;
    while drained < limit && start.elapsed() < linger {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => drained = drained.saturating_add(n),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(DRAIN_POLL),
            Err(_) => break,
        }
    }
}

/// A stream that adds the bytes read or written, sealed, to `bytes`.
struct Counted<S> {
    stream: S,
    bytes: Arc<AtomicU64>,
}

impl<S: io::Read> io::Read for Counted<S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let size = self.stream.read(out)?;
        self.bytes.fetch_add(size as u64, Ordering::Relaxed);
        Ok(size)
    }
}

impl<S: io::Write> io::Write for Counted<S> {
    fn write(&mut self, text: &[u8]) -> io::Result<usize> {
        let size = self.stream.write(text)?;
        self.bytes.fetch_add(size as u64, Ordering::Relaxed);
        Ok(size)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Indices into [`Traffic`]'s counts: through the relay, or direct.
///
/// Every packet of a link not through a relay counts as direct.
const RELAYED: usize = 0;
pub(super) const DIRECT: usize = 1;

/// What a link sent and took. `net.traffic` logs it at the link's end.
///
/// - The stream's bytes, sealed in frames, `k`s among them, counted by its threads.
/// - The packets and their bytes, sealed, each way, by path, counted by the main thread. Binds and
///   the relay's answers count as relayed. Packets `--link` loses aren't taken.
/// - The most bytes in a second of the link, each way. They're counted a frame at a time as the
///   main thread takes what came, so a second its frames stopped for counts toward the next.
#[derive(Default)]
pub(super) struct Traffic {
    pub(super) written: Arc<AtomicU64>,
    pub(super) read: Arc<AtomicU64>,
    /// By [`RELAYED`] and [`DIRECT`].
    pub(super) sent: [Count; 2],
    pub(super) taken: [Count; 2],
    /// Packets queued, received and shed on the relay stream. Only the stream counts their bytes.
    pub(super) streamed_sent: u64,
    pub(super) streamed_taken: u64,
    pub(super) streamed_dropped: u64,
    /// Packets `--link` lost as they came, which `taken` leaves out.
    pub(super) lost: u64,
    /// The second counted toward, the bytes each way when it started, and the most bytes in one
    /// second before it, each way.
    second: u64,
    at_second: [u64; 2],
    most: [u64; 2],
}

#[derive(Clone, Copy, Default)]
pub(super) struct Count {
    pub(super) packets: u64,
    pub(super) bytes: u64,
}

impl Count {
    fn add(&mut self, bytes: usize) {
        self.packets += 1;
        self.bytes += bytes as u64;
    }
}

impl Traffic {
    fn bytes(&self) -> [u64; 2] {
        let packets = |[relayed, direct]: [Count; 2]| relayed.bytes + direct.bytes;
        [
            self.written.load(Ordering::Relaxed) + packets(self.sent),
            self.read.load(Ordering::Relaxed) + packets(self.taken),
        ]
    }

    /// Closes the second counted toward and starts a new one, at a new link `second`.
    fn count(&mut self, second: u64) {
        if second != self.second {
            let bytes = self.bytes();
            self.most = self.busiest(bytes);
            self.at_second = bytes;
            self.second = second;
        }
    }

    /// The most bytes in a second of the link, each way, the current second included.
    ///
    /// `bytes` is what has gone so far ([`bytes`](Self::bytes)).
    fn busiest(&self, bytes: [u64; 2]) -> [u64; 2] {
        [0, 1].map(|way| self.most[way].max(bytes[way] - self.at_second[way]))
    }
}

/// A link's round trip, smoothed like TCP does (RFC 6298's SRTT and RTTVAR).
///
/// It holds the mean and mean deviation, in seconds. The mean is none before the first sample.
#[derive(Default)]
pub(super) struct Trip {
    pub(super) mean: Option<f64>,
    pub(super) deviation: f64,
}

impl Trip {
    fn sample(&mut self, trip: Duration, relay_lockstep: bool) {
        let trip = trip.as_secs_f64();
        match self.mean {
            Some(mean) => {
                self.deviation += ((mean - trip).abs() - self.deviation) / 4.0;
                self.mean = Some(mean + (trip - mean) / 8.0);
            }
            None => {
                self.mean = Some(trip);
                // Guessing half a long relay trip as jitter would keep lockstep at its
                // maximum input delay for two seconds. Cap only the first guess.
                self.deviation = if relay_lockstep {
                    (trip / 2.0).min(Tick::DT.as_secs_f64())
                } else {
                    trip / 2.0
                };
            }
        }
    }

    /// The ticks one way takes: half the round trip plus [`MARGIN`] deviations, rounded up.
    ///
    /// What's sent seldom fails to come within them. None before the first sample.
    pub(super) fn ticks(&self) -> Option<u64> {
        let way = self.mean? / 2.0 + MARGIN * self.deviation;
        Some((way / Tick::DT.as_secs_f64()).ceil() as u64)
    }

    /// Mean and mean deviation in milliseconds, to a tenth, for the logs.
    fn millis(&self) -> Option<[f64; 2]> {
        let millis = |seconds: f64| (seconds * 10_000.0).round() / 10.0;
        Some([millis(self.mean?), millis(self.deviation)])
    }
}

#[test]
fn relay_lockstep_allows_one_tick_of_jitter_until_it_measures_two_trips() {
    let mut trip = Trip::default();
    trip.sample(Duration::from_millis(260), true);
    assert_eq!(trip.ticks(), Some(11));
    trip.sample(Duration::from_millis(400), true);
    assert!(trip.deviation > Tick::DT.as_secs_f64());
    assert!(trip.ticks().is_some_and(|ticks| ticks > 13));
    let mut rollback = Trip::default();
    rollback.sample(Duration::from_millis(260), false);
    assert_eq!(rollback.ticks(), Some(25));
}

/// How many deviations past one way a link's delay allows: two.
///
/// TCP allows four for its retransmissions. The deviation is the round trip's. Where each way's
/// jitter is its own, that is some 1.4 times one way's, so two allow nearly three of one way's.
/// Inputs that come late cost a stall (`net.delay` counts them). Four would make the delay most of
/// the round trip.
const MARGIN: f64 = 2.0;

/// Waits while more than `most` bytes of lines wait for the main thread to take them.
///
/// Returns false, for the reading thread to stop, once the link has let go of `waiting`, or after
/// `lost` waiting ([`LOST`]), which it notes in `waiting`.
fn room(waiting: &Arc<Waiting>, most: usize, lost: Duration) -> bool {
    let since = Instant::now();
    while waiting.bytes.load(Ordering::Acquire) > most {
        if Arc::strong_count(waiting) == 1 {
            return false;
        }
        if since.elapsed() >= lost {
            waiting.stalled.store(true, Ordering::Release);
            return false;
        }
        thread::park_timeout(PARKED);
    }
    true
}

/// Reads a line without its `\n` or `\r\n`. `None` once the stream ends, even partway through a
/// line.
///
/// It's like `gg_api::read_line`, which builds without `dev` lack.
///
/// Fails with `InvalidData` for a line of more than `most` bytes, or one that isn't UTF-8.
pub(super) fn read_line(reader: &mut impl BufRead, most: usize) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let limit = most as u64 + 1;
    reader.by_ref().take(limit).read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        if line.len() >= most {
            let message = format!("a line of more than {most} bytes");
            return Err(io::Error::new(ErrorKind::InvalidData, message));
        }
        return Ok(None);
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
}

/// Draws a probe's challenge, 64 bits of the OS's secure randomness.
///
/// Gives none if the OS gives none, and warns of the link's first such failure by `undrawn`
/// (`net.link`). The address whose probe needed the challenge then isn't probed ([`Path::step`]).
/// A [`Path`] draws only for a probe due, so at most [`CANDIDATES`](path::CANDIDATES) draws go
/// each [`REPROBE`](path::REPROBE).
fn draw(undrawn: &mut bool) -> Option<u64> {
    let mut bytes = [0; 8];
    match secure::random(&mut bytes) {
        Ok(()) => Some(u64::from_be_bytes(bytes)),
        Err(error) => {
            if !mem::replace(undrawn, true) {
                warn!(
                    code = codes::NET_LINK.as_str(),
                    "Can't draw a challenge to probe the other end's address with, so packets \
                     may stay on the relay, or be lost on a link without one: {error}"
                );
            }
            None
        }
    }
}

/// The next of `random`'s SplitMix64 numbers, from 0 up to 1 in steps of 2⁻⁵³.
///
/// It's for `--link`'s conditions, which nothing replays.
fn unit(random: &mut u64) -> f64 {
    *random = random.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *random;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}
