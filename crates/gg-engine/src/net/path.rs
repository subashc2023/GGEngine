//! Chooses where a link sends its packets: through its relay, or direct to an address the other
//! end proved it receives at.
//!
//! A link through a relay sends through the relay or direct to the other end, depending on which
//! ways its packets show work.
//!
//! Each end tells the other on the stream where its socket is (`at`), in two forms. One is the
//! address the relay saw, which is how the end's router maps it. The other is the address the
//! socket is bound to, for two ends behind one router. Once given the other's addresses, a link
//! probes each of them every [`REPROBE`], for [`PUNCH`]. Each end's probes open its own router for
//! the other's packets, like UDP hole punching (Ford, Srisuresh and Kegel, "Peer-to-Peer
//! Communication Across Network Address Translators", USENIX 2005). UDP hole punching got through
//! 82% of the NATs they tested, and TCP's got through 64%. That is why the stream stays on the
//! relay.
//!
//! A probe is a tiny packet that carries a random challenge, its address's own. The other end
//! answers a challenge on the stream (`heard`), once while the challenge is among the last
//! [`CANDIDATES`] it answered ([`Path::answer`]). The answer proves the other end receives at the
//! address the probe went to. A link also probes where the other's direct packets come from,
//! because a router that maps each destination its own way makes that another address. So a link
//! probes at most [`CANDIDATES`] addresses. Its other packets go through the relay, or direct to a
//! proven address only. So an end can't aim the other's packets at an address it never received
//! at, by its `at` or by a forged source. Such an address gets only probes: at most one each
//! [`REPROBE`], however `at`s and sources name it or move it among the candidates. An address is
//! taken as the OS sends to it ([`canonical`]), so naming it under another scope ID doesn't make
//! it another.
//!
//! Each packet carries a byte sealed inside it. The byte says whether its link hears the other
//! direct: whether a packet, a probe included, came direct within its quiet ([`Path::quiet`]) of
//! when the link last looked for packets. A link sends only direct while two things hold: a packet
//! came direct from a proven address within the quiet, and the other's latest packet says the
//! other hears this end direct. It sends to the proven address a packet came from latest, whatever
//! addresses not proven, such as forged sources, packets came from since. So a way that works only
//! one way is never taken, and the ends settle on the same way. A direct way that stops falls back
//! to the relay within the quiet and probes again: for [`PUNCH`], then each [`CONSENT`] until a way
//! is direct again. Routers that map each destination their own way leave the packets on the relay,
//! and a link that never went direct stops probing after [`PUNCH`].
//!
//! The quiet is a few of the other end's gaps between direct packets ([`GAPS`]), from [`QUIET`] to
//! [`MOST_QUIET`]. So an end sending a few packets a second, like one running a few frames a
//! second, keeps the way direct. Hearing is judged as of the link's last look, not as it sends. So
//! a long frame of this end's, such as one restoring a world, isn't the other's silence. A link
//! whose other end restores a world it sent doesn't look ([`Path::look`]'s caller), so that end's
//! long frame isn't either.
//!
//! A link not through a relay has one address to send to: the port the other's hello or `world`
//! names, at the connection's IP ([`Path::only`]). It probes that address each [`REPROBE`] for
//! [`PUNCH`], then each [`CONSENT`] until it answers. Its other packets are lost until the address
//! is proven. Once proven, both relayed and direct-only links re-probe proven addresses with a
//! fresh challenge every [`CONSENT`], and expire any proof unconfirmed for [`CONSENT_EXPIRY`]
//! (RFC 7675 consent freshness). So an end can't aim packets at another host behind its own IP,
//! such as a carrier-grade NAT's, or keep drawing packets to a reassigned port.
//!
//! A link without a relay, or one that went direct, probes on because an end whose frames are held,
//! as at a script's breakpoint, answers nothing until they resume. A packet that then comes direct
//! draws a probe at once ([`Path::called`]). The probes until then keep this end's router open to it.
//!
//! The path is a state machine without a clock, I/O or randomness: a link gives it each instant
//! and each challenge.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

/// How long a link probes the other's addresses before it gives up.
///
/// A link without a relay, or one that has gone direct, doesn't give up: it then probes every
/// [`CONSENT`].
///
/// Probing starts once the link is given the addresses, or after a direct way stops. An `at`
/// starts it at most once a `PUNCH`. A later `at` that comes sooner extends probing: it starts it
/// again a `PUNCH` after the last start.
pub(super) const PUNCH: Duration = Duration::from_secs(5);

/// How often a proven candidate is re-probed with a fresh challenge for consent freshness (RFC
/// 7675), and how often a link that doesn't give up probes on past [`PUNCH`].
pub(super) const CONSENT: Duration = Duration::from_secs(5);

/// How long a candidate's proof stays valid without a fresh consent echo before expiring (RFC
/// 7675).
pub(super) const CONSENT_EXPIRY: Duration = Duration::from_secs(30);

/// How long a link waits before it probes a place among its candidates, or an address, again: a
/// tenth of a second.
pub(super) const REPROBE: Duration = Duration::from_millis(100);

/// The most addresses a link probes: the two of the other's latest `at`, then where the other's
/// direct packets came from, if neither.
pub(super) const CANDIDATES: usize = 3;

/// The place among the candidates of a direct packet's source that no `at` gave.
const CAME: usize = 2;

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

/// Where a link's packet goes, and the probes due as it goes ([`Path::step`]).
#[derive(Debug, PartialEq)]
pub(super) struct Ways {
    /// The proven address the packet goes to, past the relay.
    ///
    /// `None` sends it through the relay. A link without one loses it, because its address isn't
    /// proven yet.
    pub(super) direct: Option<SocketAddr>,
    pub(super) probes: [Option<Probe>; CANDIDATES],
}

/// A probe due: where it goes, and the challenge it carries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Probe {
    pub(super) to: SocketAddr,
    pub(super) challenge: u64,
}

/// A change of way, which a link logs.
#[derive(Debug, PartialEq)]
pub(super) enum Change {
    /// Packets go only direct, to this address.
    Direct(SocketAddr),
    /// Packets go back to the relay because the direct way stopped.
    Stopped,
    /// Probing's time passed without a way direct both ways.
    Unpunched,
}

/// One of the other's addresses that a link probes.
///
/// - `challenge`: what its active probe carries, drawn per probe round and cleared on echo so an
///   old `heard` cannot be replayed to refresh consent.
/// - `proven`: whether the other end echoed a challenge within [`CONSENT_EXPIRY`].
/// - `proven_at`: when consent was last confirmed by an echo.
/// - `refresh_sent`: when the latest consent-refresh probe went out while proven.
/// - `came`: when a packet last came direct from it.
#[derive(Clone, Copy)]
struct Candidate {
    at: SocketAddr,
    challenge: Option<u64>,
    proven: bool,
    proven_at: Option<Instant>,
    refresh_sent: Option<Instant>,
    came: Option<Instant>,
}

impl Candidate {
    fn new(at: SocketAddr, came: Option<Instant>) -> Self {
        Self {
            at,
            challenge: None,
            proven: false,
            proven_at: None,
            refresh_sent: None,
            came,
        }
    }
}

/// A link's way.
#[derive(Default)]
pub(super) struct Path {
    /// The addresses the link probes: those of the other's latest `at`, then at [`CAME`] a direct
    /// packet's source that neither is.
    ///
    /// `probed` is each place's latest probe: where it went, and when. It outlasts the place's
    /// candidate, so no place or address is probed more often than each [`REPROBE`]
    /// ([`step`](Self::step)). `ours` is the socket's address, as the latest `at` came.
    ///
    /// `alone` is whether the link has no relay. Its one candidate is then where its packets go
    /// once proven ([`only`](Self::only)).
    candidates: [Option<Candidate>; CANDIDATES],
    probed: [Option<(SocketAddr, Instant)>; CANDIDATES],
    ours: Option<SocketAddr>,
    alone: bool,
    /// Whether a packet has come direct since the last step ([`called`](Self::called)).
    called: bool,
    /// Whether an `at` waits to start probing, and when an `at` last started it.
    pending: bool,
    started: Option<Instant>,
    probing: Option<Instant>,
    /// When a packet last came direct, from any address, and the gap between direct packets,
    /// smoothed.
    heard: Option<Instant>,
    gap: Duration,
    /// When the link last looked for packets. Hearing is judged as of then.
    looked: Option<Instant>,
    /// Whether the other's latest packet said it hears this end direct.
    confirmed: bool,
    direct: bool,
    /// Whether a link through a relay has gone direct, so it probes on until it does again.
    went_direct: bool,
    /// The challenges this end last answered, and when ([`answer`](Self::answer)).
    answered: [Option<(u64, Instant)>; CANDIDATES],
}

impl Path {
    /// Whether the last step chose a proven direct route. A probe alone doesn't count.
    pub(super) fn direct(&self) -> bool {
        self.direct
    }

    /// Takes the other's addresses `theirs` for a socket bound at `ours`.
    ///
    /// - It skips addresses that could reach something other than the other end ([`reachable`]).
    /// - An address the link already probes keeps its challenge and proof.
    /// - The proven address a packet came from latest, within the quiet of the last look, stays a
    ///   candidate. If `theirs` leaves it out, it takes [`CAME`]. It doesn't while [`CAME`] holds
    ///   a proven address a packet came from within the quiet. So a changed `at`, such as one an
    ///   answer forged as the relay's has the other end send, doesn't end a direct way.
    /// - Probing starts as the next packet goes, or a [`PUNCH`] after an `at` last started it.
    pub(super) fn at(&mut self, theirs: [SocketAddr; 2], ours: SocketAddr) {
        let ours = canonical(ours);
        self.ours = Some(ours);
        let target = self.proven_heard();
        let mut given = [None; 2];
        for (place, at) in theirs.into_iter().map(canonical).enumerate() {
            if reachable(at, ours) && holds(&given, at).is_none() {
                let held = holds(&self.candidates, at);
                given[place] = Some(held.unwrap_or_else(|| Candidate::new(at, None)));
            }
        }
        let mut came = self.candidates[CAME].filter(|came| holds(&given, came.at).is_none());
        let kept = (came.zip(self.looked)).is_some_and(|(came, looked)| self.fresh(came, looked));
        if let Some(target) = target.filter(|&target| !kept && holds(&given, target).is_none()) {
            came = holds(&self.candidates, target);
        }
        self.candidates = [given[0], given[1], came];
        self.pending = given.iter().any(Option::is_some);
    }

    /// Takes the one address a link not through a relay sends to: the port the other's hello or
    /// `world` names, at the connection's IP.
    ///
    /// It is the link's only candidate. [`step`](Self::step) probes it while unproven, each
    /// [`REPROBE`] for [`PUNCH`] and then each [`CONSENT`]. It sends packets there once proven, and
    /// re-probes every [`CONSENT`] for consent freshness. An address the link already probes keeps
    /// its challenge and proof.
    pub(super) fn only(&mut self, at: SocketAddr) {
        let at = canonical(at);
        let held = holds(&self.candidates, at);
        if held.is_none() {
            self.pending = true;
            self.probing = None;
        }
        self.candidates = [
            Some(held.unwrap_or_else(|| Candidate::new(at, None))),
            None,
            None,
        ];
        self.alone = true;
    }

    /// Notes that a packet came direct. While packets don't go direct, the next step of a link that
    /// probes on probes without waiting out a [`CONSENT`].
    pub(super) fn called(&mut self) {
        self.called = true;
    }

    /// Notes the link looked for packets at `now`, before taking those that came.
    pub(super) fn look(&mut self, now: Instant) {
        self.looked = Some(now);
    }

    /// Takes a packet that came at `now`, direct from `from` or through the relay (`None`).
    ///
    /// - `confirms` is whether the packet says the other end hears this one direct.
    /// - A packet that came direct at a later instant than the last moves the gap ([`GAPS`]).
    /// - Once an `at` has come, a direct packet from an address no candidate holds takes [`CAME`].
    ///   It doesn't if the address could reach another ([`reachable`]). Nor does it while
    ///   [`CAME`] holds a proven address that a packet came from within the quiet. So packets from
    ///   forged sources can't push a proven address out.
    pub(super) fn came(&mut self, from: Option<SocketAddr>, confirms: bool, now: Instant) {
        if let Some(from) = from.map(canonical) {
            self.called();
            if let Some(last) = self.heard {
                let gap = now.saturating_duration_since(last);
                if gap >= self.gap {
                    self.gap = gap;
                } else if !gap.is_zero() {
                    self.gap -= (self.gap - gap) / 8;
                }
            }
            self.heard = Some(now);
            let kept = (self.candidates[CAME]).is_some_and(|came| self.fresh(came, now));
            let held = (self.candidates.iter_mut().flatten()).find(|held| held.at == from);
            if let Some(held) = held {
                held.came = Some(now);
            } else if !kept && self.ours.is_some_and(|ours| reachable(from, ours)) {
                self.candidates[CAME] = Some(Candidate::new(from, Some(now)));
            }
        }
        self.confirmed = confirms;
    }

    /// How long after the latest direct packet the link still hears the other direct.
    pub(super) fn quiet(&self) -> Duration {
        (self.gap * GAPS).clamp(QUIET, MOST_QUIET)
    }

    /// Whether `candidate` is proven, and a packet came from it within [`quiet`](Self::quiet) of
    /// `now`.
    fn fresh(&self, candidate: Candidate, now: Instant) -> bool {
        let quiet = self.quiet();
        candidate.proven
            && (candidate.came).is_some_and(|came| now.saturating_duration_since(came) < quiet)
    }

    /// Whether a packet came direct within [`quiet`](Self::quiet) of the link's last look.
    ///
    /// This end's packets say this value.
    pub(super) fn hears_direct(&self) -> bool {
        let quiet = self.quiet();
        self.heard
            .zip(self.looked)
            .is_some_and(|(came, looked)| looked.saturating_duration_since(came) < quiet)
    }

    /// Whether the other end has proven an address, so packets go there.
    #[cfg(test)]
    pub(super) fn proven(&self) -> bool {
        self.candidates.iter().flatten().any(|held| held.proven)
    }

    /// The proven address a packet came from latest, if one came within [`quiet`](Self::quiet) of
    /// the link's last look.
    fn proven_heard(&self) -> Option<SocketAddr> {
        let (looked, quiet) = (self.looked?, self.quiet());
        (self.candidates.iter().flatten())
            .filter(|candidate| candidate.proven)
            .filter_map(|candidate| Some((candidate.came?, candidate.at)))
            .filter(|&(came, _)| looked.saturating_duration_since(came) < quiet)
            .max_by_key(|&(came, _)| came)
            .map(|(_, at)| at)
    }

    /// Where a packet sent at `now` goes, the probes due with it, and a change of way.
    ///
    /// Expires proofs older than [`CONSENT_EXPIRY`] first. The packet goes direct only to a proven
    /// address, as the module says; proven addresses also draw rotated consent probes every
    /// [`CONSENT`]. Otherwise packets go through the relay, or are lost on a link without one.
    /// While probing, each candidate is probed for [`PUNCH`] ([`probes`](Self::probes)), drawing
    /// challenges from `challenge`, then reports [`Change::Unpunched`]. A link without a relay, or
    /// one that has gone direct, goes on probing after that, each [`CONSENT`].
    pub(super) fn step(
        &mut self,
        now: Instant,
        mut challenge: impl FnMut() -> Option<u64>,
    ) -> (Ways, Option<Change>) {
        let mut expired_alone = false;
        for candidate in self.candidates.iter_mut().flatten() {
            if candidate.proven
                && candidate
                    .proven_at
                    .is_some_and(|at| now.saturating_duration_since(at) >= CONSENT_EXPIRY)
            {
                candidate.proven = false;
                candidate.proven_at = None;
                candidate.challenge = None;
                candidate.refresh_sent = None;
                if self.alone {
                    expired_alone = true;
                }
            }
        }
        let called = std::mem::take(&mut self.called);
        if self.alone {
            if let Some(only) = self.candidates[0]
                && only.proven
            {
                self.probing = None;
                self.pending = false;
                let probes = self.consent_probes(now, &mut challenge);
                let ways = Ways {
                    direct: Some(only.at),
                    probes,
                };
                return (ways, None);
            }
            if std::mem::take(&mut self.pending) || expired_alone {
                self.probing = Some(now);
            }
            let probing = self
                .probing
                .is_some_and(|start| now.saturating_duration_since(start) < PUNCH);
            let change = if expired_alone {
                Some(Change::Stopped)
            } else if !probing && self.probing.take().is_some() {
                Some(Change::Unpunched)
            } else {
                None
            };
            let every = if probing || called { REPROBE } else { CONSENT };
            let ways = Ways {
                direct: None,
                probes: self.probes(now, every, challenge),
            };
            return (ways, change);
        }
        if self.pending
            && (self.started).is_none_or(|started| now.saturating_duration_since(started) >= PUNCH)
        {
            self.pending = false;
            self.started = Some(now);
            self.probing = Some(now);
        }
        let mut change = None;
        if let Some(to) = self.proven_heard().filter(|_| self.confirmed) {
            if !std::mem::replace(&mut self.direct, true) {
                change = Some(Change::Direct(to));
                self.went_direct = true;
            }
            self.probing = None;
            let probes = self.consent_probes(now, &mut challenge);
            let ways = Ways {
                direct: Some(to),
                probes,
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
        let probes = if probing || self.went_direct {
            let every = if probing || called { REPROBE } else { CONSENT };
            self.probes(now, every, challenge)
        } else {
            [None; CANDIDATES]
        };
        let ways = Ways {
            direct: None,
            probes,
        };
        (ways, change)
    }

    /// Emits a rotated consent-freshness probe for each proven candidate whose proof and last
    /// consent probe are at least [`CONSENT`] old (RFC 7675).
    fn consent_probes(
        &mut self,
        now: Instant,
        mut challenge: impl FnMut() -> Option<u64>,
    ) -> [Option<Probe>; CANDIDATES] {
        let mut probes = [None; CANDIDATES];
        let recent =
            |&(_, probed): &(SocketAddr, Instant)| now.saturating_duration_since(probed) < REPROBE;
        let places = (self.candidates.iter_mut().zip(&mut probes)).enumerate();
        for (place, (candidate, probe)) in places {
            let Some(candidate) = candidate else { continue };
            if !candidate.proven {
                continue;
            }
            let due = candidate
                .proven_at
                .is_some_and(|at| now.saturating_duration_since(at) >= CONSENT)
                && candidate
                    .refresh_sent
                    .is_none_or(|sent| now.saturating_duration_since(sent) >= CONSENT);
            if !due {
                continue;
            }
            if self.probed[place].as_ref().is_some_and(recent)
                || (self.probed.iter().flatten())
                    .any(|probed| probed.0 == candidate.at && recent(probed))
            {
                continue;
            }
            self.probed[place] = Some((candidate.at, now));
            if let Some(fresh) = challenge() {
                candidate.challenge = Some(fresh);
                candidate.refresh_sent = Some(now);
                *probe = Some(Probe {
                    to: candidate.at,
                    challenge: fresh,
                });
            }
        }
        probes
    }

    /// The probes due at `now`: one to each candidate, unless the candidate's place or address had
    /// a probe within `every`, a [`REPROBE`] or longer.
    ///
    /// A candidate's first probe draws its challenge from `challenge`. If that gives none, the
    /// candidate isn't probed.
    fn probes(
        &mut self,
        now: Instant,
        every: Duration,
        mut challenge: impl FnMut() -> Option<u64>,
    ) -> [Option<Probe>; CANDIDATES] {
        let mut probes = [None; CANDIDATES];
        // A probe within `every` is still its place's latest, because its place waits that long.
        // So an address moved to another place waits too.
        let recent =
            |&(_, probed): &(SocketAddr, Instant)| now.saturating_duration_since(probed) < every;
        let places = (self.candidates.iter_mut().zip(&mut probes)).enumerate();
        for (place, (candidate, probe)) in places {
            let Some(candidate) = candidate else { continue };
            if self.probed[place].as_ref().is_some_and(recent)
                || (self.probed.iter().flatten())
                    .any(|probed| probed.0 == candidate.at && recent(probed))
            {
                continue;
            }
            self.probed[place] = Some((candidate.at, now));
            if candidate.challenge.is_none() {
                candidate.challenge = challenge();
            }
            *probe = (candidate.challenge).map(|challenge| Probe {
                to: candidate.at,
                challenge,
            });
        }
        probes
    }

    /// Takes the other end's word at `now` that a probe carrying `challenge` came (`heard`).
    ///
    /// The address that probe went to is then proven with consent timestamp `now`, and its active
    /// challenge is cleared so replaying the same `heard` cannot refresh consent. A challenge no
    /// candidate carries, such as one whose address has since gone, proves nothing.
    pub(super) fn echoed(&mut self, challenge: u64, now: Instant) {
        for candidate in self.candidates.iter_mut().flatten() {
            if candidate.challenge == Some(challenge) {
                candidate.proven = true;
                candidate.proven_at = Some(now);
                candidate.challenge = None;
                candidate.refresh_sent = None;
            }
        }
    }

    /// Whether this end answers a probe that came at `now` carrying `challenge` (`heard`, on the
    /// stream).
    ///
    /// It answers each challenge once, while the challenge is among the last [`CANDIDATES`]
    /// answered. It answers at most [`CANDIDATES`] each [`REPROBE`], as many as the other's probes
    /// carry. So probes, however many, can't fill the stream with answers.
    pub(super) fn answer(&mut self, challenge: u64, now: Instant) -> bool {
        if (self.answered.iter().flatten()).any(|&(answered, _)| answered == challenge) {
            return false;
        }
        // An empty place, or else the oldest answer's once it's a REPROBE old.
        let oldest = (self.answered.iter_mut())
            .min_by_key(|answered| answered.map(|(_, at)| at))
            .expect("places for answers");
        if oldest.is_some_and(|(_, at)| now.saturating_duration_since(at) < REPROBE) {
            return false;
        }
        *oldest = Some((challenge, now));
        true
    }
}

/// `at` as the OS sends to it: without a flow label, and without a scope ID unless it's link-local.
///
/// The OS sends to the same destination whatever the flow label, and whatever the scope ID of an
/// address that isn't link-local (`fe80::/10`). So each address enters a [`Path`] in this form,
/// and an end can't name one destination as several addresses, such as `[V%1]:p` and `[V%2]:p`,
/// to have it probed more often.
fn canonical(at: SocketAddr) -> SocketAddr {
    match at {
        SocketAddr::V6(mut v6) => {
            v6.set_flowinfo(0);
            if !v6.ip().is_unicast_link_local() {
                v6.set_scope_id(0);
            }
            SocketAddr::V6(v6)
        }
        SocketAddr::V4(_) => at,
    }
}

/// The candidate among `candidates` at `at`, if any.
fn holds(candidates: &[Option<Candidate>], at: SocketAddr) -> Option<Candidate> {
    (candidates.iter().flatten())
        .find(|candidate| candidate.at == at)
        .copied()
}

/// Whether `at` could reach only the other end from a socket bound at `ours`.
///
/// It couldn't if it's another family's, unspecified, multicast or broadcast, or port 0. Nor could
/// a loopback address, unless `ours` is one too. An IPv4 address mapped into IPv6 counts as the
/// IPv4 one, because a socket of both families sends to that.
fn reachable(at: SocketAddr, ours: SocketAddr) -> bool {
    let ip = at.ip().to_canonical();
    at.is_ipv4() == ours.is_ipv4()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && at.port() != 0
        && (!ip.is_loopback() || ours.ip().to_canonical().is_loopback())
        && !matches!(ip, IpAddr::V4(ip) if ip.is_broadcast())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::Ipv4Addr;

    use super::*;

    fn at(text: &str) -> SocketAddr {
        text.parse().expect("an address")
    }

    const MS: Duration = Duration::from_millis(1);

    /// Stands for the link's randomness: challenges counting from 1.
    #[derive(Default)]
    struct Drawn(u64);

    impl Drawn {
        fn next(&mut self) -> Option<u64> {
            self.0 += 1;
            Some(self.0)
        }
    }

    /// The addresses `ways` probes, in order.
    fn probed(ways: &Ways) -> Vec<SocketAddr> {
        ways.probes.iter().flatten().map(|probe| probe.to).collect()
    }

    /// Packets through the relay, or lost on a link without one, and no probe due.
    fn relayed() -> Ways {
        Ways {
            direct: None,
            probes: [None; CANDIDATES],
        }
    }

    /// Packets only direct, to `to`, and no probe due.
    fn direct(to: SocketAddr) -> Ways {
        Ways {
            direct: Some(to),
            probes: [None; CANDIDATES],
        }
    }

    /// Before the other's addresses come, packets go only through the relay.
    ///
    /// Once the addresses are given, each is probed every [`REPROBE`], for [`PUNCH`] from the
    /// first probe, while packets go through the relay. After that, if no way direct worked, the
    /// probes stop, and the change is reported once.
    #[test]
    fn a_link_probes_the_other_s_addresses_for_a_while() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        assert_eq!(path.step(start, || drawn.next()), (relayed(), None));
        let (mapped, bound) = (at("203.0.113.7:40000"), at("192.168.1.5:50123"));
        path.at([mapped, bound], at("10.0.0.2:50000"));
        let later = start + Duration::from_secs(30);
        let probe = |to, challenge| Some(Probe { to, challenge });
        let probing = Ways {
            direct: None,
            probes: [probe(mapped, 1), probe(bound, 2), None],
        };
        assert_eq!(path.step(later, || drawn.next()), (probing, None));
        let mut step = |now| probed(&path.step(now, || drawn.next()).0);
        assert_eq!(step(later + REPROBE - MS), []);
        assert_eq!(step(later + REPROBE), [mapped, bound]);
        assert_eq!(step(later + PUNCH - MS), [mapped, bound]);
        let (ways, change) = path.step(later + PUNCH, || drawn.next());
        assert_eq!((ways, change), (relayed(), Some(Change::Unpunched)));
        assert_eq!(path.step(later + PUNCH + MS, || drawn.next()).1, None);
        // Each address kept the challenge its first probe drew.
        assert_eq!(drawn.0, 2);
    }

    /// An address whose challenge can't be drawn isn't probed, and is tried again a [`REPROBE`]
    /// later.
    #[test]
    fn an_address_without_a_challenge_isn_t_probed() {
        let start = Instant::now();
        let mut path = Path::default();
        let mapped = at("203.0.113.7:40000");
        path.at([mapped, mapped], at("10.0.0.2:50000"));
        let mut draws = 0;
        let mut undrawn = || {
            draws += 1;
            None
        };
        assert_eq!(path.step(start, &mut undrawn), (relayed(), None));
        assert_eq!(
            path.step(start + REPROBE - MS, &mut undrawn),
            (relayed(), None)
        );
        assert_eq!(draws, 1);
        assert_eq!(probed(&path.step(start + REPROBE, || Some(7)).0), [mapped]);
    }

    /// Counts the probes of `ways`, sent at `now`, by address, failing at one sooner than a
    /// [`REPROBE`] after the last to its address.
    fn count(ways: &Ways, now: Instant, last: &mut BTreeMap<SocketAddr, (Instant, usize)>) {
        for to in probed(ways) {
            let (sent, probes) = last.entry(to).or_insert((now, 0));
            assert!(
                *probes == 0 || now - *sent >= REPROBE,
                "{to} again after {:?}",
                now - *sent
            );
            (*sent, *probes) = (now, *probes + 1);
        }
    }

    /// An `at` naming addresses that never answer draws only probes there, at their rate.
    ///
    /// Here the other's packets also come direct from one of them, saying it hears this end, as a
    /// peer forging their source would send. Without an answer, each address gets a probe each
    /// [`REPROBE`] for [`PUNCH`], and no packet.
    #[test]
    fn addresses_that_never_answer_get_only_probes_at_their_rate() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let (aimed, other) = (at("198.51.100.7:40000"), at("192.168.1.9:50123"));
        path.at([aimed, other], at("10.0.0.2:50000"));
        let mut last = BTreeMap::new();
        for ms in 0..PUNCH.as_millis() as u32 + 100 {
            let now = start + ms * MS;
            path.look(now);
            path.came(Some(aimed), true, now);
            let (ways, _) = path.step(now, || drawn.next());
            assert_eq!(ways.direct, None, "at {ms} ms");
            count(&ways, now, &mut last);
        }
        let probes: Vec<usize> = last.values().map(|&(_, probes)| probes).collect();
        let each = (PUNCH.as_millis() / REPROBE.as_millis()) as usize;
        assert_eq!(probes, [each, each]);
    }

    /// An address moved among the places, or dropped and given again, is probed at most once each
    /// [`REPROBE`].
    ///
    /// Here `at`s move a third party's address between the places an `at` gives, each 10 ms. A
    /// forged source puts it at [`CAME`], and other addresses take its places. No address is
    /// probed sooner than a [`REPROBE`] after its last probe. At most [`CANDIDATES`] probes go in
    /// any [`REPROBE`] together.
    #[test]
    fn an_address_moved_between_places_is_probed_at_most_once_each_reprobe() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let ours = at("10.0.0.2:50000");
        let aimed = at("198.51.100.7:40000");
        let (x, y) = (at("198.51.100.8:40000"), at("198.51.100.9:40000"));
        let mut last = BTreeMap::new();
        let mut sent = Vec::new();
        for ms in 0..PUNCH.as_millis() as u32 {
            let now = start + ms * MS;
            match ms / 10 % 4 {
                0 => path.at([aimed, x], ours),
                1 => path.at([x, aimed], ours),
                2 => {
                    path.at([x, y], ours);
                    path.came(Some(aimed), true, now);
                }
                // Leaves it at CAME, from where the next `at` takes it to place 0.
                _ => path.at([y, x], ours),
            }
            let (ways, _) = path.step(now, || drawn.next());
            count(&ways, now, &mut last);
            sent.extend(ways.probes.iter().flatten().map(|_| now));
        }
        for (first, &from) in sent.iter().enumerate() {
            let within = sent[first..]
                .iter()
                .take_while(|&&probe| probe - from < REPROBE);
            assert!(within.count() <= CANDIDATES, "at {from:?}");
        }
        let each = (PUNCH.as_millis() / REPROBE.as_millis()) as usize;
        assert!(last[&aimed].1 <= each, "{}", last[&aimed].1);
    }

    /// One destination named under scope IDs and flow labels is one address, probed at most once
    /// each [`REPROBE`].
    ///
    /// Here an `at` names a third party's IPv6 address under two scope IDs. Packets come from it
    /// under a third, and with a flow label, as from forged sources. The OS sends to the one
    /// destination whatever they are, because the address isn't link-local. It gets at most ten
    /// probes a second. A link without a relay takes its address so too, and a link-local address
    /// keeps its scope ID.
    #[test]
    fn a_destination_named_under_scope_ids_is_probed_as_one_address() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let aimed = at("[2001:db8::1]:40000");
        let named = [at("[2001:db8::1%1]:40000"), at("[2001:db8::1%2]:40000")];
        path.at(named, at("[2001:db8::5]:50000"));
        let SocketAddr::V6(mut labeled) = aimed else {
            panic!("an IPv6 address");
        };
        labeled.set_flowinfo(7);
        let forged = [at("[2001:db8::1%3]:40000"), SocketAddr::V6(labeled)];
        let mut last = BTreeMap::new();
        for ms in 0..PUNCH.as_millis() as u32 {
            let now = start + ms * MS;
            path.look(now);
            path.came(Some(forged[ms as usize % 2]), true, now);
            let (ways, _) = path.step(now, || drawn.next());
            assert_eq!(ways.direct, None, "at {ms} ms");
            count(&ways, now, &mut last);
        }
        assert_eq!(last.keys().copied().collect::<Vec<_>>(), [aimed]);
        let each = (PUNCH.as_millis() / REPROBE.as_millis()) as usize;
        assert_eq!(last[&aimed].1, each);

        let mut path = Path::default();
        path.only(at("[2001:db8::1%4]:40000"));
        assert_eq!(probed(&path.step(start, || Some(1)).0), [aimed]);
        let link_local = at("[fe80::1%4]:40000");
        path.only(link_local);
        assert_eq!(
            probed(&path.step(start + REPROBE, || Some(2)).0),
            [link_local]
        );
    }

    /// Packets from forged sources, saying the other hears this end, draw only probes there.
    ///
    /// Each comes from an address of its own, as a forger's might. Each address takes the place of
    /// the last at [`CAME`]. That place is probed each [`REPROBE`] at most, whatever address it
    /// holds, and no packet goes to any of them. The `at`'s address, proven, gets no packet
    /// either, because none comes from there.
    #[test]
    fn forged_sources_get_only_probes_at_their_rate() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let mapped = at("203.0.113.7:40000");
        path.at([mapped, mapped], at("10.0.0.2:50000"));
        path.step(start, || drawn.next());
        path.echoed(1, start);
        let mut probes = 0;
        let mut last = None;
        for ms in 0..PUNCH.as_millis() as u32 + 100 {
            let now = start + ms * MS;
            let port = 1000 + u16::try_from(ms).expect("a port");
            let forged = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 9), port));
            path.look(now);
            path.came(Some(forged), true, now);
            let (ways, change) = path.step(now, || drawn.next());
            assert_eq!(ways.direct, None, "at {ms} ms");
            assert!(!matches!(change, Some(Change::Direct(_))), "at {ms} ms");
            if let Some(probe) = ways.probes[CAME] {
                assert_eq!(probe.to, forged);
                assert!(last.is_none_or(|last| now - last >= REPROBE), "at {ms} ms");
                (last, probes) = (Some(now), probes + 1);
            }
        }
        assert_eq!(probes, PUNCH.as_millis() / REPROBE.as_millis());
    }

    /// Packets from addresses not proven leave a direct way as it is.
    ///
    /// Here the link goes direct to where the other's packets come from, proven at [`CAME`], as
    /// behind a router that maps each destination its own way. Then packets also come from other
    /// addresses, as from forged sources. The way stays direct to the proven address, with no
    /// change and no probe.
    #[test]
    fn packets_from_addresses_not_proven_leave_a_direct_way_as_it_is() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let (mapped, bound) = (at("203.0.113.7:40000"), at("192.168.1.5:50123"));
        path.at([mapped, bound], at("10.0.0.2:50000"));
        let from = at("203.0.113.7:40001");
        path.look(start);
        path.came(Some(from), true, start);
        assert_eq!(
            probed(&path.step(start, || drawn.next()).0),
            [mapped, bound, from]
        );
        path.echoed(3, start);
        path.look(start + MS);
        path.came(Some(from), true, start + MS);
        let (ways, change) = path.step(start + MS, || drawn.next());
        assert_eq!((ways, change), (direct(from), Some(Change::Direct(from))));
        for ms in 2..1000 {
            let now = start + ms * MS;
            let port = 1000 + u16::try_from(ms).expect("a port");
            let forged = SocketAddr::from((Ipv4Addr::new(198, 51, 100, 9), port));
            path.look(now);
            if ms % 4 == 0 {
                path.came(Some(from), true, now);
            }
            path.came(Some(forged), true, now);
            let stepped = path.step(now, || drawn.next());
            assert_eq!(stepped, (direct(from), None), "at {ms} ms");
        }
    }

    /// A changed `at` leaves a direct way as it is.
    ///
    /// - The link goes direct to an address an `at` gave. A later `at` leaves it out, as the other
    ///   end sends once its router maps it anew, or once someone forges the relay's answer. The
    ///   address keeps its proof at [`CAME`], and the way stays direct to it, with no change.
    /// - Once none comes from it for the quiet, back to the relay, probing the new addresses and
    ///   the old.
    #[test]
    fn a_changed_at_leaves_a_direct_way_as_it_is() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let ours = at("10.0.0.2:50000");
        let (mapped, bound) = (at("203.0.113.7:40000"), at("192.168.1.5:50123"));
        path.at([mapped, bound], ours);
        path.step(start, || drawn.next());
        path.echoed(1, start);
        path.look(start + MS);
        path.came(Some(mapped), true, start + MS);
        let (ways, change) = path.step(start + MS, || drawn.next());
        assert_eq!(
            (ways, change),
            (direct(mapped), Some(Change::Direct(mapped)))
        );
        let (moved, rebound) = (at("203.0.113.7:40001"), at("192.168.1.5:50124"));
        path.at([moved, rebound], ours);
        let mut now = start;
        for ms in 2..100 {
            now = start + ms * MS;
            path.look(now);
            path.came(Some(mapped), true, now);
            assert_eq!(
                path.step(now, || drawn.next()),
                (direct(mapped), None),
                "at {ms} ms"
            );
        }
        let quiet = now + path.quiet();
        path.look(quiet);
        let (ways, change) = path.step(quiet, || drawn.next());
        assert_eq!((ways.direct, change), (None, Some(Change::Stopped)));
        assert_eq!(probed(&ways), [moved, rebound, mapped]);
    }

    /// A link without a relay sends to its one address only once the other end answers a probe
    /// there.
    ///
    /// - Until answered, the address gets a probe each [`REPROBE`] up to [`PUNCH`], and packets
    ///   are lost.
    /// - An answer carrying another challenge proves nothing.
    /// - Once answered within [`PUNCH`], packets go there, with no probe until [`CONSENT`].
    /// - The address given again keeps its proof. Another address starts unproven and probes anew.
    #[test]
    fn a_link_without_a_relay_sends_to_its_address_once_answered() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let only = at("192.0.2.7:50123");
        path.only(only);
        let probing = Ways {
            direct: None,
            probes: [
                Some(Probe {
                    to: only,
                    challenge: 1,
                }),
                None,
                None,
            ],
        };
        assert_eq!(path.step(start, || drawn.next()), (probing, None));
        let lost = path.step(start + REPROBE - MS, || drawn.next());
        assert_eq!(lost, (relayed(), None));
        let later = start + PUNCH - REPROBE;
        assert_eq!(probed(&path.step(later, || drawn.next()).0), [only]);
        path.echoed(2, later + MS);
        assert_eq!(path.step(later + MS, || drawn.next()), (relayed(), None));
        path.echoed(1, later + 2 * MS);
        assert_eq!(
            path.step(later + 2 * MS, || drawn.next()),
            (direct(only), None)
        );
        path.only(only);
        assert_eq!(
            path.step(later + 3 * MS, || drawn.next()),
            (direct(only), None)
        );
        let moved = at("192.0.2.7:50124");
        path.only(moved);
        let (ways, change) = path.step(later + REPROBE, || drawn.next());
        assert_eq!(
            (ways.direct, probed(&ways), change),
            (None, vec![moved], None)
        );
        assert_eq!(drawn.0, 2);
    }

    /// A link without a relay slows to a probe each [`CONSENT`] after [`PUNCH`], with
    /// [`Change::Unpunched`], and hurries again when given a new address. Each packet from the
    /// address draws a probe at once, at most one each [`REPROBE`].
    #[test]
    fn a_link_without_a_relay_slows_its_probes_after_punch() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let only = at("192.0.2.7:50123");
        path.only(only);
        assert_eq!(probed(&path.step(start, || drawn.next()).0), [only]);
        assert_eq!(
            probed(&path.step(start + PUNCH - MS, || drawn.next()).0),
            [only]
        );
        assert_eq!(
            path.step(start + PUNCH, || drawn.next()),
            (relayed(), Some(Change::Unpunched))
        );
        let latest = start + PUNCH - MS;
        assert_eq!(
            path.step(latest + CONSENT - MS, || drawn.next()),
            (relayed(), None)
        );
        let (ways, change) = path.step(latest + CONSENT, || drawn.next());
        assert_eq!((probed(&ways), change), (vec![only], None));
        path.called();
        assert_eq!(
            path.step(latest + CONSENT + REPROBE - MS, || drawn.next()),
            (relayed(), None)
        );
        path.called();
        let called = latest + CONSENT + REPROBE;
        assert_eq!(probed(&path.step(called, || drawn.next()).0), [only]);
        assert_eq!(
            path.step(called + REPROBE, || drawn.next()),
            (relayed(), None)
        );
        assert_eq!(drawn.0, 1);

        let moved = at("192.0.2.7:50124");
        path.only(moved);
        let given = called + 2 * REPROBE;
        assert_eq!(probed(&path.step(given, || drawn.next()).0), [moved]);
        let (_, change) = path.step(given + PUNCH, || drawn.next());
        assert_eq!(change, Some(Change::Unpunched));
        path.echoed(2, given + PUNCH + MS);
        assert_eq!(
            path.step(given + PUNCH + MS, || drawn.next()),
            (direct(moved), None)
        );
    }

    /// Both direct-only and relayed links emit rotated consent probes every [`CONSENT`], ignore
    /// replayed old challenges, and expire unconfirmed proofs at [`CONSENT_EXPIRY`].
    #[test]
    fn consent_probes_rotate_reject_replays_and_expire_on_alone_and_relayed_links() {
        // 1. Direct-only (`alone`) link: rotated refresh keeps consent alive; replay rejected;
        //    30s silence expires with `Change::Stopped` and re-probes, until an answer.
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let only = at("192.0.2.7:50123");
        path.only(only);
        let (ways, change) = path.step(start, || drawn.next());
        assert_eq!(change, None);
        let first = ways.probes[0].expect("initial probe").challenge;
        path.echoed(first, start + MS);
        assert_eq!(
            path.step(start + CONSENT, || drawn.next()),
            (direct(only), None),
            "not yet CONSENT since proven_at"
        );
        let refresh_at = start + MS + CONSENT;
        let (ways, change) = path.step(refresh_at, || drawn.next());
        assert_eq!(change, None);
        assert_eq!(ways.direct, Some(only));
        let second = ways.probes[0].expect("consent refresh probe").challenge;
        assert_ne!(second, first, "consent challenge must rotate");
        // No duplicate refresh before the next CONSENT interval.
        assert_eq!(
            path.step(refresh_at + REPROBE, || drawn.next()),
            (direct(only), None)
        );
        // Replaying the old challenge does NOT refresh `proven_at`.
        path.echoed(first, refresh_at + 2 * REPROBE);
        // Echoing the fresh challenge DOES refresh `proven_at`.
        let confirmed_at = refresh_at + 3 * REPROBE;
        path.echoed(second, confirmed_at);
        // Replaying `second` after it was echoed must not refresh `proven_at` later.
        let silent_start = confirmed_at;
        let (ways, _) = path.step(silent_start + CONSENT, || drawn.next());
        let third = ways.probes[0].expect("next consent probe").challenge;
        assert_ne!(third, second);
        path.echoed(second, silent_start + CONSENT + MS);
        // Advance through CONSENT intervals without answering `third` or later challenges.
        let (ways, _) = path.step(silent_start + 2 * CONSENT, || drawn.next());
        let fourth = ways.probes[0].expect("rotated again").challenge;
        assert_ne!(fourth, third);
        assert_eq!(ways.direct, Some(only));
        // Still valid 1 ms before CONSENT_EXPIRY since `silent_start`.
        assert_eq!(
            path.step(silent_start + CONSENT_EXPIRY - MS, || drawn.next())
                .0
                .direct,
            Some(only)
        );
        // Expires at `silent_start + CONSENT_EXPIRY`: reports `Stopped`, drops direct, re-probes.
        let expired = silent_start + CONSENT_EXPIRY;
        assert_eq!(
            path.step(expired, || drawn.next()),
            (relayed(), Some(Change::Stopped))
        );
        let again = expired + REPROBE;
        let (ways, change) = path.step(again, || drawn.next());
        assert_eq!((probed(&ways), change), (vec![only], None));
        let probe = ways.probes[0].expect("a probe").challenge;
        path.echoed(fourth, again + MS);
        assert_eq!(
            path.step(again + MS, || drawn.next()),
            (relayed(), None),
            "an answer to a probe from before"
        );
        path.echoed(probe, again + 2 * MS);
        assert_eq!(
            path.step(again + 2 * MS, || drawn.next()),
            (direct(only), None)
        );

        // 2. Relayed link: consent refresh while direct, replay rejected, 30s expiry falls back
        //    to relay with `Change::Stopped` and re-probes.
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let mapped = at("203.0.113.7:40000");
        path.at([mapped, mapped], at("10.0.0.2:50000"));
        let (ways, _) = path.step(start, || drawn.next());
        let c1 = ways.probes[0].expect("initial probe").challenge;
        path.echoed(c1, start + MS);
        path.look(start + 2 * MS);
        path.came(Some(mapped), true, start + 2 * MS);
        let (ways, change) = path.step(start + 2 * MS, || drawn.next());
        assert_eq!(
            (ways, change),
            (direct(mapped), Some(Change::Direct(mapped)))
        );
        // At 5s past `proven_at`, emits a rotated consent probe while staying direct.
        let t_refresh = start + MS + CONSENT;
        path.look(t_refresh);
        path.came(Some(mapped), true, t_refresh);
        let (ways, change) = path.step(t_refresh, || drawn.next());
        assert_eq!(change, None);
        assert_eq!(ways.direct, Some(mapped));
        let c2 = ways.probes[0].expect("relayed consent refresh").challenge;
        assert_ne!(c2, c1);
        // Replaying `c1` does not prevent expiry at `start + MS + CONSENT_EXPIRY`.
        path.echoed(c1, t_refresh + MS);
        let t_expire = start + MS + CONSENT_EXPIRY;
        path.look(t_expire);
        path.came(Some(mapped), true, t_expire);
        let (ways, change) = path.step(t_expire, || drawn.next());
        assert_eq!(ways.direct, None, "expired proof drops back to relay");
        assert_eq!(change, Some(Change::Stopped));
        assert_eq!(probed(&ways), [mapped], "re-probes after falling back");
    }

    /// An address the other end answers for gets the packets, once both ends hear each other.
    ///
    /// - The other's packets come direct from one of its addresses and say it hears this end:
    ///   probes still.
    /// - The other end answers another address's challenge: probes still.
    /// - It answers that address's: packets go only there, reported once.
    #[test]
    fn an_address_answered_for_gets_the_packets() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let (mapped, bound) = (at("203.0.113.7:40000"), at("192.168.1.5:50123"));
        path.at([mapped, bound], at("192.168.1.9:50000"));
        path.step(start, || drawn.next());
        path.look(start + MS);
        path.came(Some(bound), true, start + MS);
        assert_eq!(
            path.step(start + 2 * MS, || drawn.next()),
            (relayed(), None)
        );
        path.echoed(1, start + 3 * MS);
        assert_eq!(path.step(start + 3 * MS, || drawn.next()).0.direct, None);
        path.echoed(2, start + 4 * MS);
        let (ways, change) = path.step(start + 4 * MS, || drawn.next());
        assert_eq!((ways, change), (direct(bound), Some(Change::Direct(bound))));
        assert_eq!(path.step(start + 5 * MS, || drawn.next()).1, None);
    }

    /// A link goes direct only once both ends say they hear each other direct.
    ///
    /// - A packet came direct, but the other's packets don't say it has had one: probes still.
    /// - Once the other's packets say so, and the other end has answered the address's challenge:
    ///   only direct, to where the packet came from, reported once.
    /// - Once none has come direct for [`QUIET`], or the other's packets say the other hasn't had
    ///   one: back to the relay, probing again.
    #[test]
    fn a_link_goes_direct_once_both_ends_hear_each_other_so() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let (mapped, bound) = (at("203.0.113.7:40000"), at("192.168.1.5:50123"));
        path.at([mapped, bound], at("10.0.0.2:50000"));
        path.step(start, || drawn.next());
        // From a port other than the one given, like a router mapping each destination its own way.
        let from = at("203.0.113.7:40001");
        path.look(start + MS);
        path.came(Some(from), false, start + MS);
        assert!(path.hears_direct());
        let (ways, change) = path.step(start + REPROBE, || drawn.next());
        assert_eq!(
            (ways.direct, probed(&ways), change),
            (None, vec![mapped, bound, from], None)
        );
        path.echoed(3, start + REPROBE);
        let confirmed = start + REPROBE + MS;
        path.look(confirmed);
        path.came(None, true, confirmed);
        let (ways, change) = path.step(confirmed + MS, || drawn.next());
        assert_eq!((ways, change), (direct(from), Some(Change::Direct(from))));
        assert_eq!(path.step(confirmed + 2 * MS, || drawn.next()).1, None);

        let quiet = start + MS + QUIET;
        path.look(quiet);
        assert!(!path.hears_direct());
        let (ways, change) = path.step(quiet, || drawn.next());
        assert_eq!((ways.direct, change), (None, Some(Change::Stopped)));
        assert_eq!(probed(&ways), [mapped, bound, from]);
        path.look(quiet + MS);
        path.came(Some(from), true, quiet + MS);
        assert_eq!(
            path.step(quiet + MS, || drawn.next()).1,
            Some(Change::Direct(from))
        );
        path.came(Some(from), false, quiet + 2 * MS);
        let (ways, change) = path.step(quiet + 2 * MS, || drawn.next());
        assert_eq!((ways.direct, change), (None, Some(Change::Stopped)));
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
        path.step(start, || Some(1));
        path.echoed(1, start);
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
                let (ways, change) = path.step(now + frame * gap / 8, || None);
                // The second packet gives the first gap.
                if packet > 1 {
                    assert!(ways.direct.is_some(), "at packet {packet}, frame {frame}");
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
        assert!(path.step(last + 3 * MOST_QUIET, || None).0.direct.is_some());
        path.look(last + MOST_QUIET);
        let (ways, change) = path.step(last + MOST_QUIET, || None);
        assert_eq!((ways.direct, change), (None, Some(Change::Stopped)));
    }

    /// A link that went direct goes direct again once the other end's frames resume, held for
    /// longer than a proof lasts. Meanwhile it probes each [`CONSENT`] past [`PUNCH`].
    ///
    /// Each end sends 50 packets a second, and hears the other at once. What comes to the held end
    /// waits in its socket.
    #[test]
    fn a_link_goes_direct_again_after_the_other_end_is_held() {
        /// An end: its path, what waits in its socket, and the challenges answered on the stream.
        struct End {
            path: Path,
            at: SocketAddr,
            socket: Vec<(Option<SocketAddr>, bool, Option<u64>)>,
            stream: Vec<u64>,
            direct: bool,
            probes: usize,
        }
        /// A frame of `end`: it takes what came and sends a packet and the probes due to `other`.
        fn frame(end: &mut End, other: &mut End, now: Instant, drawn: &mut Drawn) {
            end.path.look(now);
            for challenge in end.stream.drain(..) {
                end.path.echoed(challenge, now);
            }
            for (from, hears, probe) in end.socket.drain(..) {
                end.path.came(from, hears, now);
                if let Some(challenge) = probe.filter(|&probe| end.path.answer(probe, now)) {
                    other.stream.push(challenge);
                }
            }
            let hears = end.path.hears_direct();
            let (ways, _) = end.path.step(now, || drawn.next());
            end.direct = ways.direct.is_some();
            other
                .socket
                .push((ways.direct.map(|_| end.at), hears, None));
            for probe in ways.probes.into_iter().flatten() {
                assert_eq!(probe.to, other.at);
                end.probes += 1;
                other
                    .socket
                    .push((Some(end.at), hears, Some(probe.challenge)));
            }
        }
        let mut drawn = Drawn::default();
        let [mut ours, mut theirs] = ["203.0.113.7:40000", "198.51.100.7:40000"].map(|text| End {
            path: Path::default(),
            at: at(text),
            socket: Vec::new(),
            stream: Vec::new(),
            direct: false,
            probes: 0,
        });
        ours.path.at([theirs.at; 2], ours.at);
        theirs.path.at([ours.at; 2], theirs.at);
        let mut now = Instant::now();
        let mut play = |ours: &mut End, theirs: &mut End, held: bool, time: Duration| {
            let end = now + time;
            while now < end {
                now += 20 * MS;
                frame(ours, theirs, now, &mut drawn);
                if !held {
                    frame(theirs, ours, now, &mut drawn);
                }
            }
        };
        play(&mut ours, &mut theirs, false, Duration::from_secs(1));
        assert!(ours.direct && theirs.direct);
        for held in [
            QUIET + PUNCH,
            CONSENT_EXPIRY + 2 * PUNCH,
            20 * CONSENT_EXPIRY,
        ] {
            play(&mut ours, &mut theirs, true, MOST_QUIET + PUNCH);
            assert!(!ours.direct, "through the relay");
            ours.probes = 0;
            play(&mut ours, &mut theirs, true, held);
            let most = held.as_secs() / CONSENT.as_secs() + 1;
            assert!(ours.probes as u64 <= most, "{} in {held:?}", ours.probes);
            play(&mut ours, &mut theirs, false, Duration::from_secs(1));
            assert!(ours.direct && theirs.direct, "held for {held:?}");
        }
    }

    /// A way that works only one way is never taken, its address proven or not.
    ///
    /// Here this end hears the other direct, and the other never says it hears this end.
    #[test]
    fn a_way_that_works_one_way_alone_is_never_taken() {
        let start = Instant::now();
        let mut path = Path::default();
        let mapped = at("203.0.113.7:40000");
        path.at([mapped, mapped], at("10.0.0.2:50000"));
        path.step(start, || Some(1));
        path.echoed(1, start);
        for ms in 0..PUNCH.as_millis() as u32 + 100 {
            let now = start + ms * MS;
            path.look(now);
            path.came(Some(mapped), false, now);
            let (ways, change) = path.step(now, || None);
            assert_eq!(ways.direct, None, "at {ms} ms");
            assert!(!matches!(change, Some(Change::Direct(_))), "at {ms} ms");
        }
    }

    /// An `at` starts probing at most once a [`PUNCH`].
    ///
    /// - A later `at` that comes sooner has its addresses probed as probing goes on.
    /// - It starts probing again a `PUNCH` after the last start, not a `PUNCH` after it came.
    /// - An `at` after that starts probing at once.
    #[test]
    fn an_at_starts_probing_at_most_once_a_punch() {
        let start = Instant::now();
        let mut path = Path::default();
        let mut drawn = Drawn::default();
        let ours = at("10.0.0.2:50000");
        let (first, second) = (at("203.0.113.7:40000"), at("203.0.113.8:40000"));
        path.at([first, first], ours);
        let mut step = |path: &mut Path, now| {
            let (ways, change) = path.step(now, || drawn.next());
            (probed(&ways), change)
        };
        assert_eq!(step(&mut path, start), (vec![first], None));
        path.at([second, second], ours);
        assert_eq!(step(&mut path, start + REPROBE), (vec![second], None));
        assert_eq!(step(&mut path, start + PUNCH), (vec![second], None));
        let restarted = start + PUNCH + 2 * REPROBE;
        assert_eq!(step(&mut path, restarted), (vec![second], None));
        let unpunched = (Vec::new(), Some(Change::Unpunched));
        assert_eq!(step(&mut path, start + 2 * PUNCH), unpunched);
        path.at([first, first], ours);
        assert_eq!(step(&mut path, start + 2 * PUNCH + MS), (vec![first], None));
    }

    /// A probe's challenge is answered once, and at most [`CANDIDATES`] answers go each
    /// [`REPROBE`].
    ///
    /// - The other's three addresses' probes, each [`REPROBE`]: each challenge answered once.
    /// - A flood of challenges, ten a millisecond for a second: thirty answered.
    #[test]
    fn challenges_are_answered_once_each_and_at_most_three_a_tenth_of_a_second() {
        let start = Instant::now();
        let mut path = Path::default();
        for round in 0..5 {
            let now = start + round * REPROBE;
            let answered = [1, 2, 3].map(|challenge| path.answer(challenge, now));
            assert_eq!(answered, [round == 0; 3], "round {round}");
        }
        let flood = start + Duration::from_secs(1);
        let mut answers = 0;
        for ms in 0..1000 {
            for challenge in 0..10 {
                let challenge = 1000 + 10 * u64::from(ms) + challenge;
                answers += usize::from(path.answer(challenge, flood + ms * MS));
            }
        }
        assert_eq!(answers, 30);
    }

    /// Addresses that could reach something other than the other end are never probed.
    ///
    /// - That holds for those an `at` gives, and for where a packet comes from.
    /// - An IPv4 address mapped into IPv6 counts as the IPv4 one.
    #[test]
    fn addresses_that_could_reach_another_are_skipped() {
        let start = Instant::now();
        let ours = at("192.168.1.5:50000");
        let skipped = [
            "[2001:db8::1]:40000",
            "0.0.0.0:40000",
            "127.0.0.1:40000",
            "255.255.255.255:9",
            "224.0.0.1:9",
        ]
        .map(at);
        let mut path = Path::default();
        for skipped in skipped {
            path.at([skipped, skipped], ours);
            assert_eq!(probed(&path.step(start, || Some(1)).0), [], "{skipped}");
        }
        let given = at("192.168.1.9:40000");
        path.at([given, given], ours);
        for (place, skipped) in (1..).zip(skipped) {
            let now = start + place * REPROBE;
            path.came(Some(skipped), false, now);
            assert_eq!(probed(&path.step(now, || Some(2)).0), [given], "{skipped}");
        }

        let ours = at("[2001:db8::5]:50000");
        let mapped = [
            "[::ffff:0.0.0.0]:40000",
            "[::ffff:127.0.0.1]:40000",
            "[::ffff:255.255.255.255]:9",
            "[::ffff:224.0.0.1]:9",
        ]
        .map(at);
        let mut path = Path::default();
        for skipped in mapped {
            path.at([skipped, skipped], ours);
            assert_eq!(probed(&path.step(start, || Some(1)).0), [], "{skipped}");
        }
        let given = at("[::ffff:203.0.113.7]:40000");
        path.at([given, given], ours);
        assert_eq!(probed(&path.step(start, || Some(1)).0), [given]);

        let mut path = Path::default();
        let loopback = at("127.0.0.1:40000");
        path.at([loopback, loopback], at("127.0.0.1:50000"));
        assert_eq!(probed(&path.step(start, || Some(1)).0), [loopback]);
    }
}
