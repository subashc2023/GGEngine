//! What keeps a session to the runs given its code
//! ([Networking](../../../../ARCHITECTURE.md#networking)):
//!
//! - The code.
//! - The Noise `NNpsk0` handshake, through `snow`. The handshake opens each connection, is keyed
//!   by the code, and makes the link's keys.
//! - The stream's frames and the packets, sealed under those keys.
//!
//! Stream nonces count from 0 each way, and packets' nonces count from [`PACKETS`]. So no two
//! messages share a nonce under a key.
//!
//! A frame is its length, 2 bytes big-endian, then its sealed text. Together they are at most
//! 65,535 bytes, like a Noise message. A packet is its nonce, 8 bytes big-endian, then its sealed
//! text. A packet is [`SEALED`] bytes more than its text. A packet that doesn't open, or whose
//! nonce came before, is dropped ([`Replays`]). A frame that doesn't open ends its stream.

use std::fmt::{self, Write as _};
use std::io::{self, BufRead, ErrorKind, Read, Write};
use std::str::FromStr;
use std::sync::Arc;

use gg_relay::Room;
use snow::params::HashChoice;
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::{Builder, StatelessTransportState};

/// The handshake's Noise pattern: NN, with the code's key mixed in before the first message.
///
/// In NN, each end's key is made only for the connection. Mixing the code's key in before the
/// first message (`psk0`) lets the end that took the connection refuse a run without the code at
/// the first message, before any work of its own. X25519, ChaCha20-Poly1305 and BLAKE2s are fast
/// without the CPU's AES instructions.
///
/// The first message holds nothing fresh, so one recorded on the way passes again. So that end
/// counts the connection only once its first frame opens ([`first_frame`]).
const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";

/// The prologue both ends' handshakes are bound to.
///
/// A later version of these formats changes it.
const PROLOGUE: &[u8] = b"gg-engine session 1";

/// The keys of the code's two HMACs: the code's own key (Noise's pre-shared key) and its room's at
/// a relay.
///
/// The keys differ, so the code's key can't be found from the room.
const CODE_KEY: &[u8] = b"gg-engine session code";
const ROOM_KEY: &[u8] = b"gg-engine relay room";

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

/// A session's code, given to each of its runs, that keys its links.
///
/// A code is 80 random bits, written as 16 of [`SYMBOLS`] in fours, as `7KQ2-9XMB-4TZD-P0WH`. Its
/// `Debug` writes none of it, because the code is the session's key.
///
/// 80 bits suffice. A first message recorded on the path lets someone test codes against it
/// offline, a microsecond each. At 10¹⁰ a second, 2⁸⁰ codes take some 10¹⁴ s. Each handshake's
/// keys also come from both ends' keys made for it, so a code found later opens no earlier link.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Code([u8; 10]);

impl Code {
    /// Makes a code from the OS's randomness, like Noise's own keys.
    ///
    /// Fails if the OS gives none.
    pub(crate) fn make() -> io::Result<Self> {
        let mut bytes = [0; 10];
        random(&mut bytes)?;
        Ok(Self(bytes))
    }

    fn key(&self) -> [u8; 32] {
        self.hmac(CODE_KEY)
    }

    /// The session's room at a relay, where its runs find each other.
    ///
    /// The room is the first 16 bytes of the code's HMAC-BLAKE2s under [`ROOM_KEY`]. A relay, and
    /// anyone on the path to it, sees the room. From the room, they can't find the code or its key
    /// (an HMAC under another key).
    pub(crate) fn room(&self) -> Room {
        let hmac = self.hmac(ROOM_KEY);
        Room(hmac[..16].try_into().expect("32 bytes"))
    }

    fn hmac(&self, key: &[u8]) -> [u8; 32] {
        let mut hash = DefaultResolver
            .resolve_hash(&HashChoice::Blake2s)
            .expect("snow's resolver has BLAKE2s, as its `use-blake2` feature is on");
        let mut hmac = [0; 32];
        hash.hmac(key, &self.0, &mut hmac);
        hmac
    }
}

/// Reads 16 symbols in any case. `I` and `L` read as `1`, `O` as `0`, and hyphens and spaces are
/// skipped.
impl FromStr for Code {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (mut bits, mut symbols) = (0u128, 0);
        for symbol in text.chars() {
            let value = match symbol.to_ascii_uppercase() {
                '-' | ' ' => continue,
                'I' | 'L' => 1,
                'O' => 0,
                upper => {
                    (SYMBOLS.iter().position(|&of| char::from(of) == upper)).ok_or_else(|| {
                        format!("`{symbol}` isn't one of its symbols, the digits and letters but U")
                    })?
                }
            };
            symbols += 1;
            bits = bits << 5 | value as u128;
        }
        if symbols != 16 {
            return Err(format!("it has {symbols} symbols, and a code 16"));
        }
        let bytes = bits.to_be_bytes();
        Ok(Self(bytes[6..].try_into().expect("16 bytes less 6")))
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut bytes = [0; 16];
        bytes[6..].copy_from_slice(&self.0);
        let bits = u128::from_be_bytes(bytes);
        for at in 0..16 {
            if at > 0 && at % 4 == 0 {
                f.write_char('-')?;
            }
            let value = (bits >> (75 - 5 * at)) & 31;
            f.write_char(char::from(SYMBOLS[value as usize]))?;
        }
        Ok(())
    }
}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Code(..)")
    }
}

/// A link's keys, one per direction, made by its handshake.
///
/// They are usable from any thread. Each message is sealed under the nonce it's given.
pub(super) type Keys = StatelessTransportState;

/// Runs the handshake on `stream` keyed by `code`, and returns the link's keys.
///
/// This end is the one that made the connection, or, if `accepted`, the one that took it. The
/// maker writes the first message, and the other end can't read it without the code. The other end
/// answers. Each message is a frame. Reads wait as long as the stream's timeout.
///
/// Fails with:
///
/// - `InvalidData` at a first message that doesn't open, from a run of another session or from
///   something that isn't a run, or at an answer that doesn't open;
/// - `UnexpectedEof` where the other end closed the connection, like an end that refuses this one
///   or has the most handshakes under way it takes;
/// - the stream's errors.
pub(super) fn handshake<S: Read + Write>(
    stream: &mut S,
    code: &Code,
    accepted: bool,
) -> io::Result<Keys> {
    let key = code.key();
    let builder = Builder::new(PATTERN.parse().expect("a pattern snow knows"))
        .psk(0, &key)
        .and_then(|builder| builder.prologue(PROLOGUE))
        .map_err(io::Error::other)?;
    let made = if accepted {
        builder.build_responder()
    } else {
        builder.build_initiator()
    };
    let mut state = made.map_err(io::Error::other)?;
    // Each message is 48 bytes: a key and an empty payload's tag.
    let (mut message, mut payload) = ([0; 64], [0; 64]);
    let closed = |why: &str| io::Error::new(ErrorKind::UnexpectedEof, why.to_owned());
    if accepted {
        let size =
            read_frame(stream, &mut message)?.ok_or_else(|| closed("it closed the connection"))?;
        state
            .read_message(&message[..size], &mut payload)
            .map_err(|_| {
                io::Error::new(ErrorKind::InvalidData, "it doesn't hold the session's code")
            })?;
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

/// Opens `packet` ([`seal_packet`]) and returns its nonce and text.
///
/// Returns `None` if the packet doesn't open, like one forged, changed on the way or sealed under
/// other keys.
pub(super) fn open_packet(keys: &Keys, packet: &[u8]) -> Option<(u64, Vec<u8>)> {
    let (nonce, sealed) = packet.split_first_chunk::<8>()?;
    let nonce = u64::from_be_bytes(*nonce);
    let mut text = vec![0; sealed.len().checked_sub(TAG)?];
    let size = keys.read_message(nonce, sealed, &mut text).ok()?;
    text.truncate(size);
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

/// The ends of a loopback connection (maker, then taker) with their keys, keyed by [`TESTED`].
#[cfg(test)]
pub(super) fn linked() -> [(std::net::TcpStream, Keys); 2] {
    linked_by(&TESTED, &TESTED).map(|end| end.expect("a handshake"))
}

/// Like [`linked`], with the maker given `making` and the taker `taking`.
///
/// Each end may fail instead.
#[cfg(test)]
pub(super) fn linked_by(
    making: &Code,
    taking: &Code,
) -> [io::Result<(std::net::TcpStream, Keys)>; 2] {
    use std::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind("127.0.0.1:0").expect("listening");
    let at = listener.local_addr().expect("an address");
    std::thread::scope(|scope| {
        let made = scope.spawn(|| {
            let mut stream = TcpStream::connect(at)?;
            handshake(&mut stream, making, false).map(|keys| (stream, keys))
        });
        let (mut stream, _) = listener.accept().expect("accepted");
        // At a refusal, this end drops before the other end is awaited. The other end then reads
        // the close.
        let took = handshake(&mut stream, taking, true).map(|keys| (stream, keys));
        [made.join().expect("made"), took]
    })
}

#[cfg(test)]
pub(crate) const TESTED: Code = Code(*b"tested run");

#[cfg(test)]
mod tests {
    use super::*;

    /// A code is written in fours and read back in any case.
    ///
    /// Reading treats `I`, `L` and `O` as `1`, `1` and `0`, and spaces as hyphens. 15 or 17
    /// symbols, or a `U`, isn't a code.
    #[test]
    fn a_code_reads_back_as_it_s_written() {
        let code = Code([0x39, 0xe8, 0x51, 0x37, 0x4b, 0x1f, 0xa6, 0x9b, 0x5d, 0x42]);
        let written = code.to_string();
        assert_eq!(written, "77M5-2DTB-3YK9-PQA2");
        assert_eq!(written.parse(), Ok(code));
        assert_eq!("77m5 2dtb 3yk9 pqa2".parse(), Ok(code));
        assert_eq!(
            Code::from_str("0000-1111-0000-1111"),
            "oOoo-IiLl-OOOO-1lI1".parse()
        );
        let all = "ZZZZ-ZZZZ-ZZZZ-ZZZZ".parse::<Code>().expect("a code");
        assert_eq!(all, Code([0xff; 10]));
        assert_eq!(all.to_string(), "ZZZZ-ZZZZ-ZZZZ-ZZZZ");
        for wrong in [
            "77M5-2DTB-3YK9-PQA",
            "77M5-2DTB-3YK9-PQA22",
            "77M5-2DTB-3YK9-PQAU",
            "",
        ] {
            assert!(wrong.parse::<Code>().is_err(), "{wrong}");
        }
        assert_eq!(format!("{code:?}"), "Code(..)");
        // Made from the OS's randomness, each its own.
        assert_ne!(Code::make().expect("a code"), Code::make().expect("a code"));
    }

    /// A code's room at a relay is its own and the same each time; another code has another room.
    ///
    /// The room holds none of the code's key. The relay sees the room and mustn't learn the key.
    #[test]
    fn a_code_s_room_is_its_own_and_not_its_key() {
        let code = Code([0x39, 0xe8, 0x51, 0x37, 0x4b, 0x1f, 0xa6, 0x9b, 0x5d, 0x42]);
        let other = Code([0; 10]);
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

        let other = Code(*b"other run!");
        let [Err(made), Err(took)] = linked_by(&other, &TESTED) else {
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
    #[test]
    fn hostile_handshake_messages_fail_without_a_panic() {
        // The maker's first message, as it writes it before it waits for the answer.
        let mut maker = Duplex {
            input: &[],
            written: Vec::new(),
        };
        let closed = handshake(&mut maker, &TESTED, false).expect_err("no answer");
        assert_eq!(closed.kind(), ErrorKind::UnexpectedEof);
        let first = maker.written;
        // The taker's answer to it.
        let mut taker = Duplex {
            input: &first,
            written: Vec::new(),
        };
        handshake(&mut taker, &TESTED, true).expect("taken");
        let answer = taker.written;
        let mut taken = 0;
        let most = |len: usize| (64 << 10) + 4 * len as u64;
        crate::mutation::fuzz(4, &[&first], 3000, most, |input| {
            let mut taker = Duplex {
                input,
                written: Vec::new(),
            };
            taken += usize::from(handshake(&mut taker, &TESTED, true).is_ok());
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
            assert!(handshake(&mut maker, &TESTED, false).is_err());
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
        for text in ["hello\tgg-lockstep 14\tTested\n", "k\nt 5\n", "end\n"] {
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
        let codes = ["77M5-2DTB-3YK9-PQA2".as_bytes(), b"77m5 2dtb 3yk9 pqa2"];
        let read = |input: &[u8]| {
            if let Ok(text) = std::str::from_utf8(input) {
                let _ = text.parse::<Code>();
            }
        };
        crate::mutation::fuzz(8, &codes, 3000, |_| 1 << 10, read);
    }
}
