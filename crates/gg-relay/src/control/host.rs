//! Renew a live registration on a separate authenticated connection to the same relay.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use rustls::sign::CertifiedKey;
use tracing::{info, warn};

use super::pem::Source;
use super::trust::{Hex, report};
use super::{Client, Control, HOST_ALPN, invalid};
use crate::{ANSWER, Endpoint, Hosting, Lease, RenewalProof, Room, VERSION, answer, codes, open};

/// The certificate chain and private key a relay operator authorized to host rooms.
///
/// Registrations watch the PEM files for replacements. Clones share the last accepted
/// credentials for reconnects, including while one of the files is being replaced.
#[derive(Clone)]
pub struct HostIdentity(Arc<Mutex<Arc<Credentials>>>);

impl std::fmt::Debug for HostIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostIdentity(..)")
    }
}

pub(super) struct Credentials {
    pub(super) fingerprint: [u8; 32],
    source: Option<Source>,
    key: Arc<CertifiedKey>,
}

impl Credentials {
    fn new(source: Option<Source>, key: CertifiedKey) -> Arc<Self> {
        Arc::new(Self {
            fingerprint: gg_sha256::digest(&key.cert[0]),
            source,
            key: Arc::new(key),
        })
    }

    fn replacement(&self) -> io::Result<Option<Arc<Self>>> {
        let Some(source) = &self.source else {
            return Ok(None);
        };
        Ok(source
            .replacement()?
            .map(|(source, key)| Self::new(Some(source), key)))
    }

    pub(super) fn resolver(&self) -> Arc<dyn rustls::client::ResolvesClientCert> {
        Arc::new(Resolver(Arc::downgrade(&self.key)))
    }
}

// The registration's rustls connection keeps its config for the whole session. Only
// the handshake needs the signing key. Let rotation release the previous key.
#[derive(Debug)]
struct Resolver(Weak<CertifiedKey>);

impl rustls::client::ResolvesClientCert for Resolver {
    fn resolve(&self, _: &[&[u8]], _: &[rustls::SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        self.0.upgrade()
    }

    fn has_certs(&self) -> bool {
        self.0.strong_count() != 0
    }
}

impl HostIdentity {
    /// Reads a leaf-first PEM client chain and its unencrypted PEM private key.
    ///
    /// Point both arguments at one file to publish the pair with a single rename.
    pub fn from_pem(cert: &Path, key: &Path) -> io::Result<Self> {
        let (source, key) = Source::load(cert, key, ("--relay-host-cert", "--relay-host-key"))?;
        Ok(Self::new(Some(source), key))
    }

    pub(super) fn new(source: Option<Source>, key: CertifiedKey) -> Self {
        Self(Arc::new(Mutex::new(Credentials::new(source, key))))
    }

    pub(super) fn current(&self) -> Arc<Credentials> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn accepted(&self, active: &Arc<Credentials>, relay: SocketAddr) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Arc::clone(active);
        info!(
            code = codes::RELAY_HOST_TLS.as_str(), status = "rotated",
            %relay, fingerprint = %Hex(&active.fingerprint),
            "The relay accepted the replacement host certificate"
        );
    }

    pub(crate) fn register(
        &self,
        endpoint: &Endpoint<'_>,
        room: Room,
        lease: Option<&Lease>,
    ) -> io::Result<Hosting> {
        let tls = endpoint.tls.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a host identity requires a tls:// relay",
            )
        })?;
        let register = |key: &Credentials| {
            Hosting::register(
                endpoint.address,
                Some(tls),
                Some(&tls.for_host(key)),
                room,
                lease,
            )
        };
        let mut active = self.current();
        // A previously revoked host can recover while disconnected. A partial or rejected
        // replacement must not prevent a reconnect with still-authorized credentials.
        let replacement = active.replacement().and_then(|next| {
            next.map(|next| register(&next).map(|host| (host, next)))
                .transpose()
        });
        let register_current = || {
            register(&active).inspect(|registered| {
                info!(
                    code = codes::RELAY_HOST_TLS.as_str(), status = "registered",
                    relay = %registered.relay(), fingerprint = %Hex(&active.fingerprint),
                    "The relay accepted the host certificate"
                );
            })
        };
        let mut hosting = match replacement {
            Ok(Some((registered, next))) => {
                active = next;
                self.accepted(&active, registered.relay());
                registered
            }
            Ok(None) => register_current()?,
            Err(error) => register_current().map_err(|fallback| {
                io::Error::new(fallback.kind(), format!(
                    "replacement host credentials failed ({error}), previous credentials failed ({fallback})"
                ))
            })?,
        };
        if active.source.is_some() {
            let relay = hosting.relay();
            let binding = hosting.stream.binding()?;
            let identity = self.clone();
            let tls = tls.clone();
            let (stop, stopped) = mpsc::channel();
            let watch = Watch {
                identity,
                active,
                relay,
                tls,
                room,
                binding,
            };
            match thread::Builder::new()
                .name("gg-relay-renew".to_owned())
                .spawn(move || watch.run(&stopped))
            {
                Ok(_) => hosting.renewal = Some(stop),
                Err(error) => warn!(
                    code = codes::RELAY_HOST_TLS.as_str(), status = "unavailable",
                    %relay, %error, "Can't watch the host certificate until the next registration"
                ),
            }
        }
        Ok(hosting)
    }
}

struct Watch {
    identity: HostIdentity,
    active: Arc<Credentials>,
    relay: SocketAddr,
    tls: Client,
    room: Room,
    binding: Binding,
}

impl Watch {
    fn renew(&self, next: &Credentials, uncertain: &mut bool) -> io::Result<()> {
        let (socket, _) = open(self.relay)?;
        let stream = Control::connect(socket, Some(&self.tls.for_host(next)))?;
        let proof = stream.renewal_proof(&self.binding)?;
        // If the reply is lost, even restoring the original files needs confirmation.
        // An explicit refusal (including by older relays) changes no authorization.
        let previous = std::mem::replace(uncertain, true);
        stream.write_line(&format!("{VERSION} renew {} {proof}", self.room))?;
        let line = answer(&stream, ANSWER)?;
        if line != "renewed" {
            if line.starts_with("refused ") {
                *uncertain = previous;
            }
            // Never include an untrusted reply that could echo the proof.
            return Err(invalid("relay refused host certificate renewal"));
        }
        *uncertain = false;
        Ok(())
    }

    fn run(mut self, stopped: &mpsc::Receiver<()>) {
        let mut rejected = None;
        let mut uncertain = false;
        let mut retry: Option<(Source, Instant)> = None;
        while let Err(mpsc::RecvTimeoutError::Timeout) =
            stopped.recv_timeout(Duration::from_secs(1))
        {
            let update = match self.active.replacement() {
                Ok(None) if uncertain => Ok(Some(Arc::clone(&self.active))),
                other => other,
            };
            // Back off on the same rejected files. A new publication need not wait.
            if let Ok(Some(next)) = &update
                && let Some((source, at)) = &retry
                && next.source.as_ref() == Some(source)
                && at.elapsed() < Duration::from_secs(5)
            {
                continue;
            }
            let update = update.and_then(|candidate| {
                if let Some(next) = &candidate
                    && let Err(error) = self.renew(next, &mut uncertain)
                {
                    retry = next.source.clone().map(|source| (source, Instant::now()));
                    return Err(error);
                }
                retry = None;
                Ok(candidate.filter(|next| !Arc::ptr_eq(next, &self.active)))
            });
            if matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                return;
            }
            match update {
                Ok(Some(next)) => {
                    rejected = None;
                    self.active = next;
                    self.identity.accepted(&self.active, self.relay);
                }
                Ok(None) if rejected.take().is_some() => info!(
                    code = codes::RELAY_HOST_TLS.as_str(), status = "restored",
                    relay = %self.relay, fingerprint = %Hex(&self.active.fingerprint),
                    "Host files match the registered certificate and key again"
                ),
                Err(error) if report(&mut rejected, &error) => warn!(
                    code = codes::RELAY_HOST_TLS.as_str(), status = "rejected",
                    relay = %self.relay, fingerprint = %Hex(&self.active.fingerprint), %error,
                    "Couldn't confirm host certificate renewal. Keeping the registration and retrying"
                ),
                _ => {}
            }
        }
    }
}

/// Unique to the original registration, even if its lease is later reclaimed.
#[derive(Clone, Copy)]
pub(crate) struct Binding([u8; 32]);

impl Control {
    // TLS 1.3 exporters (RFC 8446 §7.5). Only the proof on the fresh connection
    // crosses the wire. Neither a lease nor a proof from another handshake suffices.
    fn export(&self, label: &[u8], context: Option<&[u8]>) -> io::Result<[u8; 32]> {
        let host = || invalid("renewal requires the authenticated host protocol");
        let tls = self
            .tls
            .as_ref()
            .ok_or_else(host)?
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if tls.alpn_protocol() != Some(HOST_ALPN) {
            return Err(host());
        }
        tls.export_keying_material([0; 32], label, context)
            .map_err(invalid)
    }

    pub(crate) fn binding(&self) -> io::Result<Binding> {
        self.export(b"EXPORTER-gg-relay-registration", None)
            .map(Binding)
    }

    pub(crate) fn renewal_proof(&self, binding: &Binding) -> io::Result<RenewalProof> {
        self.export(b"EXPORTER-gg-relay-renewal", Some(&binding.0))
            .map(RenewalProof)
    }
}
