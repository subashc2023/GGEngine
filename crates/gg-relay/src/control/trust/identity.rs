//! Validate a replacement TLS chain before publishing it.

use std::io;
use std::path::Path;
use std::sync::Arc;

use rustls::sign::CertifiedKey;
use x509_parser::extensions::GeneralName;

use super::super::{invalid, pem::Source};
use super::{Certificate, UnixTime, parse_x509_certificate};

pub(in crate::control) struct Identity {
    pub(super) key: Arc<CertifiedKey>,
    pub(super) certificates: Vec<Certificate>,
    source: Option<Source>,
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

    fn from_files((source, key): (Source, CertifiedKey)) -> Self {
        Self {
            source: Some(source),
            ..Self::new(key)
        }
    }

    pub(super) fn load(cert: &Path, key: &Path) -> io::Result<Self> {
        Source::load(cert, key, ("--tls-cert", "--tls-key")).map(Self::from_files)
    }

    pub(super) fn replacement(&self) -> io::Result<Option<Self>> {
        let Some(source) = &self.source else {
            return Ok(None);
        };
        let Some(files) = source.replacement()? else {
            return Ok(None);
        };
        let candidate = Self::from_files(files);
        let now = UnixTime::now();
        let leaf = Self::check(&candidate.key, now, true)?;
        // A normal fullchain omits the root. Check the supplied links up to the last CA.
        // Clients still decide which roots to trust and which name the relay must serve.
        if let [_, intermediates @ .., last] = candidate.key.cert.as_slice() {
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
        Ok(Some(candidate))
    }

    // Keep startup diagnostics for an expired installation. During rotation, keep serving
    // the previous chain until the replacement is usable, including its intermediates.
    pub(in crate::control) fn check(
        key: &CertifiedKey,
        now: UnixTime,
        server: bool,
    ) -> io::Result<webpki::EndEntityCert<'_>> {
        // rustls limits a handshake body to 0xffff bytes. RFC 8446 §4.4.2 adds four
        // bytes for the empty context and list length, then five per entry without extensions.
        let size = 4 + key.cert.iter().map(|der| der.len() + 5).sum::<usize>();
        if size > usize::from(u16::MAX) {
            return Err(invalid("chain exceeds the TLS handshake limit"));
        }
        let leaf = webpki::EndEntityCert::try_from(key.end_entity_cert().map_err(invalid)?)
            .map_err(invalid)?;
        let seconds = now.as_secs() as i64;
        for (index, der) in key.cert.iter().enumerate() {
            let (rest, cert) =
                parse_x509_certificate(der).map_err(|_| invalid("invalid certificate"))?;
            if !rest.is_empty() {
                return Err(invalid("trailing data after certificate"));
            }
            if seconds < cert.validity().not_before.timestamp() {
                return Err(invalid("replacement certificate is not yet valid"));
            }
            if seconds > cert.validity().not_after.timestamp() {
                return Err(invalid("replacement certificate has expired"));
            }
            if index == 0 {
                if server && leaf.valid_dns_names().next().is_none()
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
                        .is_some_and(|usage| {
                            if server {
                                !usage.value.server_auth
                            } else {
                                !usage.value.client_auth
                            }
                        })
                    || cert
                        .key_usage()
                        .map_err(invalid)?
                        .is_some_and(|usage| !usage.value.digital_signature())
                {
                    return Err(invalid(if server {
                        "replacement leaf cannot authenticate a TLS server"
                    } else {
                        "replacement leaf cannot authenticate a TLS client"
                    }));
                }
            } else if !cert.is_ca() {
                return Err(invalid("expected a CA after the leaf"));
            }
        }
        Ok(leaf)
    }
}
