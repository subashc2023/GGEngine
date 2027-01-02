//! Read the same bytes for change detection and for a host's or relay's new TLS identity.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use gg_sha256::digest;
use rustls::pki_types::{CertificateDer, pem::PemObject};
use rustls::sign::CertifiedKey;

use super::{credentials, invalid};

pub(super) const LIMIT: u64 = 1024 * 1024;

/// rustls skips other PEM items and text. A directory must supply exactly one leaf.
pub(super) fn leaf(pem: &[u8]) -> io::Result<CertificateDer<'static>> {
    let bad = || invalid("expected one PEM leaf certificate");
    if pem.len() as u64 > LIMIT {
        return Err(bad());
    }
    let mut lines = std::str::from_utf8(pem).map_err(|_| bad())?.lines();
    if lines.next() != Some("-----BEGIN CERTIFICATE-----")
        || lines.next_back() != Some("-----END CERTIFICATE-----")
        || lines.any(|line| line.contains('-'))
    {
        return Err(bad());
    }
    let der = CertificateDer::from_pem_slice(pem).map_err(|_| bad())?;
    let (rest, cert) = x509_parser::parse_x509_certificate(&der).map_err(|_| bad())?;
    if !rest.is_empty() || cert.is_ca() {
        return Err(bad());
    }
    Ok(der)
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Source {
    cert: PathBuf,
    key: PathBuf,
    flags: (&'static str, &'static str),
    // Keep the hashes across polls, never the PEM private key.
    hashes: [[u8; 32]; 2],
}

impl Source {
    pub(crate) fn load(
        cert: &Path,
        key: &Path,
        flags: (&'static str, &'static str),
    ) -> io::Result<(Self, CertifiedKey)> {
        let pem = Pem::read(cert, key, flags)?;
        let source = Self {
            cert: cert.to_owned(),
            key: key.to_owned(),
            flags,
            hashes: pem.hashes(),
        };
        Ok((source, pem.parse()?))
    }

    pub(crate) fn replacement(&self) -> io::Result<Option<(Self, CertifiedKey)>> {
        let pem = Pem::read(&self.cert, &self.key, self.flags)?;
        let hashes = pem.hashes();
        if hashes == self.hashes {
            return Ok(None);
        }
        let key = pem.parse()?;
        key.keys_match().map_err(invalid)?;
        Ok(Some((
            Self {
                hashes,
                ..self.clone()
            },
            key,
        )))
    }
}

struct Pem {
    chain: Vec<u8>,
    key: Option<Vec<u8>>,
}

impl Pem {
    fn read(cert: &Path, key: &Path, (cert_flag, key_flag): (&str, &str)) -> io::Result<Self> {
        let read = |path: &Path| {
            // Bound the work of polling both paths every second on long-running connections.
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
            chain: read(cert).map_err(|e| invalid(format!("reading {cert_flag}: {e}")))?,
            // One path lets an operator publish both inputs with a single rename.
            key: (cert != key)
                .then(|| read(key))
                .transpose()
                .map_err(|e| invalid(format!("reading {key_flag}: {e}")))?,
        })
    }

    fn hashes(&self) -> [[u8; 32]; 2] {
        let cert = digest(&self.chain);
        [cert, self.key.as_deref().map_or(cert, digest)]
    }

    fn parse(&self) -> io::Result<CertifiedKey> {
        credentials(
            self.chain.as_slice(),
            self.key.as_deref().unwrap_or(&self.chain),
        )
    }
}
