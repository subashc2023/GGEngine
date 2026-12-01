//! Chooses which way a link through a relay sends its packets.
//!
//! A link sends through the relay, direct to the other end, or both, depending on which ways its
//! packets show work.
//!
//! Each end tells the other on the stream where its socket is (`at`), in two forms. One is the
//! address the relay saw, which is how the end's router maps it. The other is the address the
//! socket is bound to, for two ends behind one router. Once given the other's addresses, a link
//! sends each packet through the relay and to each of those addresses, for [`PUNCH`]. Each end's
//! sending opens its own router for the other's packets, like UDP hole punching (Ford, Srisuresh
//! and Kegel, "Peer-to-Peer Communication Across Network Address Translators", USENIX 2005). UDP
//! hole punching got through 82% of the NATs they tested, and TCP's got through 64%. That is why
//! the stream stays on the relay.
//!
//! Each packet carries a byte sealed inside it. The byte says whether its link hears the other
//! direct: whether a packet came direct within its quiet ([`Path::quiet`]) of when the link last
//! looked for packets. A link sends only direct, to where the latest direct packet came from, while
//! two things hold: it hears the other direct, and the other's latest packet says the other hears
//! it too. So a way that works only one way is never taken, and the ends settle on the same way. A
//! direct way that stops falls back to the relay within the quiet and probes again for [`PUNCH`].
//! Routers that map each destination their own way leave the packets on the relay.
//!
//! The quiet is a few of the other end's gaps between direct packets ([`GAPS`]), from [`QUIET`] to
//! [`MOST_QUIET`]. So an end sending a few packets a second, like one running a few frames a
//! second, keeps the way direct. Hearing is judged as of the link's last look, not as it sends. So
//! a long frame of this end's, such as one restoring a world, isn't the other's silence. A link
//! whose other end restores a world it sent doesn't look ([`Path::look`]'s caller), so that end's
//! long frame isn't either.
//!
//! The path is a state machine without a clock or I/O: a link gives it each instant.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

/// How long a link probes the other's addresses, sending both ways.
///
/// A probe starts once the link is given the addresses, or after a direct way stops.
pub(super) const PUNCH: Duration = Duration::from_secs(5);

/// The least and most time a link still hears the other direct after a packet last came direct.
///
/// Between them, the time is [`GAPS`] of the other end's gaps between direct packets.
pub(super) const QUIET: Duration = Duration::from_millis(250);
pub(super) const MOST_QUIET: Duration = Duration::from_secs(2);

/// How many of the other end's gaps between direct packets a link waits past the latest before it
/// no longer hears the other direct.
///
/// The gap rises at once to a longer one, and falls an eighth of the way to each shorter one. So
/// a lost packet or two, or a slower frame, doesn't send the packets through the relay.
const GAPS: u32 = 4;

#[derive(Debug, PartialEq)]
pub(super) struct Ways {
    pub(super) relay: bool,
    pub(super) direct: Vec<SocketAddr>,
}

/// A change of way, which a link logs.
#[derive(Debug, PartialEq)]
pub(super) enum Change {
    /// Packets go only direct, to this address.
    Direct(SocketAddr),
    /// Packets go back to the relay because the direct way stopped.
    Stopped,
    /// A probe's time passed without a way direct both ways.
    Unpunched,
}

/// A link's way.
#[derive(Default)]
pub(super) struct Path {
    theirs: Vec<SocketAddr>,
    pending: bool,
    probing: Option<Instant>,
    /// Where and when a packet last came direct, and the gap between direct packets, smoothed.
    heard: Option<(SocketAddr, Instant)>,
    gap: Duration,
    /// When the link last looked for packets. Hearing is judged as of then.
    looked: Option<Instant>,
    /// Whether the other's latest packet said it hears this end direct.
    confirmed: bool,
    direct: bool,
}

impl Path {
    /// Takes the other's addresses `theirs` for a socket bound at `ours`.
    ///
    /// It skips addresses that could reach something other than the other end: another family's,
    /// unspecified, multicast, and the loopback's (unless `ours` is a loopback address too). A
    /// probe starts as the next packet goes.
    pub(super) fn at(&mut self, theirs: [SocketAddr; 2], ours: SocketAddr) {
        let reachable = |at: &SocketAddr| {
            let ip = at.ip();
            ip.is_ipv4() == ours.is_ipv4()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && at.port() != 0
                && (!ip.is_loopback() || ours.ip().is_loopback())
                && !matches!(ip, IpAddr::V4(ip) if ip.is_broadcast())
        };
        self.theirs.clear();
        for at in theirs.into_iter().filter(reachable) {
            if !self.theirs.contains(&at) {
                self.theirs.push(at);
            }
        }
        self.pending = !self.theirs.is_empty();
    }

    /// Notes the link looked for packets at `now`, before taking those that came.
    pub(super) fn look(&mut self, now: Instant) {
        self.looked = Some(now);
    }

    /// Takes a packet that came at `now`, direct from `from` or through the relay (`None`).
    ///
    /// `confirms` is whether the packet says the other end hears this one direct. A packet that
    /// came direct at a later instant than the last moves the gap ([`GAPS`]).
    pub(super) fn came(&mut self, from: Option<SocketAddr>, confirms: bool, now: Instant) {
        if let Some(from) = from {
            if let Some((_, last)) = self.heard {
                let gap = now.saturating_duration_since(last);
                if gap >= self.gap {
                    self.gap = gap;
                } else if !gap.is_zero() {
                    self.gap -= (self.gap - gap) / 8;
                }
            }
            self.heard = Some((from, now));
        }
        self.confirmed = confirms;
    }

    /// How long after the latest direct packet the link still hears the other direct.
    pub(super) fn quiet(&self) -> Duration {
        (self.gap * GAPS).clamp(QUIET, MOST_QUIET)
    }

    /// Whether a packet came direct within [`quiet`](Self::quiet) of the link's last look.
    ///
    /// This end's packets say this value.
    pub(super) fn hears_direct(&self) -> bool {
        let quiet = self.quiet();
        self.heard
            .zip(self.looked)
            .is_some_and(|((_, came), looked)| looked.saturating_duration_since(came) < quiet)
    }

    pub(super) fn step(&mut self, now: Instant) -> (Ways, Option<Change>) {
        if std::mem::take(&mut self.pending) {
            self.probing = Some(now);
        }
        let hears = self.hears_direct();
        let mut change = None;
        if hears && self.confirmed {
            let (to, _) = self.heard.expect("a packet came direct");
            if !std::mem::replace(&mut self.direct, true) {
                change = Some(Change::Direct(to));
            }
            self.probing = None;
            let ways = Ways {
                relay: false,
                direct: vec![to],
            };
            return (ways, change);
        }
        if std::mem::take(&mut self.direct) {
            change = Some(Change::Stopped);
            self.probing = Some(now);
        }
        let probing = self
            .probing
            .is_some_and(|start| now.saturating_duration_since(start) < PUNCH);
        if !probing && self.probing.take().is_some() {
            change = Some(Change::Unpunched);
        }
        let mut direct = Vec::new();
        if probing {
            direct.extend_from_slice(&self.theirs);
            // Also sends to where the other's packet came from. A router that maps each destination
            // its own way may make that an address other than either one given.
            if let Some((from, _)) = self.heard.filter(|_| hears)
                && !direct.contains(&from)
            {
                direct.push(from);
            }
        }
        let ways = Ways {
            relay: true,
            direct,
        };
        (ways, change)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> SocketAddr {
        text.parse().expect("an address")
    }

    const MS: Duration = Duration::from_millis(1);

    /// Before the other's addresses come, packets go only through the relay.
    ///
    /// Once the addresses are given, each packet also goes direct to each address, for [`PUNCH`]
    /// from the first one sent. After that, if none came direct, packets go only through the
    /// relay again, and the change is reported once.
    #[test]
    fn a_link_probes_the_other_s_addresses_for_a_while() {
        let start = Instant::now();
        let mut path = Path::default();
        let relayed = Ways {
            relay: true,
            direct: Vec::new(),
        };
        assert_eq!(path.step(start), (relayed, None));
        let (mapped, bound) = (at("203.0.113.7:40000"), at("192.168.1.5:50123"));
        path.at([mapped, bound], at("10.0.0.2:50000"));
        let later = start + Duration::from_secs(30);
        let probing = Ways {
            relay: true,
            direct: vec![mapped, bound],
        };
        assert_eq!(path.step(later), (probing, None));
        let probing = path.step(later + PUNCH - MS).0;
        assert_eq!(probing.direct, [mapped, bound]);
        let (ways, change) = path.step(later + PUNCH);
        assert_eq!((ways.relay, ways.direct), (true, Vec::new()));
        assert_eq!(change, Some(Change::Unpunched));
        assert_eq!(path.step(later + PUNCH + MS).1, None);
    }

    /// A link goes direct only once both ends say they hear each other direct.
    ///
    /// - A packet came direct, but the other's packets don't say it has had one: both ways still.
    /// - Once the other's packets say so: only direct, to where the packet came from, reported
    ///   once.
    /// - Once none has come direct for [`QUIET`], or the other's packets say the other hasn't had
    ///   one: back to the relay, probing again.
    #[test]
    fn a_link_goes_direct_once_both_ends_hear_each_other_so() {
        let start = Instant::now();
        let mut path = Path::default();
        let (mapped, bound) = (at("203.0.113.7:40000"), at("192.168.1.5:50123"));
        path.at([mapped, bound], at("10.0.0.2:50000"));
        path.step(start);
        // From a port other than the one given, like a router mapping each destination its own way.
        let from = at("203.0.113.7:40001");
        path.look(start + MS);
        path.came(Some(from), false, start + MS);
        assert!(path.hears_direct());
        let (ways, change) = path.step(start + 2 * MS);
        assert_eq!(
            (ways.relay, ways.direct, change),
            (true, vec![mapped, bound, from], None)
        );
        path.look(start + 3 * MS);
        path.came(None, true, start + 3 * MS);
        let direct = Ways {
            relay: false,
            direct: vec![from],
        };
        let (ways, change) = path.step(start + 4 * MS);
        assert_eq!((ways, change), (direct, Some(Change::Direct(from))));
        assert_eq!(path.step(start + 5 * MS).1, None);

        let quiet = start + MS + QUIET;
        path.look(quiet);
        assert!(!path.hears_direct());
        let (ways, change) = path.step(quiet);
        assert_eq!((ways.relay, change), (true, Some(Change::Stopped)));
        assert_eq!(ways.direct, [mapped, bound]);
        path.look(quiet + MS);
        path.came(Some(from), true, quiet + MS);
        assert_eq!(path.step(quiet + MS).1, Some(Change::Direct(from)));
        path.came(Some(from), false, quiet + 2 * MS);
        let (ways, change) = path.step(quiet + 2 * MS);
        assert_eq!((ways.relay, change), (true, Some(Change::Stopped)));
    }

    /// A link stays direct while the other end sends a few packets a second.
    ///
    /// - Packets 400 ms apart, as from an end running at 2.5 frames a second: direct throughout.
    /// - The quiet follows the gap up at once, and down an eighth at a time.
    /// - Once none comes for a few gaps, back to the relay.
    /// - A long frame of this end's own, with no look, isn't the other's silence.
    #[test]
    fn a_link_stays_direct_for_a_few_of_the_other_s_gaps() {
        let start = Instant::now();
        let mut path = Path::default();
        let from = at("203.0.113.7:40000");
        path.at([from, from], at("10.0.0.2:50000"));
        path.step(start);
        let gap = 400 * MS;
        let mut now = start;
        for packet in 0..20 {
            now = start + packet * gap;
            // Looks each frame, many to a packet.
            for frame in 0..8 {
                path.look(now + frame * gap / 8);
                if frame == 0 {
                    path.came(Some(from), true, now);
                }
                let (ways, change) = path.step(now + frame * gap / 8);
                // The second packet gives the first gap.
                if packet > 1 {
                    assert!(!ways.relay, "at packet {packet}, frame {frame}");
                    assert!(change.is_none(), "at packet {packet}, frame {frame}");
                }
            }
        }
        assert_eq!(path.quiet(), GAPS * gap);
        // A faster end: the quiet falls toward its gaps, an eighth at a time.
        path.came(Some(from), true, now + 10 * MS);
        assert_eq!(path.quiet(), GAPS * (gap - (gap - 10 * MS) / 8));
        for packet in 0..100 {
            path.came(Some(from), true, now + (11 + packet) * MS);
        }
        assert_eq!(path.quiet(), QUIET);
        path.came(Some(from), true, now + 5 * gap);
        assert_eq!(path.quiet(), MOST_QUIET);

        // This end's frame stops for longer than the quiet. Hearing is judged as of its last look.
        let last = now + 5 * gap;
        path.look(last);
        assert!(!path.step(last + 3 * MOST_QUIET).0.relay);
        path.look(last + MOST_QUIET);
        let (ways, change) = path.step(last + MOST_QUIET);
        assert_eq!((ways.relay, change), (true, Some(Change::Stopped)));
    }

    /// A way that works only one way is never taken on its own.
    ///
    /// Here this end hears the other direct, and the other never says it hears this end.
    #[test]
    fn a_way_that_works_one_way_alone_is_never_taken() {
        let start = Instant::now();
        let mut path = Path::default();
        let mapped = at("203.0.113.7:40000");
        path.at([mapped, mapped], at("10.0.0.2:50000"));
        for ms in 0..PUNCH.as_millis() as u32 + 100 {
            let now = start + ms * MS;
            path.look(now);
            path.came(Some(mapped), false, now);
            let (ways, change) = path.step(now);
            assert!(ways.relay, "at {ms} ms");
            assert!(!matches!(change, Some(Change::Direct(_))), "at {ms} ms");
        }
    }

    /// Addresses that could reach something other than the other end are skipped.
    #[test]
    fn addresses_that_could_reach_another_are_skipped() {
        let start = Instant::now();
        let ours = at("192.168.1.5:50000");
        let mut path = Path::default();
        for skipped in [
            "[2001:db8::1]:40000",
            "0.0.0.0:40000",
            "127.0.0.1:40000",
            "255.255.255.255:9",
        ] {
            path.at([at(skipped), at(skipped)], ours);
            assert_eq!(path.step(start).0.direct, Vec::new(), "{skipped}");
        }
        path.at(
            [at("127.0.0.1:40000"), at("127.0.0.1:40000")],
            at("127.0.0.1:50000"),
        );
        assert_eq!(path.step(start).0.direct, [at("127.0.0.1:40000")]);
    }
}
