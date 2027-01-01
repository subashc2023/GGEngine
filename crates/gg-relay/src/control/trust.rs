//! Reload the relay's identity and host trust independently for new TLS connections.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gg_sha256::digest;
use rustls::pki_types::{
    CertificateDer, CertificateRevocationListDer, SubjectPublicKeyInfoDer, UnixTime, pem::PemObject,
};
use rustls::server::{WebPkiClientVerifier, danger::ClientCertVerifier};
use rustls::sign::SingleCertAndKey;
use rustls::{RootCertStore, ServerConfig};
use webpki::{BorrowedCertRevocationList, CertRevocationList, RawPublicKeyEntity};
use x509_parser::{
    asn1_rs::{FromDer, Sequence},
    parse_x509_certificate, parse_x509_crl,
    prelude::{CertificateRevocationList, X509Certificate},
};

use super::{ALPN, HOST_ALPN, invalid};
pub(super) use identity::Identity;
pub(crate) use monitor::Monitor;
use monitor::{Certificate, Fault};
pub(super) use monitor::{Hex, report};
use store::Store;

mod identity;
mod monitor;
mod store;

pub(crate) type HostChain = Arc<[CertificateDer<'static>]>;

#[derive(Clone)]
pub(crate) struct Server {
    pub(crate) config: Arc<ServerConfig>,
    identity: Arc<Identity>,
    certificates: Vec<Certificate>,
    verifier: Option<Arc<dyn ClientCertVerifier>>,
    trust: Option<Arc<Trust>>,
}

struct Trust {
    files: Files,
    history: History,
    // Only the active lists have deadlines. History also includes retired issuers.
    updates: BTreeMap<[u8; 32], i64>,
    store: Option<Arc<Store>>,
}

/// Key by the issuer name webpki matches. Removing an issuer or changing its key
/// must not reset its sequence. Each issuer publishes one full list (RFC 5280 §5.2.3).
type History = BTreeMap<[u8; 32], Version>;
type Signers<'a> = BTreeMap<Vec<u8>, X509Certificate<'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Version {
    /// Unsigned, big-endian and left-padded so array comparison is numeric.
    number: [u8; 20],
    issued: i64,
    /// Hash the signed fields. A fresh signature on the same fields changes nothing.
    content: [u8; 32],
}

impl Version {
    fn read(
        der: &[u8],
        issuer: [u8; 32],
        signers: Option<&Signers<'_>>,
    ) -> io::Result<(Self, i64)> {
        let (rest, list) = parse_x509_crl(der).map_err(invalid)?;
        if !rest.is_empty() {
            return Err(invalid("trailing data after host CRL"));
        }
        // webpki checks the integer's encoding and size but drops its value. Require
        // exactly one number before comparing, even on first publication.
        list.tbs_cert_list.extensions_map().map_err(invalid)?;
        let bytes = list
            .crl_number()
            .ok_or_else(|| invalid("missing host CRL number"))?
            .to_bytes_be();
        let mut number = [0; 20];
        let start = number
            .len()
            .checked_sub(bytes.len())
            .ok_or_else(|| invalid("host CRL number exceeds 20 bytes"))?;
        number[start..].copy_from_slice(&bytes);
        let issued = list.last_update().timestamp();
        let next = list
            .next_update()
            .ok_or_else(|| invalid("missing host CRL nextUpdate"))?
            .timestamp();
        if issued > UnixTime::now().as_secs() as i64 {
            return Err(Fault::Future {
                issuer,
                number,
                issued,
                next,
            }
            .into());
        }
        if let Some(signers) = signers {
            // A client may never supply the key that advances persistent history.
            // rustls still validates every host's actual chain, CRL signatures and expiry.
            let signer = signers.get(list.issuer().as_raw()).ok_or_else(|| {
                invalid("missing host CRL signer certificate in --host-ca or --host-crl")
            })?;
            if !signer.is_ca()
                || signer
                    .key_usage()
                    .map_err(invalid)?
                    .is_some_and(|ku| !ku.value.crl_sign())
            {
                return Err(invalid(
                    "host CRL signer needs a CA certificate with CRL signing permission",
                ));
            }
            verify_signature(&list, signer)?;
        }
        Ok((
            Self {
                number,
                issued,
                content: digest(list.tbs_cert_list.as_ref()),
            },
            next,
        ))
    }

    fn check(self, issuer: [u8; 32], old: Self) -> io::Result<()> {
        let reason = if self.number < old.number {
            "lower_number"
        } else if self.issued < old.issued {
            "earlier_this_update"
        } else if self.number == old.number && self.content != old.content {
            "number_reused"
        } else {
            return Ok(());
        };
        Err(Fault::Rollback {
            issuer,
            reason,
            old,
            candidate: self,
        }
        .into())
    }
}

/// Use the relay's TLS algorithms here too. webpki has already required the inner
/// and outer signature identifiers to agree. Match their parameters as well as the OID.
fn verify_signature(
    list: &CertificateRevocationList<'_>,
    signer: &X509Certificate<'_>,
) -> io::Result<()> {
    let (_, outer) = Sequence::from_der(list.as_raw()).map_err(invalid)?;
    let (rest, _) = Sequence::from_der(outer.as_ref()).map_err(invalid)?;
    let (_, algorithm) = Sequence::from_der(rest).map_err(invalid)?;
    let spki = SubjectPublicKeyInfoDer::from(signer.public_key().raw);
    let key = RawPublicKeyEntity::try_from(&spki).map_err(invalid)?;
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    for &candidate in provider.signature_verification_algorithms.all {
        if candidate.signature_alg_id().as_ref() == algorithm.as_ref()
            && key
                .verify_signature(
                    candidate,
                    list.tbs_cert_list.as_ref(),
                    &list.signature_value.data,
                )
                .is_ok()
        {
            return Ok(());
        }
    }
    Err(invalid("invalid or unsupported host CRL signature"))
}

/// Compare contents even when two replacements have the same size and modification time.
struct Files {
    ca: PathBuf,
    crl: Option<PathBuf>,
    authorities: Vec<u8>,
    lists: Option<Vec<u8>>,
}

impl Files {
    fn read(ca: &Path, crl: Option<&Path>) -> io::Result<Self> {
        let read = |path: &Path| {
            std::fs::read(path)
                .map_err(|error| invalid(format!("reading {}: {error}", path.display())))
        };
        let authorities = read(ca)?;
        // Point both flags at one PEM bundle to replace both sets in a single rename.
        let lists = crl.filter(|path| *path != ca).map(read).transpose()?;
        Ok(Self {
            ca: ca.to_owned(),
            crl: crl.map(Path::to_owned),
            authorities,
            lists,
        })
    }

    fn build(
        self,
        identity: Arc<Identity>,
        previous: &History,
        store: Option<Arc<Store>>,
    ) -> io::Result<Server> {
        let roots = CertificateDer::pem_slice_iter(&self.authorities)
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        let mut crls = Vec::new();
        let mut history = previous.clone();
        let mut updates = BTreeMap::new();
        let mut certificates = Vec::new();
        if self.crl.is_some() {
            let pem = self.lists.as_ref().unwrap_or(&self.authorities);
            crls = CertificateRevocationListDer::pem_slice_iter(pem)
                .collect::<Result<Vec<_>, _>>()
                .map_err(invalid)?;
            // An empty iterator would silently turn revocation checks off.
            if crls.is_empty() {
                return Err(invalid("--host-crl requires at least one PEM X509 CRL"));
            }
            // A separate list bundle may pin intermediate signing keys. Only the CA
            // file supplies roots to rustls, even if the list bundle includes certificates.
            let signers = if store.is_some() {
                if let Some(pem) = &self.lists {
                    certificates = CertificateDer::pem_slice_iter(pem)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(invalid)?;
                }
                Some(signing_keys(roots.iter().chain(&certificates))?)
            } else {
                None
            };
            // webpki uses the first matching list. Never let an old list hide a later one.
            for der in &crls {
                let list = CertRevocationList::from(
                    BorrowedCertRevocationList::from_der(der).map_err(invalid)?,
                );
                if list.issuing_distribution_point().is_some() {
                    return Err(invalid(
                        "--host-crl requires a full list without a distribution point",
                    ));
                }
                let issuer = digest(list.issuer());
                let (version, next) = Version::read(der, issuer, signers.as_ref())?;
                if updates.insert(issuer, next).is_some() {
                    return Err(invalid("--host-crl takes only one list per issuer"));
                }
                if let Some(old) = history.insert(issuer, version) {
                    version.check(issuer, old)?;
                }
            }
        }
        let mut server = Server::new(identity, Some(roots), crls)?;
        server.certificates.extend(
            certificates
                .iter()
                .map(|der| Certificate::read("host_signer", der)),
        );
        // Validate the whole candidate before committing any issuer. One thread publishes
        // updates, and an I/O failure leaves the active verifier and its history untouched.
        if let Some(store) = &store
            && history != *previous
        {
            store.save(&history).map_err(|error| Fault::State {
                operation: "save",
                error,
            })?;
        }
        server.trust = Some(Arc::new(Trust {
            files: self,
            history,
            updates,
            store,
        }));
        Ok(server)
    }
}

fn signing_keys<'a>(
    certificates: impl Iterator<Item = &'a CertificateDer<'static>>,
) -> io::Result<Signers<'a>> {
    let mut keys = Signers::new();
    for der in certificates {
        let (rest, cert) = parse_x509_certificate(der).map_err(invalid)?;
        if !rest.is_empty()
            || keys
                .insert(cert.subject().as_raw().to_vec(), cert)
                .is_some()
        {
            return Err(invalid(
                "expected one host CRL signer certificate per issuer name",
            ));
        }
    }
    Ok(keys)
}

pub(crate) fn server(
    cert: &Path,
    key: &Path,
    host_ca: Option<&Path>,
    host_crl: Option<&Path>,
    host_crl_state: Option<&Path>,
) -> io::Result<Server> {
    if host_crl_state.is_some() && host_crl.is_none() {
        return Err(invalid("--host-crl-state requires --host-crl"));
    }
    let identity = Arc::new(Identity::load(cert, key)?);
    match host_ca {
        Some(ca) => {
            let files = Files::read(ca, host_crl)?;
            let (store, history) = match host_crl_state {
                Some(dir) => {
                    let (store, history) = Store::open(dir).map_err(|error| Fault::State {
                        operation: "open",
                        error: invalid(format!("{}: {error}", dir.display())),
                    })?;
                    (Some(Arc::new(store)), history)
                }
                None => (None, History::new()),
            };
            files.build(identity, &history, store)
        }
        None if host_crl.is_some() => Err(invalid("--host-crl requires --host-ca")),
        None => Server::new(identity, None, Vec::new()),
    }
}

impl Server {
    pub(super) fn new(
        identity: Arc<Identity>,
        host_ca: Option<Vec<CertificateDer<'static>>>,
        crls: Vec<CertificateRevocationListDer<'static>>,
    ) -> io::Result<Self> {
        let mut certificates = Vec::new();
        let verifier = if let Some(certs) = host_ca {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let mut roots = RootCertStore::empty();
            for cert in certs {
                certificates.push(Certificate::read("host_ca", &cert));
                roots.add(cert).map_err(invalid)?;
            }
            // Joiners and ticket pickups share this listener. Only registrations require a chain.
            // With CRLs, every non-anchor certificate needs a known status and a current list.
            Some(
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                    .with_crls(crls)
                    .enforce_revocation_expiration()
                    .allow_unauthenticated()
                    .build()
                    .map_err(invalid)?,
            )
        } else {
            None
        };
        Ok(Self {
            config: Self::configure(&identity, verifier.as_ref())?,
            identity,
            certificates,
            verifier,
            trust: None,
        })
    }

    fn configure(
        identity: &Identity,
        verifier: Option<&Arc<dyn ClientCertVerifier>>,
    ) -> io::Result<Arc<ServerConfig>> {
        // A fresh configuration owns a new session cache. A ticket for the old identity
        // must never let a new connection skip authenticating its replacement.
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(invalid)?
            .with_client_cert_verifier(
                verifier
                    .cloned()
                    .unwrap_or_else(WebPkiClientVerifier::no_client_auth),
            )
            .with_cert_resolver(Arc::new(SingleCertAndKey::from(Arc::clone(&identity.key))));
        config.alpn_protocols = vec![ALPN.to_vec()];
        if verifier.is_some() {
            config.alpn_protocols.push(HOST_ALPN.to_vec());
            // Check certificate validity anew on every registration, including a lease reclaim.
            config.send_tls13_tickets = 0;
        }
        Ok(Arc::new(config))
    }

    pub(crate) fn rotation(&self) -> io::Result<Option<Self>> {
        let Some(identity) = self.identity.replacement()? else {
            return Ok(None);
        };
        Ok(Some(Self {
            config: Self::configure(&identity, self.verifier.as_ref())?,
            identity: Arc::new(identity),
            ..self.clone()
        }))
    }

    pub(crate) fn requires_certificate(&self) -> bool {
        self.verifier.is_some()
    }

    pub(crate) fn checks_revocation(&self) -> bool {
        self.trust
            .as_ref()
            .is_some_and(|trust| trust.files.crl.is_some())
    }

    pub(crate) fn persists_crl_history(&self) -> bool {
        self.trust
            .as_ref()
            .is_some_and(|trust| trust.store.is_some())
    }

    pub(crate) fn replacement(&self) -> io::Result<Option<Self>> {
        let Some(trust) = &self.trust else {
            return Ok(None);
        };
        let old = &trust.files;
        let files = Files::read(&old.ca, old.crl.as_deref())?;
        if files.authorities == old.authorities && files.lists == old.lists {
            return Ok(None);
        }
        files
            .build(
                Arc::clone(&self.identity),
                &trust.history,
                trust.store.clone(),
            )
            .map(Some)
    }

    /// The handshake proved possession of the leaf's private key. Check its chain against
    /// the current trust store even if that handshake used an older one.
    pub(crate) fn permits(&self, chain: Option<&HostChain>) -> bool {
        let Some(verifier) = &self.verifier else {
            return true;
        };
        chain
            .and_then(|chain| chain.split_first())
            .is_some_and(|(leaf, rest)| {
                verifier
                    .verify_client_cert(leaf, rest, UnixTime::now())
                    .is_ok()
            })
    }
}
