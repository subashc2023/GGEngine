//! A one-use invitation to a pair, through a TLS relay.
//!
//! Five symbols route the connection. The other seven never go to the relay. SPAKE2's
//! 32-byte result keys Noise for the first connection. Only its authenticated answer
//! reveals the host's public key, which the joiner pins for ordinary Noise reconnects.
//!
//! The joiner writes one byte: 1 to pair, 0 to reconnect. Pairing exchanges the two
//! 33-byte messages of RustCrypto's SPAKE2 (Ed25519Group), joiner A and host B.
//! Nothing here changes a regular session's wire format or lets it accept an invitation.

use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gg_relay::Room;
use rand_chacha::{ChaCha20Rng, rand_core::SeedableRng};
use spake2::{Ed25519Group, Identity, Password, Spake2};

use super::{Code, End, Key, Keys, hmac, noise, random, symbols, write_symbols};

const SYMBOLS: u32 = 12;
const LIFETIME: Duration = Duration::from_secs(300);
const ATTEMPTS: u8 = 5;
pub(super) const PROLOGUE: &[u8] = b"gg-engine invitation 1";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Invite(u64);

impl Invite {
    pub(crate) fn make() -> io::Result<Self> {
        let mut bytes = [0; 8];
        random(&mut bytes)?;
        Ok(Self(u64::from_be_bytes(bytes) >> 4))
    }

    fn room(self) -> Room {
        let route = (self.0 >> 35).to_be_bytes();
        let name = hmac(b"gg-engine invitation room 1", &route);
        Room(name[..16].try_into().expect("32 bytes"))
    }

    fn exchange(self, stream: &mut (impl Read + Write), host: bool) -> io::Result<[u8; 32]> {
        let mut seed = [0; 32];
        random(&mut seed)?;
        let rng = ChaCha20Rng::from_seed(seed);
        let password = Password::new(self.0.to_be_bytes());
        let a = Identity::new(b"gg-engine invitation 1 joiner");
        let b = Identity::new(b"gg-engine invitation 1 host");
        let (state, message) = if host {
            Spake2::<Ed25519Group>::start_b_with_rng(&password, &a, &b, rng)
        } else {
            Spake2::<Ed25519Group>::start_a_with_rng(&password, &a, &b, rng)
        };
        stream.write_all(&message)?;
        let mut other = [0; 33];
        stream.read_exact(&mut other)?;
        let key = state.finish(&other).map_err(|_| refused())?;
        key.try_into().map_err(|_| refused())
    }
}

impl fmt::Debug for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Invite(..)")
    }
}

/// What a player can type. An invitation is never a Noise key or a normal session code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum JoinCode {
    Full(Code),
    Short(Invite),
}

impl FromStr for JoinCode {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (bits, count) = symbols(text)?;
        match count {
            SYMBOLS => Ok(Self::Short(Invite(bits as u64))),
            super::WRITTEN => Ok(Self::Full(Code(bits))),
            _ => Err("expected 12 invitation symbols or 20 session symbols".into()),
        }
    }
}

impl fmt::Display for JoinCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full(code) => code.fmt(f),
            Self::Short(invite) => write_symbols(f, u128::from(invite.0), SYMBOLS),
        }
    }
}

fn refused() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "can't pair with this invitation")
}

/// One budget per registration, shared by parallel handshakes and across relay reconnects.
pub(in crate::net) struct Offer {
    code: Invite,
    until: Instant,
    budget: Mutex<Budget>,
}

#[derive(Default)]
struct Budget {
    started: u8,
    failed: u8,
    claimed: bool,
}

impl Offer {
    pub(in crate::net) fn new(code: Invite) -> Self {
        Self {
            code,
            until: Instant::now() + LIFETIME,
            budget: Mutex::default(),
        }
    }

    pub(in crate::net) fn room(&self) -> Room {
        self.code.room()
    }

    fn budget(&self) -> MutexGuard<'_, Budget> {
        self.budget.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A host can share its invitation only while another attempt can start.
    pub(in crate::net) fn available(&self) -> bool {
        let budget = self.budget();
        !budget.claimed && budget.started < ATTEMPTS && Instant::now() < self.until
    }

    /// A fifth attempt in flight can still succeed. Never retire a claimed room.
    pub(in crate::net) fn expired(&self) -> bool {
        let budget = self.budget();
        !budget.claimed && (budget.failed == ATTEMPTS || Instant::now() >= self.until)
    }

    pub(super) fn take(&self, stream: &mut (impl Read + Write), key: &Key) -> io::Result<Keys> {
        let mut mode = [0];
        stream.read_exact(&mut mode)?;
        {
            let mut budget = self.budget();
            if mode[0] == 0 && budget.claimed {
                drop(budget);
                return super::handshake(stream, End::Takes(key));
            }
            if mode[0] != 1
                || budget.claimed
                || budget.started == ATTEMPTS
                || Instant::now() >= self.until
            {
                return Err(refused());
            }
            budget.started += 1;
        }
        let result = self
            .code
            .exchange(stream, true)
            .and_then(|psk| noise(stream, End::Offers(key, self), &psk));
        if result.is_err() {
            self.budget().failed += 1;
        }
        result
    }

    /// Only after the joiner's Noise message authenticates, before releasing our static key.
    pub(super) fn claim(&self) -> io::Result<()> {
        let mut budget = self.budget();
        if budget.claimed || Instant::now() >= self.until {
            return Err(refused());
        }
        budget.claimed = true;
        Ok(())
    }
}

/// A guest tries the invitation once. Reconnects use the authenticated host's full code.
pub(in crate::net) struct Guest {
    code: Invite,
    until: Instant,
    tried: AtomicBool,
    pub(super) pinned: OnceLock<Code>,
}

impl Guest {
    pub(super) fn join(&self, stream: &mut (impl Read + Write)) -> io::Result<Keys> {
        if let Some(code) = self.pinned.get() {
            stream.write_all(&[0])?;
            return super::handshake(stream, End::Makes(code));
        }
        if Instant::now() >= self.until || self.tried.swap(true, Ordering::AcqRel) {
            return Err(refused());
        }
        stream.write_all(&[1])?;
        let psk = self.code.exchange(stream, false)?;
        noise(stream, End::Redeems(self), &psk)
    }
}

#[derive(Clone)]
pub(in crate::net) enum Destination {
    Known(Code),
    Invited(Arc<Guest>),
}

impl From<Code> for Destination {
    fn from(code: Code) -> Self {
        Self::Known(code)
    }
}

impl From<JoinCode> for Destination {
    fn from(code: JoinCode) -> Self {
        match code {
            JoinCode::Full(code) => Self::Known(code),
            JoinCode::Short(code) => Self::Invited(Arc::new(Guest {
                code,
                until: Instant::now() + LIFETIME,
                tried: AtomicBool::new(false),
                pinned: OnceLock::new(),
            })),
        }
    }
}

impl Destination {
    pub(in crate::net) fn room(&self) -> Room {
        match self {
            Self::Known(code) => code.room(),
            Self::Invited(guest) => guest.code.room(),
        }
    }

    pub(in crate::net) fn exhausted(&self) -> bool {
        matches!(self, Self::Invited(guest) if guest.pinned.get().is_none()
            && (guest.tried.load(Ordering::Acquire) || Instant::now() >= guest.until))
    }

    pub(in crate::net) fn end(&self) -> End<'_> {
        match self {
            Self::Known(code) => End::Makes(code),
            Self::Invited(guest) => End::Redeems(guest),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{TESTED, linked_ends};
    use super::*;

    fn pair(host: &Offer, guest: &Destination) -> [bool; 2] {
        linked_ends(guest.end(), |stream| host.take(stream, &TESTED)).map(|end| end.is_ok())
    }

    #[test]
    fn invitations_are_short_private_and_separate_from_full_codes() {
        let code = JoinCode::Short(Invite::make().unwrap());
        let written = code.to_string();
        assert_eq!(written.len(), 14);
        assert_eq!(written.parse(), Ok(code));
        assert!(written.parse::<Code>().is_err());
        assert_eq!(format!("{code:?}"), "Short(Invite(..))");
        let read = "oOoi l1OI JkMn".parse::<JoinCode>().unwrap();
        assert_eq!(read.to_string(), "0001-1101-JKMN");
        assert_eq!(Invite(0).room(), Invite((1 << 35) - 1).room());
        assert_ne!(Invite(0).room(), Invite(1 << 35).room());
    }

    #[test]
    fn only_the_paired_run_reconnects_even_after_the_invitation_expires() {
        let code = Invite::make().unwrap();
        let mut offer = Offer::new(code);
        let wrong = Destination::from(JoinCode::Short(Invite(code.0 ^ 1)));
        assert_eq!(wrong.room(), offer.room());
        assert_eq!(pair(&offer, &wrong), [false; 2]);
        assert!(wrong.exhausted());
        let guest = Destination::from(JoinCode::Short(code));
        assert!(offer.available());
        assert_eq!(pair(&offer, &guest), [true; 2]);
        assert!(!offer.available());
        let duplicate = Destination::from(JoinCode::Short(code));
        assert_eq!(pair(&offer, &duplicate), [false; 2]);
        offer.until = Instant::now();
        assert!(!offer.expired());
        assert_eq!(pair(&offer, &guest), [true; 2]);
    }

    #[test]
    fn simultaneous_guests_can_only_claim_one_invitation_once() {
        let code = Invite::make().unwrap();
        let offer = Offer::new(code);
        let start = std::sync::Barrier::new(2);
        let mut results = std::thread::scope(|scope| {
            let attempt = || {
                let guest = Destination::from(JoinCode::Short(code));
                start.wait();
                pair(&offer, &guest)
            };
            let other = scope.spawn(attempt);
            [attempt(), other.join().unwrap()]
        });
        results.sort_unstable();
        assert_eq!(results, [[false; 2], [true; 2]]);
    }

    #[test]
    fn unclaimed_invitations_stop_at_their_deadline_or_attempt_limit() {
        let code = Invite::make().unwrap();
        let guest = Destination::from(JoinCode::Short(code));
        let mut expired = Offer::new(code);
        expired.until = Instant::now();
        assert!(expired.expired());
        assert!(!expired.available());
        assert_eq!(pair(&expired, &guest), [false; 2]);
        let offer = Offer::new(code);
        for _ in 0..ATTEMPTS {
            assert!(!offer.expired());
            let wrong = Destination::from(JoinCode::Short(Invite(code.0 ^ 1)));
            assert_eq!(pair(&offer, &wrong), [false; 2]);
        }
        assert!(offer.expired());
        assert!(!offer.available());
        let fresh = Destination::from(JoinCode::Short(code));
        assert_eq!(pair(&offer, &fresh), [false; 2]);
    }
}
