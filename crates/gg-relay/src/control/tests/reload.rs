use std::{fs, path::PathBuf};

use gg_core::files::write_whole;
use rcgen::{
    CertificateRevocationListParams, DnType, KeyIdMethod, RevokedCertParams, SerialNumber,
    date_time_ymd,
};

use super::*;

fn crl(ca: &Ca, number: u64, revoked: &[u64]) -> String {
    crl_until(ca, number, revoked, 4096)
}

fn crl_until(ca: &Ca, number: u64, revoked: &[u64], year: i32) -> String {
    dated_crl(ca, number.into(), revoked, 2020, year)
}

fn dated_crl(ca: &Ca, number: SerialNumber, revoked: &[u64], issued: i32, year: i32) -> String {
    let this_update = date_time_ymd(issued, 1, 1);
    CertificateRevocationListParams {
        this_update,
        next_update: date_time_ymd(year, 1, 1),
        crl_number: number,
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

    fn trusted(roots: &str, lists: &str) -> Self {
        let files = Self::new();
        let tls = rcgen::generate_simple_self_signed(vec!["relay.test".to_owned()]).unwrap();
        files.put("cert", &tls.cert.pem());
        files.put("key", &tls.signing_key.serialize_pem());
        files.put("ca", roots);
        files.put("crl", lists);
        files
    }

    fn load(&self, persist: bool) -> io::Result<Server> {
        server(
            &self.0.join("cert"),
            &self.0.join("key"),
            Some(&self.0.join("ca")),
            Some(&self.0.join("crl")),
            persist.then_some(self.0.as_path()),
        )
    }

    fn listen(&self, ca: &Ca, lists: Option<String>) -> (crate::Relay, Client) {
        let tls = rcgen::generate_simple_self_signed(vec!["relay.test".to_owned()]).unwrap();
        let config = server(
            &self.put("cert", &tls.cert.pem()),
            &self.put("key", &tls.signing_key.serialize_pem()),
            Some(&self.put("ca", &ca.pem())),
            lists.map(|pem| self.put("crl", &pem)).as_deref(),
            None,
        )
        .unwrap();
        (start(config), trusting(&[&tls.cert]))
    }
}

fn trusting(certs: &[&rcgen::Certificate]) -> Client {
    let mut roots = RootCertStore::empty();
    for cert in certs {
        roots.add(cert.der().clone()).unwrap();
    }
    Client {
        name: name("relay.test:7800").unwrap(),
        config: client_config(roots).unwrap(),
        pin: None,
    }
}

fn wait_for_rotation<'a>(address: &'a str, cert: &rcgen::Certificate) -> Endpoint<'a> {
    // Trust only the replacement. A reply proves a fresh handshake used its key.
    let next = Endpoint {
        address,
        tls: Some(trusting(&[cert])),
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Err(error) = next.join(Room([99; 16])) {
        assert_eq!(error.kind(), ErrorKind::InvalidData, "{error}");
        assert!(
            Instant::now() < deadline,
            "still waiting for TLS rotation: {error}"
        );
        thread::sleep(Duration::from_millis(100));
    }
    next
}

#[test]
fn only_a_current_server_chain_for_a_dns_name_or_ip_can_rotate_in() {
    let files = Files::new();
    let issuer = ca();
    let key = KeyPair::generate().unwrap();
    let params = || CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
    let sign = |p: CertificateParams| p.signed_by(&key, &issuer).unwrap().pem();
    let leaf = sign(params());
    let active = server(
        &files.put("cert", &leaf),
        &files.put("key", &key.serialize_pem()),
        None,
        None,
        None,
    )
    .unwrap();
    assert!(active.rotation().unwrap().is_none());
    let mut expired = params();
    expired.not_after = date_time_ymd(2021, 1, 1);
    let mut future = params();
    future.not_before = date_time_ymd(4000, 1, 1);
    let mut client = params();
    client.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    for rejected in [
        sign(CertificateParams::default()),
        sign(expired),
        sign(future),
        sign(client),
        format!("{leaf}{}", ca().pem()),
        format!("{leaf}{}", issuer.pem().repeat(256)),
        format!("{leaf}-----BEGIN CERTIFICATE-----\n"),
    ] {
        files.put("cert", &rejected);
        assert!(active.rotation().is_err());
    }
    files.put("cert", &format!("{leaf}{}", issuer.pem()));
    files.put("key", "-----BEGIN private canary");
    let error = active.rotation().err().unwrap();
    assert!(!error.to_string().contains("canary"));
    files.put("key", &key.serialize_pem());
    let renewed = active.rotation().unwrap().unwrap();
    assert!(renewed.rotation().unwrap().is_none());
}

#[test]
fn tls_rotation_keeps_hosts_and_pairs_alive_but_retires_old_session_tickets() {
    let files = Files::new();
    let old = rcgen::generate_simple_self_signed(vec!["relay.test".to_owned()]).unwrap();
    let new = rcgen::generate_simple_self_signed(vec!["relay.test".to_owned()]).unwrap();
    let path = files.put("tls", &(old.cert.pem() + &old.signing_key.serialize_pem()));
    let relay = start(server(&path, &path, None, None, None).unwrap());
    let at = relay.address().to_string();
    let previous = Endpoint {
        address: &at,
        tls: Some(trusting(&[&old.cert])),
    };
    let endpoint = Endpoint {
        address: &at,
        tls: Some(trusting(&[&old.cert, &new.cert])),
    };
    // Leave the old client's cached tickets untouched until the new identity is live.
    assert!(matches!(previous.join(ROOM), Ok(Joined::Unhosted)));
    let mut host = endpoint.host(ROOM, None).unwrap();
    let (mut taken, mut joined) = connected(&endpoint, ROOM, &mut host);
    files.put("tls", &(new.cert.pem() + &new.signing_key.serialize_pem()));
    let next = wait_for_rotation(&at, &new.cert);
    let error = previous
        .join(Room([99; 16]))
        .err()
        .expect("old certificate retired");
    assert_eq!(error.kind(), ErrorKind::InvalidData, "{error}");
    taken.write_all(b"play").unwrap();
    let mut data = [0; 4];
    joined.read_exact(&mut data).unwrap();
    assert_eq!(&data, b"play");
    pair(&next, host);
    relay.stop();
}

#[test]
fn a_split_tls_update_and_host_revocation_do_not_block_each_other() {
    let files = Files::new();
    let issuer = ca();
    let revoked = issue(&issuer, 1);
    let sibling = issue(&issuer, 2);
    let initial = crl(&issuer, 1, &[]);
    let (relay, client) = files.listen(&issuer, Some(initial.clone()));
    let at = relay.address().to_string();
    let previous = Endpoint {
        address: &at,
        tls: Some(client),
    };
    let mut host = previous.host_with_identity(ROOM, None, &revoked).unwrap();
    let lease = host.lease();
    let new = rcgen::generate_simple_self_signed(vec!["relay.test".to_owned()]).unwrap();
    // The relay must still revoke the host and serve its old certificate until the key arrives.
    files.put("cert", &new.cert.pem());
    files.put("crl", &crl(&issuer, 2, &[1]));
    wait_for_removal(&mut host);
    assert!(matches!(previous.join(ROOM), Ok(Joined::Unhosted)));

    // Rejecting a rollback must leave TLS rotation and the last good revocations in force.
    files.put("crl", &initial);
    files.put("key", &new.signing_key.serialize_pem());
    let next = wait_for_rotation(&at, &new.cert);
    assert!(next.host(ROOM, Some(&lease)).is_err());
    assert!(
        next.host_with_identity(ROOM, Some(&lease), &revoked)
            .is_err()
    );
    let replacement = next
        .host_with_identity(ROOM, Some(&lease), &sibling)
        .unwrap();
    pair(&next, replacement);
    relay.stop();
}

#[test]
fn reloads_require_monotonic_numbers_and_dates_and_allow_identical_signed_fields() {
    let issuer = ca();
    let initial = crl(&issuer, 255, &[1]);
    let files = Files::trusted(&issuer.pem(), &initial);
    let first = files.load(false).unwrap();
    for bad in [
        crl(&issuer, 254, &[]),
        crl(&issuer, 255, &[]),
        dated_crl(&issuer, 256.into(), &[1], 2019, 4096),
        dated_crl(&issuer, 256.into(), &[1], 4000, 4096),
    ] {
        files.put("crl", &bad);
        assert!(first.replacement().is_err());
    }
    files.put("crl", &format!("\n{}", crl(&issuer, 255, &[1])));
    let same = first.replacement().unwrap().unwrap();
    files.put("crl", &crl(&issuer, 256, &[1]));
    let next = same.replacement().unwrap().unwrap();
    let wide = SerialNumber::from_slice(&[0x7f; 20]);
    files.put("crl", &dated_crl(&issuer, wide, &[1], 2020, 4096));
    let latest = next.replacement().unwrap().unwrap();
    files.put("crl", &crl(&issuer, u64::MAX, &[]));
    assert!(latest.replacement().is_err());
    assert!(!files.0.join("crl.state").exists());
}

#[test]
fn restart_refuses_rollback_missing_or_damaged_history_and_concurrent_use() {
    let issuer = ca();
    let old = crl(&issuer, 1, &[]);
    let new = crl(&issuer, 2, &[1]);
    let files = Files::trusted(&issuer.pem(), &old);
    let state = files.0.join("crl.state");
    {
        let first = files.load(true).unwrap();
        assert!(files.load(true).is_err());
        files.put("crl", &new);
        let next = first.replacement().unwrap().unwrap();
        drop(first);
        assert!(files.load(true).is_err());
        files.put("crl", &old);
        assert!(next.replacement().is_err());
    }
    assert!(files.load(true).is_err());
    files.put("crl", &crl(&issuer, 2, &[]));
    assert!(files.load(true).is_err());
    files.put("crl", &new);
    assert!(files.load(true).is_ok());
    let mut bytes = fs::read(&state).unwrap();
    bytes[10] ^= 1;
    fs::write(&state, &bytes).unwrap();
    assert!(files.load(true).is_err());
    fs::write(&state, []).unwrap();
    assert!(files.load(true).is_err());
    fs::remove_file(state).unwrap();
    assert!(files.load(true).is_err());
}

#[test]
fn an_invalid_signature_or_failed_write_cannot_pin_a_higher_crl_number() {
    let issuer = ca();
    let wrong = crl(&ca(), 99, &[]);
    let files = Files::trusted(&issuer.pem(), &wrong);
    assert!(files.load(true).is_err());
    files.put("crl", &crl(&issuer, 3, &[]));
    let initial = files.load(true).unwrap();
    let state = files.0.join("crl.state");
    let original = fs::read(&state).unwrap();
    files.put("crl", &wrong);
    assert!(initial.replacement().is_err());
    let permissions = fs::metadata(&state).unwrap().permissions();
    let mut locked = permissions.clone();
    locked.set_readonly(true);
    fs::set_permissions(&state, locked).unwrap();
    files.put("crl", &crl(&issuer, 5, &[1]));
    assert!(initial.replacement().is_err());
    fs::set_permissions(&state, permissions).unwrap();
    assert_eq!(fs::read(&state).unwrap(), original);
    files.put("crl", &crl(&issuer, 4, &[1]));
    assert!(initial.replacement().unwrap().is_some());
    assert_ne!(fs::read(&state).unwrap(), original);
}

#[test]
fn pinning_an_intermediate_crl_signer_does_not_make_it_a_host_root() {
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, "Root");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root = Ca::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.serial_number = Some(7.into());
    let issuer = Ca::signed_by(params, KeyPair::generate().unwrap(), &root).unwrap();
    let leaf = CertificateParams::default()
        .signed_by(&KeyPair::generate().unwrap(), &issuer)
        .unwrap();
    let chain: HostChain = Arc::from([leaf.der().clone(), issuer.der().clone()]);
    let lists = format!("{}{}", crl(&root, 1, &[]), crl(&issuer, 1, &[]));
    let files = Files::trusted(&root.pem(), &lists);
    assert!(files.load(true).is_err());
    files.put("crl", &format!("{}{lists}", issuer.pem()));
    let current = files.load(true).unwrap();
    assert!(current.permits(Some(&chain)));
    files.put(
        "crl",
        &format!(
            "{}{}{}",
            issuer.pem(),
            crl(&root, 2, &[7]),
            crl(&issuer, 1, &[])
        ),
    );
    let revoked = current.replacement().unwrap().unwrap();
    assert!(!revoked.permits(Some(&chain)));
}

#[test]
fn history_survives_removing_an_issuer_and_a_failed_bundle_advances_none() {
    let first = ca();
    let mut params = CertificateParams::default();
    params
        .distinguished_name
        .push(DnType::CommonName, "Second CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    let second = Ca::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let roots = format!("{}{}", first.pem(), second.pem());
    let lists = |a, b| format!("{}{}", crl(&second, b, &[]), crl(&first, a, &[]));
    let files = Files::trusted(&roots, &lists(7, 1));
    let initial = files.load(true).unwrap();
    files.put("crl", &lists(6, 20));
    assert!(initial.replacement().is_err());
    files.put("ca", &second.pem());
    files.put("crl", &crl(&second, 2, &[]));
    let remaining = initial.replacement().unwrap().unwrap();
    files.put("ca", &roots);
    files.put("crl", &lists(6, 3));
    assert!(remaining.replacement().is_err());
    drop((initial, remaining));
    assert!(files.load(true).is_err());
    files.put("crl", &lists(8, 3));
    assert!(files.load(true).is_ok());
}

fn wait_for_removal(host: &mut Hosting) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while host.joiner().is_ok() {
        assert!(Instant::now() < deadline, "registration still active");
    }
}

fn host_pem(issuer: &Ca, serial: u64) -> (rcgen::Certificate, String) {
    let (cert, key) = host_leaf(issuer, serial);
    (cert, key.serialize_pem())
}

#[test]
fn host_rotation_preserves_tickets_and_pairs_and_moves_revocation_to_the_new_leaf() {
    let files = Files::new();
    let issuer = ca();
    let (relay, client) = files.listen(&issuer, Some(crl(&issuer, 1, &[])));
    let at = relay.address().to_string();
    let endpoint = Endpoint {
        address: &at,
        tls: Some(client),
    };
    let (first, key) = host_pem(&issuer, 1);
    let path = files.put("host", &(first.pem() + &key));
    let identity = HostIdentity::from_pem(&path, &path).unwrap();
    let mut host = endpoint.host_with_identity(ROOM, None, &identity).unwrap();
    let lease = host.lease();
    let (mut taken, mut joined) = connected(&endpoint, ROOM, &mut host);

    thread::scope(|scope| {
        let joining = scope.spawn(|| endpoint.join(ROOM).unwrap());
        let ticket = loop {
            assert!(!joining.is_finished());
            if let Some(ticket) = host.joiner().unwrap() {
                break ticket;
            }
        };
        let (next, key) = host_pem(&issuer, 2);
        files.put("host", &(next.pem() + &key));
        let expected = gg_sha256::digest(next.der());
        while identity.current().fingerprint != expected {
            assert!(!joining.is_finished(), "ticket expired before renewal");
            assert!(host.joiner().unwrap().is_none());
        }
        let _pair = host.pickup().take(&ticket).unwrap();
        assert!(matches!(joining.join().unwrap(), Joined::Paired(_)));
    });

    // The second host's withdrawal proves the relay has applied the new list.
    let mut witness = endpoint
        .host_with_identity(Room([43; 16]), None, &issue(&issuer, 4))
        .unwrap();
    files.put("crl", &crl(&issuer, 2, &[1, 4]));
    wait_for_removal(&mut witness);
    drop(connected(&endpoint, ROOM, &mut host));
    files.put("crl", &crl(&issuer, 3, &[1, 2, 4]));
    wait_for_removal(&mut host);
    drop(host);
    taken.write_all(b"play").unwrap();
    let mut data = [0; 4];
    joined.read_exact(&mut data).unwrap();
    assert_eq!(&data, b"play");

    // The next retry must read a certificate installed while disconnected.
    files.put("host", "invalid host PEM");
    let error = endpoint
        .host_with_identity(ROOM, Some(&lease), &identity)
        .err()
        .unwrap();
    assert!(error.to_string().contains("PEM certificate"), "{error}");
    let (next, key) = host_pem(&issuer, 3);
    files.put("host", &(next.pem() + &key));
    let reclaimed = endpoint
        .host_with_identity(ROOM, Some(&lease), &identity)
        .unwrap();
    assert_eq!(reclaimed.lease(), lease);
    pair(&endpoint, reclaimed);
    relay.stop();
}

#[test]
fn a_split_or_untrusted_host_update_keeps_the_last_accepted_identity_for_reconnect() {
    let files = Files::new();
    let issuer = ca();
    let (relay, client) = files.listen(&issuer, None);
    let at = relay.address().to_string();
    let endpoint = Endpoint {
        address: &at,
        tls: Some(client),
    };
    let (first, key) = host_pem(&issuer, 1);
    let identity =
        HostIdentity::from_pem(&files.put("host", &first.pem()), &files.put("secret", &key))
            .unwrap();
    let mut host = endpoint.host_with_identity(ROOM, None, &identity).unwrap();
    let lease = host.lease();
    let (untrusted, key) = host_pem(&ca(), 2);
    for (path, pem) in [("host", untrusted.pem()), ("secret", key)] {
        files.put(path, &pem);
        drop(connected(&endpoint, ROOM, &mut host));
        drop(host);
        wait_for_disconnect(&relay);
        host = endpoint
            .host_with_identity(ROOM, Some(&lease), &identity)
            .unwrap();
        assert_eq!(host.lease(), lease);
        assert_eq!(
            identity.current().fingerprint,
            gg_sha256::digest(first.der())
        );
    }
    pair(&endpoint, host);
    relay.stop();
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
        // A renewal can finish its handshake before a revocation and arrive after it.
        let client = endpoint.tls.as_ref().unwrap().for_host(&first.current());
        let stale =
            Control::connect(TcpStream::connect(relay.address()).unwrap(), Some(&client)).unwrap();
        let proof = stale
            .renewal_proof(&unaffected.stream.binding().unwrap())
            .unwrap();
        files.put("crl", &crl(&ca, 2, &[1]));
        wait_for_removal(&mut host);
        stale
            .write_line(&format!("{} renew {ROOM} {proof}", crate::VERSION))
            .unwrap();
        assert!(answer(&stale, ANSWER).unwrap().starts_with("refused "));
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
    let old_client = endpoint.tls.as_ref().unwrap().for_host(&former.current());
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
    let load = || server(&cert, &key, Some(&trust), Some(&trust), None);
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

#[test]
fn lifecycle_alerts_follow_active_trust() {
    // The logger belongs to the process. Keep the other relays' events out of these counts.
    const CHILD: &str = "GG_RELAY_LIFECYCLE_TEST";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "control::tests::reload::lifecycle_alerts_follow_active_trust",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("RUST_LOG", "info")
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        for (field, count) in [
            ("role=host status=expired", 1),
            ("[relay.crl]", 1),
            ("status=unhealthy", 1),
            ("status=healthy", 2),
            ("reason=lower_number", 1),
            ("reason=number_reused", 1),
            ("reason=earlier_this_update", 1),
            ("[relay.crl_rollback]", 3),
        ] {
            assert_eq!(log.matches(field).count(), count, "{field} in {log}");
        }
        return;
    }

    gg_core::log::init("relay", None, true);
    let issuer = ca();
    let files = Files::trusted(&issuer.pem(), &crl_until(&issuer, 2, &[], 2021));
    let current = files.load(true).unwrap();
    let mut params = CertificateParams::default();
    params.not_after = date_time_ymd(2021, 1, 1);
    let expired = params
        .signed_by(&KeyPair::generate().unwrap(), &issuer)
        .unwrap();
    let chain: HostChain = Arc::from([expired.der().clone()]);
    let hosts = [chain.clone(), chain];
    let mut monitor = Monitor::default();
    monitor.check(&current, &hosts);
    let state = files.0.join("crl.state");
    let saved = fs::read(&state).unwrap();
    fs::write(&state, []).unwrap();
    monitor.check(&current, &hosts);
    monitor.check(&current, &hosts);
    fs::write(&state, saved).unwrap();
    monitor.check(&current, &hosts);

    // A rejected update must not suppress a different failure at the next poll.
    for bad in [
        String::new(),
        crl(&issuer, 1, &[]),
        crl(&issuer, 2, &[]),
        dated_crl(&issuer, 3.into(), &[], 2019, 4096),
    ] {
        files.put("crl", &bad);
        let error = current.replacement().err().unwrap();
        monitor.rejected(&error);
        monitor.rejected(&error);
        monitor.check(&current, &hosts);
    }
    files.put("crl", &crl(&issuer, 3, &[]));
    let next = current.replacement().unwrap().unwrap();
    assert!(monitor.accepted());
    monitor.check(&next, &[]);
}
