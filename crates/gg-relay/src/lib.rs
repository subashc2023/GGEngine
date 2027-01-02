//! The relay that a session's runs meet through when routers keep them apart.
//!
//! This crate holds both ends of the relay's protocol, and the relay itself ([`serve`], [`run`]).
//! See [Networking](../../../ARCHITECTURE.md#networking).
//!
//! A relay pairs a host with each joiner that comes for its [`Room`]. It carries each pair's bytes
//! and datagrams both ways. It reads none of them, because the runs seal them under keys of their
//! own.
//!
//! Use [`Endpoint`] for a game's configured relay. `tls://host:port` requires TLS 1.3 and
//! a certificate for that host. The relay takes a PEM chain and private key
//! (`--tls-cert`, `--tls-key`). It takes no plain registrations in this mode. Bare `host:port`
//! and [`serve`] keep the original plain protocol. The relay reloads both TLS files together.
//! New connections use the new certificate. Registrations and established pairs stay connected.
//!
//! TLS negotiates ALPN `gg-relay/2` except for [`Endpoint::host_with_identity`], which requires
//! `gg-relay/2-host`. Only a relay with `--host-ca` accepts that protocol. It requires both that
//! protocol and a client certificate from a listed authority for every `host`, even with a lease.
//! A `join` or `take` needs no client certificate. A `renew` uses a fresh `gg-relay/2-host`
//! connection to the registration's address with the replacement client certificate.
//!
//! The relay reloads `--host-ca` and `--host-crl` automatically and rechecks registered hosts.
//! With `--host-crl`, supply one current, signed and numbered certificate revocation list per
//! issuer in each host's chain. The relay remembers each issuer's latest list across reloads.
//! `--host-crl-state` keeps that history across restarts. Established pairs stay connected.
//! See the [service guide](../../../apps/relay/gg-relay.service) for certificate warnings,
//! CRL deadlines, rollback alerts and saved history checks.
//!
//! The protocol's lines each end in `\n` and hold at most [`MAX_LINE`] bytes:
//!
//! ```text
//! gg-relay 2 host <room> [<lease>]
//!                             a host or server registers its room (32 hex digits), with the lease
//!                               the relay gave it for the room, if any; answered `hosting <lease>`
//!                               (64 hex digits), or `refused <why>`, as for a room held or kept,
//!                               or a relay full
//! gg-relay 2 renew <room> <proof>
//!                             update a live registration's client chain, answered `renewed`
//!                               or `refused <why>` on the new connection
//! come <ticket>               relay to host: a joiner came for its room (64 hex digits)
//! k                           host and relay, each second: still there
//! gg-relay 2 take <ticket>    a host's new connection, for the ticket's joiner
//! gg-relay 2 join <room>      a joiner or client; answered `none` while no host holds the room,
//!                               or `refused <why>`
//! paired <token>              relay to each end once the host takes the pair: the other end's
//!                               bytes follow; the token (64 hex digits) binds this end's socket
//! ```
//!
//! Renewal uses two 32-byte TLS 1.3 exports (RFC 8446 §7.5). On the registration, export
//! `EXPORTER-gg-relay-registration` with empty context. Use those bytes as the context for
//! `EXPORTER-gg-relay-renewal` on the new connection. Only the second result goes on the wire,
//! as 64 hex digits. Both chains must still be trusted. The lease and tickets stay in place.
//!
//! Over TLS, the host's registration stays in TLS for its lifetime. A joiner or a host taking a
//! ticket sends TLS `close_notify` after its request. The relay reads it before pairing, then
//! sends `paired` and its own `close_notify` to each end. Each end reads both and sends one raw
//! newline. Only once both newlines arrive does the relay copy bytes. So neither TLS reader can
//! buffer bytes from the game's handshake. These steps add nothing to plain connections.
//!
//! The protocol's datagrams go over UDP, on the same port:
//!
//! ```text
//! gg-relay bind <token> [<proof>]
//!                             an end's socket, binding it to the token's end of a pair, with the
//!                               last proof the relay sent the socket, if any
//! gg-relay prove <proof>      the relay's answer to a bind from an address it hasn't bound, or
//!                               last proved 15 s before: the proof (32 hex digits) that the
//!                               socket's next bind echoes
//! gg-relay bound <address>    the relay's answer once it has bound the address: the bind's source
//!                               address, as routers map it
//! ```
//!
//! Any other datagram from a bound socket goes to the other end's socket. A datagram starting
//! `gg-relay ` is the relay's own and is never forwarded. No sealed packet starts that way, because
//! its first byte is 0x80 or more.
//!
//! A relay binds an address only once a bind from it echoes the proof that the relay sent there.
//!
//! - So no one binds an address it doesn't receive at, by a forged source or a token seen on the
//!   way. A pair's datagrams go only to an address that its end proved.
//! - A proof is the first 16 bytes of an HMAC-SHA-256 under the relay's own secret. It covers the
//!   token, the address and the period of 30 s it was made in, and holds into the next period. So
//!   the relay keeps nothing for it.
//! - To an address it hasn't bound, the relay sends only `prove`, fewer bytes than the bind it
//!   answers. It answers no bind whose token it didn't give.
//! - An end binds each second, so that its router keeps the mapping. A bind 15 s after its
//!   address's last proof is answered `prove`. The relay forwards nothing to an address proved 30 s
//!   or more before.
//! - Each end's binds are held to a rate (4 a second, bursts of 12). Binds past it are dropped
//!   before computing HMACs or sending replies.
//!
//! A room is its host's while the host's connection lasts, and for 30 s after, for the host to take
//! back with its lease. Meanwhile a joiner finds no host, and anyone else is refused. Each address
//! keeps at most [`Limits::per_address`] such rooms (by [`key`]), and the relay keeps at most
//! 65,536 in all; a leaving host evicts only its own address's oldest kept room, never another
//! address's unexpired lease. With `--host-ip`, only the listed source addresses may register
//! or reclaim rooms. Runs still check who holds a room. A joiner refuses an end that doesn't
//! hold the key its code names, so a run that takes another's room fails every handshake.
//!
//! A relay caps both the connections it holds and those it starts per second, in all and from one
//! address. It drops excess connections before starting a thread or TLS handshake. On a plain
//! connection it first sends `refused <why>`. Closing a connection frees its slot but doesn't
//! refill either rate.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

/// The codes of the relay's log events.
pub mod codes;
mod control;
mod relay;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;
use std::time::{Duration, Instant};

pub use control::HostIdentity;
use control::{Client, Control};
pub use relay::{Relay, key, serve, serve_keeping};

/// What logs call a pair's ends, by side.
const ENDS: [&str; 2] = ["joiner", "host"];

/// The version each connection's first line names. Incompatible lines or datagrams bump it.
const VERSION: &str = "gg-relay 2";

/// What a relay's datagrams start with, and their three kinds.
const DATAGRAM: &[u8] = b"gg-relay ";
const BIND: &[u8] = b"gg-relay bind ";
const PROVE: &[u8] = b"gg-relay prove ";
const BOUND: &[u8] = b"gg-relay bound ";

/// How long a proof of a socket's address holds.
///
/// The relay makes proofs by periods of `PROOF` since it started, and takes one made in this
/// period or the last. It asks a bound address to prove itself again `PROOF / 2` after its last
/// proof, and forwards nothing to it once `PROOF` has passed. So an address that an end no longer
/// receives at, such as a router's port given to someone else, gets the pair's datagrams for at
/// most `PROOF`.
const PROOF: Duration = Duration::from_secs(30);

/// How long a relay keeps a room after its host's connection ends, for that host's lease only.
///
/// An engine's host registers again within 15 s of losing its relay: 10 s of silence
/// ([`SILENT`]), then 5 s. So a restarted host, which has no lease, waits up to this long for its
/// room.
const KEPT: Duration = Duration::from_secs(30);

/// The most rooms a relay keeps for hosts that left them: about 8 MiB.
///
/// Each address (by [`key`]) also keeps at most [`Limits::per_address`]. Past either cap, a
/// leaving host evicts only its own address's oldest kept room; if the global cap is still full,
/// the leaving room is freed rather than evicting another address's unexpired lease.
const MOST_KEPT: usize = 65_536;

/// The most bytes a line may have, its `\n` included. The reader drops a connection past it.
pub const MAX_LINE: usize = 256;

/// How long a first line may take to reach a relay, and its answer to come back.
///
/// A joiner's answer may take [`TAKE`] more, because the joiner waits for its host.
const ANSWER: Duration = Duration::from_secs(5);

/// How long a relay waits for a host to take a joiner.
const TAKE: Duration = Duration::from_secs(5);

/// How long each side of a host's connection stays quiet before it says `k`, and how long it hears
/// nothing before it drops the other side.
const KEEP: Duration = Duration::from_secs(1);
const SILENT: Duration = Duration::from_secs(10);

/// How long a pair's end may send nothing before the relay ends the pair. Sessions' links say `k`
/// each second.
const IDLE: Duration = Duration::from_secs(30);

/// The most bytes a datagram may have: a path's MTU. The relay drops a longer datagram.
const MAX_DATAGRAM: usize = 1500;

/// A relay's defaults: where it listens, and the most connections, in all and from one address.
///
/// `[::]` listens on IPv4 too ([`serve`]).
const LISTEN: &str = "[::]:7800";
const MOST: usize = 4096;
const PER_ADDRESS: usize = 16;

/// The most a relay holds and forwards, as `gg-relay`'s flags set them.
///
/// The default sits well above what a game's session sends, so only traffic that isn't a game's
/// session meets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most connections at once. The relay refuses more (`full`).
    pub most: usize,
    /// The most connections at once from one address. The relay refuses more.
    ///
    /// An IPv6 /64 counts as one address. A session takes three: its host's room and the pair's
    /// two ends. A server takes one, plus two for each client. Renewing a host certificate
    /// needs one more connection during the exchange.
    pub per_address: usize,
    /// New connections across all listeners, including those that send no first line.
    pub starts: Rate,
    /// New connections from one address, counted as for [`Self::per_address`].
    pub starts_per_address: Rate,
    /// Each end's bytes on its connection. Past this rate, the relay reads the connection more
    /// slowly. TCP holds the sender meanwhile, so no bytes are lost.
    pub stream: Rate,
    /// Each end's datagrams, and their bytes. Past these rates, the relay drops datagrams like a
    /// lossy link would. Sessions send them again.
    pub datagrams: Rate,
    pub datagram_bytes: Rate,
}

/// A token bucket's rate: `per_second`, 1 or more, in bursts of up to `burst`. A datagram of more
/// bytes than the burst never passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    pub per_second: u64,
    pub burst: u64,
}

/// A burst covers two seconds of new connections.
fn starts(per_second: usize) -> Rate {
    let per_second = per_second as u64;
    Rate {
        per_second,
        burst: per_second.saturating_mul(2),
    }
}

impl Default for Limits {
    /// Limits sized from a 3D session of two skinned characters and a ball.
    ///
    /// - One address can fill all its slots and reconnect once in a single burst.
    /// - Datagrams: four times the most a second that session sends, a server's to each client.
    /// - Datagram bytes: three times those datagrams' bytes.
    /// - The stream's burst passes a joiner's world at once. Its rate is 30 times a session's
    ///   stream after that.
    fn default() -> Self {
        Self {
            most: MOST,
            per_address: PER_ADDRESS,
            starts: starts(512),
            starts_per_address: starts(PER_ADDRESS),
            stream: Rate {
                per_second: 128 << 10,
                burst: 1 << 20,
            },
            datagrams: Rate {
                per_second: 500,
                burst: 1000,
            },
            datagram_bytes: Rate {
                per_second: 256 << 10,
                burst: 512 << 10,
            },
        }
    }
}

/// A session's room at a relay: 16 bytes, as 32 hex digits.
///
/// Runs derive it from the session's code, which names the host's key, so that only they find it.
/// The relay sees the room, as does the path without TLS. The room doesn't reveal the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Room(pub [u8; 16]);

impl Room {
    /// The room's first 8 hex digits, which logs name it by.
    fn short(&self) -> String {
        self.to_string()[..8].to_owned()
    }
}

impl fmt::Display for Room {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(&self.0, f)
    }
}

impl FromStr for Room {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        read_hex(text)
            .map(Self)
            .ok_or_else(|| "a room is 32 hex digits".to_owned())
    }
}

/// A relay's secret that binds a socket to an end of a pair.
///
/// It's 256 bits from the OS's secure generator, compared in constant time. `Debug` shows none of
/// it.
#[derive(Clone, Copy, Eq)]
pub struct Token([u8; 32]);

/// A relay's secret, like a [`Token`]. A host's new connection takes a joiner by it.
#[derive(Clone, Copy, Eq)]
pub struct Ticket([u8; 32]);

/// A relay's secret, like a [`Token`], that its host takes its room back by.
///
/// The relay gives it as the room is registered, and keeps the room for it for 30 s after the
/// host's connection ends.
#[derive(Clone, Copy, Eq)]
pub struct Lease([u8; 32]);

/// A relay's proof that a socket receives at its address: 16 bytes, as 32 hex digits.
///
/// The relay sends it to the address a bind came from. The socket's next bind echoes it.
#[derive(Clone, Copy, Eq)]
pub struct Proof([u8; 16]);

/// 32 bytes from the OS's secure generator. Fails if the OS gives no random numbers.
fn random() -> io::Result<[u8; 32]> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| io::Error::other(format!("the OS gave no random numbers: {error}")))?;
    Ok(bytes)
}

/// The secrets' impls: hex digits, a comparison in constant time, and a hash of the bytes for the
/// relay's maps.
macro_rules! secret {
    ($type:ident) => {
        impl $type {
            fn parse(text: &str) -> Option<Self> {
                read_hex(text).map(Self)
            }
        }

        // Hashes the bytes, because equality compares them.
        impl std::hash::Hash for $type {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.0.hash(state);
            }
        }

        impl PartialEq for $type {
            fn eq(&self, other: &Self) -> bool {
                let differ = (self.0.iter().zip(&other.0))
                    .fold(0, |differ, (a, b)| std::hint::black_box(differ | (a ^ b)));
                differ == 0
            }
        }

        impl fmt::Display for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write_hex(&self.0, f)
            }
        }

        impl fmt::Debug for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($type), "(..)"))
            }
        }
    };
}

secret!(Token);
secret!(Ticket);
secret!(Lease);
secret!(Proof);

/// Proof on the renewal connection of control over the live registration.
#[derive(Clone, Copy, Eq)]
struct RenewalProof([u8; 32]);
secret!(RenewalProof);

/// Writes `bytes` as lowercase hex.
fn write_hex(bytes: &[u8], f: &mut impl fmt::Write) -> fmt::Result {
    bytes.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
}

/// Reads the `N` bytes `text` holds as hex of either case. `None` unless `text` is exactly that.
fn read_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
        let pair = std::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(bytes)
}

/// A configured relay, with its certificate identity for `tls://host:port`.
///
/// Bare `host:port` uses the original plaintext registration protocol. A TLS endpoint never
/// retries in plain text. It verifies the configured name or IP against the system's roots
/// or the one certificate given to [`Self::pinned`].
pub struct Endpoint<'a> {
    address: &'a str,
    tls: Option<Client>,
}

impl<'a> Endpoint<'a> {
    /// Reads the address and, for TLS, the system's roots. Resolves the address at each use.
    pub fn new(address: &'a str) -> io::Result<Self> {
        let (address, tls) = Client::parse(address)?;
        Ok(Self { address, tls })
    }

    /// Trusts one temporary relay certificate on IPv4 loopback.
    ///
    /// Obtain the self-signed leaf from a trusted directory. Each connection, including
    /// ticket pickup, checks TLS, the IP and the exact leaf. System trust stays separate.
    ///
    /// # Errors
    ///
    /// - `address` isn't `tls://` followed by a loopback IPv4 address and a nonzero port.
    /// - `leaf_pem` isn't one PEM leaf certificate or TLS setup fails.
    pub fn pinned(address: &'a str, leaf_pem: &[u8]) -> io::Result<Self> {
        let (address, client) = Client::pinned(address, leaf_pem)?;
        Ok(Self {
            address,
            tls: Some(client),
        })
    }

    /// Times a TCP connection and the relay's authenticated TLS handshake.
    ///
    /// The probe presents no host identity and closes without sending a control line. It says
    /// nothing about permission to host. It counts only the successful address, excluding name
    /// resolution and shutdown.
    ///
    /// All addresses and TLS operations share `until`. The OS resolver can block past it, so run
    /// probes on workers and stop waiting for their results at the deadline.
    ///
    /// # Errors
    ///
    /// - The address is plaintext, the deadline passes or connecting or closing fails.
    pub fn probe(&self, until: Instant) -> io::Result<Duration> {
        let client = self
            .tls
            .as_ref()
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "a relay probe requires TLS"))?;
        if Instant::now() >= until {
            return Err(ErrorKind::TimedOut.into());
        }
        let (socket, _, start) = open_until(self.address, Some(until))?;
        let stream = Control::connect_until(socket, Some(client), until)?;
        let elapsed = start.elapsed();
        stream.close_until(until)?;
        if Instant::now() >= until {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(elapsed)
    }

    /// Like [`Hosting::start`], using this endpoint's transport for registration and tickets.
    pub fn host(&self, room: Room, lease: Option<&Lease>) -> io::Result<Hosting> {
        Hosting::register(self.address, self.tls.as_ref(), None, room, lease)
    }

    /// Registers or reclaims a room with a client certificate, only at a relay requiring one.
    ///
    /// The registration watches the identity files and renews over a second TLS connection.
    /// Joins and ticket pickups never use the identity.
    pub fn host_with_identity(
        &self,
        room: Room,
        lease: Option<&Lease>,
        identity: &HostIdentity,
    ) -> io::Result<Hosting> {
        identity.register(self, room, lease)
    }

    /// Like [`join`], using this endpoint's transport.
    pub fn join(&self, room: Room) -> io::Result<Joined> {
        join_at(self.address, self.tls.as_ref(), room)
    }
}

/// The relay that issued a ticket. Its address stays fixed even if the name resolves differently.
#[derive(Clone)]
pub struct Pickup {
    address: SocketAddr,
    tls: Option<Client>,
}

impl Pickup {
    /// Like [`take`], using the registration's address and TLS identity.
    pub fn take(&self, ticket: &Ticket) -> io::Result<Paired> {
        let (socket, relay) = open(self.address)?;
        let stream = Control::connect(socket, self.tls.as_ref())?;
        stream.write_line(&format!("{VERSION} take {ticket}"))?;
        stream.close()?;
        let line = answer(&stream, ANSWER)?;
        paired(stream, relay, &line)
    }
}

/// A host's or server's hold on its room at a relay.
pub struct Hosting {
    stream: Control,
    /// Dropping the sender stops the file watcher without waiting on disk or a TLS handshake.
    renewal: Option<std::sync::mpsc::Sender<()>>,
    pickup: Pickup,
    lease: Lease,
    /// A line partly read, because a read's timeout may cut a line off.
    partial: Vec<u8>,
    /// When something last came from the relay, and when this end last said `k`.
    heard: Instant,
    said: Instant,
}

impl Hosting {
    /// Registers `room` at the relay at `relay`, with the `lease` that relay gave this host for the
    /// room, if any ([`lease`](Self::lease)).
    ///
    /// For plain connections only. Use [`Endpoint::host`] for a configured address.
    ///
    /// It connects to `relay`'s first address, IPv4's first, that takes the connection within 5 s.
    /// The relay keeps a room for 30 s after its host's connection ends, and only its lease takes
    /// the room meanwhile. A lease the relay doesn't keep the room for changes nothing.
    ///
    /// Fails with `ConnectionRefused`, saying why, if the relay refuses, such as for a room that's
    /// held or kept for another lease. Also fails if `relay` names no address, if no address takes
    /// the connection within 5 s, or if writing or reading the answer within 5 s fails.
    pub fn start(relay: impl ToSocketAddrs, room: Room, lease: Option<&Lease>) -> io::Result<Self> {
        Self::register(relay, None, None, room, lease)
    }

    fn register(
        relay: impl ToSocketAddrs,
        tls: Option<&Client>,
        registration: Option<&Client>,
        room: Room,
        lease: Option<&Lease>,
    ) -> io::Result<Self> {
        let (socket, address) = open(relay)?;
        let stream = Control::connect(socket, registration.or(tls))?;
        let line = match lease {
            Some(lease) => format!("{VERSION} host {room} {lease}"),
            None => format!("{VERSION} host {room}"),
        };
        stream.write_line(&line)?;
        let line = answer(&stream, ANSWER)?;
        let Some(lease) = line.strip_prefix("hosting ") else {
            return Err(refused(&line));
        };
        let lease = Lease::parse(lease).ok_or_else(|| unknown(&line))?;
        let now = Instant::now();
        Ok(Self {
            stream,
            renewal: None,
            pickup: Pickup {
                address,
                tls: tls.cloned(),
            },
            lease,
            partial: Vec::new(),
            heard: now,
            said: now,
        })
    }

    /// The relay's address that took the room, where datagrams go.
    pub fn relay(&self) -> SocketAddr {
        self.pickup.address
    }

    /// Where to take tickets, including the relay's certificate identity when using TLS.
    pub fn pickup(&self) -> Pickup {
        self.pickup.clone()
    }

    /// The lease that takes the room back at this relay, for the next [`start`](Self::start) once
    /// this connection is lost.
    pub fn lease(&self) -> Lease {
        self.lease
    }

    /// Waits up to a second for the next joiner or client, and returns its ticket for [`Pickup::take`].
    ///
    /// Otherwise returns `None`, so that the caller can stop between calls. Says `k` each second.
    ///
    /// Fails once the relay is silent for 10 s, closes, or sends an unknown line. The relay says
    /// `k` each second. Also fails if a write fails.
    pub fn joiner(&mut self) -> io::Result<Option<Ticket>> {
        let now = Instant::now();
        if now.saturating_duration_since(self.said) >= KEEP {
            self.stream.write_line("k")?;
            self.said = now;
        }
        let Some(line) = read_line(&self.stream, &mut self.partial, now + KEEP)? else {
            if self.heard.elapsed() >= SILENT {
                let silent = SILENT.as_secs();
                let why = format!("nothing came from the relay for {silent} s");
                return Err(io::Error::new(ErrorKind::TimedOut, why));
            }
            return Ok(None);
        };
        self.heard = Instant::now();
        match line.split_once(' ') {
            None if line == "k" => Ok(None),
            Some(("come", ticket)) => Ticket::parse(ticket)
                .map(Some)
                .ok_or_else(|| unknown(&line)),
            _ => Err(unknown(&line)),
        }
    }
}

/// What a joiner or a client finds at a room.
pub enum Joined {
    /// The room's host took it.
    Paired(Paired),
    /// No host holds the room, perhaps not yet.
    Unhosted,
}

/// An end of a pair at a relay: the connection and the token for [`bind`].
///
/// The connection's next bytes are the other end's.
pub struct Paired {
    pub stream: TcpStream,
    pub token: Token,
    /// The relay's address that took the connection, where [`bind`]s go.
    pub relay: SocketAddr,
}

/// Comes for `room` at the relay at `relay`, as a joiner or a client.
///
/// For plain connections only. Use [`Endpoint::join`] for a configured address.
///
/// It connects as [`Hosting::start`] does, and waits the relay's 5 s for the host to take it.
///
/// Fails with `ConnectionRefused`, saying why, if the relay refuses, such as when the host doesn't
/// take it or the relay is full. Also fails if `relay` names no address, if no address takes the
/// connection within 5 s, or if writing or reading the answer within 10 s fails.
pub fn join(relay: impl ToSocketAddrs, room: Room) -> io::Result<Joined> {
    join_at(relay, None, room)
}

fn join_at(relay: impl ToSocketAddrs, tls: Option<&Client>, room: Room) -> io::Result<Joined> {
    let (socket, relay) = open(relay)?;
    let stream = Control::connect(socket, tls)?;
    stream.write_line(&format!("{VERSION} join {room}"))?;
    stream.close()?;
    let line = answer(&stream, TAKE + ANSWER)?;
    if line == "none" {
        return Ok(Joined::Unhosted);
    }
    paired(stream, relay, &line).map(Joined::Paired)
}

/// Takes the joiner or client that `ticket` names, on a new connection to the relay at `relay`.
///
/// For plain connections only. Use [`Hosting::pickup`] and [`Pickup::take`] with TLS.
/// `ticket` comes from [`Hosting::joiner`].
///
/// Fails with `ConnectionRefused`, saying why, if the relay refuses, such as once the joiner has
/// gone. Also fails if connecting, writing or reading the answer within 5 s fails.
pub fn take(relay: SocketAddr, ticket: &Ticket) -> io::Result<Paired> {
    Pickup {
        address: relay,
        tls: None,
    }
    .take(ticket)
}

/// Makes the end of a pair at `relay` from the answer `line` on `stream`, and clears the stream's
/// timeouts.
fn paired(stream: Control, relay: SocketAddr, line: &str) -> io::Result<Paired> {
    let Some(token) = line.strip_prefix("paired ") else {
        return Err(refused(line));
    };
    let token = Token::parse(token).ok_or_else(|| unknown(line))?;
    let stream = stream.into_pair()?;
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    Ok(Paired {
        stream,
        token,
        relay,
    })
}

/// Writes into `datagram` a bind of its sender to the end of a pair that `token` names, echoing
/// `proof`.
///
/// `proof` is the last one [`proof`] read from the relay's answers to the socket's binds, kept
/// until [`bound`] reads an answer. A link's socket sends the bind until [`bound`] reads an answer,
/// and at once after [`proof`] reads a new one. It sends the bind again each second, because
/// routers' mappings change, and the relay asks for a proof again now and then.
pub fn bind(token: &Token, proof: Option<&Proof>, datagram: &mut Vec<u8>) {
    datagram.clear();
    datagram.extend_from_slice(BIND);
    datagram.extend_from_slice(token.to_string().as_bytes());
    if let Some(proof) = proof {
        datagram.push(b' ');
        datagram.extend_from_slice(proof.to_string().as_bytes());
    }
}

/// Reads the proof that a relay's answer to a bind asks the socket's next bind to echo.
///
/// Returns `None` if `datagram` isn't such an answer.
pub fn proof(datagram: &[u8]) -> Option<Proof> {
    Proof::parse(std::str::from_utf8(datagram.strip_prefix(PROVE)?).ok()?)
}

/// Reads the address that a relay's answer to a bind says the bind came from, once the relay has
/// bound it.
///
/// That's the socket's address, as routers map it. Returns `None` if `datagram` isn't such an
/// answer.
pub fn bound(datagram: &[u8]) -> Option<SocketAddr> {
    std::str::from_utf8(datagram.strip_prefix(BOUND)?)
        .ok()?
        .parse()
        .ok()
}

/// Connects to the relay at the first of `relay`'s addresses, in [`preferred`] order, that takes
/// the connection within [`ANSWER`]. Returns the stream and that address.
///
/// Fails if `relay` names no address, or with each address's error if none takes it.
fn open(relay: impl ToSocketAddrs) -> io::Result<(TcpStream, SocketAddr)> {
    open_until(relay, None).map(|(stream, at, _)| (stream, at))
}

/// Like [`open`], also returning when the successful connection started.
fn open_until(
    relay: impl ToSocketAddrs,
    until: Option<Instant>,
) -> io::Result<(TcpStream, SocketAddr, Instant)> {
    let addresses = preferred(relay.to_socket_addrs()?.collect());
    let mut failed: Option<(ErrorKind, String)> = None;
    for at in addresses {
        let start = Instant::now();
        let left = until.map_or(ANSWER, |end| end.saturating_duration_since(start));
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        match TcpStream::connect_timeout(&at, left.min(ANSWER)) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                stream.set_write_timeout(Some(ANSWER))?;
                return Ok((stream, at, start));
            }
            Err(error) => {
                let why = format!("{at}: {error}");
                failed = Some(match failed {
                    None => (error.kind(), why),
                    Some((_, before)) => (error.kind(), format!("{before}; {why}")),
                });
            }
        }
    }
    let (kind, why) = failed.unwrap_or((ErrorKind::NotFound, "it names no address".to_owned()));
    Err(io::Error::new(kind, why))
}

/// `addresses` with IPv4's first, each family in the resolver's order.
///
/// A relay of an older engine listens on IPv4 only. A broken IPv6 route costs [`ANSWER`] a try,
/// while a network without IPv4 fails IPv4 at once.
fn preferred(mut addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    addresses.sort_by_key(SocketAddr::is_ipv6);
    addresses
}

/// Reads a line within `within`, like [`read_line`]. Fails with `TimedOut` if no line comes.
fn answer(stream: &Control, within: Duration) -> io::Result<String> {
    read_line(stream, &mut Vec::new(), Instant::now() + within)?.ok_or_else(|| {
        let why = format!("no line came within {} s", within.as_secs());
        io::Error::new(ErrorKind::TimedOut, why)
    })
}

/// Reads a line, without its break, onto `partial`.
///
/// It reads a byte at a time, so that nothing past the line is read. Returns `None` once `deadline`
/// passes, and `partial` keeps what came.
///
/// Fails with `UnexpectedEof` once the connection closes. Fails with `InvalidData` at a line of
/// [`MAX_LINE`] bytes or more, or at a line that isn't UTF-8.
fn read_line(
    stream: &Control,
    partial: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<Option<String>> {
    let mut byte = [0];
    loop {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        match stream.read_byte(&mut byte, deadline) {
            Ok(0) => {
                let why = "the connection closed";
                return Err(io::Error::new(ErrorKind::UnexpectedEof, why));
            }
            Ok(_) if byte[0] == b'\n' => {
                let line = std::mem::take(partial);
                return String::from_utf8(line)
                    .map(Some)
                    .map_err(|error| io::Error::new(ErrorKind::InvalidData, error));
            }
            Ok(_) if partial.len() + 1 >= MAX_LINE => {
                let why = format!("a line of {MAX_LINE} bytes or more");
                return Err(io::Error::new(ErrorKind::InvalidData, why));
            }
            Ok(_) => partial.push(byte[0]),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
}

/// The error for an unexpected answer `line`: the relay's refusal with its reason, or an unknown
/// line.
fn refused(line: &str) -> io::Error {
    match line.strip_prefix("refused ") {
        Some(why) => io::Error::new(
            ErrorKind::ConnectionRefused,
            format!("the relay refused it: {why}"),
        ),
        None => unknown(line),
    }
}

/// The error for a line that isn't one of the relay's.
fn unknown(line: &str) -> io::Error {
    let line: String = line.chars().take(64).collect();
    io::Error::new(
        ErrorKind::InvalidData,
        format!("the relay sent a line that isn't one: {line}"),
    )
}

/// The help text, for the program called `program`.
fn usage(program: &str) -> String {
    let renewal = if cfg!(unix) {
        "\n       gg-relay renew --help   Check and renew a private PEM bundle, then exit"
    } else {
        ""
    };
    let Limits {
        starts,
        starts_per_address,
        stream,
        datagrams,
        datagram_bytes: bytes,
        ..
    } = Limits::default();
    let kib = |rate: Rate| (rate.per_second >> 10, rate.burst >> 10);
    let ((stream_rate, stream_burst), (bytes_rate, bytes_burst)) = (kib(stream), kib(bytes));
    let (datagram_rate, datagram_burst) = (datagrams.per_second, datagrams.burst);
    let (total, each) = (starts.per_second, starts_per_address.per_second);
    format!(
        "Usage: {program} [options]{renewal}

Pairs a session's runs that can't connect to each other, a host or a server with each joiner or
client that comes for its room, by its code, and copies what each pair sends the other, sealed
under keys the relay doesn't hold: over TCP, and over UDP on the same port.

Options:
  --listen <ADDRESS>   Listen at ADDRESS, TCP and UDP, rather than {LISTEN}; at `[::]`, on IPv4
                       too
  --tls-cert <FILE>    Require TLS 1.3 for all control lines. FILE is the PEM certificate chain,
                       leaf first. Clients use tls://HOST:PORT and verify HOST and the chain.
  --tls-key <FILE>     Unencrypted PEM private key for --tls-cert. Supply both or neither.
                       The relay checks both files every second. Use one PEM path for both
                       to rotate the pair in one rename. A bad update keeps the active pair.
                       Without them the relay accepts only plain text registration.
  --host-ca <FILE>     Require a client certificate from this dedicated PEM CA bundle to
                       register, renew or reclaim rooms. Requires TLS. Joiners need no certificate.
                       Hosts use --relay-host-cert and --relay-host-key. If --host-ip is
                       also set, hosts must pass both checks.
  --host-crl <FILE>    Check host certificates against a PEM bundle of revocation lists.
                       Requires --host-ca. Supply one current, signed and numbered full list
                       per issuer. Reloads reject older lists and recheck registered hosts.
  --host-crl-state <DIR>
                       Remember the latest lists across restarts in this private directory.
                       Requires --host-crl. For intermediate CAs, include their certificates
                       in a separate --host-crl bundle. Keep only roots in --host-ca.
  --host-ip <IP>       Only this source IP may register, renew or reclaim rooms. Repeat for more.
                       Default: any address. Joiners can always come from any address.
                       A shared router or proxy grants every host behind it the same access.
  --most <N>           Hold at most N connections at once, rather than {MOST}, refusing those past
                       it: a host holds one, and each joiner or client one, and one more of its
                       host's while it's paired. Renewal takes one extra connection briefly
  --per-address <N>    Hold at most N of them from one address, rather than {PER_ADDRESS}, an IPv6
                       address's /64 counting as one
  --starts <N>         Start N connections a second in all (default {total}), in bursts of 2N
  --starts-per-address <N>
                       Start N a second from one address (default {each}), in bursts of 2N
  --idle-exit <SECONDS>
                       Exit successfully after SECONDS without a room, lease, waiting joiner
                       or pair. Connection probes don't count. By default the relay stays up.
  --logs <DIR>         Write its JSON log in DIR, rather than in `logs` beside its executable
  --journal            Log to the console alone, for a service's journal, and write no JSON log,
                       which nothing would rotate
  -h, --help           Print this help

Each end of a pair may send, a second and in a burst:
  its stream     {stream_rate:>4} KiB  {stream_burst:>5} KiB  read more slowly past them
  datagrams      {datagram_rate:>4}      {datagram_burst:>5}      dropped past them
  their bytes    {bytes_rate:>4} KiB  {bytes_burst:>5} KiB  dropped past them

Watch relay.tls for certificate rotation, relay.certificate for the 30-day expiry warning
and relay.crl for the 24-hour renewal warning. Watch relay.crl_rollback and relay.crl_state
for revocation history.

Environment:
  RUST_LOG             The log filter, such as `debug`

Exits 1 if it can't load TLS files or listen, and 2 on bad arguments.
"
    )
}

/// What [`parse`] reads from a relay's arguments.
#[derive(Debug, PartialEq)]
struct Options {
    listen: String,
    host_ips: HashSet<IpAddr>,
    host_ca: Option<PathBuf>,
    host_crl: Option<PathBuf>,
    host_crl_state: Option<PathBuf>,
    tls_cert: Option<PathBuf>,
    tls_key: Option<PathBuf>,
    limits: Limits,
    idle_exit: Option<Duration>,
    /// The JSON log's folder. `None` means `logs` beside the executable.
    logs: Option<PathBuf>,
    /// The relay logs to the console alone, which a service's journal keeps and rotates.
    ///
    /// A JSON log grows by some 600 bytes a pair, and a service runs for months.
    journal: bool,
}

/// Runs a relay like the `gg-relay` executable does, by `args`.
///
/// `args` are the arguments after the executable's name. It logs to the console, and to a JSON log
/// unless `--journal`. Only `--idle-exit` ends a relay for inactivity. On Unix, `renew` runs one
/// certificate renewal check with console logging and exits without starting a relay.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    #[cfg(unix)]
    let args = {
        let mut args = args.into_iter().peekable();
        if args.peek().is_some_and(|arg| arg == "renew") {
            return control::renew::run(args.skip(1));
        }
        args
    };
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.file_stem()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "gg-relay".to_owned());
    let Options {
        listen,
        host_ips,
        host_ca,
        host_crl,
        host_crl_state,
        tls_cert,
        tls_key,
        limits,
        idle_exit,
        logs,
        journal,
    } = match parse(args) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => {
            print!("{}", usage(&program));
            return ExitCode::SUCCESS;
        }
        Err(why) => {
            eprintln!("error: {why}\n\n{}", usage(&program));
            return ExitCode::from(2);
        }
    };
    let logs = logs.unwrap_or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("logs")))
            .unwrap_or_else(|| PathBuf::from("logs"))
    });
    gg_core::log::init("relay", (!journal).then_some(logs.as_path()), true);
    let tls = match (tls_cert, tls_key) {
        (Some(cert), Some(key)) => control::server(
            &cert,
            &key,
            host_ca.as_deref(),
            host_crl.as_deref(),
            host_crl_state.as_deref(),
        )
        .inspect_err(control::Monitor::startup_error)
        .map(Some),
        (None, None) => Ok(None),
        _ => unreachable!("parse requires both TLS files together"),
    };
    match tls
        .and_then(|tls| relay::serve_for(&listen, limits, relay::Times::default(), host_ips, tls))
    {
        Ok(relay) => {
            if let Some(after) = idle_exit {
                relay.wait_until_idle(after);
            } else {
                relay.wait();
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            tracing::error!(
                code = codes::RELAY_START.as_str(),
                "Can't relay at {listen}: {error}"
            );
            ExitCode::FAILURE
        }
    }
}

/// Parses [`run`]'s arguments. Returns `None` for `--help`.
fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Option<Options>, String> {
    let mut options = Options {
        listen: LISTEN.to_owned(),
        host_ips: HashSet::new(),
        host_ca: None,
        host_crl: None,
        host_crl_state: None,
        tls_cert: None,
        tls_key: None,
        limits: Limits::default(),
        idle_exit: None,
        logs: None,
        journal: false,
    };
    let connections = |flag: &str, given: String| {
        given
            .parse()
            .ok()
            .filter(|&most: &usize| most > 0)
            .ok_or_else(|| {
                format!("`{flag}` takes a number of connections, 1 or more, not `{given}`")
            })
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = (arg.into_string()).map_err(|arg| format!("{arg:?} isn't valid Unicode"))?;
        let (flag, value) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        // A switch takes no value.
        let switch = value.is_none();
        let mut value = || {
            value
                .clone()
                .or_else(|| args.next().and_then(|value| value.into_string().ok()))
                .ok_or_else(|| format!("`{flag}` needs a value"))
        };
        match flag {
            "-h" | "--help" => return Ok(None),
            "--listen" => options.listen = value()?,
            "--tls-cert" | "--tls-key" | "--host-ca" | "--host-crl" | "--host-crl-state" => {
                let path = match flag {
                    "--tls-cert" => &mut options.tls_cert,
                    "--tls-key" => &mut options.tls_key,
                    "--host-ca" => &mut options.host_ca,
                    "--host-crl" => &mut options.host_crl,
                    _ => &mut options.host_crl_state,
                };
                let given = value()?;
                if given.is_empty()
                    || path.is_some()
                    || (switch && (given.starts_with("--") || given == "-h"))
                {
                    return Err(format!("`{flag}` takes one path"));
                }
                *path = Some(given.into());
            }
            "--host-ip" => {
                let given = value()?;
                let ip = given.parse::<IpAddr>().map_err(|_| {
                    format!("`--host-ip` takes one IPv4 or IPv6 address, got `{given}`")
                })?;
                options.host_ips.insert(ip.to_canonical());
            }
            "--most" => options.limits.most = connections(flag, value()?)?,
            "--per-address" => options.limits.per_address = connections(flag, value()?)?,
            "--starts" => options.limits.starts = starts(connections(flag, value()?)?),
            "--starts-per-address" => {
                options.limits.starts_per_address = starts(connections(flag, value()?)?);
            }
            "--idle-exit" => {
                let seconds = value()?
                    .parse::<u64>()
                    .ok()
                    .filter(|&n| n > 0 && options.idle_exit.is_none())
                    .ok_or("`--idle-exit` takes one positive whole number of seconds")?;
                options.idle_exit = Some(Duration::from_secs(seconds));
            }
            "--logs" => {
                let given = value()?;
                if given.is_empty() {
                    return Err("`--logs` takes a folder, not nothing".to_owned());
                }
                options.logs = Some(PathBuf::from(given));
            }
            "--journal" if switch => options.journal = true,
            _ => return Err(format!("unknown argument `{arg}`")),
        }
    }
    if options.tls_cert.is_some() != options.tls_key.is_some() {
        return Err("give `--tls-cert` and `--tls-key` together".to_owned());
    }
    if options.host_ca.is_some() && options.tls_cert.is_none() {
        return Err("`--host-ca` requires `--tls-cert` and `--tls-key`".to_owned());
    }
    if options.host_crl.is_some() && options.host_ca.is_none() {
        return Err("`--host-crl` requires `--host-ca`".to_owned());
    }
    if options.host_crl_state.is_some() && options.host_crl.is_none() {
        return Err("`--host-crl-state` requires `--host-crl`".to_owned());
    }
    if options.journal && options.logs.is_some() {
        return Err("`--journal` writes no JSON log, so it takes no `--logs`".to_owned());
    }
    Ok(Some(options))
}

#[cfg(test)]
mod tests;
