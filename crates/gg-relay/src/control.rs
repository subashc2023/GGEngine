//! A relay's control lines, in plain text for old addresses and over TLS 1.3 for `tls://`.
//!
//! Only a host's connection stays in TLS. A pair hands its sockets to the game's Noise handshake
//! once both ends of each TLS connection have sent and received close_notify (RFC 8446 §6.1).

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddrV4, TcpStream};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject};
use rustls::sign::CertifiedKey;
use rustls::{
    ClientConfig, ClientConnection, Connection, RootCertStore, ServerConfig, ServerConnection,
};

mod host;
mod pem;
#[cfg(unix)]
pub(crate) mod renew;
mod trust;
pub(crate) use host::Binding;
pub use host::HostIdentity;
pub(crate) use trust::{HostChain, Monitor, Server, server};

use super::ANSWER;

/// Require the relay's protocol before either side writes a control line.
const ALPN: &[u8] = b"gg-relay/2";
/// A host configured with credentials must never register at a relay that doesn't check them.
const HOST_ALPN: &[u8] = b"gg-relay/2-host";

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, format!("relay TLS: {error}"))
}

fn credentials(cert: impl Read, key: impl Read) -> io::Result<CertifiedKey> {
    // PEM errors can include lines from the input. Either file may also contain the key.
    let chain = CertificateDer::pem_reader_iter(cert)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid("invalid PEM certificate chain"))?;
    if chain.is_empty() {
        return Err(invalid("expected at least one PEM certificate"));
    }
    let key = PrivateKeyDer::from_pem_reader(key)
        .map_err(|_| invalid("expected an unencrypted PEM private key"))?;
    certified(chain, key)
}

fn certified(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> io::Result<CertifiedKey> {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    CertifiedKey::from_der(chain, key, &provider).map_err(invalid)
}

/// The trust store and the original name, even when a ticket goes to an already resolved IP.
#[derive(Clone)]
pub(crate) struct Client {
    name: ServerName<'static>,
    config: Arc<ClientConfig>,
    /// A trust anchor alone would accept a replacement signed with the same key.
    pin: Option<Arc<CertificateDer<'static>>>,
}

fn client_config(roots: RootCertStore) -> io::Result<Arc<ClientConfig>> {
    if roots.is_empty() {
        return Err(invalid("no trusted root certificates"));
    }
    let mut config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .map_err(invalid)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = vec![ALPN.to_vec()];
    Ok(Arc::new(config))
}

fn native() -> io::Result<Arc<ClientConfig>> {
    // Reading the platform's roots can take longer than connecting. Host and join retry often.
    static NATIVE: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(config) = NATIVE.get() {
        return Ok(Arc::clone(config));
    }
    // Regional probes can start together. Load the roots once even on a cold start,
    // and let a later connection retry a failed load.
    static LOADING: Mutex<()> = Mutex::new(());
    let _loading = LOADING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(config) = NATIVE.get() {
        return Ok(Arc::clone(config));
    }
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let config = client_config(roots)?;
    Ok(Arc::clone(NATIVE.get_or_init(|| config)))
}

impl Client {
    fn for_host(&self, identity: &host::Credentials) -> Self {
        // Keep credentials out of the shared trust configuration and the ticket pickup.
        let mut config = (*self.config).clone();
        config.client_auth_cert_resolver = identity.resolver();
        config.resumption = rustls::client::Resumption::disabled();
        config.alpn_protocols = vec![HOST_ALPN.to_vec()];
        Self {
            name: self.name.clone(),
            config: Arc::new(config),
            pin: self.pin.clone(),
        }
    }

    pub(super) fn pinned<'a>(address: &'a str, leaf_pem: &[u8]) -> io::Result<(&'a str, Self)> {
        let bad = || invalid("expected tls://IPv4:port on loopback");
        let address = address.strip_prefix("tls://").ok_or_else(bad)?;
        let at = address.parse::<SocketAddrV4>().map_err(|_| bad())?;
        if !at.ip().is_loopback() || at.port() == 0 {
            return Err(bad());
        }
        let leaf = pem::leaf(leaf_pem)?;
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(leaf.as_ref()))
            .map_err(invalid)?;
        let mut config = client_config(roots)?;
        // Require a fresh leaf at every connection, even after a successful probe.
        Arc::make_mut(&mut config).resumption = rustls::client::Resumption::disabled();
        Ok((
            address,
            Self {
                name: ServerName::from(IpAddr::V4(*at.ip())),
                config,
                pin: Some(Arc::new(leaf)),
            },
        ))
    }

    pub(crate) fn parse(address: &str) -> io::Result<(&str, Option<Self>)> {
        let Some(address) = address.strip_prefix("tls://") else {
            if address.contains("://") {
                return Err(invalid("expected tls://host:port or host:port"));
            }
            return Ok((address, None));
        };
        Ok((
            address,
            Some(Self {
                name: name(address)?,
                config: native()?,
                pin: None,
            }),
        ))
    }
}

fn name(address: &str) -> io::Result<ServerName<'static>> {
    let bad = || invalid("expected tls://host:port, with IPv6 addresses in brackets");
    let (host, port) = address.rsplit_once(':').ok_or_else(bad)?;
    if !port.bytes().all(|b| b.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|port| port > 0)
    {
        return Err(bad());
    }
    if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let ip = ip.parse().map_err(|_| bad())?;
        return Ok(ServerName::from(IpAddr::V6(ip)));
    }
    if host.contains(':') {
        return Err(bad());
    }
    ServerName::try_from(host.to_owned()).map_err(|_| bad())
}

/// The time left on every socket operation, even within one fragmented TLS handshake or record.
struct Timed<'a> {
    socket: &'a TcpStream,
    deadline: Instant,
}

impl Timed<'_> {
    fn left(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(left)
    }
}

impl Read for Timed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.left()?))?;
        self.socket.read(buf)
    }
}

impl Write for Timed<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.left()?))?;
        self.socket.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

pub(crate) struct Control {
    pub(crate) socket: TcpStream,
    // A host's reader and ticket writer share one TLS session. Only the reader reads the socket.
    tls: Option<Arc<Mutex<Connection>>>,
}

impl Control {
    pub(crate) fn connect(socket: TcpStream, client: Option<&Client>) -> io::Result<Self> {
        Self::connect_until(socket, client, Instant::now() + ANSWER)
    }

    pub(crate) fn connect_until(
        socket: TcpStream,
        client: Option<&Client>,
        deadline: Instant,
    ) -> io::Result<Self> {
        let tls = client
            .map(|client| {
                ClientConnection::new(Arc::clone(&client.config), client.name.clone())
                    .map(Connection::from)
            })
            .transpose()
            .map_err(invalid)?;
        Self::start(socket, tls, deadline, client.and_then(|c| c.pin.as_deref()))
    }

    pub(crate) fn accept(
        socket: TcpStream,
        server: Option<Arc<ServerConfig>>,
        deadline: Instant,
    ) -> io::Result<Self> {
        let tls = server
            .map(|server| ServerConnection::new(server).map(Connection::from))
            .transpose()
            .map_err(invalid)?;
        Self::start(socket, tls, deadline, None)
    }

    fn start(
        socket: TcpStream,
        mut tls: Option<Connection>,
        deadline: Instant,
        pin: Option<&CertificateDer<'_>>,
    ) -> io::Result<Self> {
        if let Some(conn) = &mut tls {
            conn.complete_io(&mut Timed {
                socket: &socket,
                deadline,
            })?;
            if conn.is_handshaking() || !matches!(conn.alpn_protocol(), Some(ALPN | HOST_ALPN)) {
                return Err(invalid("the relay protocol was not negotiated"));
            }
            if pin.is_some() && conn.peer_certificates().and_then(|chain| chain.first()) != pin {
                return Err(invalid(
                    "the relay certificate differs from the pinned leaf",
                ));
            }
        }
        Ok(Self {
            socket,
            tls: tls.map(|conn| Arc::new(Mutex::new(conn))),
        })
    }

    /// Only after a completed server handshake with the operator's client verifier.
    pub(crate) fn host_chain(&self) -> Option<HostChain> {
        let conn = self
            .tls
            .as_ref()?
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if conn.alpn_protocol() != Some(HOST_ALPN) {
            return None;
        }
        conn.peer_certificates().map(Arc::from)
    }

    pub(crate) fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            socket: self.socket.try_clone()?,
            tls: self.tls.clone(),
        })
    }

    pub(crate) fn write_line(&self, line: &str) -> io::Result<()> {
        let bytes = format!("{line}\n");
        let Some(tls) = &self.tls else {
            return (&self.socket).write_all(bytes.as_bytes());
        };
        let mut conn = tls.lock().unwrap_or_else(PoisonError::into_inner);
        conn.writer().write_all(bytes.as_bytes())?;
        self.flush(&mut conn, Instant::now() + ANSWER)
    }

    fn flush(&self, conn: &mut Connection, deadline: Instant) -> io::Result<()> {
        let mut timed = Timed {
            socket: &self.socket,
            deadline,
        };
        while conn.wants_write() {
            if conn.write_tls(&mut timed)? == 0 {
                return Err(ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }

    pub(crate) fn read_byte(&self, byte: &mut [u8; 1], deadline: Instant) -> io::Result<usize> {
        let mut timed = Timed {
            socket: &self.socket,
            deadline,
        };
        let Some(tls) = &self.tls else {
            return timed.read(byte);
        };
        loop {
            {
                let mut conn = tls.lock().unwrap_or_else(PoisonError::into_inner);
                match conn.reader().read(byte) {
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                    result => return result,
                }
            }
            // Wait outside the lock so the relay can send tickets and keepalives to a quiet host.
            // Only this thread reads. Once peek returns, read_tls can take those bytes at once.
            self.socket.set_read_timeout(Some(timed.left()?))?;
            if self.socket.peek(byte)? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            let mut conn = tls.lock().unwrap_or_else(PoisonError::into_inner);
            conn.read_tls(&mut timed)?;
            conn.process_new_packets().map_err(invalid)?;
            self.flush(&mut conn, deadline)?;
        }
    }

    pub(crate) fn close(&self) -> io::Result<()> {
        self.close_until(Instant::now() + ANSWER)
    }

    pub(crate) fn close_until(&self, deadline: Instant) -> io::Result<()> {
        if let Some(tls) = &self.tls {
            let mut conn = tls.lock().unwrap_or_else(PoisonError::into_inner);
            conn.send_close_notify();
            self.flush(&mut conn, deadline)?;
        }
        Ok(())
    }

    pub(crate) fn expect_close(&self, deadline: Instant) -> io::Result<()> {
        if self.tls.is_some() && self.read_byte(&mut [0], deadline)? != 0 {
            return Err(invalid("extra bytes before close_notify"));
        }
        Ok(())
    }

    /// Clients close TLS writes after their request. After the relay's paired and close_notify,
    /// they send a single raw newline. Until it arrives, no game byte can follow the relay's
    /// close_notify into the client's TLS buffer. No registration data goes outside TLS.
    pub(crate) fn ready(&self, deadline: Instant) -> io::Result<()> {
        if self.tls.is_some() {
            let mut byte = [0];
            Timed {
                socket: &self.socket,
                deadline,
            }
            .read_exact(&mut byte)?;
            if byte[0] != b'\n' {
                return Err(invalid("expected the end of pairing"));
            }
        }
        Ok(())
    }

    /// Release the TLS buffers before the relay spends the rest of the session copying bytes.
    pub(crate) fn into_socket(self) -> TcpStream {
        self.socket
    }

    pub(crate) fn into_pair(self) -> io::Result<TcpStream> {
        if self.tls.is_some() {
            self.expect_close(Instant::now() + ANSWER)?;
            (&self.socket).write_all(b"\n")?;
        }
        Ok(self.socket)
    }
}

#[cfg(test)]
mod tests {
    mod reload;
    use std::thread;

    use super::*;
    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa,
        KeyPair, KeyUsagePurpose,
    };

    use crate::{Endpoint, Hosting, Joined, Limits, Room, answer, relay};

    const ROOM: Room = Room([42; 16]);

    // Trust only this test's certificate. The name is deliberately different from the socket's IP.
    fn identity() -> (Server, Client) {
        relay_identity(None)
    }

    fn relay_identity(host_ca: Option<Vec<CertificateDer<'static>>>) -> (Server, Client) {
        let identity = rcgen::generate_simple_self_signed(vec!["relay.test".to_owned()]).unwrap();
        let cert = identity.cert.der().clone();
        let key =
            PrivateKeyDer::from_pem_slice(identity.signing_key.serialize_pem().as_bytes()).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let client = Client {
            name: name("relay.test:7800").unwrap(),
            config: client_config(roots).unwrap(),
            pin: None,
        };
        let identity = Arc::new(trust::Identity::new(certified(vec![cert], key).unwrap()));
        (Server::new(identity, host_ca, Vec::new()).unwrap(), client)
    }

    fn start(server: Server) -> crate::Relay {
        relay::serve_for(
            "127.0.0.1:0",
            Limits::default(),
            relay::Times::default(),
            Default::default(),
            Some(server),
        )
        .unwrap()
    }

    #[test]
    fn a_pin_requires_one_leaf_and_a_literal_tls_loopback_address() {
        let tls = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let pem = tls.cert.pem();
        let local = "tls://127.0.0.1:7801";
        assert!(Endpoint::pinned(local, pem.as_bytes()).is_ok());
        for address in [
            "127.0.0.1:7801",
            "tls://[::1]:7801",
            "tls://localhost:7801",
            "tls://192.0.2.1:7801",
            "tls://127.0.0.1:0",
            "tls://127.0.0.1:65536",
        ] {
            assert!(
                Endpoint::pinned(address, pem.as_bytes()).is_err(),
                "{address}"
            );
        }
        for bad in [
            String::new(),
            ca().pem(),
            format!("{pem}{pem}"),
            format!("{pem}{}", tls.signing_key.serialize_pem()),
            format!("unexpected\n{pem}"),
        ] {
            assert!(Endpoint::pinned(local, bad.as_bytes()).is_err());
        }
    }

    #[test]
    fn a_pin_checks_the_ip_and_exact_leaf_on_probes_registrations_and_tickets() {
        let key = KeyPair::generate().unwrap();
        let issue = |name: &str, serial: u64| {
            let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
            params.serial_number = Some(serial.into());
            params.self_signed(&key).unwrap()
        };
        let serve = |leaf: &rcgen::Certificate| {
            let key = PrivateKeyDer::Pkcs8(key.serialize_der().into());
            let key = certified(vec![leaf.der().clone()], key).unwrap();
            start(Server::new(Arc::new(trust::Identity::new(key)), None, Vec::new()).unwrap())
        };
        let leaf = issue("127.0.0.1", 1);
        let relay = serve(&leaf);
        let at = format!("tls://{}", relay.address());
        let other = issue("127.0.0.1", 2);
        let stale = Endpoint::pinned(&at, other.pem().as_bytes()).unwrap();
        let rejected = stale.probe(Instant::now() + ANSWER).unwrap_err();
        assert!(rejected.to_string().contains("pinned leaf"), "{rejected}");
        assert!(stale.host(ROOM, None).is_err());
        assert_eq!(relay.holds()[2], 0);
        let endpoint = Endpoint::pinned(&at, leaf.pem().as_bytes()).unwrap();
        endpoint.probe(Instant::now() + ANSWER).unwrap();
        pair(&endpoint, endpoint.host(ROOM, None).unwrap());
        relay.stop();

        let wrong = issue("relay.test", 3);
        let relay = serve(&wrong);
        let at = format!("tls://{}", relay.address());
        let endpoint = Endpoint::pinned(&at, wrong.pem().as_bytes()).unwrap();
        assert!(endpoint.probe(Instant::now() + ANSWER).is_err());
        relay.stop();
    }

    type Ca = CertifiedIssuer<'static, KeyPair>;

    fn ca() -> Ca {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        Ca::self_signed(params, KeyPair::generate().unwrap()).unwrap()
    }

    fn host_leaf(ca: &Ca, serial: u64) -> (rcgen::Certificate, KeyPair) {
        let mut params = CertificateParams::default();
        params.serial_number = Some(serial.into());
        params
            .extended_key_usages
            .push(ExtendedKeyUsagePurpose::ClientAuth);
        let key = KeyPair::generate().unwrap();
        (params.signed_by(&key, ca).unwrap(), key)
    }

    fn issue(ca: &Ca, serial: u64) -> HostIdentity {
        let (cert, key) = host_leaf(ca, serial);
        let der = PrivateKeyDer::Pkcs8(key.serialize_der().into());
        HostIdentity::new(None, certified(vec![cert.der().clone()], der).unwrap())
    }

    fn host_identity() -> (CertificateDer<'static>, HostIdentity) {
        let ca = ca();
        (ca.der().clone(), issue(&ca, 1))
    }

    #[test]
    fn credentials_require_a_relay_that_checks_them() {
        let (server, client) = identity();
        let relay = start(server);
        let at = relay.address().to_string();
        let (_, host) = host_identity();
        for tls in [None, Some(client)] {
            let endpoint = Endpoint { address: &at, tls };
            assert!(endpoint.host_with_identity(ROOM, None, &host).is_err());
        }
        assert_eq!(relay.holds()[2], 0);
        relay.stop();
    }

    #[test]
    fn a_host_certificate_does_not_replace_the_source_address_check() {
        let (ca, host) = host_identity();
        let (server, client) = relay_identity(Some(vec![ca]));
        let relay = relay::serve_for(
            "127.0.0.1:0",
            Limits::default(),
            relay::Times::default(),
            ["192.0.2.1".parse().unwrap()].into(),
            Some(server),
        )
        .unwrap();
        let at = relay.address().to_string();
        let endpoint = Endpoint {
            address: &at,
            tls: Some(client),
        };
        let refusal = endpoint
            .host_with_identity(ROOM, None, &host)
            .err()
            .unwrap();
        assert!(refusal.to_string().contains("address may not host"));
        assert!(matches!(endpoint.join(ROOM), Ok(Joined::Unhosted)));
        relay.stop();
    }

    #[test]
    fn tls_keeps_the_lease_and_the_ticket_s_identity_and_hands_off_the_whole_stream() {
        let (server, client) = identity();
        let relay = start(server);
        let at = relay.address().to_string();
        let endpoint = Endpoint {
            address: &at,
            tls: Some(client),
        };
        assert!(matches!(endpoint.join(ROOM), Ok(Joined::Unhosted)));
        let first = endpoint.host(ROOM, None).unwrap();
        let lease = first.lease();
        drop(first);
        wait_for_disconnect(&relay);
        let error = endpoint.host(ROOM, None).err().expect("a lease is needed");
        assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
        let host = endpoint.host(ROOM, Some(&lease)).expect("reclaimed");
        assert_eq!(host.lease(), lease);
        assert_eq!(host.relay(), relay.address());
        pair(&endpoint, host);
        relay.stop();
    }

    #[test]
    fn a_host_needs_a_trusted_certificate_even_when_reclaiming_with_a_lease() {
        let (ca, host) = host_identity();
        let (server, client) = relay_identity(Some(vec![ca]));
        let relay = start(server);
        let at = relay.address().to_string();
        // Negotiating the host protocol without a client certificate grants no access.
        let mut anonymous = client.clone();
        Arc::make_mut(&mut anonymous.config).alpn_protocols = vec![HOST_ALPN.to_vec()];
        let anonymous = Endpoint {
            address: &at,
            tls: Some(anonymous),
        };
        let endpoint = Endpoint {
            address: &at,
            tls: Some(client),
        };
        let (_, other) = host_identity();
        let refused = |lease| {
            for guest in [&endpoint, &anonymous] {
                let error = guest.host(ROOM, lease).err().expect("no certificate");
                assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
                assert!(error.to_string().contains("trusted client certificate"));
            }
            assert!(endpoint.host_with_identity(ROOM, lease, &other).is_err());
        };
        refused(None);
        assert_eq!(relay.holds()[2], 0);
        let first = endpoint.host_with_identity(ROOM, None, &host).unwrap();
        let lease = first.lease();
        drop(first);
        wait_for_disconnect(&relay);
        refused(Some(&lease));
        assert!(endpoint.host_with_identity(ROOM, None, &host).is_err());
        let reclaimed = endpoint
            .host_with_identity(ROOM, Some(&lease), &host)
            .unwrap();
        assert_eq!(reclaimed.lease(), lease);
        pair(&endpoint, reclaimed);
        relay.stop();
    }

    #[test]
    fn renewing_requires_both_the_live_registration_and_a_fresh_authenticated_connection() {
        let issuer = ca();
        let (old, next) = (issue(&issuer, 1), issue(&issuer, 2));
        let (server, client) = relay_identity(Some(vec![issuer.der().clone()]));
        let relay = start(server);
        let at = relay.address().to_string();
        let endpoint = Endpoint {
            address: &at,
            tls: Some(client.clone()),
        };
        let first = endpoint.host_with_identity(ROOM, None, &old).unwrap();
        let previous = first.stream.binding().unwrap();
        let lease = first.lease();
        drop(first);
        wait_for_disconnect(&relay);
        let host = endpoint
            .host_with_identity(ROOM, Some(&lease), &old)
            .unwrap();
        assert_eq!(lease, host.lease());
        let active = host.stream.binding().unwrap();

        let connect = |tls: &Client| {
            Control::connect(TcpStream::connect(relay.address()).unwrap(), Some(tls)).unwrap()
        };
        let renew = |stream: Control, proof: crate::RenewalProof| {
            stream
                .write_line(&format!("{} renew {ROOM} {proof}", crate::VERSION))
                .unwrap();
            answer(&stream, ANSWER).unwrap()
        };
        let tls = client.for_host(&next.current());
        let stale = connect(&tls);
        let proof = stale.renewal_proof(&previous).unwrap();
        assert!(renew(stale, proof).starts_with("refused "));

        // The listener also allows joiners with no certificate, even with the host ALPN.
        let mut anonymous = client;
        Arc::make_mut(&mut anonymous.config).alpn_protocols = vec![HOST_ALPN.to_vec()];
        let guest = connect(&anonymous);
        let proof = guest.renewal_proof(&active).unwrap();
        assert!(renew(guest, proof).starts_with("refused "));

        let fresh = connect(&tls);
        let proof = fresh.renewal_proof(&active).unwrap();
        assert!(renew(connect(&tls), proof).starts_with("refused "));
        assert_eq!(renew(fresh, proof), "renewed");
        pair(&endpoint, host);
        relay.stop();
    }

    fn wait_for_disconnect(relay: &crate::Relay) {
        let start = Instant::now();
        while relay.holds()[0] > 0 {
            assert!(start.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn connected(
        endpoint: &Endpoint<'_>,
        room: Room,
        host: &mut Hosting,
    ) -> (TcpStream, TcpStream) {
        let pickup = host.pickup();
        let deadline = Instant::now() + Duration::from_secs(30);
        thread::scope(|scope| {
            let joining = scope.spawn(|| endpoint.join(room).expect("joined"));
            let ticket = loop {
                assert!(!joining.is_finished() && Instant::now() < deadline);
                if let Some(ticket) = host.joiner().expect("ticket or keepalive") {
                    break ticket;
                }
            };
            let taken = pickup.take(&ticket).expect("ticket at the same TLS relay");
            let Joined::Paired(joined) = joining.join().unwrap() else {
                panic!("the room has a host");
            };
            assert_ne!(taken.token, joined.token);
            taken.stream.set_read_timeout(Some(ANSWER)).unwrap();
            joined.stream.set_read_timeout(Some(ANSWER)).unwrap();
            (taken.stream, joined.stream)
        })
    }

    fn pair(endpoint: &Endpoint<'_>, mut host: Hosting) {
        let (mut taken, mut joined) = connected(endpoint, ROOM, &mut host);
        joined.write_all(b"joiner").unwrap();
        taken.write_all(b"host").unwrap();
        let mut came = [0; 6];
        taken.read_exact(&mut came).unwrap();
        assert_eq!(&came, b"joiner");
        joined.read_exact(&mut came[..4]).unwrap();
        assert_eq!(&came[..4], b"host");
    }

    #[test]
    fn a_probe_authenticates_the_relay_without_sending_a_room_or_credentials() {
        let (server, client) = relay_identity(Some(vec![ca().der().clone()]));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap().to_string();
        let endpoint = Endpoint {
            address: &at,
            tls: Some(client),
        };
        let plain = Endpoint::new(&at).unwrap();
        assert_eq!(
            plain.probe(Instant::now() + ANSWER).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            endpoint.probe(Instant::now()).unwrap_err().kind(),
            ErrorKind::TimedOut
        );
        let serving = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let stream =
                Control::accept(socket, Some(server.config), Instant::now() + ANSWER).unwrap();
            assert!(stream.host_chain().is_none());
            stream.expect_close(Instant::now() + ANSWER).unwrap();
        });
        let start = Instant::now();
        let elapsed = endpoint.probe(start + ANSWER).unwrap();
        assert!(elapsed <= start.elapsed());
        serving.join().unwrap();
    }

    #[test]
    fn tls_refuses_an_unknown_issuer_a_wrong_name_and_plaintext() {
        let (server, mut client) = identity();
        let relay = start(server);
        let at = relay.address().to_string();
        let (_, untrusted) = identity();
        client.name = name("elsewhere.test:7800").unwrap();
        for tls in [client, untrusted] {
            let endpoint = Endpoint {
                address: &at,
                tls: Some(tls),
            };
            assert_eq!(
                endpoint.probe(Instant::now() + ANSWER).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
            let error = endpoint
                .host(ROOM, None)
                .err()
                .expect("certificate refused");
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{error}");
            assert!(
                matches!(
                    error
                        .get_ref()
                        .and_then(|cause| cause.downcast_ref::<rustls::Error>()),
                    Some(rustls::Error::InvalidCertificate(_))
                ),
                "{error}"
            );
        }
        assert!(Hosting::start(relay.address(), ROOM, None).is_err());
        assert_eq!(relay.holds()[2], 0);
        relay.stop();
    }

    #[test]
    fn tls_requires_a_clean_end_before_the_game_takes_the_socket() {
        let (server, client) = identity();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap().to_string();
        let serving = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let stream =
                Control::accept(socket, Some(server.config), Instant::now() + ANSWER).unwrap();
            assert_eq!(
                crate::answer(&stream, ANSWER).unwrap(),
                format!("{} join {ROOM}", crate::VERSION)
            );
            stream.expect_close(Instant::now() + ANSWER).unwrap();
            stream
                .write_line(&format!("paired {}", crate::Token([3; 32])))
                .unwrap();
            // Losing the transport here must not look like TLS close_notify.
        });
        let endpoint = Endpoint {
            address: &at,
            tls: Some(client),
        };
        let error = endpoint.join(ROOM).err().expect("missing close_notify");
        assert_eq!(error.kind(), ErrorKind::UnexpectedEof, "{error}");
        serving.join().unwrap();
    }

    #[test]
    fn tls_never_retries_registration_in_plain_text() {
        let relay = crate::serve("127.0.0.1:0", Limits::default()).unwrap();
        let (_, client) = identity();
        let at = relay.address().to_string();
        let endpoint = Endpoint {
            address: &at,
            tls: Some(client),
        };
        assert!(endpoint.host(ROOM, None).is_err());
        assert_eq!(relay.holds()[2], 0);
        relay.stop();
    }

    #[test]
    fn tls_checks_the_configured_dns_name_or_ip_without_the_port() {
        assert_eq!(name("relay.test:7800").unwrap().to_str(), "relay.test");
        for address in ["[::1]:7800", "127.0.0.1:7800"] {
            assert!(matches!(name(address), Ok(ServerName::IpAddress(_))));
        }
        for address in [
            "tls://",
            "tcp://host:1234",
            "tls://[abc]:2",
            "tls://::1:7800",
            "tls://host:0",
            "tls://host:65536",
            "tls://host:10/path",
            "tls://tls://host:10",
        ] {
            assert!(Endpoint::new(address).is_err(), "{address}");
        }
        assert!(Endpoint::new("localhost:7800").unwrap().tls.is_none());
        assert!(client_config(RootCertStore::empty()).is_err());
    }
}
