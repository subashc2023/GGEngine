//! What keeps a session to the runs given its code, and its host to the run that holds its key
//! ([Networking](../../../../ARCHITECTURE.md#networking)):
//!
//! - The host's key, and the code that names it.
//! - The Noise `NXpsk0` handshake, through `snow`. The handshake opens each connection, is keyed
//!   by the code, proves that the end that took the connection holds the key, and makes the link's
//!   keys.
//! - The stream's frames and the packets, sealed under those keys.
//!
//! The handshake's first message is the maker's key made for the connection and an empty
//! payload's tag: 48 bytes. The answer is the taker's key made for it, the host's key sealed, and
//! the tag: 96 bytes. Each goes as a frame.
//!
//! Stream nonces count from 0 each way, and packets' nonces count from [`PACKETS`]. So no two
//! messages share a nonce under a key.
//!
//! A frame is its length, 2 bytes big-endian, then its sealed text. Together they are at most
//! 65,535 bytes, like a Noise message. A packet is its nonce, 8 bytes big-endian, then its sealed
//! text. A packet is [`SEALED`] bytes more than its text. A packet that doesn't open, or whose
//! nonce came before, is dropped ([`Replays`]). A frame that doesn't open ends its stream.

pub(super) mod invite;

use invite::{Guest, Invite, JoinCode, Offer};
use std::fmt::{self, Write as _};
use std::io::{self, BufRead, ErrorKind, Read, Write};
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use gg_relay::Room;
use snow::params::{DHChoice, HashChoice};
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::{Builder, StatelessTransportState};

/// The handshake's Noise pattern: NX, with the code's key mixed in before the first message.
///
/// - Mixing the code's key in before the first message (`psk0`) lets the host refuse a run
///   without the code at the first message, before any work of its own.
/// - In NX, the host sends its static key in its answer, sealed, and proves that it holds the
///   key's private half (`es`). The joiner refuses a key that its code doesn't name.
/// - Why not NK: the joiner would need the whole key before the first message, 52 symbols that a
///   typed code has no room for. Why not XK or XX: nothing needs the joiner's key, because the
///   code is all that a joiner holds.
/// - X25519, ChaCha20-Poly1305 and BLAKE2s are fast without the CPU's AES instructions.
///
/// The first message holds nothing fresh, so one recorded on the way passes again. So the host
/// counts the connection only once its first frame opens ([`first_frame`]).
const PATTERN: &str = "Noise_NXpsk0_25519_ChaChaPoly_BLAKE2s";

/// The prologue both ends' handshakes are bound to.
///
/// A later version of these formats changes it.
const PROLOGUE: &[u8] = b"gg-engine session 2";

/// The keys of the three HMACs: the code's of the host's public key, the code's own key (Noise's
/// pre-shared key), and its room's at a relay.
///
/// The keys differ, so neither the code's key nor the code can be found from the room.
const HOST_KEY: &[u8] = b"gg-engine host key";
const CODE_KEY: &[u8] = b"gg-engine session code";
const ROOM_KEY: &[u8] = b"gg-engine relay room";

/// The bits of a code, and the symbols that write them, 5 bits each.
const BITS: u32 = 100;
const WRITTEN: u32 = BITS / 5;

/// Bytes Noise's tag takes, and the most a Noise message may have, tag included.
const TAG: usize = 16;
const MOST: usize = 65535;

/// The first nonce of a link's packets each way.
///
/// It keeps packets' nonces apart from the stream's. The stream's nonces count from 0 and never
/// reach it.
pub(super) const PACKETS: u64 = 1 << 63;

/// The bytes sealing adds to a packet's text: nonce and tag.
pub(super) const SEALED: usize = 8 + TAG;

/// Fills `bytes` from the OS's secure randomness, through snow's resolver (getrandom).
///
/// Fails if the OS gives none.
pub(crate) fn random(bytes: &mut [u8]) -> io::Result<()> {
    let mut random = DefaultResolver
        .resolve_rng()
        .ok_or_else(|| io::Error::other("no source of random numbers"))?;
    random
        .try_fill_bytes(bytes)
        .map_err(|error| io::Error::other(format!("the OS gave no random numbers: {error}")))
}

/// Crockford's base 32: the digits and the letters except I, L, O and U.
///
/// Those four letters read as other symbols or spell words.
const SYMBOLS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A session's code: the name of its host's key, given to each of its runs, that keys its links.
///
/// A code is 100 bits, written as 20 of [`SYMBOLS`] in fours, as `7KQ2-9XMB-4TZD-P0WH-3RNA`. Its
/// `Debug` writes none of it, because the code keys the session's links.
///
/// The bits are the first 100 of an HMAC-BLAKE2s of the host's public key, under [`HOST_KEY`]
/// ([`Code::of`]). Only the runs given the code learn the key, in a handshake's sealed answer. They
/// stand against two searches:
///
/// - A first message recorded on the path lets someone test codes against it offline, a
///   microsecond each. At 10¹⁰ a second, 2¹⁰⁰ codes take some 10²⁰ s.
/// - A run with the code that would pose as its host must find a key whose code is the same: 2¹⁰⁰
///   keys. It's 2⁸⁰ to match any one of a million codes, as many as a million public servers give.
///
/// Each handshake's keys also come from both ends' keys made for it, so a code found later opens
/// no earlier link.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Code(u128);

impl Code {
    /// The code that names the host whose public key is `public`.
    pub(crate) fn of(public: &[u8]) -> Self {
        let hmac = hmac(HOST_KEY, public);
        let mut bytes = [0; 16];
        bytes[3..].copy_from_slice(&hmac[..13]);
        // The first 100 of the 104 bits.
        Self(u128::from_be_bytes(bytes) >> 4)
    }

    /// The code's key, Noise's pre-shared key: the HMAC of its bits, 16 bytes big-endian, under
    /// [`CODE_KEY`].
    fn key(&self) -> [u8; 32] {
        hmac(CODE_KEY, &self.0.to_be_bytes())
    }

    /// The session's room at a relay, where its runs find each other.
    ///
    /// The room is the first 16 bytes of the code's HMAC under [`ROOM_KEY`], like its key. A
    /// relay, and anyone on the path to it, sees the room. From the room, they can't find the code
    /// or its key, which are HMACs under other keys. The code names the host's key, so a run that
    /// takes the room without the key fails every joiner's handshake.
    pub(crate) fn room(&self) -> Room {
        let hmac = hmac(ROOM_KEY, &self.0.to_be_bytes());
        Room(hmac[..16].try_into().expect("32 bytes"))
    }
}

/// HMAC-BLAKE2s of `data` under `key`.
fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut hash = DefaultResolver
        .resolve_hash(&HashChoice::Blake2s)
        .expect("snow's resolver has BLAKE2s, as its `use-blake2` feature is on");
    let mut hmac = [0; 32];
    hash.hmac(key, data, &mut hmac);
    hmac
}

/// Reads 20 symbols in any case. `I` and `L` read as `1`, `O` as `0`, and hyphens and spaces are
/// skipped.
impl FromStr for Code {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (bits, count) = symbols(text)?;
        if count != WRITTEN {
            return Err(format!("it has {count} symbols, and a code {WRITTEN}"));
        }
        Ok(Self(bits))
    }
}

fn symbols(text: &str) -> Result<(u128, u32), String> {
    let (mut bits, mut symbols) = (0u128, 0);
    for symbol in text.chars() {
        let value = match symbol.to_ascii_uppercase() {
            '-' | ' ' => continue,
            'I' | 'L' => 1,
            'O' => 0,
            upper => (SYMBOLS.iter().position(|&of| char::from(of) == upper))
                .ok_or_else(|| "use only digits and letters except U".to_owned())?,
        };
        if symbols == WRITTEN {
            return Err("too many symbols".to_owned());
        }
        symbols += 1;
        bits = bits << 5 | value as u128;
    }
    Ok((bits, symbols))
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_symbols(f, self.0, WRITTEN)
    }
}

fn write_symbols(f: &mut fmt::Formatter<'_>, bits: u128, count: u32) -> fmt::Result {
    for at in 0..count {
        if at > 0 && at % 4 == 0 {
            f.write_char('-')?;
        }
        let value = (bits >> (5 * (count - 1 - at))) & 31;
        f.write_char(char::from(SYMBOLS[value as usize]))?;
    }
    Ok(())
}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Code(..)")
    }
}

/// A host's or server's key: an X25519 key pair, whose public half its session's code names.
///
/// Its `Debug` writes none of it. Its file holds the private half as 64 hex digits and a line
/// break ([`Key::keep`]).
#[derive(Clone, Copy)]
pub(crate) struct Key {
    private: [u8; 32],
    public: [u8; 32],
}

impl Key {
    /// Makes a key from the OS's randomness, like Noise's own keys.
    ///
    /// Fails if the OS gives none.
    pub(crate) fn make() -> io::Result<Self> {
        let mut private = [0; 32];
        random(&mut private)?;
        Ok(Self::of(private))
    }

    /// The key whose private half is `private`, any 32 bytes, as X25519 takes them.
    fn of(private: [u8; 32]) -> Self {
        let mut dh = DefaultResolver
            .resolve_dh(&DHChoice::Curve25519)
            .expect("snow's resolver has X25519, as its `use-curve25519` feature is on");
        dh.set(&private);
        let public = dh.pubkey().try_into().expect("an X25519 key is 32 bytes");
        Self { private, public }
    }

    /// The code that names this key.
    pub(crate) fn code(&self) -> Code {
        Code::of(&self.public)
    }

    /// Reads the key kept in the file at `path`.
    ///
    /// Fails with:
    ///
    /// - `InvalidData` if the file doesn't hold a key, without saying what it holds;
    /// - `NotFound` if nothing is there;
    /// - the file's errors, like one that isn't a regular file.
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let bytes = crate::dirs::read_file(path, 1 << 10)?;
        let digits = bytes.trim_ascii();
        let mut private = [0; 32];
        if digits.len() != 64 || !digits.iter().all(u8::is_ascii_hexdigit) {
            let why = "it isn't a key: a key's file holds 64 hex digits";
            return Err(io::Error::new(ErrorKind::InvalidData, why));
        }
        for (byte, pair) in private.iter_mut().zip(digits.chunks(2)) {
            let pair = std::str::from_utf8(pair).expect("hex digits");
            *byte = u8::from_str_radix(pair, 16).expect("hex digits");
        }
        Ok(Self::of(private))
    }

    /// Reads the key kept in the file at `path`, or makes one and keeps it there if nothing is
    /// there. Returns it, and whether it was made.
    ///
    /// The file it makes is the user's alone, whole or not at all
    /// ([`crate::dirs::create_private`]). Of two runs that make one at once, both take the one
    /// that was kept.
    ///
    /// Fails like [`read`](Self::read), and if the OS gives no randomness or the file can't be
    /// written.
    pub(crate) fn keep(path: &Path) -> io::Result<(Self, bool)> {
        match Self::read(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            read => return read.map(|key| (key, false)),
        }
        let key = Self::make()?;
        let mut text = String::with_capacity(65);
        for byte in key.private {
            write!(text, "{byte:02x}").expect("a string takes what's written");
        }
        text.push('\n');
        match crate::dirs::create_private(path, text.as_bytes()) {
            Ok(()) => Ok((key, true)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                Self::read(path).map(|key| (key, false))
            }
            Err(error) => Err(error),
        }
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

/// What a run is given of its session: its host's key, or the session's code alone.
///
/// A host or server holds its key. A joiner or client holds the code, or the key that the code
/// names, as a tool that starts both ends gives it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Given {
    Key(Key),
    Code(Code),
    Offer(Key, Invite),
    Redeem(Invite),
}

impl Given {
    pub(super) fn code(self) -> JoinCode {
        match self {
            Self::Key(key) => JoinCode::Full(key.code()),
            Self::Code(code) => JoinCode::Full(code),
            Self::Offer(_, invite) | Self::Redeem(invite) => JoinCode::Short(invite),
        }
    }
}

impl From<JoinCode> for Given {
    fn from(code: JoinCode) -> Self {
        match code {
            JoinCode::Full(code) => Self::Code(code),
            JoinCode::Short(invite) => Self::Redeem(invite),
        }
    }
}

impl From<Key> for Given {
    fn from(key: Key) -> Self {
        Self::Key(key)
    }
}

/// A link's keys, one per direction, made by its handshake.
///
/// They are usable from any thread. Each message is sealed under the nonce it's given.
pub(super) type Keys = StatelessTransportState;

/// Which end of a handshake a run is.
#[derive(Clone, Copy)]
pub(super) enum End<'a> {
    /// The end that took the connection: a host or server, holding its key.
    Takes(&'a Key),
    /// The end that made it: a joiner or client, holding the session's code.
    Makes(&'a Code),
    Offers(&'a Key, &'a Offer),
    Redeems(&'a Guest),
}

/// Runs the handshake on `stream` as `end`, and returns the link's keys.
///
/// The maker writes the first message, and the taker can't read it without the code. The taker
/// answers with its key, which the maker checks against the code. Each message is a frame. Reads
/// wait as long as the stream's timeout.
///
/// Fails with:
///
/// - `InvalidData` at a first message that doesn't open, from a run of another session or from
///   something that isn't a run, or at an answer that doesn't open, as from a run that sends the
///   host's key but doesn't hold it;
/// - `PermissionDenied` at an answer whose key isn't the one the code names: a run with the code
///   that poses as the host;
/// - `UnexpectedEof` where the other end closed the connection, like an end that refuses this one
///   or has the most handshakes under way it takes;
/// - the stream's errors.
pub(super) fn handshake<S: Read + Write>(stream: &mut S, end: End<'_>) -> io::Result<Keys> {
    match end {
        End::Takes(key) => noise(stream, end, &key.code().key()),
        End::Makes(code) => noise(stream, end, &code.key()),
        End::Offers(key, offer) => offer.take(stream, key),
        End::Redeems(guest) => guest.join(stream),
    }
}

/// The handshake of a run that takes connections with `key`, for the session whose code is `code`:
/// a run with the code that poses as its host.
#[cfg(test)]
pub(super) fn posing<S: Read + Write>(stream: &mut S, code: &Code, key: &Key) -> io::Result<Keys> {
    noise(stream, End::Takes(key), &code.key())
}

/// First pairing binds Noise to SPAKE2. Every reconnect uses the pinned code.
fn noise<S: Read + Write>(stream: &mut S, end: End<'_>, psk: &[u8; 32]) -> io::Result<Keys> {
    let prologue = match end {
        End::Offers(..) | End::Redeems(_) => invite::PROLOGUE,
        End::Takes(_) | End::Makes(_) => PROLOGUE,
    };
    let key = match end {
        End::Takes(key) | End::Offers(key, _) => Some(key),
        End::Makes(_) | End::Redeems(_) => None,
    };
    let mut builder = Builder::new(PATTERN.parse().expect("a pattern snow knows"))
        .psk(0, psk)
        .and_then(|builder| builder.prologue(prologue));
    if let Some(key) = key {
        builder = builder.and_then(|builder| builder.local_private_key(&key.private));
    }
    let builder = builder.map_err(io::Error::other)?;
    let made = if key.is_some() {
        builder.build_responder()
    } else {
        builder.build_initiator()
    };
    let mut state = made.map_err(io::Error::other)?;
    // The first message is 48 bytes, the answer 96 (this module's root).
    let (mut message, mut payload) = ([0; 128], [0; 128]);
    let closed = |why: &str| io::Error::new(ErrorKind::UnexpectedEof, why.to_owned());
    if key.is_some() {
        let size =
            read_frame(stream, &mut message)?.ok_or_else(|| closed("it closed the connection"))?;
        state
            .read_message(&message[..size], &mut payload)
            .map_err(|_| {
                io::Error::new(ErrorKind::InvalidData, "it doesn't hold the session's code")
            })?;
        if let End::Offers(_, offer) = end {
            offer.claim()?;
        }
        let size = state
            .write_message(&[], &mut message)
            .map_err(io::Error::other)?;
        write_frame(stream, &message[..size])?;
    } else {
        let size = state
            .write_message(&[], &mut message)
            .map_err(io::Error::other)?;
        write_frame(stream, &message[..size])?;
        let size = read_frame(stream, &mut message)?.ok_or_else(|| {
            closed(
                "it closed the connection, as it does a run without the session's code, or one \
                 past the most handshakes it takes at once",
            )
        })?;
        state
            .read_message(&message[..size], &mut payload)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "its answer doesn't open"))?;
        // Noise has authenticated the answer under the PSK. Only a first pairing
        // learns the host here. A regular join and every reconnect already know it.
        let remote = state
            .get_remote_static()
            .map(Code::of)
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing host key"))?;
        match end {
            End::Makes(code) if *code == remote => {}
            End::Redeems(guest) if guest.pinned.set(remote).is_ok() => {}
            _ => {
                let why = "its key isn't the one the session's code names: it's a run given the code \
                           that poses as the host";
                return Err(io::Error::new(ErrorKind::PermissionDenied, why));
            }
        }
    }
    state
        .into_stateless_transport_mode()
        .map_err(io::Error::other)
}

/// Reads the other end's first frame from `stream`, and returns it as it came if it opens under
/// `keys`.
///
/// The end that took a connection reads it after the handshake. Only the end that made the keys
/// can seal it, so it shows the handshake wasn't a recorded first message played again. The frame
/// is returned whole, length first, for the link's [`Opened`] to read again.
///
/// Fails with:
///
/// - `InvalidData` at a frame that doesn't open;
/// - `UnexpectedEof` where the other end closed the connection;
/// - the stream's errors.
pub(super) fn first_frame(stream: &mut impl Read, keys: &Keys) -> io::Result<Vec<u8>> {
    let mut frame = vec![0; 2 + MOST];
    let size = read_frame(stream, &mut frame[2..])?
        .ok_or_else(|| io::Error::new(ErrorKind::UnexpectedEof, "it closed the connection"))?;
    let opened = keys.read_message(0, &frame[2..2 + size], &mut vec![0; MOST]);
    opened.map_err(|_| {
        let why = "its first frame doesn't open under the handshake's keys";
        io::Error::new(ErrorKind::InvalidData, why)
    })?;
    let length = u16::try_from(size).expect("a frame is at most 65,535 bytes");
    frame[..2].copy_from_slice(&length.to_be_bytes());
    Ok(frame[..2 + size].to_vec())
}

/// Reads a frame into `frame` and returns its length, or `None` if the stream ends between frames.
///
/// Fails with `UnexpectedEof` where the stream ends within a frame, and `InvalidData` for a frame
/// longer than `frame`.
fn read_frame(reader: &mut impl Read, frame: &mut [u8]) -> io::Result<Option<usize>> {
    let mut length = [0; 2];
    loop {
        match reader.read(&mut length[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    reader.read_exact(&mut length[1..])?;
    let size = usize::from(u16::from_be_bytes(length));
    let read = frame.get_mut(..size).ok_or_else(|| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("a frame of {size} bytes, past the most"),
        )
    })?;
    reader.read_exact(read)?;
    Ok(Some(size))
}

/// Writes `message` as a frame in one write.
///
/// One write keeps Nagle's algorithm from holding the message until the length is acknowledged.
fn write_frame(writer: &mut impl Write, message: &[u8]) -> io::Result<()> {
    let length = u16::try_from(message.len()).expect("a message is at most 65,535 bytes");
    writer.write_all(&[&length.to_be_bytes()[..], message].concat())
}

/// Writes texts to a stream in sealed frames, with nonces from 0, for the other end's [`Opened`].
pub(super) struct Sealer {
    keys: Arc<Keys>,
    nonce: u64,
    frame: Vec<u8>,
}

impl Sealer {
    pub(super) fn new(keys: Arc<Keys>) -> Self {
        Self {
            keys,
            nonce: 0,
            frame: vec![0; 2 + MOST],
        }
    }

    pub(super) fn write(&mut self, stream: &mut impl Write, text: &[u8]) -> io::Result<()> {
        for part in text.chunks(MOST - TAG) {
            let size = self
                .keys
                .write_message(self.nonce, part, &mut self.frame[2..])
                .map_err(io::Error::other)?;
            self.nonce += 1;
            let length = u16::try_from(size).expect("a message is at most 65,535 bytes");
            self.frame[..2].copy_from_slice(&length.to_be_bytes());
            stream.write_all(&self.frame[..2 + size])?;
        }
        Ok(())
    }
}

/// A `BufRead` of the texts the other end's [`Sealer`] wrote on `R`.
///
/// It opens frames as they come.
pub(super) struct Opened<R> {
    stream: R,
    keys: Arc<Keys>,
    nonce: u64,
    /// The frame last read, and its text up to `size`. The text from `at` on is unread.
    frame: Vec<u8>,
    text: Vec<u8>,
    at: usize,
    size: usize,
}

impl<R: Read> Opened<R> {
    pub(super) fn new(stream: R, keys: Arc<Keys>) -> Self {
        Self {
            stream,
            keys,
            nonce: 0,
            frame: vec![0; MOST],
            text: vec![0; MOST],
            at: 0,
            size: 0,
        }
    }
}

impl<R: Read> Read for Opened<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let text = self.fill_buf()?;
        let size = out.len().min(text.len());
        out[..size].copy_from_slice(&text[..size]);
        self.consume(size);
        Ok(size)
    }
}

/// Fails with `InvalidData` at a frame that doesn't open because it was forged or changed on the
/// way.
impl<R: Read> BufRead for Opened<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.at == self.size {
            let Some(size) = read_frame(&mut self.stream, &mut self.frame)? else {
                return Ok(&[]);
            };
            self.size = (self.keys)
                .read_message(self.nonce, &self.frame[..size], &mut self.text)
                .map_err(|_| {
                    let why = "a frame that doesn't open, forged or changed on the way";
                    io::Error::new(ErrorKind::InvalidData, why)
                })?;
            self.nonce += 1;
            self.at = 0;
        }
        Ok(&self.text[self.at..self.size])
    }

    fn consume(&mut self, amount: usize) {
        self.at = (self.at + amount).min(self.size);
    }
}

/// Seals `text` under `keys` with `nonce` into `packet`.
///
/// `text` is at most `MOST - TAG` bytes. `packet` holds the nonce, then the sealed text.
pub(super) fn seal_packet(keys: &Keys, nonce: u64, text: &[u8], packet: &mut Vec<u8>) {
    packet.clear();
    packet.extend_from_slice(&nonce.to_be_bytes());
    packet.resize(SEALED + text.len(), 0);
    let sealed = keys.write_message(nonce, text, &mut packet[8..]);
    sealed.expect("a packet's text is fewer bytes than a message's");
}

/// Opens `packet` ([`seal_packet`]) into `out`, returning its nonce.
///
/// Reuses `out`'s allocation. Returns `None` if the packet doesn't open, like one forged, changed
/// on the way or sealed under other keys.
pub(super) fn open_packet_into(keys: &Keys, packet: &[u8], out: &mut Vec<u8>) -> Option<u64> {
    let (nonce, sealed) = packet.split_first_chunk::<8>()?;
    let nonce = u64::from_be_bytes(*nonce);
    let len = sealed.len().checked_sub(TAG)?;
    out.clear();
    out.resize(len, 0);
    let size = keys.read_message(nonce, sealed, out).ok()?;
    out.truncate(size);
    Some(nonce)
}

/// Opens `packet` ([`seal_packet`]) and returns its nonce and text.
///
/// Returns `None` if the packet doesn't open, like one forged, changed on the way or sealed under
/// other keys.
#[cfg(test)]
pub(super) fn open_packet(keys: &Keys, packet: &[u8]) -> Option<(u64, Vec<u8>)> {
    let mut text = Vec::new();
    let nonce = open_packet_into(keys, packet, &mut text)?;
    Some((nonce, text))
}

/// The nonces of the packets a link has taken, kept in a window like IPsec and WireGuard (RFC
/// 6479).
///
/// The window holds the newest nonce, and which of the 127 before it were taken.
///
/// - A replayed packet is dropped.
/// - A packet out of order within the window is taken.
/// - A packet further behind is dropped too, because a later packet carries what it did.
#[derive(Default)]
pub(super) struct Replays {
    newest: Option<u64>,
    /// A bit for the newest (lowest) and each of the 127 before it, set for those taken.
    taken: u128,
}

impl Replays {
    /// Whether to take `nonce`, of a packet that opened, and takes it if so.
    ///
    /// A nonce is taken if it is [`PACKETS`] or past, wasn't taken before, and is less than 128
    /// behind the newest.
    pub(super) fn fresh(&mut self, nonce: u64) -> bool {
        if nonce < PACKETS {
            return false;
        }
        let Some(newest) = self.newest.filter(|&newest| nonce <= newest) else {
            let ahead = self.newest.map_or(u64::MAX, |newest| nonce - newest);
            let kept = if ahead < 128 { self.taken << ahead } else { 0 };
            self.taken = kept | 1;
            self.newest = Some(nonce);
            return true;
        };
        let behind = newest - nonce;
        let bit = 1u128.checked_shl(behind.try_into().unwrap_or(u32::MAX));
        match bit {
            Some(bit) if self.taken & bit == 0 => {
                self.taken |= bit;
                true
            }
            _ => false,
        }
    }
}

/// The ends of a loopback connection (maker, then taker) with their keys, the taker holding
/// [`TESTED`] and the maker its code.
#[cfg(test)]
pub(super) fn linked() -> [(std::net::TcpStream, Keys); 2] {
    linked_by(&TESTED.code(), &TESTED).map(|end| end.expect("a handshake"))
}

/// Like [`linked`], with the maker given `making` and the taker `taking`.
///
/// Each end may fail instead.
#[cfg(test)]
pub(super) fn linked_by(
    making: &Code,
    taking: &Key,
) -> [io::Result<(std::net::TcpStream, Keys)>; 2] {
    linked_through(making, |stream| handshake(stream, End::Takes(taking)))
}

/// Like [`linked_by`], with the taker's handshake `taking`.
#[cfg(test)]
pub(super) fn linked_through(
    making: &Code,
    taking: impl FnOnce(&mut std::net::TcpStream) -> io::Result<Keys>,
) -> [io::Result<(std::net::TcpStream, Keys)>; 2] {
    linked_ends(End::Makes(making), taking)
}

#[cfg(test)]
fn linked_ends(
    making: End<'_>,
    taking: impl FnOnce(&mut std::net::TcpStream) -> io::Result<Keys>,
) -> [io::Result<(std::net::TcpStream, Keys)>; 2] {
    use std::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind("127.0.0.1:0").expect("listening");
    let at = listener.local_addr().expect("an address");
    std::thread::scope(|scope| {
        let made = scope.spawn(|| {
            let mut stream = TcpStream::connect(at)?;
            handshake(&mut stream, making).map(|keys| (stream, keys))
        });
        let (mut stream, _) = listener.accept().expect("accepted");
        // At a refusal, this end drops before the other end is awaited. The other end then reads
        // the close.
        let took = taking(&mut stream).map(|keys| (stream, keys));
        [made.join().expect("made"), took]
    })
}

/// The tests' host key, whose code keys their sessions.
#[cfg(test)]
pub(crate) const TESTED: Key = Key {
    private: *b"tested run's key, made for tests",
    // X25519 of the private half, as `Key::of` makes it and a test checks.
    public: [
        0x82, 0xab, 0xdd, 0x04, 0x4c, 0x0c, 0x6f, 0xb6, 0xee, 0xa1, 0x4b, 0xb9, 0x9f, 0xf0, 0x8f,
        0x34, 0x26, 0x20, 0x9f, 0x9d, 0xfe, 0x46, 0x56, 0xb5, 0x1b, 0x1e, 0x51, 0x17, 0x9f, 0x5d,
        0xc4, 0x55,
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    /// A code is written in fours and read back in any case.
    ///
    /// Reading treats `I`, `L` and `O` as `1`, `1` and `0`, and spaces as hyphens. 19 or 21
    /// symbols, or a `U`, isn't a code.
    #[test]
    fn a_code_reads_back_as_it_s_written() {
        let code = Code(0x39e8_5137_4b1f_a69b_5d42_c0de);
        let written = code.to_string();
        assert_eq!(written, "0EF8-A4VM-P7X6-KDEM-5G6Y");
        assert_eq!(written.parse(), Ok(code));
        assert_eq!("0ef8 a4vm p7x6 kdem 5g6y".parse(), Ok(code));
        assert_eq!(
            Code::from_str("0000-1111-0000-1111-0101"),
            "oOoo-IiLl-OOOO-1lI1-O1o1".parse()
        );
        let all = "ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ".parse::<Code>().expect("a code");
        assert_eq!(all, Code((1 << BITS) - 1));
        assert_eq!(all.to_string(), "ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ");
        for wrong in [
            "0EF8-A4VM-P7X6-KDEM-5G6",
            "0EF8-A4VM-P7X6-KDEM-5G6Y2",
            "0EF8-A4VM-P7X6-KDEM-5G6U",
            "0EF8-A4VM-P7X6-KDEM",
            "",
        ] {
            assert!(wrong.parse::<Code>().is_err(), "{wrong}");
        }
        assert_eq!(format!("{code:?}"), "Code(..)");
    }

    /// A key's code is the same each time, and another key's is another. A key made from the OS's
    /// randomness is its own.
    ///
    /// A key's file keeps it: the run that makes the file and each run that reads it after have
    /// one key, and so one code. A file that holds no key isn't taken for one, and is left as it
    /// was. Neither a key's `Debug` nor a refusal shows a key.
    #[test]
    fn a_key_names_its_code_and_its_file_keeps_it() {
        assert_eq!(Key::of(TESTED.private).public, TESTED.public);
        let made = Key::make().expect("a key");
        assert_ne!(made.code(), TESTED.code());
        assert_eq!(made.code(), Key::of(made.private).code());
        assert_eq!(format!("{made:?}"), "Key(..)");

        let scratch = crate::dirs::tests::Scratch::new("key-file");
        let path = scratch.0.join("keys").join("session.key");
        let unread = Key::read(&path).expect_err("nothing there");
        assert_eq!(unread.kind(), ErrorKind::NotFound);
        let (kept, was_made) = Key::keep(&path).expect("made");
        assert!(was_made);
        let (again, was_made) = Key::keep(&path).expect("read");
        assert!(!was_made);
        assert_eq!(again.code(), kept.code());
        assert_eq!(Key::read(&path).expect("read").code(), kept.code());
        let text = std::fs::read_to_string(&path).expect("its file");
        assert_eq!(text.len(), 65, "64 hex digits and a line break");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("its file")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        }
        let not_a_key = scratch.0.join("not.key");
        for held in ["", "secret 0123", &"g".repeat(64), &"a".repeat(66)] {
            std::fs::write(&not_a_key, held).expect("written");
            let refused = Key::keep(&not_a_key).expect_err("not a key");
            assert_eq!(refused.kind(), ErrorKind::InvalidData, "{held}");
            if !held.is_empty() {
                assert!(!refused.to_string().contains(held), "{refused}");
            }
            assert_eq!(std::fs::read_to_string(&not_a_key).expect("kept"), held);
        }
        std::fs::write(&not_a_key, format!("  {}\r\n", "0f".repeat(32))).expect("written");
        assert_eq!(
            Key::read(&not_a_key).expect("a key").code(),
            Key::of([0x0f; 32]).code()
        );
    }

    /// A code's room at a relay is its own and the same each time; another code has another room.
    ///
    /// The room holds none of the code's key. The relay sees the room and mustn't learn the key.
    #[test]
    fn a_code_s_room_is_its_own_and_not_its_key() {
        let code = TESTED.code();
        let other = Code(0);
        assert_eq!(code.room(), code.room());
        assert_ne!(code.room(), other.room());
        let key = code.key();
        assert!(key.windows(16).all(|part| part != code.room().0), "{key:?}");
    }

    /// Each nonce from [`PACKETS`] on is taken once.
    ///
    /// A nonce 127 behind the newest is taken, and one 128 behind isn't. After a jump ahead, the
    /// window moves with it.
    #[test]
    fn replays_take_each_packet_s_nonce_once() {
        let mut replays = Replays::default();
        assert!(!replays.fresh(PACKETS - 1));
        assert!(replays.fresh(PACKETS + 200));
        assert!(!replays.fresh(PACKETS + 200));
        assert!(replays.fresh(PACKETS + 200 - 127));
        assert!(!replays.fresh(PACKETS + 200 - 127));
        assert!(!replays.fresh(PACKETS + 200 - 128));
        assert!(replays.fresh(PACKETS + 201));
        assert!(replays.fresh(PACKETS + 199));
        // The window moves with a jump, and keeps the nonces still within it.
        assert!(replays.fresh(PACKETS + 300));
        assert!(!replays.fresh(PACKETS + 201));
        assert!(replays.fresh(PACKETS + 250));
        assert!(!replays.fresh(PACKETS + 250));
        assert!(replays.fresh(u64::MAX - 1));
        assert!(!replays.fresh(PACKETS + 300));
    }

    /// Ends given the same code make keys that open the frames and packets the other end seals.
    ///
    /// Given different codes, the end that took the connection refuses the first message. The end
    /// that made the connection finds it closed.
    #[test]
    fn a_handshake_keys_its_link_by_the_code() {
        let [(_, making), (_, taking)] = linked();
        let (making, taking) = (Arc::new(making), Arc::new(taking));
        let mut stream = Vec::new();
        let mut sealer = Sealer::new(Arc::clone(&making));
        let long = "x".repeat(MOST * 2);
        for text in ["hello\n", long.as_str(), "end\n"] {
            sealer.write(&mut stream, text.as_bytes()).expect("written");
        }
        let mut opened = String::new();
        Opened::new(&stream[..], Arc::clone(&taking))
            .read_to_string(&mut opened)
            .expect("opened");
        assert_eq!(opened, format!("hello\n{long}end\n"));
        // Nothing of the text shows.
        assert!(!stream.windows(5).any(|bytes| bytes == b"hello"));
        // A frame changed on the way ends the stream.
        let mut changed = stream.clone();
        changed[5] ^= 1;
        let error = Opened::new(&changed[..], Arc::clone(&taking))
            .read_to_string(&mut String::new())
            .expect_err("refused");
        assert_eq!(error.kind(), ErrorKind::InvalidData);

        let mut packet = Vec::new();
        seal_packet(&making, PACKETS, b"a 0 0 0 - 0 - -\n", &mut packet);
        assert_eq!(packet.len(), SEALED + 16);
        let opened = open_packet(&taking, &packet);
        assert_eq!(opened, Some((PACKETS, b"a 0 0 0 - 0 - -\n".to_vec())));
        // Sent back to its sender, changed, or under another nonce, it doesn't open.
        assert_eq!(open_packet(&making, &packet), None);
        let mut changed = packet.clone();
        changed[12] ^= 1;
        assert_eq!(open_packet(&taking, &changed), None);
        changed = packet.clone();
        changed[7] ^= 1;
        assert_eq!(open_packet(&taking, &changed), None);
        assert_eq!(open_packet(&taking, &packet[..SEALED - 1]), None);

        let other = Code(7);
        let [Err(made), Err(took)] = linked_by(&other, &TESTED) else {
            panic!("a run of another code was taken");
        };
        assert_eq!(took.kind(), ErrorKind::InvalidData, "{took}");
        assert_eq!(made.kind(), ErrorKind::UnexpectedEof, "{made}");
    }

    /// A joiner refuses a run that holds the session's code but not the key it names, whatever key
    /// that run takes connections with.
    ///
    /// Such a run reads the first message and answers it, because it holds the code. Its answer
    /// opens, but its key isn't the code's. The joiner refuses it before it seals a frame, so that
    /// run never takes a link. A joiner given that run's own code instead meets the host, which
    /// refuses it as any run without the session's code.
    #[test]
    fn a_joiner_refuses_a_run_with_the_code_but_another_key() {
        let poser = Key::make().expect("a key");
        let code = TESTED.code();
        let [Err(made), took] = linked_through(&code, |stream| posing(stream, &code, &poser))
        else {
            panic!("a run that poses as the host was taken for it");
        };
        assert_eq!(made.kind(), ErrorKind::PermissionDenied, "{made}");
        assert!(made.to_string().contains("poses as the host"), "{made}");
        let (mut stream, keys) = took.expect("its own part of the handshake");
        // It never learns of the refusal in its handshake. Its first frame shows the joiner made
        // no link: none comes.
        stream
            .set_read_timeout(Some(super::super::tests::PATIENCE))
            .expect("a timeout");
        let never = first_frame(&mut stream, &keys).expect_err("no frame");
        assert_eq!(never.kind(), ErrorKind::UnexpectedEof, "{never}");
        let [Err(made), Err(took)] = linked_by(&poser.code(), &TESTED) else {
            panic!("a run of another code was taken");
        };
        assert_eq!(took.kind(), ErrorKind::InvalidData, "{took}");
        assert_eq!(made.kind(), ErrorKind::UnexpectedEof, "{made}");
    }

    /// A stream that reads `input` and keeps what's written to it, as the other end of a
    /// handshake.
    struct Duplex<'i> {
        input: &'i [u8],
        written: Vec<u8>,
    }

    impl Read for Duplex<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.input.read(out)
        }
    }

    impl Write for Duplex<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.written.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Either end of a handshake refuses messages that aren't the other's without a panic, at any
    /// bytes. Only the messages as sent complete it.
    ///
    /// The messages are the maker's first, 48 bytes, and the taker's answer, 96 bytes with its
    /// sealed key, each as a frame. Changes to the answer's sealed key fail like any other.
    #[test]
    fn hostile_handshake_messages_fail_without_a_panic() {
        let code = TESTED.code();
        // The maker's first message, as it writes it before it waits for the answer.
        let mut maker = Duplex {
            input: &[],
            written: Vec::new(),
        };
        let closed = handshake(&mut maker, End::Makes(&code)).expect_err("no answer");
        assert_eq!(closed.kind(), ErrorKind::UnexpectedEof);
        let first = maker.written;
        assert_eq!(first.len(), 2 + 48);
        // The taker's answer to it.
        let mut taker = Duplex {
            input: &first,
            written: Vec::new(),
        };
        handshake(&mut taker, End::Takes(&TESTED)).expect("taken");
        let answer = taker.written;
        assert_eq!(answer.len(), 2 + 96);
        let mut taken = 0;
        let most = |len: usize| (64 << 10) + 4 * len as u64;
        crate::mutation::fuzz(4, &[&first], 3000, most, |input| {
            let mut taker = Duplex {
                input,
                written: Vec::new(),
            };
            taken += usize::from(handshake(&mut taker, End::Takes(&TESTED)).is_ok());
        });
        // The corpus's own first message, and those with only bytes after it.
        assert!(taken >= 1, "{taken}");
        // Never the maker's: its keys are made anew, so no answer recorded before opens. Each
        // maker makes its key first, which takes most of a millisecond in a debug build.
        crate::mutation::fuzz(5, &[&answer], 500, most, |input| {
            let mut maker = Duplex {
                input,
                written: Vec::new(),
            };
            assert!(handshake(&mut maker, End::Makes(&code)).is_err());
        });
    }

    /// A link's stream of sealed frames, and its packets, are opened or refused without a panic at
    /// any bytes. A frame's length names at most the frame's room, which is made once.
    #[test]
    fn hostile_frames_and_packets_fail_without_a_panic() {
        let [(_, making), (_, taking)] = linked();
        let (making, taking) = (Arc::new(making), Arc::new(taking));
        let mut stream = Vec::new();
        let mut sealer = Sealer::new(Arc::clone(&making));
        for text in ["hello\tgg-lockstep 15\tTested\n", "k\nt 5\n", "end\n"] {
            sealer.write(&mut stream, text.as_bytes()).expect("written");
        }
        let mut packets = Vec::new();
        for (nonce, text) in [
            (PACKETS, &b"\x01a 0 0 0 - 0 - -\n"[..]),
            (PACKETS + 9, b"\x04"),
        ] {
            let mut packet = Vec::new();
            seal_packet(&making, nonce, text, &mut packet);
            packets.push(packet);
        }
        let mut lines = 0;
        // An opened stream makes room for a frame and its text: twice 64 KiB.
        let most = |len: usize| (256 << 10) + 4 * len as u64;
        crate::mutation::fuzz(6, &[&stream], 3000, most, |input| {
            let mut opened = Opened::new(input, Arc::clone(&taking));
            while let Ok(Some(_)) = super::super::link::read_line(&mut opened, 1 << 10) {
                lines += 1;
            }
        });
        assert!(lines >= 4, "{lines}");
        let mut fresh = 0;
        let corpus: Vec<&[u8]> = packets.iter().map(Vec::as_slice).collect();
        crate::mutation::fuzz(7, &corpus, 3000, most, |input| {
            let mut replays = Replays::default();
            if let Some((nonce, _)) = open_packet(&taking, input) {
                fresh += usize::from(replays.fresh(nonce));
            }
        });
        assert!(fresh >= 2, "{fresh}");
        let codes = [
            "0EF8-A4VM-P7X6-KDEM-5G6Y".as_bytes(),
            b"0ef8 a4vm p7x6 kdem 5g6y",
        ];
        let read = |input: &[u8]| {
            if let Ok(text) = std::str::from_utf8(input) {
                let _ = text.parse::<Code>();
            }
        };
        crate::mutation::fuzz(8, &codes, 3000, |_| 1 << 10, read);
    }
}
