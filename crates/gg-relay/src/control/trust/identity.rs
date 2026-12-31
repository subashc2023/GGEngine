//! Read the same bytes for change detection and for the relay's new TLS identity.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::sign::CertifiedKey;
use x509_parser::extensions::GeneralName;

use super::super::{credentials, invalid};
use super::{Certificate, UnixTime, digest, parse_x509_certificate};

pub(in crate::control) struct Identity {
    pub(super) key: Arc<CertifiedKey>,
    pub(super) certificates: Vec<Certificate>,
    source: Option<Source>,
}

struct Source {
    cert: PathBuf,
    key: PathBuf,
    // Keep the hashes across polls, never the PEM private key.
    hashes: [[u8; 32]; 2],
}

struct Pem {
    chain: Vec<u8>,
    key: Option<Vec<u8>>,
}

impl Pem {
    fn read(cert: &Path, key: &Path) -> io::Result<Self> {
        let read = |path: &Path| {
            // Bound the work of polling both paths every second on the housekeeping thread.
            const LIMIT: u64 = 1024 * 1024;
            if !std::fs::metadata(path)?.is_file() {
                return Err(invalid("expected a regular TLS file"));
            }
            let mut contents = Vec::new();
            std::fs::File::open(path)?
                .take(LIMIT + 1)
                .read_to_end(&mut contents)?;
            if contents.len() as u64 > LIMIT {
                return Err(invalid("TLS file exceeds 1 MiB"));
            }
            Ok(contents)
        };
        Ok(Self {
            chain: read(cert).map_err(|e| invalid(format!("reading --tls-cert: {e}")))?,
            // One path lets an operator publish both inputs with a single rename.
            key: (cert != key)
                .then(|| read(key))
                .transpose()
                .map_err(|e| invalid(format!("reading --tls-key: {e}")))?,
        })
    }

    fn hashes(&self) -> [[u8; 32]; 2] {
        let cert = digest(&self.chain);
        [cert, self.key.as_deref().map_or(cert, digest)]
    }

    fn parse(&self, source: Source) -> io::Result<Identity> {
        let key = credentials(
            self.chain.as_slice(),
            self.key.as_deref().unwrap_or(&self.chain),
        )?;
        let mut identity = Identity::new(key);
        identity.source = Some(source);
        Ok(identity)
    }
}

impl Identity {
    pub(in crate::control) fn new(key: CertifiedKey) -> Self {
        Self {
            certificates: key
                .cert
                .iter()
                .map(|der| Certificate::read("relay", der))
                .collect(),
            key: Arc::new(key),
            source: None,
        }
    }

    pub(super) fn load(cert: &Path, key: &Path) -> io::Result<Self> {
        let pem = Pem::read(cert, key)?;
        pem.parse(Source {
            cert: cert.to_owned(),
            key: key.to_owned(),
            hashes: pem.hashes(),
        })
    }

    pub(super) fn replacement(&self) -> io::Result<Option<Self>> {
        let Some(source) = &self.source else {
            return Ok(None);
        };
        let pem = Pem::read(&source.cert, &source.key)?;
        let hashes = pem.hashes();
        if hashes == source.hashes {
            return Ok(None);
        }
        let candidate = pem.parse(Source {
            cert: source.cert.clone(),
            key: source.key.clone(),
            hashes,
        })?;
        candidate.check(UnixTime::now())?;
        Ok(Some(candidate))
    }

    // Keep startup diagnostics for an expired installation. During rotation, keep serving
    // the previous chain until the replacement is usable, including its intermediates.
    fn check(&self, now: UnixTime) -> io::Result<()> {
        self.key.keys_match().map_err(invalid)?;
        // rustls limits a handshake body to 0xffff bytes. RFC 8446 §4.4.2 adds four
        // bytes for the empty context and list length, then five per entry without extensions.
        let size = 4 + self.key.cert.iter().map(|der| der.len() + 5).sum::<usize>();
        if size > usize::from(u16::MAX) {
            return Err(invalid(
                "relay chain exceeds the client's TLS handshake limit",
            ));
        }
        let leaf = webpki::EndEntityCert::try_from(self.key.end_entity_cert().map_err(invalid)?)
            .map_err(invalid)?;
        let seconds = now.as_secs() as i64;
        for (index, der) in self.key.cert.iter().enumerate() {
            let (rest, cert) =
                parse_x509_certificate(der).map_err(|_| invalid("invalid relay certificate"))?;
            if !rest.is_empty() {
                return Err(invalid("trailing data after relay certificate"));
            }
            if seconds < cert.validity().not_before.timestamp() {
                return Err(invalid("replacement certificate is not yet valid"));
            }
            if seconds > cert.validity().not_after.timestamp() {
                return Err(invalid("replacement certificate has expired"));
            }
            if index == 0 {
                if leaf.valid_dns_names().next().is_none()
                    && !cert.subject_alternative_name().map_err(invalid)?.is_some_and(|san| {
                        san.value.general_names.iter().any(|name|
                            matches!(name, GeneralName::IPAddress(ip) if matches!(ip.len(), 4 | 16)))
                    })
                {
                    return Err(invalid("replacement leaf needs a DNS or IP subject alternative name"));
                }
                if cert.is_ca()
                    || cert
                        .extended_key_usage()
                        .map_err(invalid)?
                        .is_some_and(|usage| !usage.value.server_auth)
                    || cert
                        .key_usage()
                        .map_err(invalid)?
                        .is_some_and(|usage| !usage.value.digital_signature())
                {
                    return Err(invalid("replacement leaf cannot authenticate a TLS server"));
                }
            } else if !cert.is_ca() {
                return Err(invalid("expected a CA after the relay leaf"));
            }
        }
        // A normal fullchain omits the root. Check the supplied links up to the last CA.
        // Clients still decide which roots to trust and which name the relay must serve.
        if let [_, intermediates @ .., last] = self.key.cert.as_slice() {
            let provider = rustls::crypto::aws_lc_rs::default_provider();
            leaf.verify_for_usage(
                provider.signature_verification_algorithms.all,
                &[webpki::anchor_from_trusted_cert(last).map_err(invalid)?],
                intermediates,
                now,
                webpki::KeyUsage::server_auth(),
                None,
                None,
            )
            .map_err(invalid)?;
        }
        Ok(())
    }
}
