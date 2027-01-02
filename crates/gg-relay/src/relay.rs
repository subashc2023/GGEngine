//! The relay that [`serve`] runs.
//!
//! The relay cuts a corner: it uses threads, not polling.
//!
//! - It runs a thread per connection, and two for a host's (to read and to write).
//! - It runs a thread for each UDP socket's datagrams, and one that frees the rooms kept past
//!   [`KEPT`].
//! - It runs one thread that closes refused connections.
//!
//! Its ceiling is some thousands of connections, under [`MOST`](super::MOST) by default, and the
//! datagrams one thread forwards a second. The upgrade is to poll the sockets from a few threads,
//! like `mio` does.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
    UdpSocket,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use super::{
    ANSWER, BIND, BOUND, Control, DATAGRAM, ENDS, IDLE, KEEP, KEPT, Lease, Limits, MAX_DATAGRAM,
    MOST_KEPT, PROOF, PROVE, Proof, Rate, RenewalProof, Room, SILENT, TAKE, Ticket, Token, VERSION,
    answer, codes,
    control::{Binding, HostChain, Monitor, Server},
    random, read_line,
};

/// How often the relay frees rooms kept past [`Times::kept`], and how long a datagrams' thread
/// waits after a failed read.
const WAKE: Duration = Duration::from_millis(250);

/// Where [`listen`] picks a port for port 0, and how many ports it tries.
///
/// It picks among IANA's dynamic ports, from 0xC000. Where Hyper-V excludes ranges for one
/// protocol, about one pick in six fails. So all 32 fail about once in 10^25.
pub(crate) const DYNAMIC: u16 = 0xC000;
pub(crate) const PICKS: u32 = 32;

/// How many refused connections wait to close, and how long each is read.
///
/// Refused connections past that count close at once. Each one is read so that it closes without a
/// reset, because a reset could lose the refusal.
const CLOSING: usize = 64;
const LINGER: Duration = Duration::from_secs(1);

/// The most addresses with a spent connection bucket, even with custom rates.
/// When full, the relay refuses new addresses until a bucket refills.
const MOST_START_ADDRESSES: usize = 65_536;

/// Lines a second the relay reads from a host's connection, in bursts of up to 10.
///
/// A host says `k` once each [`KEEP`], so this is ten times what a client sends. Past it the relay
/// reads more slowly and TCP holds the host back. It never drops a host for it.
pub(crate) const HOST_LINES: Rate = Rate {
    per_second: 10,
    burst: 10,
};

/// Refusals a second the relay logs at info, in bursts of up to 10.
///
/// Refusals past it log at debug, so a flood of refused connections can't grow the log without
/// bound. One line a second is at most 86,400 lines a day.
pub(crate) const REFUSAL_LOGS: Rate = Rate {
    per_second: 1,
    burst: 10,
};

/// How long an accept thread suppresses repeated accept errors after warning about one.
const ACCEPT_WARN_INTERVAL: Duration = Duration::from_secs(10);

/// UDP binds a second the relay answers for one end of a pair, in bursts of up to 12.
///
/// An end binds once a second, and twice when proving a new address or renewing its proof, so
/// binds past this rate are dropped before computing HMACs or sending replies.
pub(crate) const BINDS: Rate = Rate {
    per_second: 4,
    burst: 12,
};

/// How long [`owns`] waits for each of its own connections and datagrams.
const PROBE: Duration = Duration::from_secs(1);

/// A relay [`serve`] started.
///
/// It runs until [`stop`](Self::stop), not until dropped, because std's blocking accept and read
/// can't be interrupted otherwise.
pub struct Relay {
    /// Each listener's address: one, or IPv6's then IPv4's ([`listen`]).
    addresses: Vec<SocketAddr>,
    shared: Arc<Shared>,
    /// A thread for each listener, one for each UDP socket, and the one that runs [`free`].
    accepting: Vec<JoinHandle<()>>,
    forwarding: Vec<JoinHandle<()>>,
    freeing: JoinHandle<()>,
}

/// The relay's UDP sockets: one for each family it listens on.
///
/// An IPv6 socket that takes IPv4 too stands for both, with no IPv4 socket.
#[derive(Default)]
struct Datagrams {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
}

impl Datagrams {
    /// Sends `datagram` to `to`, an address as [`canonical`] gives it, from the socket of its family.
    ///
    /// Without an IPv4 socket, the IPv6 socket sends to an IPv4 address by its mapped form.
    fn send_to(&self, datagram: &[u8], to: SocketAddr) -> io::Result<usize> {
        match (to.ip(), &self.v4, &self.v6) {
            (IpAddr::V4(_), Some(v4), _) => v4.send_to(datagram, to),
            (IpAddr::V4(ip), None, Some(v6)) => v6.send_to(
                datagram,
                SocketAddr::new(ip.to_ipv6_mapped().into(), to.port()),
            ),
            (IpAddr::V6(_), _, Some(v6)) => v6.send_to(datagram, to),
            _ => Err(io::Error::new(
                ErrorKind::Unsupported,
                format!("the relay has no socket for {to}'s family"),
            )),
        }
    }
}

/// `address`, with an IPv4-mapped IPv6 address as the IPv4 address it maps.
///
/// An IPv6 socket that takes IPv4 too gives IPv4 peers mapped addresses. A run reads a bind's
/// answer as its own family, and the relay keys a pair's ends by address, so each is kept unmapped.
fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

/// Shuts down `stream` in `how`, ignoring errors when the peer is already closed.
fn shutdown_quietly(stream: &TcpStream, how: Shutdown) {
    #[expect(clippy::let_underscore_must_use, reason = "peer may already be closed")]
    let _ = stream.shutdown(how);
}

/// The times a relay waits and holds for: [`ANSWER`], [`TAKE`], [`KEPT`] and [`PROOF`], except in
/// the tests that wait them out.
#[derive(Clone, Copy)]
pub(crate) struct Times {
    pub(crate) answer: Duration,
    pub(crate) take: Duration,
    pub(crate) kept: Duration,
    pub(crate) proof: Duration,
    pub(crate) most_kept: usize,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            answer: ANSWER,
            take: TAKE,
            kept: KEPT,
            proof: PROOF,
            most_kept: MOST_KEPT,
        }
    }
}

struct Shared {
    state: Mutex<State>,
    limits: Limits,
    /// Exact, canonical source addresses. An empty set skips the address check.
    host_ips: HashSet<IpAddr>,
    /// Take this lock before state. Only registrations hold it through a room claim.
    tls: Option<RwLock<Server>>,
    times: Times,
    /// The key of the relay's proofs ([`Shared::proof`]), 256 bits from the OS's secure generator.
    ///
    /// `started` is when the relay started, from which proofs' periods count.
    secret: [u8; 32],
    started: Instant,
    forwarded: AtomicU64,
    stopping: AtomicBool,
    refusals: Mutex<Refusals>,
}

/// The rate at which refusals log at info, as [`REFUSAL_LOGS`] sets it.
pub(crate) struct Refusals {
    bucket: Bucket,
    /// Refusals logged at debug since the last one logged at info.
    unlogged: u64,
}

impl Refusals {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            bucket: Bucket::full(REFUSAL_LOGS, now),
            unlogged: 0,
        }
    }

    /// Counts a refusal at `now`. Returns how many went unlogged before it if it may log at info,
    /// and `None` if it may not.
    pub(crate) fn log(&mut self, now: Instant) -> Option<u64> {
        if self.bucket.holds(REFUSAL_LOGS, 1, now) {
            self.bucket.spend(1);
            Some(std::mem::take(&mut self.unlogged))
        } else {
            self.unlogged += 1;
            None
        }
    }
}

/// Throttles repeated accept errors on one thread to at most one warning per
/// [`ACCEPT_WARN_INTERVAL`].
#[derive(Default)]
struct AcceptWarnings {
    last: Option<Instant>,
    suppressed: u64,
}

impl AcceptWarnings {
    /// Counts an accept error at `now`.
    ///
    /// Returns how many errors were suppressed since the previous warning when this one may log,
    /// and `None` until [`ACCEPT_WARN_INTERVAL`] elapses.
    fn log(&mut self, now: Instant) -> Option<u64> {
        let ready = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= ACCEPT_WARN_INTERVAL);
        if ready {
            self.last = Some(now);
            Some(std::mem::take(&mut self.suppressed))
        } else {
            self.suppressed = self.suppressed.saturating_add(1);
            None
        }
    }

    /// Resets the throttle state after an accepted connection.
    fn reset(&mut self) {
        self.last = None;
        self.suppressed = 0;
    }
}

/// The relay's rooms, joiners, pairs and connections: one lock over them, never held across I/O.
#[derive(Default)]
struct State {
    /// Each open connection's stream, cloned for [`Relay::stop`] to shut. The map's length is how
    /// many connections the relay holds.
    open: HashMap<u64, Arc<TcpStream>>,
    /// How many connections each address holds, by [`key`]. An address is here only while it holds
    /// any.
    addresses: HashMap<IpAddr, usize>,
    /// All listeners spend the same buckets. A bucket lives across disconnects until full again.
    starts: Option<Bucket>,
    starts_per_address: HashMap<IpAddr, Bucket>,
    /// The last number a connection or a pair took.
    next: u64,
    /// Whether the relay has refused a connection as full since it last took one, so that it logs
    /// once.
    full: bool,
    /// Each room, how many of them are kept for hosts that left ([`Host::Left`]), the order those
    /// hosts left in, and each address's kept rooms by [`key`].
    rooms: HashMap<Room, Hosted>,
    kept: usize,
    left: VecDeque<(Room, Instant)>,
    kept_by_address: HashMap<IpAddr, KeptByAddress>,
    waiting: HashMap<Ticket, Waiting>,
    pairs: HashMap<u64, Pair>,
    /// First empty check since the last successful registration, only for `--idle-exit`.
    idle_since: Option<Instant>,
    /// The pair's end that each token binds, and the end each bound socket belongs to.
    ///
    /// A pair's `bound[side]` is an address exactly while `bound` maps it to that end.
    tokens: HashMap<Token, (u64, usize)>,
    bound: HashMap<SocketAddr, (u64, usize)>,
}

/// The kept rooms held by one source address (by [`key`]) in FIFO order.
#[derive(Default)]
struct KeptByAddress {
    count: usize,
    left: VecDeque<(Room, Instant)>,
}

impl State {
    /// Charges both rates only if the connection passes both.
    fn start(
        &mut self,
        address: IpAddr,
        limits: &Limits,
        now: Instant,
    ) -> Result<(), &'static str> {
        let all = self
            .starts
            .get_or_insert_with(|| Bucket::full(limits.starts, now));
        if !all.holds(limits.starts, 1, now) {
            return Err("too many new connections");
        }
        let rate = limits.starts_per_address;
        let full = self.starts_per_address.len() >= MOST_START_ADDRESSES;
        let one = match self.starts_per_address.entry(address) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(_) if full => return Err("too many new addresses"),
            Entry::Vacant(entry) => entry.insert(Bucket::full(rate, now)),
        };
        if !one.holds(rate, 1, now) {
            return Err("too many new connections from one address");
        }
        all.spend(1);
        one.spend(1);
        Ok(())
    }

    fn free_starts(&mut self, rate: Rate, now: Instant) {
        self.starts_per_address
            .retain(|_, bucket| !bucket.holds(rate, rate.burst, now));
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Accounts for a room leaving [`Host::Left`] for `address`.
    fn unkeep(&mut self, address: IpAddr) {
        self.kept -= 1;
        if let Entry::Occupied(mut held) = self.kept_by_address.entry(address) {
            held.get_mut().count -= 1;
            if held.get().count == 0 {
                held.remove();
            } else {
                let rooms = &self.rooms;
                let kept = held.get_mut();
                while let Some(&(room, at)) = kept.left.front() {
                    let live = matches!(
                        rooms.get(&room),
                        Some(Hosted {
                            host: Host::Left {
                                at: left,
                                address: owner,
                            },
                            ..
                        }) if *left == at && *owner == address
                    );
                    if live {
                        break;
                    }
                    kept.left.pop_front();
                }
                if kept.left.len() > 2 * kept.count.max(16) {
                    kept.left.retain(|&(room, at)| {
                        matches!(
                            rooms.get(&room),
                            Some(Hosted {
                                host: Host::Left {
                                    at: left,
                                    address: owner,
                                },
                                ..
                            }) if *left == at && *owner == address
                        )
                    });
                }
            }
        }
    }

    /// Evicts the oldest room still in [`Host::Left`] belonging to `address`.
    fn evict_left_for(&mut self, address: IpAddr) -> bool {
        let evicted = {
            let Some(entry) = self.kept_by_address.get_mut(&address) else {
                return false;
            };
            let rooms = &self.rooms;
            let mut found = None;
            while let Some((room, at)) = entry.left.pop_front() {
                if matches!(
                    rooms.get(&room),
                    Some(Hosted {
                        host: Host::Left {
                            at: left,
                            address: owner,
                        },
                        ..
                    }) if *left == at && *owner == address
                ) {
                    found = Some(room);
                    break;
                }
            }
            found
        };
        if let Some(room) = evicted {
            self.rooms.remove(&room);
            self.unkeep(address);
            return true;
        }
        false
    }

    /// Frees each room kept for a host that left it `kept` or more before `now`.
    fn free_lapsed(&mut self, kept: Duration, now: Instant) {
        if self.kept == 0 {
            self.left.clear();
            return;
        }
        while let Some(&(room, at)) = self.left.front() {
            let live = match self.rooms.get(&room) {
                Some(Hosted {
                    host: Host::Left { at: left, address },
                    ..
                }) if *left == at => Some(*address),
                _ => None,
            };
            let Some(address) = live else {
                self.left.pop_front();
                continue;
            };
            if now.saturating_duration_since(at) < kept {
                break;
            }
            self.left.pop_front();
            self.rooms.remove(&room);
            self.unkeep(address);
        }
    }

    /// Keeps `room` for its host from `address` that left at `now`, or removes it if keeping would
    /// exceed `per_address` or `most_kept` without evicting another address's unexpired lease.
    fn keep_left(
        &mut self,
        room: Room,
        address: IpAddr,
        now: Instant,
        kept_for: Duration,
        per_address: usize,
        most_kept: usize,
    ) {
        if most_kept == 0 || per_address == 0 {
            self.rooms.remove(&room);
            return;
        }
        self.free_lapsed(kept_for, now);
        let from_address = self
            .kept_by_address
            .get(&address)
            .map_or(0, |kept| kept.count);
        if from_address >= per_address || self.kept >= most_kept {
            self.evict_left_for(address);
        }
        let from_address = self
            .kept_by_address
            .get(&address)
            .map_or(0, |kept| kept.count);
        if from_address < per_address
            && self.kept < most_kept
            && let Some(hosted) = self.rooms.get_mut(&room)
        {
            hosted.host = Host::Left { at: now, address };
            self.kept += 1;
            let entry = self.kept_by_address.entry(address).or_default();
            entry.count += 1;
            entry.left.push_back((room, now));
            self.left.push_back((room, now));
            self.trim_left();
        } else {
            self.rooms.remove(&room);
        }
    }

    /// Drops stale front entries from `left`, and compacts it if churn outgrew `rooms`.
    fn trim_left(&mut self) {
        while let Some(&(room, at)) = self.left.front() {
            let live = matches!(
                self.rooms.get(&room),
                Some(Hosted { host: Host::Left { at: left, .. }, .. }) if *left == at
            );
            if !live {
                self.left.pop_front();
            } else {
                break;
            }
        }
        if self.left.len() > 2 * self.rooms.len().max(64) {
            let rooms = &self.rooms;
            self.left.retain(|&(room, at)| {
                matches!(
                    rooms.get(&room),
                    Some(Hosted { host: Host::Left { at: left, .. }, .. }) if *left == at
                )
            });
        }
    }
}

/// A room: its lease, and its host or when its host left.
struct Hosted {
    lease: Lease,
    host: Host,
}

struct Authorization {
    binding: Binding,
    chain: HostChain,
}

enum Host {
    /// The host's connection. `come` takes joiners' tickets to its writing thread.
    Here {
        connection: u64,
        address: IpAddr,
        auth: Option<Arc<Authorization>>,
        come: Sender<Ticket>,
    },
    /// When the host's connection ended and its source address by [`key`]. Until [`Times::kept`]
    /// after, only the room's lease takes the room.
    Left { at: Instant, address: IpAddr },
}

impl Hosted {
    /// Whether the room is kept for a host that left it more than `kept` before `now`.
    fn lapsed(&self, kept: Duration, now: Instant) -> bool {
        matches!(
            self.host,
            Host::Left { at, .. } if now.saturating_duration_since(at) >= kept
        )
    }
}

/// A joiner waiting for its host. `paired` brings it the pair's number and the host's connection.
struct Waiting {
    room: Room,
    /// The registration that received the ticket. A later holder of the room has its own.
    registration: u64,
    joiner: Control,
    paired: Sender<(u64, TcpStream)>,
}

/// A pair. Its arrays are by end, the joiner's first.
///
/// - `bound`: the end's socket's address, once proved. `proven`: when it was last proved. The
///   relay forwards nothing to it [`Times::proof`] after.
/// - `held`: how long the end's stream was held back.
/// - `datagrams`: the datagrams that went on. `dropped`: those that went past a rate.
/// - `counted`, `weighed` and `binds`: the buckets of datagrams, their bytes and UDP binds.
/// - `limited`: whether the pair logged the end passing one of those rates.
/// - `ends`: the threads still running.
struct Pair {
    room: Room,
    tokens: [Token; 2],
    bound: [Option<SocketAddr>; 2],
    proven: [Instant; 2],
    bytes: [u64; 2],
    held: [Duration; 2],
    datagrams: [u64; 2],
    dropped: [u64; 2],
    counted: [Bucket; 2],
    weighed: [Bucket; 2],
    binds: [Bucket; 2],
    limited: [bool; 2],
    ends: u8,
    made: Instant,
}

impl Pair {
    /// Counts a datagram of `size` bytes from end `side` at `now`. Returns `Ok` if `limits` let it
    /// on, else the rate it's past.
    fn datagram(
        &mut self,
        side: usize,
        size: usize,
        limits: &Limits,
        now: Instant,
    ) -> Result<(), &'static str> {
        let size = size as u64;
        if !self.counted[side].holds(limits.datagrams, 1, now) {
            self.dropped[side] += 1;
            return Err("datagrams");
        }
        if !self.weighed[side].holds(limits.datagram_bytes, size, now) {
            self.dropped[side] += 1;
            return Err("datagram bytes");
        }
        self.counted[side].spend(1);
        self.weighed[side].spend(size);
        self.datagrams[side] += 1;
        Ok(())
    }
}

/// A token bucket that a [`Rate`] fills. `tokens` falls below 0 while what passed owes tokens.
struct Bucket {
    tokens: f64,
    filled: Instant,
}

impl Bucket {
    /// Makes a full bucket. Each end starts with one, so that what a session sends first, such as
    /// the world a joiner takes, passes at once.
    fn full(rate: Rate, now: Instant) -> Self {
        Self {
            tokens: rate.burst as f64,
            filled: now,
        }
    }

    /// Fills the bucket as `rate` has by `now`, up to the rate's burst.
    fn fill(&mut self, rate: Rate, now: Instant) {
        let secs = now.saturating_duration_since(self.filled).as_secs_f64();
        self.tokens = (self.tokens + secs * rate.per_second as f64).min(rate.burst as f64);
        self.filled = now;
    }

    fn holds(&mut self, rate: Rate, n: u64, now: Instant) -> bool {
        self.fill(rate, now);
        self.tokens >= n as f64
    }

    fn spend(&mut self, n: u64) {
        self.tokens -= n as f64;
    }

    /// Takes `n` tokens at `now`, filled by `rate`, and owes what it lacks.
    ///
    /// Returns how long `rate` takes to repay the debt. The taker waits that long before it passes
    /// on what it took the tokens for.
    fn owe(&mut self, rate: Rate, n: u64, now: Instant) -> Duration {
        self.fill(rate, now);
        self.spend(n);
        if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-self.tokens / rate.per_second as f64)
        }
    }
}

/// What a connection from `ip` counts as toward a cap per address, such as
/// [`Limits::per_address`].
///
/// That's an IPv4 address, mapped or not, or an IPv6 address's /64, because one host holds a whole
/// /64.
pub fn key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(ip) => IpAddr::V4(ip),
            None => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() & (u128::MAX << 64))),
        },
    }
}

/// A connection from `address`, by [`key`], that the relay holds until this drops.
struct Open {
    shared: Arc<Shared>,
    number: u64,
    address: IpAddr,
    may_host: bool,
}

impl Drop for Open {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.open.remove(&self.number);
        if let Entry::Occupied(mut held) = state.addresses.entry(self.address) {
            *held.get_mut() -= 1;
            if *held.get() == 0 {
                held.remove();
            }
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A thread that panicked holding the lock left the maps whole, because each change is one
        // call.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn server(&self) -> Option<RwLockReadGuard<'_, Server>> {
        self.tls
            .as_ref()
            .map(|tls| tls.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Counts a refusal, like [`Refusals::log`].
    fn refusal(&self) -> Option<u64> {
        let mut refusals = self.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        refusals.log(Instant::now())
    }

    /// The period of [`Times::proof`] that `now` falls in, counted from the relay's start.
    fn period(&self, now: Instant) -> u64 {
        let since = now.saturating_duration_since(self.started);
        (since.as_nanos() / self.times.proof.as_nanos().max(1)) as u64
    }

    /// The proof, made in `period`, that the socket at `at` receives there, for the end that
    /// `token` names.
    ///
    /// It's the first 16 bytes of the HMAC-SHA-256 under the relay's secret of the period (8 bytes,
    /// big-endian), the token's 32 bytes, the address's IP (4 or 16 bytes) and its port (2,
    /// big-endian). `at` is [`canonical`], so an IPv4 peer's proof is alike on either socket.
    fn proof(&self, period: u64, token: &Token, at: SocketAddr) -> Proof {
        let mut message = Vec::with_capacity(8 + 32 + 16 + 2);
        message.extend_from_slice(&period.to_be_bytes());
        message.extend_from_slice(&token.0);
        match at.ip() {
            IpAddr::V4(ip) => message.extend_from_slice(&ip.octets()),
            IpAddr::V6(ip) => message.extend_from_slice(&ip.octets()),
        }
        message.extend_from_slice(&at.port().to_be_bytes());
        let hmac = gg_sha256::hmac_sha256(&self.secret, &message);
        Proof(hmac[..16].try_into().expect("16 of 32 bytes"))
    }
}

/// Starts a relay at `address` that holds connections and pairs to `limits`.
///
/// The relay takes TCP and UDP on one port. For port 0, that's any port free for both.
///
/// At `[::]`, it listens on IPv6 and IPv4 both. Where IPv6 can't be bound, it listens on IPv4 only,
/// and warns (`relay.ipv6`).
///
/// Fails with `InvalidInput` for a rate of 0 a second or a connection burst of 0.
/// Also fails if it can't bind both at `address` or at any port it tries for port 0,
/// if the OS gives no random numbers for its secret, or if it can't start its threads.
/// At an unspecified address, a port counts as taken
/// where another socket takes what's sent to the loopback there.
pub fn serve(address: &str, limits: Limits) -> io::Result<Relay> {
    serve_within(address, limits, Times::default())
}

/// [`serve`], keeping a room for its host's lease for `kept` in place of 30 s.
///
/// It's for the tests of hosts that come back for their rooms, and of runs that take a room from
/// another, so that they needn't wait 30 s.
pub fn serve_keeping(address: &str, limits: Limits, kept: Duration) -> io::Result<Relay> {
    let times = Times {
        kept,
        ..Times::default()
    };
    serve_within(address, limits, times)
}

/// [`serve`] with `times` in place of the relay's.
pub(crate) fn serve_within(address: &str, limits: Limits, times: Times) -> io::Result<Relay> {
    serve_for(address, limits, times, HashSet::new(), None)
}

/// Like [`serve_within`], accepting room registrations only from `host_ips` if given.
pub(crate) fn serve_for(
    address: &str,
    limits: Limits,
    times: Times,
    host_ips: HashSet<IpAddr>,
    tls: Option<Server>,
) -> io::Result<Relay> {
    let rates = [
        limits.starts,
        limits.starts_per_address,
        limits.stream,
        limits.datagrams,
        limits.datagram_bytes,
    ];
    if rates.iter().any(|rate| rate.per_second == 0) {
        let why = format!("a rate of 0 a second, in {limits:?}");
        return Err(io::Error::new(ErrorKind::InvalidInput, why));
    }
    if limits.starts.burst == 0 || limits.starts_per_address.burst == 0 {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "a connection burst of 0",
        ));
    }
    let secret = random()?;
    let bound = listen(address)?;
    let mut addresses = Vec::new();
    let mut datagrams = Datagrams::default();
    for (listener, udp) in &bound {
        addresses.push(listener.local_addr()?);
        let sending = Some(udp.try_clone()?);
        match udp.local_addr()? {
            SocketAddr::V4(_) => datagrams.v4 = sending,
            SocketAddr::V6(_) => datagrams.v6 = sending,
        }
    }
    let datagrams = Arc::new(datagrams);
    let host_ca = tls.as_ref().is_some_and(Server::requires_certificate);
    let host_crl = tls.as_ref().is_some_and(Server::checks_revocation);
    let host_crl_state = tls.as_ref().is_some_and(Server::persists_crl_history);
    let shared = Arc::new(Shared {
        state: Mutex::new(State::default()),
        limits,
        host_ips,
        tls: tls.map(RwLock::new),
        times,
        secret,
        started: Instant::now(),
        forwarded: AtomicU64::new(0),
        stopping: AtomicBool::new(false),
        refusals: Mutex::new(Refusals::new(Instant::now())),
    });
    let (close, closing) = mpsc::sync_channel(CLOSING);
    thread::Builder::new()
        .name("gg-relay-close".to_owned())
        .spawn(move || close_all(closing))?;
    let (mut accepting, mut forwarding) = (Vec::new(), Vec::new());
    for (listener, udp) in bound {
        let (accepts, close) = (Arc::clone(&shared), close.clone());
        accepting.push(
            thread::Builder::new()
                .name("gg-relay-accept".to_owned())
                .spawn(move || accept(listener, &accepts, &close))?,
        );
        let (forwards, datagrams) = (Arc::clone(&shared), Arc::clone(&datagrams));
        forwarding.push(
            thread::Builder::new()
                .name("gg-relay-datagrams".to_owned())
                .spawn(move || forward(&udp, &datagrams, &forwards))?,
        );
    }
    drop(close);
    let frees = Arc::clone(&shared);
    let freeing = thread::Builder::new()
        .name("gg-relay-free".to_owned())
        .spawn(move || free(&frees))?;
    let at = (addresses.iter())
        .map(SocketAddr::to_string)
        .collect::<Vec<_>>()
        .join(" and ");
    let Limits {
        most,
        per_address,
        starts,
        starts_per_address,
        stream,
        datagrams,
        datagram_bytes,
    } = limits;
    info!(
        code = codes::RELAY_START.as_str(),
        address = %at,
        host_ips = shared.host_ips.len(),
        tls = shared.tls.is_some(),
        host_ca,
        host_crl,
        host_crl_state,
        most,
        per_address,
        starts = starts.per_second,
        starts_burst = starts.burst,
        starts_per_address = starts_per_address.per_second,
        starts_per_address_burst = starts_per_address.burst,
        stream = stream.per_second,
        stream_burst = stream.burst,
        datagrams = datagrams.per_second,
        datagrams_burst = datagrams.burst,
        datagram_bytes = datagram_bytes.per_second,
        datagram_bytes_burst = datagram_bytes.burst,
        "Relaying at {at}"
    );
    Ok(Relay {
        addresses,
        shared,
        accepting,
        forwarding,
        freeing,
    })
}

impl Relay {
    /// Where it listens, as the OS has it: its first listener's address, IPv6's where it has two.
    pub fn address(&self) -> SocketAddr {
        self.addresses[0]
    }

    pub fn forwarded(&self) -> u64 {
        self.shared.forwarded.load(Ordering::Relaxed)
    }

    /// Counts of what it holds, for tests that check it keeps nothing of what has gone.
    #[cfg(test)]
    pub(crate) fn holds(&self) -> [usize; 7] {
        let state = self.shared.lock();
        [
            state.open.len(),
            state.addresses.len(),
            state.rooms.len(),
            state.waiting.len(),
            state.pairs.len(),
            state.tokens.len(),
            state.bound.len(),
        ]
    }

    /// Waits until [`stop`](Self::stop) stops the relay. It's for the `gg-relay` executable, which
    /// relays until the process ends.
    pub fn wait(self) {
        let threads = (self.accepting.into_iter())
            .chain(self.forwarding)
            .chain([self.freeing]);
        for thread in threads {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a panicked thread has already reported its panic"
            )]
            let _ = thread.join();
        }
    }

    pub(super) fn wait_until_idle(self, after: Duration) {
        while !self.begin_idle_exit(after) {
            thread::sleep(WAKE);
        }
        info!(
            code = codes::RELAY_IDLE.as_str(),
            idle_secs = after.as_secs(),
            "Stopping the idle relay"
        );
        self.stop();
    }

    /// Decide under the room lock so a registration can't slip between this check and shutdown.
    pub(super) fn begin_idle_exit(&self, after: Duration) -> bool {
        let mut state = self.shared.lock();
        // Leases stay in rooms. Tickets and pairs can outlive the registration.
        if !state.rooms.is_empty() || !state.waiting.is_empty() || !state.pairs.is_empty() {
            return false;
        }
        let now = Instant::now();
        if now.saturating_duration_since(*state.idle_since.get_or_insert(now)) < after {
            return false;
        }
        self.shared.stopping.store(true, Ordering::SeqCst);
        true
    }

    /// Shuts every connection, ends every thread, and closes the relay's port.
    pub fn stop(self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        // Wakes each thread that accepts or reads datagrams, which then ends. A thread that isn't
        // blocked is taking connections or datagrams, and sees `stopping` at its next one. Keep
        // wake TCP streams open until the accept threads finish so their peers stay connected.
        let mut wakes = Vec::with_capacity(self.addresses.len());
        for address in &self.addresses {
            let ip = match address.ip() {
                IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
                ip => ip,
            };
            let at = SocketAddr::new(ip, address.port());
            if let Ok(wake) = TcpStream::connect_timeout(&at, ANSWER) {
                wakes.push(wake);
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the wake only ends a blocked read, as the connect does a blocked accept"
            )]
            let _ =
                UdpSocket::bind(SocketAddr::new(ip, 0)).and_then(|waker| waker.send_to(&[], at));
        }
        #[expect(
            clippy::iter_over_hash_type,
            reason = "each connection shuts apart from the others"
        )]
        for stream in self.shared.lock().open.values() {
            shutdown_quietly(stream, Shutdown::Both);
        }
        self.wait();
        drop(wakes);
    }
}

/// Binds TCP's listener and UDP's socket at `address`, on one port, for each family it listens on.
///
/// At IPv6's unspecified address, `[::]`, it listens on IPv4 too ([`families`]).
///
/// Port 0 can't be left to the OS. Windows picks each protocol's port by a count of its own. TCP's
/// port can be excluded for UDP, in stretches of hundreds, and that fails every relay until the
/// count passes. So this picks at random among the dynamic ports until one is free for both,
/// [`PICKS`] times at most, like `portpicker` does.
fn listen(address: &str) -> io::Result<Vec<(TcpListener, UdpSocket)>> {
    let mut at: Vec<SocketAddr> = address.to_socket_addrs()?.collect();
    if at.first().is_none_or(|at| at.port() != 0) {
        return families(&at);
    }
    let mut picks = 1;
    loop {
        let mut bytes = [0; 2];
        getrandom::fill(&mut bytes)
            .map_err(|error| io::Error::other(format!("the OS gave no random numbers: {error}")))?;
        // The dynamic ports are 0xC000 to 0xFFFF: the low 14 bits pick one.
        let port = DYNAMIC | (u16::from_le_bytes(bytes) & 0x3FFF);
        for at in &mut at {
            at.set_port(port);
        }
        match families(&at) {
            Err(_) if picks < PICKS => picks += 1,
            done => return done,
        }
    }
}

/// Binds [`both`] at `at`, and, at IPv6's unspecified address, at IPv4's too.
///
/// - Where an IPv6 socket takes IPv4 too, as by default on Linux and macOS, it's the one socket of
///   each protocol. IPv4's bind then fails as taken.
/// - Where it doesn't, as on Windows, IPv4 gets sockets of its own.
/// - Where IPv6 fails to bind other than as taken, as on a host without IPv6, the relay listens on
///   IPv4 only, and warns (`relay.ipv6`).
///
/// At an unspecified address, the sockets must take what's sent to the loopback of each family they
/// serve ([`owns`]). Otherwise the port fails as taken, and [`listen`] picks another for port 0.
fn families(at: &[SocketAddr]) -> io::Result<Vec<(TcpListener, UdpSocket)>> {
    let any = (at.first()).filter(|at| at.ip() == IpAddr::V6(Ipv6Addr::UNSPECIFIED));
    let Some(&any) = any else {
        let bound = both(at)?;
        match bound.0.local_addr()?.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => owns(&bound, Ipv4Addr::LOCALHOST.into())?,
            IpAddr::V6(ip) if ip.is_unspecified() => owns(&bound, Ipv6Addr::LOCALHOST.into())?,
            _ => {}
        }
        return Ok(vec![bound]);
    };
    let v4 = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), any.port());
    let ipv6 = match both(&[any]) {
        Ok(bound) => bound,
        Err(error) if error.kind() == ErrorKind::AddrInUse => return Err(error),
        Err(error) => {
            warn!(
                code = codes::RELAY_IPV6.as_str(),
                "Listening on IPv4 only, because IPv6 can't be bound: {error}"
            );
            let ipv4 = both(&[v4])?;
            owns(&ipv4, Ipv4Addr::LOCALHOST.into())?;
            return Ok(vec![ipv4]);
        }
    };
    owns(&ipv6, Ipv6Addr::LOCALHOST.into())?;
    match both(&[v4]) {
        Ok(ipv4) => {
            owns(&ipv4, Ipv4Addr::LOCALHOST.into())?;
            Ok(vec![ipv6, ipv4])
        }
        // Taken by the IPv6 sockets themselves, if they take IPv4 too.
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            owns(&ipv6, Ipv4Addr::LOCALHOST.into())?;
            Ok(vec![ipv6])
        }
        Err(error) => Err(error),
    }
}

/// Fails as taken unless what's sent to `loopback` at `bound`'s port reaches `bound`'s sockets.
///
/// Windows lets a socket at a specific address share a port with one at the unspecified address,
/// and so does macOS for TCP. The specific socket then takes what's sent to its address, such as a
/// test's connection to the relay at `127.0.0.1`. So the relay connects to the loopback at its port
/// and sends a datagram there. Its own sockets must take both within [`PROBE`]. That also tells
/// whether IPv6's sockets take IPv4, which std can't read.
///
/// - It checks only as the relay starts. A socket bound there later still takes what's sent there.
/// - A loopback that can't be bound, as `::1` on a host without IPv6, takes nothing, so it passes.
fn owns((listener, udp): &(TcpListener, UdpSocket), loopback: IpAddr) -> io::Result<()> {
    let at = SocketAddr::new(loopback, listener.local_addr()?.port());
    let Ok(probe) = UdpSocket::bind(SocketAddr::new(loopback, 0)) else {
        return Ok(());
    };
    if takes_connection(listener, at)? && takes_datagram(udp, &probe, at)? {
        return Ok(());
    }
    Err(io::Error::new(
        ErrorKind::AddrInUse,
        format!("what's sent to {at} doesn't reach the relay: another socket holds the port there"),
    ))
}

/// Whether `listener` takes a connection to `at` within [`PROBE`].
fn takes_connection(listener: &TcpListener, at: SocketAddr) -> io::Result<bool> {
    let Ok(probe) = TcpStream::connect_timeout(&at, PROBE) else {
        return Ok(false);
    };
    let ours = probe.local_addr()?;
    listener.set_nonblocking(true)?;
    let took = polled(|| listener.accept().map(|(_, from)| canonical(from) == ours));
    listener.set_nonblocking(false)?;
    took
}

/// Whether `udp` reads a datagram that `probe` sends to `at` within [`PROBE`].
///
/// The datagram is [`DATAGRAM`] alone, which no relay answers or forwards.
fn takes_datagram(udp: &UdpSocket, probe: &UdpSocket, at: SocketAddr) -> io::Result<bool> {
    probe.send_to(DATAGRAM, at)?;
    let ours = probe.local_addr()?;
    // Room for any datagram: Windows fails a read of one that doesn't fit.
    let mut buffer = vec![0; 1 << 16];
    udp.set_nonblocking(true)?;
    let took = polled(|| {
        udp.recv_from(&mut buffer)
            .map(|(_, from)| canonical(from) == ours)
    });
    udp.set_nonblocking(false)?;
    took
}

/// Calls `poll` on a nonblocking socket until it answers `true`, for up to [`PROBE`]. Returns
/// whether it did.
///
/// `poll` answers `false` for anything else it took, which is dropped, because the relay hasn't
/// started.
fn polled(mut poll: impl FnMut() -> io::Result<bool>) -> io::Result<bool> {
    let deadline = Instant::now() + PROBE;
    loop {
        let waiting = match poll() {
            Ok(true) => return Ok(true),
            Ok(false) => false,
            Err(error) if error.kind() == ErrorKind::WouldBlock => true,
            // A connection reset before it was taken, or a call interrupted: not the probe.
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::Interrupted
                ) =>
            {
                false
            }
            Err(error) => return Err(error),
        };
        if Instant::now() >= deadline {
            return Ok(false);
        }
        if waiting {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// TCP's listener at the first of `at` it can bind, and UDP's socket at the same address.
fn both(at: &[SocketAddr]) -> io::Result<(TcpListener, UdpSocket)> {
    let listener = TcpListener::bind(at)?;
    let udp = UdpSocket::bind(listener.local_addr()?)?;
    Ok((listener, udp))
}

/// Accepts connections until the relay stops, and serves each on a thread of its own.
///
/// Connections past a count or rate, in all or from one address, are refused and sent to `close`.
fn accept(listener: TcpListener, shared: &Arc<Shared>, close: &SyncSender<TcpStream>) {
    let Limits {
        most, per_address, ..
    } = shared.limits;
    if shared.stopping.load(Ordering::SeqCst) {
        return;
    }
    let mut accept_warnings = AcceptWarnings::default();
    for stream in listener.incoming() {
        if shared.stopping.load(Ordering::SeqCst) {
            return;
        }
        let mut stream = match stream {
            Ok(stream) => {
                accept_warnings.reset();
                stream
            }
            Err(error) => {
                if shared.stopping.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(suppressed) = accept_warnings.log(Instant::now()) {
                    warn!(
                        code = codes::RELAY_ACCEPT.as_str(),
                        suppressed, "Can't accept a connection: {error}"
                    );
                }
                // For errors such as running out of files, which would come again at once.
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        // Fails once the connection's other end has gone again.
        let Ok(peer) = stream.peer_addr() else {
            continue;
        };
        // The /64 that shares a rate limit doesn't share permission to host.
        let ip = peer.ip().to_canonical();
        let may_host = shared.host_ips.is_empty() || shared.host_ips.contains(&ip);
        let address = key(ip);
        let admitted = {
            let mut state = shared.lock();
            // Read under the lock, because `stop` sets it before it shuts every open connection.
            // So `stop` shuts any connection taken before.
            if shared.stopping.load(Ordering::SeqCst) {
                return;
            }
            let from_address = state.addresses.get(&address).copied().unwrap_or(0);
            if state.open.len() >= most {
                if !std::mem::replace(&mut state.full, true)
                    && let Some(unlogged) = shared.refusal()
                {
                    warn!(
                        code = codes::RELAY_REFUSED.as_str(),
                        most,
                        unlogged,
                        "Refusing connections: the relay holds the most it holds, {most}, as \
                         those after are until one closes"
                    );
                }
                Err("full".to_owned())
            } else if from_address >= per_address {
                // Logged without the address, because the relay logs no addresses.
                debug!(
                    code = codes::RELAY_REFUSED.as_str(),
                    per_address, "Refused a connection: its address holds the most it may"
                );
                Err(format!(
                    "its address holds {per_address} connections, the most the relay holds from one"
                ))
            } else if let Err(why) = state.start(address, &shared.limits, Instant::now()) {
                drop(state);
                log_refusal(shared, why);
                Err(why.to_owned())
            } else {
                state.full = false;
                let number = state.number();
                match stream.try_clone() {
                    Ok(clone) => {
                        state.open.insert(number, Arc::new(clone));
                        *state.addresses.entry(address).or_default() += 1;
                        Ok(Open {
                            shared: Arc::clone(shared),
                            number,
                            address,
                            may_host,
                        })
                    }
                    Err(_) => Err("full".to_owned()),
                }
            }
        };
        let open = match admitted {
            Ok(open) => open,
            Err(_) if shared.tls.is_some() => {
                // Refuse before any TLS work. There is no authenticated channel for the reason.
                continue;
            }
            Err(why) => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the refusal is a courtesy, and the connection closes next"
                )]
                let _ = stream.write_all(format!("refused {why}\n").as_bytes());
                shutdown_quietly(&stream, Shutdown::Write);
                // Closed at once if `close` is full.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a full queue drops the stream, which closes it"
                )]
                let _ = close.try_send(stream);
                continue;
            }
        };
        let spawned = thread::Builder::new()
            .name("gg-relay-connection".to_owned())
            .spawn(move || serve_connection(stream, open));
        if let Err(error) = spawned {
            warn!(
                code = codes::RELAY_ACCEPT.as_str(),
                "Can't start a connection's thread: {error}"
            );
        }
    }
}

/// Closes each refused connection from `closing` once its other end has closed, or after
/// [`LINGER`].
///
/// It reads meanwhile, so that the connection closes without a reset. A reset could lose the
/// refusal.
fn close_all(closing: Receiver<TcpStream>) {
    for stream in closing {
        drain(&stream, LINGER);
    }
}

/// Reads and discards what `stream` sends until its other end closes or `within` passes.
///
/// The deadline covers all reads together. A client that trickles bytes can't extend it.
fn drain(mut stream: &TcpStream, within: Duration) {
    let mut buffer = [0; 1024];
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return;
        }
        match stream.read(&mut buffer) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Serves `stream` by its first line: a host's, a joiner's or a take's.
///
/// TLS and the first line share [`ANSWER`]. Closes `stream` as it ends, and `open` with it.
fn serve_connection(stream: TcpStream, open: Open) {
    let within = open.shared.times.answer;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a failed option only costs latency"
    )]
    let _ = stream.set_nodelay(true);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a socket that fails here is closed, and its next write fails too"
    )]
    let _ = stream.set_write_timeout(Some(within));
    let deadline = Instant::now() + within;
    let config = open
        .shared
        .server()
        .map(|server| Arc::clone(&server.config));
    let stream = match Control::accept(stream, config, deadline) {
        Ok(stream) => stream,
        Err(error) => {
            debug!(
                code = codes::RELAY_REFUSED.as_str(),
                "Closed a connection during TLS: {error}"
            );
            return;
        }
    };
    let line = match answer(&stream, deadline.saturating_duration_since(Instant::now())) {
        Ok(line) => line,
        Err(error) => {
            debug!(
                code = codes::RELAY_REFUSED.as_str(),
                "Closed a connection without a first line: {error}"
            );
            return;
        }
    };
    let Some(command) = line
        .strip_prefix(VERSION)
        .and_then(|rest| rest.strip_prefix(' '))
    else {
        if let Some(rest) = line.strip_prefix("gg-relay ") {
            let theirs = rest.split(' ').next().unwrap_or_default();
            refuse(
                &stream,
                &open.shared,
                &format!("it speaks gg-relay {theirs}, and the relay {VERSION}"),
            );
        } else {
            debug!(
                code = codes::RELAY_REFUSED.as_str(),
                "Closed a connection whose first line isn't one"
            );
        }
        return;
    };
    let command = command.split_once(' ');
    if matches!(command, Some(("join" | "take", _))) && stream.expect_close(deadline).is_err() {
        return;
    }
    match command {
        Some(("host", rest)) => {
            let (room, lease) = match rest.split_once(' ') {
                Some((room, lease)) => (room, Some(Lease::parse(lease))),
                None => (rest, None),
            };
            match (room.parse::<Room>(), lease) {
                (Err(why), _) => refuse(&stream, &open.shared, &why),
                (Ok(_), Some(None)) => {
                    refuse(&stream, &open.shared, "a lease is 64 hex digits");
                }
                (Ok(room), lease) => host(stream, &open, room, lease.flatten()),
            }
        }
        Some(("renew", rest)) => {
            if renew(&stream, &open, rest, deadline) {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a lost reply makes the host retry"
                )]
                let _ = stream.write_line("renewed").and_then(|()| stream.close());
            } else {
                refuse(&stream, &open.shared, "host certificate renewal refused");
            }
        }
        Some(("join", room)) => match room.parse() {
            Ok(room) => join(stream, open, room),
            Err(why) => refuse(&stream, &open.shared, &why),
        },
        Some(("take", ticket)) => match Ticket::parse(ticket) {
            Some(ticket) => take(stream, open, &ticket),
            None => refuse(&stream, &open.shared, "a ticket is 64 hex digits"),
        },
        _ => refuse(&stream, &open.shared, "its first line isn't one"),
    }
}

/// Sends `refused <why>` on `stream`, logs it, and returns once the client closes or after
/// [`ANSWER`] in all, whichever comes first.
///
/// It reads and discards what the client sends meanwhile. Closing with unread bytes would send a
/// reset, which could lose the refusal. Past [`REFUSAL_LOGS`] it logs at debug, not info.
fn refuse(stream: &Control, shared: &Shared, why: &str) {
    log_refusal(shared, why);
    if stream
        .write_line(&format!("refused {why}"))
        .and_then(|()| stream.close())
        .is_ok()
    {
        shutdown_quietly(&stream.socket, Shutdown::Write);
        drain(&stream.socket, shared.times.answer);
    }
}

fn log_refusal(shared: &Shared, why: &str) {
    match shared.refusal() {
        Some(unlogged) => info!(
            code = codes::RELAY_REFUSED.as_str(),
            unlogged, "Refused a connection: {why}"
        ),
        None => debug!(
            code = codes::RELAY_REFUSED.as_str(),
            "Refused a connection: {why}"
        ),
    }
}

/// Only the live host may renew. A lease can outlast several registrations.
/// The auxiliary connection proves possession of the new key without moving tickets.
fn renew(stream: &Control, open: &Open, rest: &str, deadline: Instant) -> bool {
    let Some((room, proof)) = rest.split_once(' ') else {
        return false;
    };
    let (Ok(room), Some(proof)) = (room.parse::<Room>(), RenewalProof::parse(proof)) else {
        return false;
    };
    if !open.may_host {
        return false;
    }
    let Some(chain) = stream.host_chain() else {
        return false;
    };
    let shared = &open.shared;
    let Some(server) = shared.server() else {
        return false;
    };
    let previous = {
        let state = shared.lock();
        let Some(Hosted {
            host: Host::Here {
                auth: Some(auth), ..
            },
            ..
        }) = state.rooms.get(&room)
        else {
            return false;
        };
        Arc::clone(auth)
    };
    // Check both chains under the current trust guard, outside the rooms lock. A
    // handshake may predate the latest trust reload. An expired host must reclaim.
    if stream.renewal_proof(&previous.binding).ok() != Some(proof)
        || !server.permits(Some(&previous.chain))
        || !server.permits(Some(&chain))
    {
        return false;
    }
    let mut state = shared.lock();
    if let Some(Hosted {
        host: Host::Here {
            auth: Some(auth), ..
        },
        ..
    }) = state.rooms.get_mut(&room)
        && Arc::ptr_eq(auth, &previous)
        && Instant::now() < deadline
    {
        *auth = Arc::new(Authorization {
            binding: previous.binding,
            chain,
        });
        return true;
    }
    false
}

/// Serves a host of `room`, given `lease`, and holds the room only for the first host.
///
/// - A room no one holds goes to the host, with a new lease.
/// - A room kept for a host that left goes to the host only for its lease, until [`Times::kept`]
///   after the other left.
/// - A room another host holds is refused.
///
/// A writing thread tells the host of joiners and says `k` each second. Drops the host once it's
/// silent for [`SILENT`], or at a line that isn't `k`. Keeps the room for the host's lease after
/// that, capped at [`Limits::per_address`] per address (by [`key`]) and [`Times::most_kept`] in
/// all: at either cap it evicts only that address's oldest kept room, and drops the leaving room
/// rather than evicting another address's unexpired lease.
fn host(stream: Control, open: &Open, room: Room, lease: Option<Lease>) {
    let shared = &open.shared;
    if !open.may_host {
        return refuse(&stream, shared, "this address may not host rooms");
    }
    let chain = stream.host_chain();
    // A reload either checks this registration or completes before we check its chain.
    let server = shared.server();
    if server
        .as_ref()
        .is_some_and(|tls| !tls.permits(chain.as_ref()))
    {
        drop(server);
        return refuse(
            &stream,
            shared,
            "hosting requires a trusted client certificate",
        );
    }
    let auth = if let Some(chain) = chain {
        let Ok(binding) = stream.binding() else {
            drop(server);
            return refuse(&stream, shared, "can't bind the host to its registration");
        };
        Some(Arc::new(Authorization { binding, chain }))
    } else {
        None
    };
    // Drawn before locking the rooms, and used only for a room no one holds.
    let new = match random() {
        Ok(bytes) => Lease(bytes),
        Err(error) => {
            drop(server);
            warn!(
                code = codes::RELAY_RANDOM.as_str(),
                "Can't make a room's lease: {error}"
            );
            return refuse(&stream, shared, "the relay has no random numbers");
        }
    };
    let (come, tickets) = mpsc::channel();
    let here = Host::Here {
        connection: open.number,
        address: open.address,
        auth,
        come,
    };
    let now = Instant::now();
    let most_kept = shared.times.most_kept;
    let claimed = {
        let mut state = shared.lock();
        // The handshake may have begun before the idle check closed admissions.
        if shared.stopping.load(Ordering::SeqCst) {
            return;
        }
        let mut took_kept = None;
        let result = match state.rooms.entry(room) {
            Entry::Vacant(free) => Ok(free
                .insert(Hosted {
                    lease: new,
                    host: here,
                })
                .lease),
            Entry::Occupied(mut held) => {
                let hosted = held.get_mut();
                let lapsed = hosted.lapsed(shared.times.kept, now);
                match hosted.host {
                    Host::Here { .. } => Err("another host holds the room".to_owned()),
                    Host::Left { address, .. } if lapsed || lease == Some(hosted.lease) => {
                        if lapsed {
                            hosted.lease = new;
                        }
                        hosted.host = here;
                        took_kept = Some(address);
                        Ok(hosted.lease)
                    }
                    Host::Left { .. } => Err(format!(
                        "the room's host left it, and the relay keeps it for that host's \
                         lease for {} s",
                        shared.times.kept.as_secs_f64()
                    )),
                }
            }
        };
        if let Some(left_address) = took_kept {
            state.unkeep(left_address);
            state.trim_left();
        }
        if result.is_ok() {
            // Even a session held entirely between two idle checks starts a new interval.
            state.idle_since = None;
        }
        result
    };
    drop(server);
    let lease = match claimed {
        Ok(lease) => lease,
        Err(why) => return refuse(&stream, shared, &why),
    };
    let reply = stream.try_clone().and_then(|writer| {
        writer.write_line(&format!("hosting {lease}"))?;
        Ok(writer)
    });
    let unissued = reply.is_err() && lease == new;
    let writer = reply.and_then(|writer| {
        thread::Builder::new()
            .name("gg-relay-host".to_owned())
            .spawn(move || write_tickets(writer, &tickets))
    });
    if writer.is_ok() {
        debug!(room = room.short(), "A host registered");
        let mut partial = Vec::new();
        let mut lines = Bucket::full(HOST_LINES, Instant::now());
        while let Ok(Some(line)) = read_line(&stream, &mut partial, Instant::now() + SILENT) {
            if line != "k" {
                break;
            }
            // Bound a host's lines, including the socket and TLS work to read them.
            thread::sleep(lines.owe(HOST_LINES, 1, Instant::now()));
        }
    }
    // Leaving `Here` drops its `come`, which ends the writing thread. A host that never had its
    // lease can't take the room back, so its room isn't kept.
    let mut state = shared.lock();
    if let Some(Hosted {
        host: Host::Here {
            connection, auth, ..
        },
        ..
    }) = state.rooms.get(&room)
        && *connection == open.number
    {
        // An authenticated host that leaves must not retain tickets past a later revocation.
        if auth.is_some() {
            state
                .waiting
                .retain(|_, waiting| waiting.registration != open.number);
        }
        if writer.is_ok() {
            state.keep_left(
                room,
                open.address,
                Instant::now(),
                shared.times.kept,
                shared.limits.per_address,
                most_kept,
            );
        } else {
            state.rooms.remove(&room);
        }
    } else if unissued
        && let Some(Hosted {
            lease: held,
            host: Host::Left { address, .. },
        }) = state.rooms.get(&room)
        && *held == new
    {
        // A reload withdrew this registration before the reply. Nobody got its new lease.
        let address = *address;
        state.rooms.remove(&room);
        state.unkeep(address);
        state.trim_left();
    }
    drop(state);
    shutdown_quietly(&stream.socket, Shutdown::Both);
}

/// Writes each ticket from `tickets` to a host's `stream`, and `k` after [`KEEP`] without one,
/// until the host is gone or a write fails.
fn write_tickets(stream: Control, tickets: &Receiver<Ticket>) {
    loop {
        let written = match tickets.recv_timeout(KEEP) {
            Ok(ticket) => stream.write_line(&format!("come {ticket}")),
            Err(RecvTimeoutError::Timeout) => stream.write_line("k"),
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if written.is_err() {
            shutdown_quietly(&stream.socket, Shutdown::Both);
            return;
        }
    }
}

/// Serves a joiner of `room`.
///
/// - If no host holds the room, kept for one or not, answers `none`.
/// - Otherwise, tells the host and waits [`TAKE`] for its take. Refuses the joiner after that.
/// - Once taken, copies what the joiner sends.
fn join(stream: Control, open: Open, room: Room) {
    let ticket = match random().map(Ticket) {
        Ok(ticket) => ticket,
        Err(error) => {
            warn!(
                code = codes::RELAY_RANDOM.as_str(),
                "Can't make a joiner's ticket: {error}"
            );
            return refuse(&stream, &open.shared, "the relay has no random numbers");
        }
    };
    let Ok(joiner) = stream.try_clone() else {
        return;
    };
    let (paired, pairing) = mpsc::channel();
    let told = {
        let mut state = open.shared.lock();
        if let Some(Hosted {
            host: Host::Here {
                come, connection, ..
            },
            ..
        }) = state.rooms.get(&room)
            && come.send(ticket).is_ok()
        {
            let registration = *connection;
            state.waiting.insert(
                ticket,
                Waiting {
                    room,
                    registration,
                    joiner,
                    paired,
                },
            );
            true
        } else {
            false
        }
    };
    if !told {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the joiner may have left, and the connection closes next"
        )]
        let _ = stream.write_line("none").and_then(|()| stream.close());
        shutdown_quietly(&stream.socket, Shutdown::Write);
        return;
    }
    let pair = match pairing.recv_timeout(open.shared.times.take) {
        Ok(pair) => pair,
        Err(_) => {
            // The thread that takes the joiner may have just done so. Whichever thread takes it
            // from `waiting` has it.
            let gone = open.shared.lock().waiting.remove(&ticket).is_some();
            if gone {
                let secs = open.shared.times.take.as_secs_f64();
                return refuse(
                    &stream,
                    &open.shared,
                    &format!("its host didn't take it within {secs} s"),
                );
            }
            match pairing.recv() {
                Ok(pair) => pair,
                Err(_) => return,
            }
        }
    };
    let (number, to) = pair;
    copy(stream.into_socket(), to, &open, number, 0);
}

/// Serves a host's take of the joiner that `ticket` names.
///
/// Pairs them, tells each end its token, and copies the host's bytes to the joiner. The joiner's
/// thread copies the other way.
fn take(stream: Control, open: Open, ticket: &Ticket) {
    let tokens = match random().and_then(|joiner| Ok([Token(joiner), Token(random()?)])) {
        Ok(tokens) => tokens,
        Err(error) => {
            warn!(
                code = codes::RELAY_RANDOM.as_str(),
                "Can't make a pair's tokens: {error}"
            );
            return refuse(&stream, &open.shared, "the relay has no random numbers");
        }
    };
    let Ok(host) = stream.socket.try_clone() else {
        return;
    };
    let (waiting, number) = {
        let mut state = open.shared.lock();
        let Some(waiting) = state.waiting.remove(ticket) else {
            drop(state);
            return refuse(&stream, &open.shared, "no joiner waits with its ticket");
        };
        let number = state.number();
        let Limits {
            datagrams,
            datagram_bytes,
            ..
        } = open.shared.limits;
        let now = Instant::now();
        state.pairs.insert(
            number,
            Pair {
                room: waiting.room,
                tokens,
                bound: [None; 2],
                proven: [now; 2],
                bytes: [0; 2],
                held: [Duration::ZERO; 2],
                datagrams: [0; 2],
                dropped: [0; 2],
                counted: [(); 2].map(|()| Bucket::full(datagrams, now)),
                weighed: [(); 2].map(|()| Bucket::full(datagram_bytes, now)),
                binds: [(); 2].map(|()| Bucket::full(BINDS, now)),
                limited: [false; 2],
                ends: 2,
                made: now,
            },
        );
        for (side, token) in tokens.into_iter().enumerate() {
            state.tokens.insert(token, (number, side));
        }
        (waiting, number)
    };
    let Waiting {
        room,
        joiner,
        paired,
        ..
    } = waiting;
    info!(
        code = codes::RELAY_PAIRED.as_str(),
        room = room.short(),
        pair = number,
        "Paired a host and a joiner"
    );
    // Both ends are told before either end's bytes go across.
    let deadline = Instant::now() + open.shared.times.answer;
    let told = joiner
        .write_line(&format!("paired {}", tokens[0]))
        .and_then(|()| joiner.close())
        .and_then(|()| stream.write_line(&format!("paired {}", tokens[1])))
        .and_then(|()| stream.close())
        .and_then(|()| joiner.ready(deadline))
        .and_then(|()| stream.ready(deadline));
    if told.is_err() {
        shutdown_quietly(&joiner.socket, Shutdown::Both);
        shutdown_quietly(&stream.socket, Shutdown::Both);
    }
    // The joiner's thread copies the joiner's way, and counts the joiner's end.
    if paired.send((number, host)).is_err() {
        end(&open.shared, number, 0, 0, Duration::ZERO);
    }
    copy(stream.into_socket(), joiner.into_socket(), &open, number, 1);
}

/// Copies `from`, end `side` of pair `number`, to the other end, `to`, then counts the end done.
///
/// - At `from`'s end, it shuts `to`'s sending side.
/// - Past [`IDLE`], or at a failed read or write, it shuts both connections.
/// - Past the stream's rate, it stops reading, so that TCP holds the sender back as its buffers
///   fill.
fn copy(mut from: TcpStream, mut to: TcpStream, open: &Open, number: u64, side: usize) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a socket that fails here is closed, and its next read fails too"
    )]
    let _ = from.set_read_timeout(Some(IDLE));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a socket that fails here is closed, and its next write fails too"
    )]
    let _ = to.set_write_timeout(Some(IDLE));
    let rate = open.shared.limits.stream;
    let mut bucket = Bucket::full(rate, Instant::now());
    let mut held = Duration::ZERO;
    let mut buffer = [0; 16 << 10];
    let mut bytes = 0;
    let ended = loop {
        match from.read(&mut buffer) {
            Ok(0) => {
                // Passes on the end shutting its sending side. The other end reads all that came,
                // then the end, and closes without a reset.
                shutdown_quietly(&to, Shutdown::Write);
                break Ok(());
            }
            Ok(read) => {
                let wait = bucket.owe(rate, read as u64, Instant::now());
                if !wait.is_zero() {
                    if held.is_zero() {
                        info!(
                            code = codes::RELAY_LIMITED.as_str(),
                            pair = number,
                            end = ENDS[side],
                            limit = "stream",
                            "Holding back the {} of pair {number}'s stream, past its rate",
                            ENDS[side]
                        );
                    }
                    thread::sleep(wait);
                    held += wait;
                }
                if let Err(error) = to.write_all(&buffer[..read]) {
                    break Err(error);
                }
                bytes += read as u64;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => break Err(error),
        }
    };
    if ended.is_err() {
        shutdown_quietly(&from, Shutdown::Both);
        shutdown_quietly(&to, Shutdown::Both);
    }
    end(&open.shared, number, side, bytes, held);
}

/// Counts end `side` of pair `number` done. The end copied `bytes` and was held back for `held`.
///
/// Once both ends are done, the pair, its tokens and its bound sockets go, and the pair's end is
/// logged.
fn end(shared: &Shared, number: u64, side: usize, bytes: u64, held: Duration) {
    let mut state = shared.lock();
    let Some(pair) = state.pairs.get_mut(&number) else {
        return;
    };
    pair.bytes[side] = bytes;
    pair.held[side] = held;
    pair.ends -= 1;
    if pair.ends > 0 {
        return;
    }
    let pair = state.pairs.remove(&number).expect("the pair, just found");
    for token in &pair.tokens {
        state.tokens.remove(token);
    }
    for at in pair.bound.iter().flatten() {
        if state.bound.get(at).is_some_and(|&(of, _)| of == number) {
            state.bound.remove(at);
        }
    }
    drop(state);
    info!(
        code = codes::RELAY_ENDED.as_str(),
        room = pair.room.short(),
        pair = number,
        joiner_bytes = pair.bytes[0],
        host_bytes = pair.bytes[1],
        joiner_datagrams = pair.datagrams[0],
        host_datagrams = pair.datagrams[1],
        joiner_dropped = pair.dropped[0],
        host_dropped = pair.dropped[1],
        joiner_held_secs = pair.held[0].as_secs_f64(),
        host_held_secs = pair.held[1].as_secs_f64(),
        secs = pair.made.elapsed().as_secs_f64(),
        "A pair ended: the joiner sent {} bytes and {} datagrams, the host {} and {}",
        pair.bytes[0],
        pair.datagrams[0],
        pair.bytes[1],
        pair.datagrams[1],
    );
}

/// End only registrations that lost authorization. Keep each lease as for a disconnect.
/// A ticket becomes a pair under the same lock, so no cancelled ticket can later be taken.
fn withdraw(shared: &Shared, server: &Server) -> (usize, Vec<HostChain>) {
    // Do the certificate work outside the lock that also serves streams and datagrams.
    let mut hosts: Vec<_> = shared
        .lock()
        .rooms
        .iter()
        .filter_map(|(&room, hosted)| match &hosted.host {
            Host::Here {
                connection,
                address,
                auth,
                ..
            } => Some((room, *connection, *address, auth.clone())),
            Host::Left { .. } => None,
        })
        .collect();
    // Report even an expiring host that this check withdraws. Keep the chains until
    // after publication so logging and parsing cannot delay authorization changes.
    let mut chains = Vec::with_capacity(hosts.len());
    hosts.retain(|(_, _, _, auth)| {
        let chain = auth.as_ref().map(|auth| &auth.chain);
        chains.extend(chain.cloned());
        !server.permits(chain)
    });
    if hosts.is_empty() {
        return (0, chains);
    }

    // Use connection order when several leases compete for the same address's last slots.
    hosts.sort_unstable_by_key(|&(_, connection, ..)| connection);
    let mut state = shared.lock();
    let now = Instant::now();
    let mut sockets = Vec::new();
    let mut withdrawn = HashSet::new();
    for (room, id, address, checked) in hosts {
        // An expiry sweep shares the trust read lock with renewals. Never withdraw
        // a chain installed after the snapshot, even on the very same connection.
        if let Some(Hosted {
            host: Host::Here {
                connection, auth, ..
            },
            ..
        }) = state.rooms.get(&room)
            && *connection == id
            && match (&checked, auth) {
                (Some(old), Some(current)) => Arc::ptr_eq(old, current),
                (None, None) => true,
                _ => false,
            }
        {
            withdrawn.insert(id);
            if let Some(socket) = state.open.get(&id) {
                sockets.push(Arc::clone(socket));
            }
            state.keep_left(
                room,
                address,
                now,
                shared.times.kept,
                shared.limits.per_address,
                shared.times.most_kept,
            );
        }
    }
    state
        .waiting
        .retain(|_, waiting| !withdrawn.contains(&waiting.registration));
    drop(state);
    for socket in sockets {
        shutdown_quietly(&socket, Shutdown::Both);
    }
    (withdrawn.len(), chains)
}

/// Only this thread publishes updates. Read and validate both sets under a shared lock.
/// A rejected identity must never delay a revocation, or a rejected CRL prevent renewal.
fn refresh(shared: &Shared, tls: &RwLock<Server>, monitor: &mut Monitor, check_expiry: bool) {
    let current = tls.read().unwrap_or_else(PoisonError::into_inner);
    let (mut next, recovered) = match current.replacement() {
        Ok(server) => (server, monitor.accepted()),
        Err(error) => {
            monitor.rejected(&error);
            (None, false)
        }
    };
    let trust_changed = next.is_some();
    let rotation = match next.as_ref().unwrap_or(&current).rotation() {
        Ok(Some(server)) => {
            next = Some(server);
            Ok(true)
        }
        Ok(None) => Ok(false),
        Err(error) => Err(error),
    };
    let rotated = matches!(rotation, Ok(true));

    // A connection keeps the configuration it took at accept. Change both inputs together
    // and withdraw affected registrations before releasing the lock to new hosts.
    let mut withdrawn = None;
    let current = if let Some(server) = next {
        drop(current);
        let mut current = tls.write().unwrap_or_else(PoisonError::into_inner);
        if trust_changed {
            withdrawn = Some(withdraw(shared, &server));
        }
        *current = server;
        std::sync::RwLockWriteGuard::downgrade(current)
    } else {
        current
    };
    monitor.rotation(&current, rotation);
    if let Some((closed, chains)) = withdrawn {
        info!(
            code = codes::RELAY_TRUST.as_str(),
            closed, "Reloaded host trust"
        );
        monitor.check(&current, &chains);
        return;
    }
    if recovered {
        info!(
            code = codes::RELAY_TRUST.as_str(),
            "Host trust files match active trust again"
        );
    }
    if check_expiry || recovered || rotated {
        let (closed, chains) = if current.requires_certificate() {
            withdraw(shared, &current)
        } else {
            (0, Vec::new())
        };
        if closed > 0 {
            info!(
                code = codes::RELAY_TRUST.as_str(),
                closed, "Closed expired host registrations"
            );
        }
        monitor.check(&current, &chains);
    }
}

/// Frees rooms kept past [`Times::kept`] and full address buckets every [`WAKE`].
fn free(shared: &Shared) {
    let mut monitor = Monitor::default();
    if let Some(server) = shared.server() {
        monitor.check(&server, &[]);
    }
    let mut polled = Instant::now();
    let mut checked = polled;
    while !shared.stopping.load(Ordering::SeqCst) {
        thread::sleep(WAKE);
        if let Some(tls) = &shared.tls
            && polled.elapsed() >= Duration::from_secs(1)
        {
            polled = Instant::now();
            let check_expiry = checked.elapsed() >= Duration::from_secs(30);
            if check_expiry {
                checked = polled;
            }
            refresh(shared, tls, &mut monitor, check_expiry);
        }
        let mut state = shared.lock();
        let now = Instant::now();
        state.free_lapsed(shared.times.kept, now);
        state.free_starts(shared.limits.starts_per_address, now);
    }
}

/// Takes datagrams until the relay stops.
///
/// A bind is answered as [`bind`] says. Any other datagram from a bound socket goes to the other
/// end's socket, within the sending end's rates, while that socket's proof holds.
///
/// It reads `udp` with no timeout, because on Windows a datagram that comes as a read times out can
/// be lost: with 1 ms timeouts, 9 of 20,000 on the loopback. [`Relay::stop`] wakes it with a
/// datagram. It sends from the socket of `datagrams` that has the receiver's family.
fn forward(udp: &UdpSocket, datagrams: &Datagrams, shared: &Shared) {
    let mut buffer = [0; MAX_DATAGRAM + 1];
    while !shared.stopping.load(Ordering::SeqCst) {
        let (size, from) = match udp.recv_from(&mut buffer) {
            Ok((size, from)) => (size, canonical(from)),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            // Windows' answer to a datagram sent where nothing listens, such as to an end that's
            // gone.
            Err(error) if error.kind() == ErrorKind::ConnectionReset => continue,
            Err(error) => {
                warn!(
                    code = codes::RELAY_DATAGRAMS.as_str(),
                    "Can't read a datagram: {error}"
                );
                thread::sleep(WAKE);
                continue;
            }
        };
        if size > MAX_DATAGRAM {
            continue;
        }
        let datagram = &buffer[..size];
        if datagram.starts_with(DATAGRAM) {
            let answer = read_bind(datagram).and_then(|(token, proof)| {
                bind(shared, &token, proof.as_ref(), from, Instant::now())
            });
            let answer = match answer {
                Some(Bound::Prove(proof)) => [PROVE, proof.to_string().as_bytes()].concat(),
                Some(Bound::Bound) => [BOUND, from.to_string().as_bytes()].concat(),
                None => continue,
            };
            // A bind has at least 78 bytes: `prove` has 47, and `bound` 62 at most.
            debug_assert!(answer.len() < size, "{answer:?}");
            // The run binds again, as for an answer lost on the way. Debug, because anyone may send
            // binds as fast as they like.
            if let Err(error) = datagrams.send_to(&answer, from) {
                debug!(
                    code = codes::RELAY_DATAGRAMS.as_str(),
                    "Can't send a bind's answer: {error}"
                );
            }
            continue;
        }
        let now = Instant::now();
        let lapse = shared.times.proof;
        let (to, limited) = {
            let mut state = shared.lock();
            let State { bound, pairs, .. } = &mut *state;
            let at = bound
                .get(&from)
                .and_then(|&(number, side)| Some((number, side, pairs.get_mut(&number)?)));
            match at {
                None => (None, None),
                Some((number, side, pair)) => {
                    let other = 1 - side;
                    let sender_proven = now.saturating_duration_since(pair.proven[side]) < lapse;
                    let other_proven = now.saturating_duration_since(pair.proven[other]) < lapse;
                    if !sender_proven {
                        (None, None)
                    } else {
                        match pair.datagram(side, size, &shared.limits, now) {
                            Ok(()) => (pair.bound[other].filter(|_| other_proven), None),
                            Err(limit) => {
                                let first = !std::mem::replace(&mut pair.limited[side], true);
                                (None, first.then_some((number, side, limit)))
                            }
                        }
                    }
                }
            }
        };
        if let Some((number, side, limit)) = limited {
            info!(
                code = codes::RELAY_LIMITED.as_str(),
                pair = number,
                end = ENDS[side],
                limit,
                "Dropping the {}'s datagrams of pair {number} past its rate of {limit}",
                ENDS[side]
            );
        }
        if let Some(to) = to
            && datagrams.send_to(datagram, to).is_ok()
        {
            shared.forwarded.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The token and the proof, if any, of a bind `datagram`. `None` if it isn't a bind.
fn read_bind(datagram: &[u8]) -> Option<(Token, Option<Proof>)> {
    let rest = std::str::from_utf8(datagram.strip_prefix(BIND)?).ok()?;
    let (token, proof) = match rest.split_once(' ') {
        Some((token, proof)) => (token, Some(Proof::parse(proof)?)),
        None => (rest, None),
    };
    Some((Token::parse(token)?, proof))
}

/// The relay's answer to a bind: a proof for the address, or that it's bound.
enum Bound {
    Prove(Proof),
    Bound,
}

/// Takes a bind from `from` at `now` for the pair's end that `token` names, echoing `proof`.
///
/// - Returns `None`, to answer nothing, if the token names no end or the end is past [`BINDS`].
/// - Returns [`Bound::Bound`] if `from` is the end's address, proved less than half
///   [`Times::proof`] before.
/// - Binds `from` to the end, replacing any address bound before, if `proof` is the proof for
///   `from` made in this period or the last ([`Shared::proof`]). Returns [`Bound::Bound`].
/// - Otherwise returns [`Bound::Prove`], with this period's proof for `from`.
///
/// So the relay binds only an address that received a proof, and sends an address that it hasn't
/// bound only a proof. An address bound to another end before is that end's no longer.
fn bind(
    shared: &Shared,
    token: &Token,
    proof: Option<&Proof>,
    from: SocketAddr,
    now: Instant,
) -> Option<Bound> {
    {
        let mut state = shared.lock();
        let &(number, side) = state.tokens.get(token)?;
        let pair = state.pairs.get_mut(&number)?;
        if !pair.binds[side].holds(BINDS, 1, now) {
            return None;
        }
        pair.binds[side].spend(1);
        let proven = now.saturating_duration_since(pair.proven[side]);
        if pair.bound[side] == Some(from) && proven < shared.times.proof / 2 {
            return Some(Bound::Bound);
        }
    }
    // Hashed outside the lock: only an end's binds within `BINDS` come this far.
    let period = shared.period(now);
    let made = shared.proof(period, token, from);
    let proved = proof.is_some_and(|proof| {
        *proof == made
            || period
                .checked_sub(1)
                .is_some_and(|last| *proof == shared.proof(last, token, from))
    });
    if !proved {
        return Some(Bound::Prove(made));
    }
    let mut state = shared.lock();
    let &(number, side) = state.tokens.get(token)?;
    let State { pairs, bound, .. } = &mut *state;
    let pair = pairs.get_mut(&number)?;
    pair.proven[side] = now;
    let before = pair.bound[side].replace(from);
    if let Some(before) = before.filter(|&before| before != from)
        && bound.get(&before) == Some(&(number, side))
    {
        bound.remove(&before);
    }
    if let Some((other, other_side)) = bound.insert(from, (number, side))
        && (other, other_side) != (number, side)
        && let Some(pair) = pairs.get_mut(&other)
        && pair.bound[other_side] == Some(from)
    {
        pair.bound[other_side] = None;
    }
    Some(Bound::Bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_starts_spend_both_rates_or_neither_and_refill_over_time() {
        let mut state = State::default();
        let limits = Limits {
            starts: Rate {
                per_second: 1,
                burst: 3,
            },
            starts_per_address: Rate {
                per_second: 1,
                burst: 2,
            },
            ..Limits::default()
        };
        let now = Instant::now();
        let a = key("2001:db8::1".parse().expect("IPv6"));
        let same = key("2001:db8::2".parse().expect("IPv6"));
        let b = key("203.0.113.2".parse().expect("IPv4"));
        let c = key("203.0.113.3".parse().expect("IPv4"));
        assert_eq!(state.start(a, &limits, now), Ok(()));
        assert_eq!(state.start(same, &limits, now), Ok(()));
        assert_eq!(
            state.start(a, &limits, now),
            Err("too many new connections from one address")
        );
        assert_eq!(state.start(b, &limits, now), Ok(()));
        assert_eq!(
            state.start(c, &limits, now),
            Err("too many new connections")
        );
        assert!(!state.starts_per_address.contains_key(&c));

        let later = now + Duration::from_secs(1);
        state.free_starts(limits.starts_per_address, later);
        assert_eq!(state.starts_per_address.len(), 1);
        assert!(state.starts_per_address.contains_key(&a));
        assert_eq!(state.start(a, &limits, later), Ok(()));
        assert_eq!(
            state.start(b, &limits, later),
            Err("too many new connections")
        );
        state.free_starts(limits.starts_per_address, later + Duration::from_secs(2));
        assert!(state.starts_per_address.is_empty());
    }

    #[test]
    fn new_addresses_never_evict_a_spent_connection_bucket() {
        let mut state = State::default();
        let limits = Limits {
            starts: crate::starts(MOST_START_ADDRESSES),
            ..Limits::default()
        };
        let now = Instant::now();
        for i in 0..MOST_START_ADDRESSES {
            assert_eq!(
                state.start(Ipv4Addr::from(i as u32).into(), &limits, now),
                Ok(())
            );
        }
        let new = IpAddr::V4(Ipv4Addr::LOCALHOST);
        assert_eq!(
            state.start(new, &limits, now),
            Err("too many new addresses")
        );
        assert_eq!(state.start(Ipv4Addr::from(1).into(), &limits, now), Ok(()));
        let later = now + Duration::from_secs(1);
        state.free_starts(limits.starts_per_address, later);
        assert_eq!(state.start(new, &limits, later), Ok(()));
    }

    /// Each end of a pair answers UDP binds up to [`BINDS`], dropping floods before computing
    /// HMACs or sending replies while leaving the other end unaffected.
    #[test]
    fn udp_bind_is_rate_limited_per_end() {
        let now = Instant::now();
        let shared = Shared {
            state: Mutex::new(State::default()),
            limits: Limits::default(),
            host_ips: HashSet::new(),
            tls: None,
            times: Times::default(),
            secret: [0x5a; 32],
            started: now,
            forwarded: AtomicU64::new(0),
            stopping: AtomicBool::new(false),
            refusals: Mutex::new(Refusals::new(now)),
        };
        let tokens = [Token([1; 32]), Token([2; 32])];
        {
            let mut state = shared.lock();
            state.pairs.insert(
                1,
                Pair {
                    room: Room([0; 16]),
                    tokens,
                    bound: [None; 2],
                    proven: [now; 2],
                    bytes: [0; 2],
                    held: [Duration::ZERO; 2],
                    datagrams: [0; 2],
                    dropped: [0; 2],
                    counted: [(); 2].map(|()| Bucket::full(shared.limits.datagrams, now)),
                    weighed: [(); 2].map(|()| Bucket::full(shared.limits.datagram_bytes, now)),
                    binds: [(); 2].map(|()| Bucket::full(BINDS, now)),
                    limited: [false; 2],
                    ends: 2,
                    made: now,
                },
            );
            state.tokens.insert(tokens[0], (1, 0));
            state.tokens.insert(tokens[1], (1, 1));
        }
        let from: SocketAddr = "203.0.113.10:5000".parse().expect("an address");
        // First bind gets a proof; second echoes it to bind; remaining burst still answers.
        let Some(Bound::Prove(first_proof)) = bind(&shared, &tokens[0], None, from, now) else {
            panic!("expected proof on first bind");
        };
        assert!(matches!(
            bind(&shared, &tokens[0], Some(&first_proof), from, now),
            Some(Bound::Bound)
        ));
        for _ in 2..BINDS.burst {
            assert!(matches!(
                bind(&shared, &tokens[0], None, from, now),
                Some(Bound::Bound)
            ));
        }
        // Past the burst, binds for that end are dropped even when already bound or from a new IP.
        let spoofed: SocketAddr = "198.51.100.7:6000".parse().expect("an address");
        assert!(bind(&shared, &tokens[0], None, from, now).is_none());
        assert!(bind(&shared, &tokens[0], None, spoofed, now).is_none());
        // The other end of the pair has its own bucket.
        assert!(matches!(
            bind(&shared, &tokens[1], None, from, now),
            Some(Bound::Prove(_))
        ));
        // After one second, `BINDS.per_second` more binds pass, then drop again.
        let later = now + Duration::from_secs(1);
        for _ in 0..BINDS.per_second {
            assert!(matches!(
                bind(&shared, &tokens[0], None, spoofed, later),
                Some(Bound::Prove(_))
            ));
        }
        assert!(bind(&shared, &tokens[0], None, spoofed, later).is_none());
    }

    /// Kept rooms are capped per source address, and one address can never evict another
    /// address's unexpired lease.
    #[test]
    fn kept_rooms_cap_per_address_and_never_evict_other_addresses() {
        let mut state = State::default();
        let start = Instant::now();
        let kept_for = Duration::from_secs(30);
        let ip_a: IpAddr = "203.0.113.1".parse().expect("ip a");
        let ip_b: IpAddr = "203.0.113.2".parse().expect("ip b");
        let insert_here = |state: &mut State, room: Room, connection: u64| {
            let (come, _) = mpsc::channel();
            state.rooms.insert(
                room,
                Hosted {
                    lease: Lease([connection as u8; 32]),
                    host: Host::Here {
                        connection,
                        address: ip_a,
                        auth: None,
                        come,
                    },
                },
            );
        };
        let (ra1, ra2, ra3) = (Room([1; 16]), Room([2; 16]), Room([3; 16]));
        let (rb1, rb2) = (Room([11; 16]), Room([12; 16]));

        // Per-address cap of 2 evicts only that address's oldest kept room.
        insert_here(&mut state, ra1, 1);
        state.keep_left(ra1, ip_a, start, kept_for, 2, 4);
        insert_here(&mut state, ra2, 2);
        state.keep_left(ra2, ip_a, start + Duration::from_millis(1), kept_for, 2, 4);
        insert_here(&mut state, ra3, 3);
        state.keep_left(ra3, ip_a, start + Duration::from_millis(2), kept_for, 2, 4);
        assert!(!state.rooms.contains_key(&ra1), "ip_a's oldest evicted");
        assert!(state.rooms.contains_key(&ra2));
        assert!(state.rooms.contains_key(&ra3));
        assert_eq!(state.kept, 2);
        assert_eq!(state.kept_by_address.get(&ip_a).map(|k| k.count), Some(2));

        // At global `most_kept = 2` held entirely by `ip_a`, `ip_b` cannot evict `ip_a`'s leases.
        insert_here(&mut state, rb1, 4);
        state.keep_left(rb1, ip_b, start + Duration::from_millis(3), kept_for, 2, 2);
        assert!(!state.rooms.contains_key(&rb1), "refused, not kept");
        assert!(state.rooms.contains_key(&ra2), "ip_a's lease untouched");
        assert!(state.rooms.contains_key(&ra3), "ip_a's lease untouched");
        assert_eq!(state.kept, 2);
        assert!(!state.kept_by_address.contains_key(&ip_b));

        // Once `ra2` lapses, `ip_b` can keep a room while unexpired `ra3` stays intact.
        let after_ra2 = start + kept_for + Duration::from_millis(1);
        insert_here(&mut state, rb2, 5);
        state.keep_left(rb2, ip_b, after_ra2, kept_for, 2, 2);
        assert!(!state.rooms.contains_key(&ra2), "ra2 lapsed");
        assert!(state.rooms.contains_key(&ra3), "ra3 still unexpired");
        assert!(state.rooms.contains_key(&rb2), "rb2 kept");
        assert_eq!(state.kept, 2);

        // Once all lapse, no per-address accounting remains.
        state.free_lapsed(kept_for, after_ra2 + kept_for);
        assert_eq!(state.kept, 0);
        assert!(state.rooms.is_empty());
        assert!(state.kept_by_address.is_empty());
    }

    /// Calling `Relay::stop` immediately after `serve` completes without deadlocking accept.
    #[test]
    fn rapid_stop_completes_without_deadlocking() {
        let handles: Vec<_> = (0..16)
            .map(|_| {
                thread::spawn(|| {
                    let relay = serve("127.0.0.1:0", Limits::default()).expect("a relay");
                    relay.stop();
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("stopped cleanly");
        }
    }

    /// Repeated accept errors log at most once per [`ACCEPT_WARN_INTERVAL`], count suppressed
    /// errors, and reset cleanly after a successful accept.
    #[test]
    fn accept_warnings_throttle_and_reset_on_accept() {
        let start = Instant::now();
        let mut warnings = AcceptWarnings::default();

        // First error logs immediately with zero suppressed.
        assert_eq!(warnings.log(start), Some(0));

        // Errors within the interval are suppressed and counted.
        assert_eq!(warnings.log(start), None);
        assert_eq!(warnings.log(start + Duration::from_millis(100)), None);
        assert_eq!(
            warnings.log(start + ACCEPT_WARN_INTERVAL - Duration::from_millis(1)),
            None
        );

        // Once the interval elapses, the next error logs with the suppressed count and resets it.
        let next_window = start + ACCEPT_WARN_INTERVAL;
        assert_eq!(warnings.log(next_window), Some(3));
        assert_eq!(warnings.log(next_window + Duration::from_millis(100)), None);
        assert_eq!(warnings.log(next_window + ACCEPT_WARN_INTERVAL), Some(1));

        // Suppress one error, then simulate a successful accept resetting the throttle state.
        let after_second = next_window + ACCEPT_WARN_INTERVAL;
        assert_eq!(warnings.log(after_second + Duration::from_millis(50)), None);
        warnings.reset();

        // After a reset, a new error logs immediately with a fresh suppressed count of 0.
        let post_reset = after_second + Duration::from_millis(100);
        assert_eq!(warnings.log(post_reset), Some(0));
        assert_eq!(warnings.log(post_reset + Duration::from_millis(100)), None);
        assert_eq!(warnings.log(post_reset + ACCEPT_WARN_INTERVAL), Some(1));
    }
}
