//! How links are made: listening, connecting direct or through a relay, the handshake and hello.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io::{self, ErrorKind, Read, Write};
use std::mem;
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use gg_core::{Error, Result};
use gg_relay::{HostIdentity, Joined, Token};
use tracing::{info, warn};

#[cfg(not(test))]
use super::HELLO;
#[cfg(doc)]
use super::SessionPhase;
use super::secure::invite::{Destination, Invite, Offer};
use super::secure::{self, End, Key, Keys};
use crate::args::{Endpoint, Listen, RelayAddress};
use crate::codes;
use crate::package::Files;

/// How long a joiner waits between tries at connecting to its host.
const RETRY: Duration = Duration::from_millis(250);

/// How long a joiner waits between tries at finding its host at a relay.
///
/// `REGISTER` is how long a host waits before registering again at a relay it couldn't register
/// at or lost.
const UNHOSTED: Duration = Duration::from_secs(1);
const REGISTER: Duration = Duration::from_secs(5);

/// The most handshakes a listening run has under way at once: direct, from one address, and
/// through its relay.
///
/// Past a cap, the run closes a connection as it comes, and skips a joiner its relay sends. An
/// address is an IPv4 address or an IPv6 /64 ([`gg_relay::key`]).
///
/// - A handshake holds a thread, a socket and up to 128 KiB until it and the first frame end, or
///   until [`HELLO`] after it started ([`shake`]).
/// - Through a relay the place is also held while connecting and pairing, including the TLS
///   handshake and shutdown at a TLS endpoint ([`gg_relay::Pickup::take`]).
/// - Its end keeps the place until the main thread takes it, failed or not
///   ([`Accepted::handshaken`]). So while the main thread draws no frames, the ends waiting for it
///   stay within the caps too.
///
/// So strangers without the session's code hold at most 80 threads and 10 MiB of game handshakes.
/// Up to 16 relayed connections can use rustls buffers while pairing. A server's link keeps its
/// connection's place until its hello comes. So clients, which hold the code, hold no more links
/// before their hellos.
pub(super) const DIRECT: usize = 64;
pub(super) const PER_ADDRESS: usize = 8;
pub(super) const RELAYED: usize = 16;

/// Warnings a second a run logs of one kind that another end can repeat at will, in bursts of up to
/// [`WARNING_BURST`].
///
/// They are a listening run's refused connections and handshakes, and the states a client drops.
/// Warnings past it go unlogged, and the next one logged counts them (`unlogged`). So those
/// warnings log at a bounded rate, however many connections or states come.
pub(super) const WARNINGS: f64 = 1.0;
pub(super) const WARNING_BURST: f64 = 10.0;

/// How long a listening run waits after its listener fails to accept, such as with no descriptors
/// left. The failure would otherwise come again at once.
///
/// It doesn't wait after a connection's own failure: one reset, aborted or refused before it was
/// taken, which Winsock's accept gives. Waiting then would let one address that resets a few
/// connections a second keep the listener asleep, and its backlog full.
const ACCEPT_AGAIN: Duration = Duration::from_millis(100);

/// What a hello names the run's build by.
///
/// It is the source the run's code is compiled from ([`App::source`](crate::App::source)) and the
/// package it reads. A host or server refuses a run of another build, because its simulation may
/// differ.
#[derive(Clone, Default)]
pub(crate) struct Build {
    pub(crate) source: Option<&'static str>,
    /// The run's package, if it reads one.
    pub(crate) files: Files,
}

impl Build {
    /// The build as the hello names it.
    ///
    /// - With a source: its digest and the package's
    ///   ([`Package::digest`](crate::package::Package::digest)), each 16 hex digits, `-` between,
    ///   as in `5c7cd8abeeed5f44-641dce7a72446a9c`. The package's is `-` for files read from the
    ///   disk.
    /// - Without one: the executable's digest ([`executable`]). Builds of one source on other OSes
    ///   or machines don't share it.
    ///
    /// Fails with `net.build` if the package or the executable can't be read.
    pub(crate) fn name(&self) -> Result<String> {
        let Some(source) = self.source else {
            return executable().map(str::to_owned);
        };
        let package = match self.files.packaged() {
            Some(package) => {
                let digest = package.digest().map_err(|error| {
                    let why = "can't digest the run's package, which the hello names its build by";
                    Error::new(codes::NET_BUILD, why).with_source(error)
                })?;
                format!("{digest:016x}")
            }
            None => "-".to_owned(),
        };
        Ok(format!("{source}-{package}"))
    }
}

/// The digest of the run's executable, 16 hex digits, read once per process.
///
/// It is the build of an app with no source ([`Build::name`]). Builds of one source differ across
/// OSes and machines, because rustc writes source and debug-info paths into the executable.
///
/// Fails with `net.build` if the executable can't be read.
pub(super) fn executable() -> Result<&'static str> {
    static BUILD: OnceLock<std::result::Result<String, String>> = OnceLock::new();
    let build = BUILD.get_or_init(|| {
        let _zone = gg_core::zone!();
        // Linux's link to the executable reads even once its file is deleted. A running
        // executable's file can be deleted.
        let path = if cfg!(target_os = "linux") {
            PathBuf::from("/proc/self/exe")
        } else {
            std::env::current_exe().map_err(|error| error.to_string())?
        };
        let bytes = std::fs::read(&path)
            .map_err(|error| format!("can't read {}: {error}", path.display()))?;
        Ok(format!("{:016x}", crate::ecs::bytes_digest(&bytes)))
    });
    build.as_deref().map_err(|why| {
        Error::new(
            codes::NET_BUILD,
            format!("can't digest the run's executable, which the hello names its build by: {why}"),
        )
    })
}

/// The engine as the hello names it: version, profile, and `dev` for a development build.
///
/// A development build applies patches and scene files' saves, and other builds don't.
pub(super) fn engine() -> String {
    let engine = crate::recording::engine();
    if cfg!(feature = "dev") {
        format!("{engine} dev")
    } else {
        engine
    }
}

/// A hello's line: `hello`, then protocol, app, engine, build, layers, data and the packets' port,
/// tab-separated.
///
/// `data` is the mods' [`Data`](crate::Data): its digest's 16 hex digits, or `-` for none. A host or
/// server refuses a run of other data, because its recipes and machines would differ.
pub(super) fn hello(
    protocol: &str,
    app: &str,
    build: &str,
    layers: &str,
    data: &str,
    port: u16,
) -> String {
    format!(
        "hello\t{protocol}\t{app}\t{}\t{build}\t{layers}\t{data}\t{port}\n",
        engine()
    )
}

/// The packets' port of a [`hello`], `line`, if its protocol, app, engine, build, layers and data
/// are `ours`.
///
/// `who` speaks for `ours`. Otherwise returns why the hello is refused.
pub(super) fn port_of(line: &str, ours: [&str; 6], who: &str) -> std::result::Result<u16, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    let port = parts.get(7).and_then(|port| port.parse::<u16>().ok());
    match (parts.get(1..7), port) {
        (Some(theirs), Some(port)) if parts.len() == 8 && theirs == &ours[..] => Ok(port),
        (Some([protocol, ..]), _) if *protocol != ours[0] => {
            let protocol = super::wire_preview(protocol);
            Err(format!("it speaks {protocol}, and {who} {}", ours[0]))
        }
        (Some([_, app, engine, build, layers, data]), Some(_)) if parts.len() == 8 => {
            let app = super::wire_preview(app);
            let engine = super::wire_preview(engine);
            let build = super::wire_preview(build);
            let layers = super::wire_preview(layers);
            let data = super::wire_preview(data);
            Err(format!(
                "it's app {app}, engine {engine}, build {build}, layers `{layers}`, data {data}, \
                 and {who} app {}, engine {}, build {}, layers `{}`, data {}",
                ours[1], ours[2], ours[3], ours[4], ours[5]
            ))
        }
        _ => Err("its hello isn't one".to_owned()),
    }
}

/// How long a connection's handshake and first frame may take together: [`HELLO`].
#[cfg(not(test))]
fn allowed() -> Duration {
    HELLO
}

/// In tests, it's what this thread's test sets ([`SHAKE`](super::tests::SHAKE)). Otherwise it's as
/// long as a test waits, because a busy machine can starve a handshake's threads past [`HELLO`].
#[cfg(test)]
fn allowed() -> Duration {
    super::tests::SHAKE.get().unwrap_or(super::tests::PATIENCE)
}

/// Takes `what` where `at` says, as the host whose key is `key`.
///
/// Listens at its address on one thread ([`accept`]), and registers at its relay ([`register`]) on
/// another, in the room of the key's code. Returns where connections come ([`Accepted`]), each
/// through its handshake ([`shake`]). Also returns the address listened at, which a test's port 0
/// picks.
///
/// A connection past the caps on handshakes under way ([`DIRECT`]) is refused as it comes.
/// Refused connections and handshakes log as `net.refused` at a bounded rate ([`WARNINGS`]).
///
/// Fails with `net.start` if it can't load the relay credentials, listen there or start either thread.
pub(super) fn listen(
    at: &Listen,
    what: &'static str,
    key: Key,
) -> Result<(Accepted, Option<SocketAddr>)> {
    listen_with_invite(at, what, key, None)
}

pub(super) fn listen_with_invite(
    at: &Listen,
    what: &'static str,
    key: Key,
    invite: Option<Invite>,
) -> Result<(Accepted, Option<SocketAddr>)> {
    // Check the initial files before opening even a direct listener. HostIdentity watches
    // them while registered and checks them again on reconnect.
    let identity = at
        .identity
        .as_ref()
        .map(|files| HostIdentity::from_pem(&files.cert, &files.key))
        .transpose()
        .map_err(|error| {
            let why = "can't load the relay host's `--relay-host-cert` and `--relay-host-key`";
            Error::new(codes::NET_START, why).with_source(error)
        })?;
    let (shaken, handshaken) = mpsc::channel();
    let session = Arc::new(());
    let heard = Heard::default();
    let shakes = Arc::new(Mutex::new(Shakes::default()));
    let within = allowed();
    let taker = Taker {
        what,
        key,
        offer: invite.map(Offer::new).map(Arc::new),
        within,
        shakes: Arc::clone(&shakes),
        shaken,
    };
    let started = |error: io::Error| {
        let message = format!("can't start the thread that takes {what}");
        Error::new(codes::NET_START, message).with_source(error)
    };
    let mut listening = None;
    if let Some(address) = &at.address {
        let failed = |error: io::Error| {
            let message = format!("can't listen at {address} for {what}");
            Error::new(codes::NET_START, message).with_source(error)
        };
        let listener = TcpListener::bind(address).map_err(failed)?;
        listening = Some(listener.local_addr().map_err(failed)?);
        let (taker, kept) = (taker.clone(), Arc::downgrade(&session));
        thread::Builder::new()
            .name("gg-net-accept".to_owned())
            .spawn(move || accept(&listener, &taker, &kept))
            .map_err(started)?;
    }
    let offer = taker.offer.clone();
    if let Some(relay) = &at.relay {
        let (relay, kept, heard) = (relay.clone(), Arc::downgrade(&session), heard.clone());
        thread::Builder::new()
            .name("gg-net-relay".to_owned())
            .spawn(move || register(&relay, identity.as_ref(), &taker, &kept, &heard))
            .map_err(started)?;
    }
    let accepted = Accepted {
        offer,
        handshaken,
        heard,
        shakes,
        _session: session,
    };
    Ok((accepted, listening))
}

/// What a listening run's threads take connections with.
#[derive(Clone)]
struct Taker {
    /// What the run takes, for its logs.
    what: &'static str,
    key: Key,
    offer: Option<Arc<Offer>>,
    /// How long a connection's handshake and first frame may take together: [`HELLO`] but in
    /// tests.
    within: Duration,
    shakes: Arc<Mutex<Shakes>>,
    /// Where each handshake's end goes, for the main thread.
    shaken: Sender<Ended>,
}

/// A handshake's end, with its place among the handshakes under way.
///
/// The place stays taken until the main thread takes the end ([`Accepted::handshaken`]).
type Ended = (Handshaken, Slot);

impl Taker {
    /// Runs `handshake` on its own thread, and sends its end to the main thread with its `slot`.
    ///
    /// A thread that can't start gives the place back, and logs `net.link` at a bounded rate
    /// ([`WARNINGS`]).
    fn shake_on_its_own(
        &self,
        slot: Slot,
        handshake: impl FnOnce() -> Handshaken + Send + 'static,
    ) {
        let shaken = self.shaken.clone();
        let spawned = thread::Builder::new()
            .name("gg-net-handshake".to_owned())
            .spawn(move || {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the session may have ended, and then nothing waits for the result"
                )]
                let _ = shaken.send((handshake(), slot));
            });
        if let Err(error) = spawned
            && let Some(unlogged) = may_log(&self.shakes)
        {
            let what = self.what;
            warn!(
                code = codes::NET_LINK.as_str(),
                unlogged, "Can't start a connection's handshake, for {what}: {error}"
            );
        }
    }
}

/// Takes each connection `listener` accepts while the session `kept` holds lasts, through its
/// handshake on its own thread.
///
/// A connection past a cap ([`DIRECT`]) is closed as it comes, and logged as `net.refused`. After
/// the listener fails to accept, it logs `net.link`, and waits [`ACCEPT_AGAIN`] unless only that
/// connection failed. Both log at a bounded rate ([`WARNINGS`]).
fn accept(listener: &TcpListener, taker: &Taker, kept: &Weak<()>) {
    let what = taker.what;
    for stream in listener.incoming() {
        if kept.strong_count() == 0 {
            break;
        }
        let stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                if let Some(unlogged) = may_log(&taker.shakes) {
                    warn!(
                        code = codes::NET_LINK.as_str(),
                        unlogged, "Can't accept a connection, for {what}: {error}"
                    );
                }
                if waits_after(&error) {
                    thread::sleep(ACCEPT_AGAIN);
                }
                continue;
            }
        };
        // Fails once the connection's other end has gone again.
        let Ok(address) = stream.peer_addr().map(|at| gg_relay::key(at.ip())) else {
            continue;
        };
        match admit(&taker.shakes, Some(address)) {
            Ok(slot) => {
                let (key, within) = (taker.key, taker.within);
                let taking = move || shake(stream, End::Takes(&key), None, within);
                taker.shake_on_its_own(slot, taking);
            }
            Err(why) => {
                if let Some(unlogged) = may_log(&taker.shakes) {
                    warn!(
                        code = codes::NET_REFUSED.as_str(),
                        %address,
                        unlogged,
                        "Refused a connection, for {what}: {why}"
                    );
                }
            }
        }
    }
}

/// Whether a listener that failed to accept with `error` waits [`ACCEPT_AGAIN`] before accepting
/// again: not at a connection's own failure.
fn waits_after(error: &io::Error) -> bool {
    !matches!(
        error.kind(),
        ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused
    )
}

/// Registers the session's room at `relay`, for what `taker` takes, until the session `kept` holds
/// is gone.
///
/// Takes each connection that comes for the room through its handshake on its own thread. Skips
/// one past [`RELAYED`], logging `net.refused` at a bounded rate ([`WARNINGS`]). Registers
/// again [`REGISTER`] after the relay can't be reached, refuses the room, or is lost. It registers
/// again with the lease the relay last gave it, which takes back the room the relay keeps for it
/// ([`gg_relay::Endpoint::host`]). A relay refuses the room while the host it lost still holds it.
/// Logs `net.relay` once each time. Notes in `heard` whether the room is registered, or why not.
fn register(
    relay: &RelayAddress,
    identity: Option<&HostIdentity>,
    taker: &Taker,
    kept: &Weak<()>,
    heard: &Heard,
) {
    let what = taker.what;
    let room = taker
        .offer
        .as_deref()
        .map_or_else(|| taker.key.code().room(), Offer::room);
    let mut warned = false;
    let mut lease = None;
    let finished = || {
        if taker.offer.as_ref().is_some_and(|offer| offer.expired()) {
            let why = "Invitation expired. Host a new game to invite a player.";
            heard.set(Answer::Expired(why.into()));
            warn!(code = codes::NET_REFUSED.as_str(), "{why}");
            return true;
        }
        kept.strong_count() == 0
    };
    while !finished() {
        let lost = match relay.endpoint().and_then(|endpoint| match identity {
            Some(identity) => endpoint.host_with_identity(room, lease.as_ref(), identity),
            None => endpoint.host(room, lease.as_ref()),
        }) {
            Ok(mut hosting) => {
                lease = Some(hosting.lease());
                info!(relay = %relay, "Registered the session at its relay, for {what}");
                heard.set(Answer::Hosted);
                warned = false;
                loop {
                    if finished() {
                        return;
                    }
                    match hosting.joiner() {
                        Ok(None) => {}
                        Ok(Some(ticket)) => match admit(&taker.shakes, None) {
                            Ok(slot) => {
                                let (key, within) = (taker.key, taker.within);
                                let offer = taker.offer.clone();
                                let pickup = hosting.pickup();
                                taker.shake_on_its_own(slot, move || {
                                    let paired = pickup.take(&ticket)?;
                                    let relayed = Relayed {
                                        relay: paired.relay,
                                        token: paired.token,
                                        first_trip: Duration::ZERO,
                                    };
                                    let end = match offer.as_deref() {
                                        Some(offer) => End::Offers(&key, offer),
                                        None => End::Takes(&key),
                                    };
                                    shake(paired.stream, end, Some(relayed), within)
                                });
                            }
                            Err(why) => {
                                if let Some(unlogged) = may_log(&taker.shakes) {
                                    warn!(
                                        code = codes::NET_REFUSED.as_str(),
                                        unlogged,
                                        "Skipped a joiner its relay sent, for {what}: {why}"
                                    );
                                }
                            }
                        },
                        Err(error) => break format!("lost it: {error}"),
                    }
                }
            }
            Err(error) => format!("can't register there: {error}"),
        };
        heard.set(Answer::Unreachable(lost.as_str().into()));
        if !mem::replace(&mut warned, true) {
            let again = REGISTER.as_secs();
            warn!(
                code = codes::NET_RELAY.as_str(),
                relay = %relay, "The session's relay {relay}: {lost}; registering again every {again} s"
            );
        }
        sleep_while_kept(REGISTER, kept);
    }
}

/// Sleeps `time` in steps of 100 ms while `kept`'s session lasts. Returns whether it still lasts.
fn sleep_while_kept(time: Duration, kept: &Weak<()>) -> bool {
    let wake = Instant::now() + time;
    while kept.strong_count() > 0 && Instant::now() < wake {
        let left = wake.saturating_duration_since(Instant::now());
        thread::sleep(left.min(Duration::from_millis(100)));
    }
    kept.strong_count() > 0
}

/// What the relay last answered the thread that registers the room or comes for it.
///
/// The session's status reads it ([`SessionPhase`]).
#[derive(Clone, Default)]
pub(crate) struct Heard(Arc<Mutex<Answer>>);

impl Heard {
    fn set(&self, answer: Answer) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = answer;
    }

    pub(super) fn get(&self) -> Answer {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[derive(Clone, Default)]
pub(crate) enum Answer {
    /// Nothing yet, or the session has no relay.
    #[default]
    Nothing,
    /// The host's room is registered, or the joiner's was paired with its host.
    Hosted,
    /// The joiner's room, which no host holds yet.
    Unhosted,
    /// The unclaimed invitation is spent. This registration has ended.
    Expired(Arc<str>),
    /// The relay can't be reached, or refused or lost the room, saying why.
    Unreachable(Arc<str>),
}

/// What a joiner or client keeps while it looks for its host or server ([`connect`]).
///
/// It holds what tells its threads the session is gone, and what the relay last answered.
#[derive(Default)]
pub(crate) struct Looking {
    session: Arc<()>,
    pub(super) heard: Heard,
}

pub(super) type Handshaken = io::Result<Shaken>;

pub(super) struct Shaken {
    pub(super) stream: TcpStream,
    /// The other end's first frame, already read and opened ([`secure::first_frame`]), for the
    /// link to read first. Empty on the end that made the connection.
    pub(super) first: Vec<u8>,
    pub(super) keys: Keys,
    pub(super) relayed: Option<Relayed>,
    /// The connection's place among the handshakes under way, on the end that took it, once the
    /// main thread has taken it ([`Accepted::handshaken`]).
    pub(super) slot: Option<Slot>,
}

/// A listening run's handshakes under way, held to [`DIRECT`], [`PER_ADDRESS`] and [`RELAYED`],
/// and the bucket its refusals log by.
///
/// The threads that take connections and the main thread share it.
#[derive(Default)]
struct Shakes {
    direct: usize,
    relayed: usize,
    /// The direct ones by address. An address is here only while it has any.
    addresses: BTreeMap<IpAddr, usize>,
    refusals: Warnings,
}

fn lock(shakes: &Mutex<Shakes>) -> MutexGuard<'_, Shakes> {
    // No thread panics holding the lock: each change is a few counts.
    shakes.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counts a refusal in `shakes`' bucket. Returns how many went unlogged before it if it may be
/// logged ([`WARNINGS`]).
///
/// The lock is let go before the caller logs.
fn may_log(shakes: &Mutex<Shakes>) -> Option<u64> {
    lock(shakes).refusals.log(Instant::now())
}

/// Shared handle to a listening run's refusal token bucket ([`WARNINGS`]).
///
/// Accepted links share it with their listener so pre-hello warnings from a link's reading thread
/// stay within the same bounded rate as refused handshakes.
#[derive(Clone)]
pub(super) struct RefusalBucket(Arc<Mutex<Shakes>>);

impl RefusalBucket {
    /// Counts a pre-hello refusal or error. Returns how many went unlogged before it if it may be
    /// logged ([`WARNINGS`]).
    pub(super) fn log(&self) -> Option<u64> {
        may_log(&self.0)
    }
}

/// Takes a place among `shakes` for a handshake from `address`, or through the relay for `None`.
///
/// Fails, saying why, past a cap.
fn admit(
    shakes: &Arc<Mutex<Shakes>>,
    address: Option<IpAddr>,
) -> std::result::Result<Slot, String> {
    let mut held = lock(shakes);
    match address {
        None if held.relayed >= RELAYED => {
            return Err(format!(
                "the run has {RELAYED} handshakes under way through its relay, the most it takes"
            ));
        }
        None => held.relayed += 1,
        Some(_) if held.direct >= DIRECT => {
            return Err(format!(
                "the run has {DIRECT} handshakes under way, the most it takes"
            ));
        }
        Some(address) => {
            let from = held.addresses.entry(address).or_default();
            if *from >= PER_ADDRESS {
                return Err(format!(
                    "the run has {PER_ADDRESS} handshakes under way from its address, the most it \
                     takes from one"
                ));
            }
            *from += 1;
            held.direct += 1;
        }
    }
    Ok(Slot {
        shakes: Arc::clone(shakes),
        address,
    })
}

/// A handshake's place among a listening run's [`Shakes`], given back as it drops.
///
/// The handshake's end keeps it until the main thread takes the end. A server's link then keeps it
/// until the link's hello comes.
pub(super) struct Slot {
    shakes: Arc<Mutex<Shakes>>,
    /// The connection's address, or `None` through the relay.
    address: Option<IpAddr>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut held = lock(&self.shakes);
        let Some(address) = self.address else {
            held.relayed -= 1;
            return;
        };
        held.direct -= 1;
        if let Entry::Occupied(mut from) = held.addresses.entry(address) {
            *from.get_mut() -= 1;
            if *from.get() == 0 {
                from.remove();
            }
        }
    }
}

/// The token bucket a run's warnings of one kind log by ([`WARNINGS`]), such as a listening run's
/// refusals.
pub(super) struct Warnings {
    /// The tokens as last filled, and when. A new bucket is full.
    tokens: f64,
    filled: Option<Instant>,
    /// Warnings since the last one logged.
    unlogged: u64,
    /// Warnings it let log, on every thread. A test's log capture holds only its own thread's.
    #[cfg(test)]
    logged: u64,
    /// Every warning, logged or not.
    #[cfg(test)]
    counted: u64,
}

impl Default for Warnings {
    fn default() -> Self {
        Self {
            tokens: WARNING_BURST,
            filled: None,
            unlogged: 0,
            #[cfg(test)]
            logged: 0,
            #[cfg(test)]
            counted: 0,
        }
    }
}

impl Warnings {
    /// Counts a warning at `now`. Returns how many went unlogged before it if it may be logged.
    pub(super) fn log(&mut self, now: Instant) -> Option<u64> {
        #[cfg(test)]
        {
            self.counted += 1;
        }
        if let Some(filled) = self.filled {
            let seconds = now.saturating_duration_since(filled).as_secs_f64();
            self.tokens = (self.tokens + seconds * WARNINGS).min(WARNING_BURST);
        }
        self.filled = Some(now);
        if self.tokens < 1.0 {
            self.unlogged += 1;
            return None;
        }
        self.tokens -= 1.0;
        #[cfg(test)]
        {
            self.logged += 1;
        }
        Some(mem::take(&mut self.unlogged))
    }
}

/// Where a link through a relay binds its socket: the relay's address and its end's token.
#[derive(Clone, Copy)]
pub(super) struct Relayed {
    pub(super) relay: SocketAddr,
    pub(super) token: Token,
    /// On the accepting end, time from the handshake answer to the first sealed frame.
    pub(super) first_trip: Duration,
}

/// The connections a host or server accepts ([`listen`]), each once its handshake has ended.
///
/// Each handshake runs on its own thread. So a slow connection holds neither the main thread nor a
/// joiner's place before its first frame has opened ([`shake`]). The handshakes under way are
/// capped ([`DIRECT`]), so slow ones hold up others only through the caps: eight slow connections
/// from one address hold up a ninth from it until their deadline. Dropping this tells the
/// accepting thread the session is gone. That thread ends as the next connection comes.
pub(super) struct Accepted {
    pub(super) offer: Option<Arc<Offer>>,
    handshaken: Receiver<Ended>,
    /// What the relay last answered the thread that registers the session's room, if any.
    pub(super) heard: Heard,
    /// The handshakes under way, and the bucket refusals log by.
    shakes: Arc<Mutex<Shakes>>,
    _session: Arc<()>,
}

impl Accepted {
    /// The next handshake that has ended, if any.
    ///
    /// A failed one gives its place among the handshakes under way back here, as the main thread
    /// takes it. One that held passes its place on in [`Shaken::slot`].
    pub(super) fn handshaken(&self) -> Option<Handshaken> {
        let (handshaken, slot) = self.handshaken.try_recv().ok()?;
        Some(handshaken.map(|shaken| Shaken {
            slot: Some(slot),
            ..shaken
        }))
    }

    /// Counts a handshake that failed. Returns how many refusals went unlogged before it if it may
    /// be logged ([`WARNINGS`]).
    pub(super) fn refused(&self) -> Option<u64> {
        may_log(&self.shakes)
    }

    /// Returns a shared handle to this listener's refusal token bucket for accepted links.
    pub(super) fn bucket(&self) -> RefusalBucket {
        RefusalBucket(Arc::clone(&self.shakes))
    }

    /// The handshakes under way: direct, and through the relay.
    #[cfg(test)]
    pub(super) fn under_way(&self) -> [usize; 2] {
        let held = lock(&self.shakes);
        [held.direct, held.relayed]
    }

    /// The refusals let log, by the thread that accepts and the main thread together.
    #[cfg(test)]
    pub(super) fn refusals_logged(&self) -> u64 {
        lock(&self.shakes).refusals.logged
    }
}

/// Another handle to the connection a link is made on, which shuts the connection as it drops.
///
/// Every link a run makes has one beside it, dropped after it: a server's to each client, a
/// client's to its server, and a lockstep peer's to the other. So a dropped link's threads end
/// whatever the other end does, a refused link's writing thread once it has written the refusal.
///
/// - Without it, a dropped link's threads would outlast the link. The reading thread reads until
///   the other end closes, or until nothing comes for twice [`LOST`](super::LOST). The writing
///   thread writes all that was sent first. So an end that trickles bytes, or reads slowly, would
///   keep both threads and the socket, once for each link made to it.
/// - A run refuses a link only as it takes it, or at its hello, which comes once a link. A world
///   goes only after the hello. So a refused link's writing thread has only a few short lines to
///   write before its refusal.
/// - Each link then holds four descriptors: its stream's two handles, the hangup's, and its socket
///   for packets. A server of 256 players holds about 1,024, Linux's default soft limit.
pub(super) struct Hangup {
    stream: TcpStream,
    /// Whether a refusal was sent for the writing thread to flush and tear down. When set,
    /// `Hangup::drop` skips `Shutdown::Read` so trailing bytes from the peer do not elicit a TCP
    /// reset on Windows before the peer reads the refusal; the writing thread shuts `Write`,
    /// drains within a bounded cap, and finishes with `Shutdown::Both`.
    pub(super) refused: bool,
}

impl Hangup {
    /// Fails if the stream's handle can't be cloned, such as with no descriptors left.
    pub(super) fn of(stream: &TcpStream) -> io::Result<Self> {
        #[cfg(test)]
        if super::tests::HANGUPS_FAIL.get() {
            return Err(io::Error::other("no descriptors left, as the test has it"));
        }
        Ok(Self {
            stream: stream.try_clone()?,
            refused: false,
        })
    }
}

impl Drop for Hangup {
    fn drop(&mut self) {
        if self.refused {
            return;
        }
        // Fails only once the connection has gone, which is what this is for.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "fails only once the connection has gone, which is what this is for"
        )]
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// Runs [`secure::handshake`] on `stream` as `end`.
///
/// The end that took the connection then reads the other's first frame ([`secure::first_frame`]).
/// A first message recorded on the way passes the handshake again, and only that frame shows the
/// other end made the keys. The handshake and that frame end within `within` together, whatever
/// the other end sends ([`Deadline`]). Returns the stream with its keys, and where it's `relayed`.
fn shake(
    stream: TcpStream,
    end: End<'_>,
    mut relayed: Option<Relayed>,
    within: Duration,
) -> Handshaken {
    let mut timed = Deadline {
        stream: &stream,
        until: Instant::now() + within,
    };
    let late = |what: &str, error: io::Error| match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => {
            let why = format!(
                "{what} didn't come within {} s of the handshake's start",
                within.as_secs_f64()
            );
            io::Error::new(error.kind(), why)
        }
        _ => error,
    };
    let keys = secure::handshake(&mut timed, end)
        .map_err(|error| late("its part of the handshake", error))?;
    let first = if matches!(end, End::Takes(_) | End::Offers(..)) {
        let sent = Instant::now();
        let first = secure::first_frame(&mut timed, &keys)
            .map_err(|error| late("its first frame", error))?;
        if let Some(relay) = &mut relayed {
            relay.first_trip = sent.elapsed();
        }
        first
    } else {
        Vec::new()
    };
    Ok(Shaken {
        stream,
        first,
        keys,
        relayed,
        slot: None,
    })
}

/// A stream whose reads and writes all end by one instant, `until`.
///
/// Each call waits at most the time left, and fails with `TimedOut` once none is left. std refuses
/// a timeout of zero, so the time left is checked first. Each read's own timeout would let an end
/// that sends a byte at a time hold the handshake for a timeout a byte.
struct Deadline<'s> {
    stream: &'s TcpStream,
    until: Instant,
}

impl Deadline<'_> {
    fn left(&self) -> io::Result<Duration> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(ErrorKind::TimedOut, "its time is up"));
        }
        Ok(left)
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.left()?))?;
        let mut stream = self.stream;
        stream.read(out)
    }
}

impl Write for Deadline<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        let mut stream = self.stream;
        stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut stream = self.stream;
        stream.flush()
    }
}

/// Connects to `what` where `endpoint` says, on its own thread, after `after`.
///
/// - To its address: retries every [`RETRY`].
/// - Through its relay: comes for the room `code` gives, and retries every [`UNHOSTED`] until its
///   host takes it ([`gg_relay::Endpoint::join`]).
///
/// Each answer is noted in `looking`'s [`Heard`]. Starting through a relay is logged, so a join's
/// time reads from the log. Then runs the handshake ([`shake`]), which refuses an end that doesn't
/// hold the key `code` names. Returns where the connection comes, with its keys, or why the
/// handshake failed. The thread ends once `looking` is gone.
pub(super) fn connect(
    endpoint: Endpoint,
    what: &'static str,
    after: Duration,
    code: impl Into<Destination>,
    looking: &Looking,
) -> Receiver<Handshaken> {
    let code = code.into();
    let (made, connection) = mpsc::channel();
    let (kept, heard) = (Arc::downgrade(&looking.session), looking.heard.clone());
    let within = allowed();
    let spawned = thread::Builder::new()
        .name("gg-net-connect".to_owned())
        .spawn(move || {
            if !sleep_while_kept(after, &kept) {
                return;
            }
            if let Endpoint::Relay(relay) = &endpoint {
                info!(relay = %relay, "Looking for {what} through its relay");
            }
            let mut warned = false;
            loop {
                if code.exhausted() {
                    let why = "the invitation expired or was already tried";
                    drop(made.send(Err(io::Error::new(ErrorKind::InvalidData, why))));
                    return;
                }
                let (shaken, wait) = match &endpoint {
                    Endpoint::Address(address) => {
                        let stream = address.to_socket_addrs().ok().and_then(|mut addresses| {
                            addresses.find_map(|at| TcpStream::connect(at).ok())
                        });
                        let shaken = stream.map(|stream| shake(stream, code.end(), None, within));
                        if shaken.is_none() && !mem::replace(&mut warned, true) {
                            info!(address = %address, "Waiting for {what}");
                        }
                        (shaken, RETRY)
                    }
                    Endpoint::Relay(relay) => {
                        let shaken = match relay
                            .endpoint()
                            .and_then(|endpoint| endpoint.join(code.room()))
                        {
                            Ok(Joined::Paired(paired)) => {
                                heard.set(Answer::Hosted);
                                let relayed = Relayed {
                                    relay: paired.relay,
                                    token: paired.token,
                                    first_trip: Duration::ZERO,
                                };
                                let end = code.end();
                                Some(shake(paired.stream, end, Some(relayed), within))
                            }
                            Ok(Joined::Unhosted) => {
                                heard.set(Answer::Unhosted);
                                if !mem::replace(&mut warned, true) {
                                    info!(relay = %relay, "Waiting for {what} at the relay");
                                }
                                None
                            }
                            Err(error) => {
                                heard.set(Answer::Unreachable(error.to_string().into()));
                                if !mem::replace(&mut warned, true) {
                                    warn!(
                                        code = codes::NET_RELAY.as_str(),
                                        relay = %relay,
                                        "Can't find {what} at the relay {relay}: {error}; trying \
                                         again every {} s",
                                        UNHOSTED.as_secs()
                                    );
                                }
                                None
                            }
                        };
                        (shaken, UNHOSTED)
                    }
                };
                if let Some(shaken) = shaken {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the session may have ended, and then nothing waits for the result"
                    )]
                    let _ = made.send(shaken);
                    return;
                }
                if !sleep_while_kept(wait, &kept) {
                    return;
                }
            }
        });
    if let Err(error) = spawned {
        warn!(
            code = codes::NET_LINK.as_str(),
            "Can't start the thread that connects: {error}"
        );
    }
    connection
}

#[cfg(test)]
mod tests {
    use super::super::tests::PATIENCE;
    use super::*;

    #[test]
    fn unreadable_host_credentials_stop_the_session_before_it_listens() {
        let scratch = crate::dirs::tests::Scratch::new("relay-identity");
        let mut at = Listen::through("tls://relay.example.com:7800");
        at.address = Some("127.0.0.1:0".to_owned());
        at.identity = Some(crate::args::RelayIdentity {
            cert: scratch.0.join("missing.pem"),
            key: scratch.0.join("missing.key"),
        });
        let error = listen(&at, "tests", secure::TESTED).err().expect("no host");
        assert_eq!(error.code(), "net.start");
        assert!(error.to_string().contains("--relay-host-cert"), "{error}");
    }

    /// A listening run takes at most [`PER_ADDRESS`] handshakes from one address, [`DIRECT`] in
    /// all, and [`RELAYED`] through its relay. Each place comes back as its slot drops.
    ///
    /// An IPv4 address counts the same mapped or not, and an IPv6 /64 as one address.
    #[test]
    fn a_listening_run_s_handshakes_stay_within_its_caps() {
        let shakes = Arc::new(Mutex::new(Shakes::default()));
        let address = |text: &str| Some(gg_relay::key(text.parse().expect("an address")));
        let under_way = || {
            let held = lock(&shakes);
            [held.direct, held.relayed, held.addresses.len()]
        };
        let mut slots: Vec<Slot> = (0..PER_ADDRESS)
            .map(|_| admit(&shakes, address("203.0.113.7")).expect("a place"))
            .collect();
        for full in ["203.0.113.7", "::ffff:203.0.113.7"] {
            assert!(admit(&shakes, address(full)).is_err(), "{full}");
        }
        for host in 1..=PER_ADDRESS {
            let at = format!("2001:db8:0:1::{host}");
            slots.push(admit(&shakes, address(&at)).expect("a place"));
        }
        assert!(admit(&shakes, address("2001:db8:0:1:ffff::1")).is_err());
        for at in 2..DIRECT / PER_ADDRESS {
            let at = format!("198.51.100.{at}");
            slots.extend((0..PER_ADDRESS).map(|_| admit(&shakes, address(&at)).expect("a place")));
        }
        assert_eq!(under_way(), [DIRECT, 0, DIRECT / PER_ADDRESS]);
        assert!(
            admit(&shakes, address("192.0.2.1")).is_err(),
            "past the most"
        );
        // Through the relay, apart from the direct ones.
        let relayed: Vec<Slot> = (0..RELAYED)
            .map(|_| admit(&shakes, None).expect("a place"))
            .collect();
        assert!(admit(&shakes, None).is_err(), "past the most relayed");
        assert_eq!(under_way(), [DIRECT, RELAYED, DIRECT / PER_ADDRESS]);
        drop(slots.swap_remove(0));
        slots.push(admit(&shakes, address("203.0.113.7")).expect("a place again"));
        drop((slots, relayed));
        assert_eq!(under_way(), [0, 0, 0]);
    }

    /// Handshakes' ends keep their places until the main thread takes them, failed or not.
    ///
    /// So a run whose main thread takes no turns, such as one with a file dialog open, holds at
    /// most [`PER_ADDRESS`] ends from one address, however many connections come and close.
    #[test]
    fn ends_wait_for_the_main_thread_within_the_caps() {
        let listening = crate::args::Listen::at("127.0.0.1:0");
        let (accepted, at) = listen(&listening, "tests", secure::TESTED).expect("listening");
        let at = at.expect("an address");
        for _ in 0..PER_ADDRESS {
            drop(TcpStream::connect(at).expect("connected"));
        }
        let start = Instant::now();
        while accepted.under_way() != [PER_ADDRESS, 0] {
            assert!(
                start.elapsed() < PATIENCE,
                "the first connections never took their places"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let more: Vec<TcpStream> = (0..3 * PER_ADDRESS)
            .map(|_| TcpStream::connect(at).expect("connected"))
            .collect();
        let refusals = |accepted: &Accepted| lock(&accepted.shakes).refusals.counted;
        while refusals(&accepted) < (3 * PER_ADDRESS) as u64 {
            assert!(
                start.elapsed() < PATIENCE,
                "the later connections were never refused"
            );
            thread::sleep(Duration::from_millis(2));
        }
        drop(more);
        let mut ended = 0;
        while accepted.under_way() != [0, 0] {
            assert!(
                start.elapsed() < PATIENCE,
                "the closed connections' handshakes never ended"
            );
            while let Some(handshaken) = accepted.handshaken() {
                assert!(handshaken.is_err(), "a closed connection shook");
                ended += 1;
            }
            if accepted.under_way() != [0, 0] {
                thread::sleep(Duration::from_millis(2));
            }
        }
        thread::sleep(Duration::from_millis(15));
        assert!(accepted.handshaken().is_none(), "no more ends waited");
        assert!(
            ended <= PER_ADDRESS,
            "{ended} ends waited, past the {PER_ADDRESS} places of an address"
        );
        assert_eq!(ended, PER_ADDRESS, "the others were refused as they came");
        assert_eq!(
            accepted.under_way(),
            [0, 0],
            "taking each gave its place back"
        );
    }

    /// A listener waits after a failure that would come again at once, and not after a
    /// connection's own.
    ///
    /// Winsock's accept fails for a connection reset before it was taken. Waiting after such a
    /// failure would let one address that resets a few connections a second keep the listener
    /// asleep.
    #[test]
    fn a_listener_waits_only_after_failures_not_a_connection_s_own() {
        for connection_s in [
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionRefused,
        ] {
            let failed = io::Error::from(connection_s);
            assert!(!waits_after(&failed), "{connection_s:?}");
        }
        assert!(waits_after(&io::Error::other("no descriptors left")));
    }

    /// Warnings log in a burst of [`WARNING_BURST`], then [`WARNINGS`] a second. The next one
    /// logged counts those that weren't.
    #[test]
    fn warnings_log_at_a_bounded_rate() {
        let mut warnings = Warnings::default();
        let start = Instant::now();
        for _ in 0..10 {
            assert_eq!(warnings.log(start), Some(0));
        }
        for _ in 0..5 {
            assert_eq!(warnings.log(start), None);
        }
        assert_eq!(warnings.log(start + Duration::from_millis(500)), None);
        assert_eq!(warnings.log(start + Duration::from_secs(1)), Some(6));
        assert_eq!(warnings.log(start + Duration::from_secs(1)), None);
    }

    /// A deadline ends a read that waits past it, and refuses reads and writes once it has passed.
    #[test]
    fn a_deadline_ends_reads_at_its_instant() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listening");
        let at = listener.local_addr().expect("an address");
        let _silent = TcpStream::connect(at).expect("a connection");
        let (stream, _) = listener.accept().expect("accepted");
        let start = Instant::now();
        let until = start + Duration::from_millis(200);
        let mut timed = Deadline {
            stream: &stream,
            until,
        };
        let waited = timed.read(&mut [0; 8]).expect_err("nothing came");
        let late = matches!(waited.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut);
        assert!(late, "{waited}");
        assert!(start.elapsed() >= Duration::from_millis(100), "it waited");
        thread::sleep(until.saturating_duration_since(Instant::now()) + Duration::from_millis(1));
        let passed = timed.read(&mut [0; 8]).expect_err("its time is up");
        assert_eq!(passed.kind(), ErrorKind::TimedOut);
        let written = timed.write(b"x").expect_err("its time is up");
        assert_eq!(written.kind(), ErrorKind::TimedOut);
    }
}
