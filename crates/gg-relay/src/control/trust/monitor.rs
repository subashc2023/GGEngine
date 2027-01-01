//! Check the active TLS material even while the relay is idle or a reload keeps failing.

use std::collections::HashSet;
use std::time::{Duration, Instant};
use std::{fmt, io};

use tracing::{info, warn};

use super::{CertificateDer, HostChain, Server, UnixTime, Version, digest, parse_x509_certificate};
use crate::codes;

const DAY: i64 = 86_400;
const REMINDER: Duration = Duration::from_hours(24);
const STATE_REPORT: Duration = Duration::from_hours(1);

pub(in crate::control) struct Hex<'a>(pub(in crate::control) &'a [u8]);

impl fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::write_hex(self.0, f)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Certificate {
    role: &'static str,
    fingerprint: [u8; 32],
    validity: Option<(i64, i64)>,
}

impl Certificate {
    pub(super) fn read(role: &'static str, der: &CertificateDer<'_>) -> Self {
        // This parser supplies diagnostics only. rustls decides which credentials to accept.
        let validity = parse_x509_certificate(der).ok().map(|(_, cert)| {
            let dates = cert.validity();
            (dates.not_before.timestamp(), dates.not_after.timestamp())
        });
        Self {
            role,
            fingerprint: digest(der),
            validity,
        }
    }
}

fn status(now: i64, start: i64, end: i64, crl: bool) -> Option<&'static str> {
    // Match webpki. notAfter is inclusive and nextUpdate is exclusive.
    if now < start {
        Some("not_yet_valid")
    } else if now > end || (crl && now == end) {
        Some("expired")
    } else if end - now <= (if crl { DAY } else { 30 * DAY }) {
        Some("expiring")
    } else {
        None
    }
}

type Alerts = HashSet<(&'static str, [u8; 32], &'static str)>;

/// Keep only the previous sweep. Rooms that leave and lists that retire take no space.
#[derive(Default)]
pub(crate) struct Monitor {
    alerts: Alerts,
    reminded: Option<Instant>,
    rejected: Option<(String, Instant)>,
    tls_error: Option<(String, Instant)>,
    state: Option<(bool, Instant)>,
}

impl Monitor {
    pub(crate) fn check(&mut self, server: &Server, hosts: &[HostChain]) {
        if self.reminded.is_none() && server.checks_revocation() && !server.persists_crl_history() {
            info!(
                code = codes::RELAY_CRL_STATE.as_str(),
                status = "memory_only",
                "Use --host-crl-state to preserve rollback protection across restarts"
            );
        }
        if self.reminded.is_none_or(|at| at.elapsed() >= REMINDER) {
            self.alerts.clear();
            self.reminded = Some(Instant::now());
        }
        let now = UnixTime::now().as_secs() as i64;
        // Only the authenticated leaf identifies the host. A peer may send extra certificates.
        let leaves = hosts
            .iter()
            .filter_map(|chain| chain.first())
            .map(|leaf| Certificate::read("host", leaf));
        let previous = std::mem::take(&mut self.alerts);
        certificates(
            &mut self.alerts,
            &previous,
            server
                .identity
                .certificates
                .iter()
                .chain(&server.certificates)
                .copied()
                .chain(leaves),
            now,
        );
        let Some(trust) = &server.trust else { return };
        for (issuer, &next) in &trust.updates {
            let version = &trust.history[issuer];
            let Some(status) = status(now, version.issued, next, true) else {
                continue;
            };
            let key = ("crl", version.content, status);
            self.alerts.insert(key);
            if !previous.contains(&key) {
                warn!(
                    code = codes::RELAY_CRL.as_str(),
                    status,
                    issuer = %Hex(issuer),
                    number = %Hex(&version.number),
                    this_update = version.issued,
                    next_update = next,
                    remaining_secs = next - now,
                    "Check the host CRL and publish a current list"
                );
            }
        }
        if let Some(store) = &trust.store {
            let result = store.check(&trust.history);
            let healthy = result.is_ok();
            if self
                .state
                .is_some_and(|(was, at)| was == healthy && at.elapsed() < STATE_REPORT)
            {
                return;
            }
            self.state = Some((healthy, Instant::now()));
            let issuers = trust.history.len();
            let active = trust.updates.len();
            match result {
                Ok(()) => info!(
                    code = codes::RELAY_CRL_STATE.as_str(),
                    status = "healthy",
                    operation = "check",
                    issuers,
                    active,
                    "Saved CRL history matches the relay"
                ),
                Err(error) => warn!(
                    code = codes::RELAY_CRL_STATE.as_str(),
                    status = "unhealthy", operation = "check", issuers, active, %error,
                    "Check the CRL state directory before restarting"
                ),
            }
        }
    }

    pub(crate) fn startup_error(error: &io::Error) {
        if let Some(fault) = fault(error) {
            fault.report("startup");
        }
    }

    pub(crate) fn rotation(&mut self, server: &Server, result: io::Result<bool>) {
        let fingerprint = Hex(&server.identity.certificates[0].fingerprint);
        match result {
            Err(error) => {
                if report(&mut self.tls_error, &error) {
                    warn!(
                        code = codes::RELAY_TLS.as_str(),
                        status = "rejected", %fingerprint, %error,
                        "Kept the active relay certificate and key"
                    );
                }
            }
            Ok(rotated) => {
                let recovered = self.tls_error.take().is_some();
                if rotated {
                    info!(
                        code = codes::RELAY_TLS.as_str(),
                        status = "rotated", %fingerprint,
                        "New TLS handshakes use the replacement relay certificate"
                    );
                } else if recovered {
                    info!(
                        code = codes::RELAY_TLS.as_str(),
                        status = "restored", %fingerprint,
                        "TLS files match the active relay certificate and key again"
                    );
                }
            }
        }
    }

    pub(crate) fn rejected(&mut self, error: &io::Error) {
        if !report(&mut self.rejected, error) {
            return;
        }
        if let Some(fault) = fault(error) {
            if matches!(fault, Fault::State { .. }) {
                self.state = Some((false, Instant::now()));
            }
            fault.report("reload");
        } else {
            warn!(
                code = codes::RELAY_TRUST.as_str(),
                "Kept previous host trust: {error}"
            );
        }
    }

    pub(crate) fn accepted(&mut self) -> bool {
        self.rejected.take().is_some()
    }
}

pub(in crate::control) fn report(
    previous: &mut Option<(String, Instant)>,
    error: &io::Error,
) -> bool {
    let message = error.to_string();
    if previous
        .as_ref()
        .is_some_and(|(last, at)| *last == message && at.elapsed() < REMINDER)
    {
        return false;
    }
    *previous = Some((message, Instant::now()));
    true
}

fn certificates(
    current: &mut Alerts,
    previous: &Alerts,
    active: impl Iterator<Item = Certificate>,
    now: i64,
) {
    for cert in active {
        let Certificate {
            role,
            fingerprint,
            validity,
        } = cert;
        let state = match validity {
            Some((start, end)) => status(now, start, end, false),
            None => Some("unknown"),
        };
        let Some(status) = state else { continue };
        let key = (role, fingerprint, status);
        if current.insert(key) && !previous.contains(&key) {
            warn!(
                code = codes::RELAY_CERTIFICATE.as_str(),
                role, status,
                fingerprint = %Hex(&fingerprint),
                not_before = validity.map(|(start, _)| start),
                not_after = validity.map(|(_, end)| end),
                remaining_secs = validity.map(|(_, end)| end - now),
                "Check certificate validity and renew as needed"
            );
        }
    }
}

// Preserve the reason through io::Result so a generic file error cannot mask a rollback.
#[derive(Debug)]
pub(super) enum Fault {
    Rollback {
        issuer: [u8; 32],
        reason: &'static str,
        old: Version,
        candidate: Version,
    },
    Future {
        issuer: [u8; 32],
        number: [u8; 20],
        issued: i64,
        next: i64,
    },
    State {
        operation: &'static str,
        error: io::Error,
    },
}

impl Fault {
    fn report(&self, phase: &str) {
        match self {
            Self::Rollback {
                issuer,
                reason,
                old,
                candidate,
            } => warn!(
                code = codes::RELAY_CRL_ROLLBACK.as_str(),
                phase, reason,
                issuer = %Hex(issuer),
                previous_number = %Hex(&old.number),
                attempted_number = %Hex(&candidate.number),
                previous_this_update = old.issued,
                attempted_this_update = candidate.issued,
                "Rejected host CRL rollback"
            ),
            Self::Future {
                issuer,
                number,
                issued,
                next,
            } => warn!(
                code = codes::RELAY_CRL.as_str(),
                phase,
                status = "not_yet_valid",
                issuer = %Hex(issuer),
                number = %Hex(number),
                this_update = issued,
                next_update = next,
                "Rejected a host CRL issued in the future"
            ),
            Self::State { operation, error } => warn!(
                code = codes::RELAY_CRL_STATE.as_str(),
                phase, status = "unhealthy", operation, %error,
                "Could not use the saved CRL history"
            ),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rollback {
                issuer,
                reason,
                old,
                candidate,
            } => write!(
                f,
                "host CRL rollback for {} ({reason}, {} at {} to {} at {})",
                Hex(issuer),
                Hex(&old.number),
                old.issued,
                Hex(&candidate.number),
                candidate.issued
            ),
            Self::Future {
                issuer,
                number,
                issued,
                ..
            } => {
                write!(
                    f,
                    "host CRL {} for {} has thisUpdate {issued} in the future",
                    Hex(number),
                    Hex(issuer)
                )
            }
            Self::State { operation, error } => {
                write!(f, "cannot {operation} --host-crl-state: {error}")
            }
        }
    }
}

impl std::error::Error for Fault {}

impl From<Fault> for io::Error {
    fn from(fault: Fault) -> Self {
        Self::new(io::ErrorKind::InvalidData, fault)
    }
}

fn fault(error: &io::Error) -> Option<&Fault> {
    error.get_ref()?.downcast_ref()
}

#[test]
fn renewal_windows_and_expiry_match_the_verifier_at_the_deadline() {
    let end = 100 * DAY;
    let certificate = |now| status(now, 0, end, false);
    let list = |now| status(now, 0, end, true);
    assert_eq!(certificate(-1), Some("not_yet_valid"));
    assert_eq!(certificate(end - 30 * DAY - 1), None);
    assert_eq!(certificate(end - 30 * DAY), Some("expiring"));
    assert_eq!(certificate(end), Some("expiring"));
    assert_eq!(certificate(end + 1), Some("expired"));
    assert_eq!(list(-1), Some("not_yet_valid"));
    assert_eq!(list(end - DAY - 1), None);
    assert_eq!(list(end - DAY), Some("expiring"));
    assert_eq!(list(end - 1), Some("expiring"));
    assert_eq!(list(end), Some("expired"));
}
