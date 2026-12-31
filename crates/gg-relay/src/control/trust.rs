//! The relay's TLS identity stays fixed while its host authorities and revocations change.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, CertificateRevocationListDer, UnixTime, pem::PemObject};
use rustls::server::{ResolvesServerCert, WebPkiClientVerifier, danger::ClientCertVerifier};
use rustls::{RootCertStore, ServerConfig};
use webpki::{BorrowedCertRevocationList, CertRevocationList};

use super::{ALPN, HOST_ALPN, credentials, invalid};

pub(crate) type HostChain = Arc<[CertificateDer<'static>]>;

pub(crate) struct Server {
    pub(crate) config: Arc<ServerConfig>,
    verifier: Option<Arc<dyn ClientCertVerifier>>,
    files: Option<Files>,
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

    fn build(self, resolver: Arc<dyn ResolvesServerCert>) -> io::Result<Server> {
        let roots = CertificateDer::pem_slice_iter(&self.authorities)
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        let mut crls = Vec::new();
        if self.crl.is_some() {
            let pem = self.lists.as_ref().unwrap_or(&self.authorities);
            crls = CertificateRevocationListDer::pem_slice_iter(pem)
                .collect::<Result<Vec<_>, _>>()
                .map_err(invalid)?;
            // An empty iterator would silently turn revocation checks off.
            if crls.is_empty() {
                return Err(invalid("--host-crl requires at least one PEM X509 CRL"));
            }
            // webpki uses the first matching list. Never let an old list hide a later one.
            let mut issuers = HashSet::new();
            for der in &crls {
                let list = CertRevocationList::from(
                    BorrowedCertRevocationList::from_der(der).map_err(invalid)?,
                );
                if !issuers.insert(list.issuer().to_vec()) {
                    return Err(invalid("--host-crl takes only one list per issuer"));
                }
            }
        }
        let mut server = Server::new(resolver, Some(roots), crls)?;
        server.files = Some(self);
        Ok(server)
    }
}

pub(crate) fn server(
    cert: &Path,
    key: &Path,
    host_ca: Option<&Path>,
    host_crl: Option<&Path>,
) -> io::Result<Server> {
    let resolver = credentials(cert, key)?;
    match host_ca {
        Some(ca) => Files::read(ca, host_crl)?.build(resolver),
        None if host_crl.is_some() => Err(invalid("--host-crl requires --host-ca")),
        None => Server::new(resolver, None, Vec::new()),
    }
}

impl Server {
    pub(super) fn new(
        resolver: Arc<dyn ResolvesServerCert>,
        host_ca: Option<Vec<CertificateDer<'static>>>,
        crls: Vec<CertificateRevocationListDer<'static>>,
    ) -> io::Result<Self> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = if let Some(certs) = host_ca {
            let mut roots = RootCertStore::empty();
            for cert in certs {
                roots.add(cert).map_err(invalid)?;
            }
            // Joiners and ticket pickups share this listener. Only registrations require a chain.
            // With CRLs, every non-anchor certificate needs a known status and a current list.
            Some(
                WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                    .with_crls(crls)
                    .enforce_revocation_expiration()
                    .allow_unauthenticated()
                    .build()
                    .map_err(invalid)?,
            )
        } else {
            None
        };
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(invalid)?
            .with_client_cert_verifier(
                verifier
                    .clone()
                    .unwrap_or_else(WebPkiClientVerifier::no_client_auth),
            )
            .with_cert_resolver(resolver);
        config.alpn_protocols = vec![ALPN.to_vec()];
        if verifier.is_some() {
            config.alpn_protocols.push(HOST_ALPN.to_vec());
            // Check certificate validity anew on every registration, including a lease reclaim.
            config.send_tls13_tickets = 0;
        }
        Ok(Self {
            config: Arc::new(config),
            verifier,
            files: None,
        })
    }

    pub(crate) fn requires_certificate(&self) -> bool {
        self.verifier.is_some()
    }

    pub(crate) fn checks_revocation(&self) -> bool {
        self.files.as_ref().is_some_and(|files| files.crl.is_some())
    }

    pub(crate) fn replacement(&self) -> io::Result<Option<Self>> {
        let Some(old) = &self.files else {
            return Ok(None);
        };
        let files = Files::read(&old.ca, old.crl.as_deref())?;
        if files.authorities == old.authorities && files.lists == old.lists {
            return Ok(None);
        }
        files
            .build(Arc::clone(&self.config.cert_resolver))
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
