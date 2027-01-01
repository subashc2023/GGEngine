//! Check the issuer's output against the intended use and the operator's trust roots.

use std::{io, path::Path};

use gg_sha256::digest;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, UnixTime, pem::PemObject};
use rustls::sign::CertifiedKey;
use x509_parser::parse_x509_certificate;

use super::Role;
use crate::control::{credentials, invalid, pem::LIMIT, trust::Identity};

// Load trust before contacting the issuer. An empty or broken CA file must not
// turn a scheduled retry into another certificate request.
pub(super) fn roots(path: &Path) -> io::Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    let bad_ca = || invalid("expected trusted PEM CA certificates in --ca");
    let pem = gg_core::files::read_file(path, LIMIT + 1)?;
    if pem.len() as u64 > LIMIT {
        return Err(invalid("--ca exceeds 1 MiB"));
    }
    for der in CertificateDer::pem_slice_iter(&pem) {
        let der = der.map_err(|_| bad_ca())?;
        let (rest, cert) = parse_x509_certificate(&der).map_err(|_| bad_ca())?;
        if !rest.is_empty() || !cert.is_ca() {
            return Err(bad_ca());
        }
        store.add(der).map_err(|_| bad_ca())?;
    }
    if store.is_empty() {
        return Err(bad_ca());
    }
    Ok(store)
}

// An expired bundle still needs a renewal. Its earliest deadline may be an intermediate's.
pub(super) fn current(bundle: &[u8]) -> io::Result<([u8; 32], i64)> {
    summary(&credentials(bundle, bundle)?)
}

fn summary(key: &CertifiedKey) -> io::Result<([u8; 32], i64)> {
    let mut expires = i64::MAX;
    for der in &key.cert {
        let (_, cert) = parse_x509_certificate(der).map_err(|_| invalid("invalid certificate"))?;
        expires = expires.min(cert.validity().not_after.timestamp());
    }
    Ok((digest(key.end_entity_cert().map_err(invalid)?), expires))
}

pub(super) fn validate(
    bundle: &[u8],
    role: &Role,
    store: &RootCertStore,
    now: UnixTime,
) -> io::Result<([u8; 32], i64)> {
    envelope(bundle)?;
    let key = credentials(bundle, bundle)
        .map_err(|_| invalid("expected a valid certificate chain and matching private key"))?;
    key.keys_match().map_err(invalid)?;
    let leaf = Identity::check(&key, now, matches!(role, Role::Relay(_)))?;
    let usage = match role {
        Role::Host => webpki::KeyUsage::client_auth(),
        Role::Relay(name) => {
            leaf.verify_is_valid_for_subject_name(name)
                .map_err(invalid)?;
            webpki::KeyUsage::server_auth()
        }
    };
    let intermediates = &key.cert[1..];
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    // With both roots trusted, webpki may stop before a cross-signed CA. Ask it
    // to keep searching for a verified path that uses every supplied link in order.
    let supplied = |path: &webpki::VerifiedPath<'_>| {
        if path
            .intermediate_certificates()
            .map(|cert| cert.der())
            .eq(intermediates.iter().cloned())
        {
            Ok(())
        } else {
            Err(webpki::Error::UnknownIssuer)
        }
    };
    let path = leaf
        .verify_for_usage(
            provider.signature_verification_algorithms.all,
            &store.roots,
            intermediates,
            now,
            usage,
            None,
            Some(&supplied),
        )
        .map_err(invalid)?;
    // The root itself can verify as the final link under its own key.
    if let Some(last) = intermediates.last()
        && webpki::anchor_from_trusted_cert(last)
            .map_err(invalid)?
            .subject_public_key_info
            == path.anchor().subject_public_key_info
    {
        return Err(invalid("omit the root from the certificate chain"));
    }
    summary(&key)
}

// rustls ignores text between PEM blocks and uses the first key. Never install extra
// output alongside a private key. Leave base64 and DER decoding to rustls.
fn envelope(bundle: &[u8]) -> io::Result<()> {
    let bad = || invalid("expected only a PEM chain followed by one private key");
    let mut end = None;
    let mut key = false;
    for line in std::str::from_utf8(bundle).map_err(|_| bad())?.lines() {
        if line.is_empty() {
            continue;
        }
        if let Some(expected) = end {
            if line == expected {
                end = None;
            } else if line.contains(['-', '\r']) {
                return Err(bad());
            }
        } else if key {
            return Err(bad());
        } else if line == "-----BEGIN CERTIFICATE-----" {
            end = Some("-----END CERTIFICATE-----");
        } else {
            key = true;
            end = Some(match line {
                "-----BEGIN PRIVATE KEY-----" => "-----END PRIVATE KEY-----",
                "-----BEGIN RSA PRIVATE KEY-----" => "-----END RSA PRIVATE KEY-----",
                "-----BEGIN EC PRIVATE KEY-----" => "-----END EC PRIVATE KEY-----",
                _ => return Err(bad()),
            });
        }
    }
    if end.is_some() || !key {
        return Err(bad());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::time::Duration;

    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair, date_time_ymd,
    };

    use super::*;

    #[test]
    fn renewal_verifies_the_supplied_cross_signature_when_both_roots_are_trusted() {
        let key = || KeyPair::generate().unwrap();
        let ca = |name| {
            let mut params = CertificateParams::default();
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            params.distinguished_name.push(DnType::CommonName, name);
            params
        };
        let old = CertifiedIssuer::self_signed(ca("old"), key()).unwrap();
        let new = key();
        let root = ca("new").self_signed(&new).unwrap();
        let cross = CertifiedIssuer::signed_by(ca("new"), new, &old).unwrap();
        let signing = CertifiedIssuer::signed_by(ca("signing"), key(), &cross).unwrap();
        let mut both = RootCertStore::empty();
        both.add(root.der().clone()).unwrap();
        both.add(old.der().clone()).unwrap();

        let role = Role::Relay("relay.test".try_into().unwrap());
        let secret = key();
        let leaf = CertificateParams::new(vec!["relay.test".to_owned()])
            .unwrap()
            .signed_by(&secret, &signing)
            .unwrap();
        let check = |chain: String| {
            let pem = leaf.pem() + &chain + &secret.serialize_pem();
            validate(pem.as_bytes(), &role, &both, UnixTime::now())
        };
        assert!(check(signing.pem()).is_ok());
        assert!(check(signing.pem() + &cross.pem()).is_ok());
        assert!(check(cross.pem() + &signing.pem()).is_err());
        for extra in [root.pem(), signing.pem(), old.pem()] {
            assert!(check(signing.pem() + &extra).is_err());
        }
    }

    #[test]
    fn renewal_checks_the_configured_name_usage_and_every_supplied_link() {
        let key = || KeyPair::generate().unwrap();
        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let root = CertifiedIssuer::self_signed(ca.clone(), key()).unwrap();
        let other = CertifiedIssuer::self_signed(ca.clone(), key()).unwrap();
        let id = u64::from_ne_bytes(crate::random().unwrap()[..8].try_into().unwrap());
        let path = std::env::temp_dir().join(format!("gg-renew-root-{id}.pem"));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(root.pem().as_bytes())
            .unwrap();
        let roots = roots(&path).unwrap();
        fs::remove_file(path).unwrap();

        ca.distinguished_name
            .push(DnType::CommonName, "intermediate");
        ca.not_after = date_time_ymd(2030, 1, 1);
        let deadline = ca.not_after.unix_timestamp();
        let issuer = CertifiedIssuer::signed_by(ca, key(), &root).unwrap();
        let leaf_key = key();
        let pem = leaf_key.serialize_pem();
        let mut params =
            CertificateParams::new(vec!["relay.test".into(), "127.0.0.1".into()]).unwrap();
        let untrusted = params.signed_by(&leaf_key, &other).unwrap();
        let mut issue = |usage| {
            params.extended_key_usages = vec![usage];
            params.signed_by(&leaf_key, &issuer).unwrap()
        };
        let leaf = issue(ExtendedKeyUsagePurpose::ServerAuth);
        let host = issue(ExtendedKeyUsagePurpose::ClientAuth);
        let chain = leaf.pem() + &issuer.pem();
        let server = format!("{chain}{pem}");
        let client = host.pem() + &issuer.pem() + &pem;
        let time =
            |delta: i64| UnixTime::since_unix_epoch(Duration::from_secs((deadline + delta) as u64));
        let relay = |name: &'static str| Role::Relay(name.try_into().unwrap());
        let check = |pem: &str, role| validate(pem.as_bytes(), &role, &roots, time(-60));
        let expected = (digest(leaf.der()), deadline);
        assert_eq!(current(server.as_bytes()).unwrap(), expected);
        assert_eq!(check(&server, relay("relay.test")).unwrap(), expected);
        assert_eq!(check(&server, relay("127.0.0.1")).unwrap(), expected);
        assert_eq!(
            check(&client, Role::Host).unwrap(),
            (digest(host.der()), deadline)
        );
        assert!(check(&client, relay("relay.test")).is_err());
        assert!(check(&server, Role::Host).is_err());
        assert!(check(&server, relay("elsewhere.test")).is_err());
        assert!(validate(client.as_bytes(), &Role::Host, &roots, time(1)).is_err());
        for bad in [
            untrusted.pem() + &pem,
            leaf.pem() + &pem,
            format!("{chain}{}{pem}", root.pem()),
            format!("{chain}{}", key().serialize_pem()),
            format!("{server}{pem}"),
            format!("{server}issuer secret"),
            format!("-----BEGIN issuer secret-----\n{server}"),
        ] {
            let error = check(&bad, relay("relay.test")).unwrap_err();
            assert!(!error.to_string().contains("issuer secret"));
        }
    }
}
