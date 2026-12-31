use std::{fs, path::PathBuf};

use gg_core::files::write_whole;
use rcgen::{CertificateRevocationListParams, KeyIdMethod, RevokedCertParams, date_time_ymd};

use super::*;

fn crl(ca: &Ca, number: u64, revoked: &[u64]) -> String {
    crl_until(ca, number, revoked, 4096)
}

fn crl_until(ca: &Ca, number: u64, revoked: &[u64], year: i32) -> String {
    let this_update = date_time_ymd(2020, 1, 1);
    CertificateRevocationListParams {
        this_update,
        next_update: date_time_ymd(year, 1, 1),
        crl_number: number.into(),
        issuing_distribution_point: None,
        key_identifier_method: KeyIdMethod::Sha256,
        revoked_certs: revoked
            .iter()
            .map(|&serial| RevokedCertParams {
                serial_number: serial.into(),
                revocation_time: this_update,
                reason_code: None,
                invalidity_date: None,
            })
            .collect(),
    }
    .signed_by(ca)
    .unwrap()
    .pem()
    .unwrap()
}

struct Files(PathBuf);

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Files {
    fn new() -> Self {
        let id = u64::from_ne_bytes(crate::random().unwrap()[..8].try_into().unwrap());
        let dir = std::env::temp_dir().join(format!("gg-relay-{id}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn put(&self, name: &str, pem: &str) -> PathBuf {
        let path = self.0.join(name);
        write_whole(&path, pem.as_bytes()).unwrap();
        path
    }

    fn listen(&self, ca: &Ca, lists: Option<String>) -> (crate::Relay, Client) {
        let tls = rcgen::generate_simple_self_signed(vec!["relay.test".to_owned()]).unwrap();
        let config = server(
            &self.put("cert", &tls.cert.pem()),
            &self.put("key", &tls.signing_key.serialize_pem()),
            Some(&self.put("ca", &ca.pem())),
            lists.map(|pem| self.put("crl", &pem)).as_deref(),
        )
        .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(tls.cert.der().clone()).unwrap();
        let client = Client {
            name: name("relay.test:7800").unwrap(),
            config: client_config(roots).unwrap(),
        };
        (start(config), client)
    }
}

fn wait_for_removal(host: &mut Hosting) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while host.joiner().is_ok() {
        assert!(Instant::now() < deadline, "registration still active");
    }
}

#[test]
fn revoking_one_host_cancels_its_tickets_and_keeps_its_sibling_online() {
    const OTHER: Room = Room([43; 16]);
    let ca = ca();
    let (first, sibling) = (issue(&ca, 1), issue(&ca, 2));
    let files = Files::new();
    let (relay, client) = files.listen(&ca, Some(crl(&ca, 1, &[])));
    let at = relay.address().to_string();
    let endpoint = Endpoint {
        address: &at,
        tls: Some(client),
    };
    let mut host = endpoint.host_with_identity(OTHER, None, &first).unwrap();
    let lease = host.lease();
    let unaffected = endpoint.host_with_identity(ROOM, None, &sibling).unwrap();
    let (mut taken, mut joined) = connected(&endpoint, OTHER, &mut host);

    thread::scope(|scope| {
        let joining = scope.spawn(|| endpoint.join(OTHER));
        let ticket = loop {
            assert!(!joining.is_finished());
            if let Some(ticket) = host.joiner().unwrap() {
                break ticket;
            }
        };
        files.put("crl", &crl(&ca, 2, &[1]));
        wait_for_removal(&mut host);
        assert_eq!(relay.holds()[3], 0);
        assert!(host.pickup().take(&ticket).is_err());
        assert!(!matches!(joining.join().unwrap(), Ok(Joined::Paired(_))));
    });

    taken.write_all(b"play").unwrap();
    let mut data = [0; 4];
    joined.read_exact(&mut data).unwrap();
    assert_eq!(&data, b"play");
    assert!(matches!(endpoint.join(OTHER), Ok(Joined::Unhosted)));
    assert!(
        endpoint
            .host_with_identity(Room([44; 16]), None, &first)
            .is_err()
    );
    assert!(
        endpoint
            .host_with_identity(OTHER, Some(&lease), &first)
            .is_err()
    );
    assert!(endpoint.host_with_identity(OTHER, None, &sibling).is_err());
    let replacement = endpoint
        .host_with_identity(OTHER, Some(&lease), &sibling)
        .unwrap();
    assert_eq!(replacement.lease(), lease);
    pair(&endpoint, unaffected);
    relay.stop();
}

#[test]
fn replacing_the_host_ca_without_a_crl_rechecks_registrations() {
    let (old, new) = (ca(), ca());
    let (former, next) = (issue(&old, 1), issue(&new, 1));
    let files = Files::new();
    let (relay, client) = files.listen(&old, None);
    let at = relay.address().to_string();
    let endpoint = Endpoint {
        address: &at,
        tls: Some(client),
    };
    assert!(endpoint.host_with_identity(ROOM, None, &next).is_err());
    let mut host = endpoint.host_with_identity(ROOM, None, &former).unwrap();
    let lease = host.lease();
    // The handshake finishes with the old issuer. The claim comes after its removal.
    let old_client = endpoint.tls.as_ref().unwrap().for_host(&former);
    let stale = Control::connect(
        TcpStream::connect(relay.address()).unwrap(),
        Some(&old_client),
    )
    .unwrap();
    files.put("ca", &new.pem());
    wait_for_removal(&mut host);
    stale
        .write_line(&format!("{} host {ROOM} {lease}", crate::VERSION))
        .unwrap();
    assert!(
        crate::answer(&stale, ANSWER)
            .unwrap()
            .starts_with("refused ")
    );
    drop(stale);
    assert!(
        endpoint
            .host_with_identity(ROOM, Some(&lease), &former)
            .is_err()
    );
    let replacement = endpoint
        .host_with_identity(ROOM, Some(&lease), &next)
        .unwrap();
    pair(&endpoint, replacement);
    relay.stop();
}

#[test]
fn unreadable_empty_malformed_or_ambiguous_files_cannot_replace_host_trust() {
    let files = Files::new();
    let ca = ca();
    let tls = rcgen::generate_simple_self_signed(vec!["relay.test".to_owned()]).unwrap();
    let cert = files.put("cert", &tls.cert.pem());
    let key = files.put("key", &tls.signing_key.serialize_pem());
    let current = crl(&ca, 1, &[1]);
    let trust = files.put("trust", &format!("{}{current}", ca.pem()));
    let load = || server(&cert, &key, Some(&trust), Some(&trust));
    let initial = load().unwrap();
    assert!(initial.replacement().unwrap().is_none());
    fs::remove_file(&trust).unwrap();
    assert!(initial.replacement().is_err());

    for bad in [
        ca.pem(),
        current.clone(),
        format!(
            "{}-----BEGIN X509 CRL-----\nAQID\n-----END X509 CRL-----\n",
            ca.pem()
        ),
        format!("{}{current}{}", ca.pem(), crl(&ca, 2, &[1, 2])),
    ] {
        files.put("trust", &bad);
        assert!(load().is_err());
        assert!(initial.replacement().is_err());
    }
    files.put("trust", &format!("{}{}", ca.pem(), crl(&ca, 2, &[1, 2])));
    assert!(initial.replacement().unwrap().is_some());
}

#[test]
fn hosts_need_a_current_crl_signed_by_their_issuer() {
    let issuer = ca();
    let identity = issue(&issuer, 1);
    let files = Files::new();
    for bad in [crl_until(&issuer, 1, &[], 2021), crl(&ca(), 2, &[])] {
        let (relay, client) = files.listen(&issuer, Some(bad));
        let address = relay.address().to_string();
        let endpoint = Endpoint {
            address: &address,
            tls: Some(client),
        };
        assert!(endpoint.host_with_identity(ROOM, None, &identity).is_err());
        assert!(matches!(endpoint.join(ROOM), Ok(Joined::Unhosted)));
        relay.stop();
    }
}
