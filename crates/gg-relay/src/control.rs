//! A relay's control lines, in plain text for old addresses and over TLS 1.3 for `tls://`.
//!
//! Only a host's connection stays in TLS. A pair hands its sockets to the game's Noise handshake
//! once both ends of each TLS connection have sent and received close_notify (RFC 8446 §6.1).

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject};
use rustls::server::WebPkiClientVerifier;
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{
    ClientConfig, ClientConnection, Connection, RootCertStore, ServerConfig, ServerConnection,
};

use super::ANSWER;

/// Require the relay's protocol before either side writes a control line.
const ALPN: &[u8] = b"gg-relay/2";
/// A host configured with credentials must never register at a relay that doesn't check them.
const HOST_ALPN: &[u8] = b"gg-relay/2-host";

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, format!("relay TLS: {error}"))
}

fn certificates(file: &Path) -> io::Result<Vec<CertificateDer<'static>>> {
    let chain = CertificateDer::pem_file_iter(file)
        .map_err(invalid)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(invalid)?;
    if chain.is_empty() {
        return Err(invalid("expected at least one PEM certificate"));
    }
    Ok(chain)
}

/// The certificate chain and private key a relay operator authorized to host rooms.
#[derive(Clone)]
pub struct HostIdentity(Arc<SingleCertAndKey>);

impl std::fmt::Debug for HostIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostIdentity(..)")
    }
}

impl HostIdentity {
    /// Reads a leaf-first PEM client chain and its unencrypted PEM private key.
    pub fn from_pem(cert: &Path, key: &Path) -> io::Result<Self> {
        Self::new(
            certificates(cert)?,
            PrivateKeyDer::from_pem_file(key).map_err(invalid)?,
        )
    }

    fn new(chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static>) -> io::Result<Self> {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        let key = CertifiedKey::from_der(chain, key, &provider).map_err(invalid)?;
        Ok(Self(Arc::new(SingleCertAndKey::from(key))))
    }
}

pub(crate) struct Server {
    config: Arc<ServerConfig>,
    pub(crate) require_host_cert: bool,
}

pub(crate) fn server(cert: &Path, key: &Path, host_ca: Option<&Path>) -> io::Result<Server> {
    let chain = certificates(cert)?;
    let key = PrivateKeyDer::from_pem_file(key).map_err(invalid)?;
    let roots = host_ca.map(certificates).transpose()?;
    server_config(chain, key, roots)
}

fn server_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    host_ca: Option<Vec<CertificateDer<'static>>>,
) -> io::Result<Server> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let require_host_cert = host_ca.is_some();
    let verifier = if let Some(certs) = host_ca {
        // Joiners and ticket pickups share this listener. Check the verified chain for each
        // registration in relay::host, once we know which command the connection carries.
        let mut roots = RootCertStore::empty();
        for cert in certs {
            roots.add(cert).map_err(invalid)?;
        }
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
            .allow_unauthenticated()
            .build()
            .map_err(invalid)?
    } else {
        WebPkiClientVerifier::no_client_auth()
    };
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(invalid)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)
        .map_err(invalid)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    if require_host_cert {
        config.alpn_protocols.push(HOST_ALPN.to_vec());
        // Check certificate validity anew on every registration, including a lease reclaim.
        config.send_tls13_tickets = 0;
    }
    Ok(Server {
        config: Arc::new(config),
        require_host_cert,
    })
}

/// The trust store and the original name, even when a ticket goes to an already resolved IP.
#[derive(Clone)]
pub(crate) struct Client {
    name: ServerName<'static>,
    config: Arc<ClientConfig>,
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
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let config = client_config(roots)?;
    Ok(Arc::clone(NATIVE.get_or_init(|| config)))
}

impl Client {
    pub(crate) fn for_host(&self, identity: &HostIdentity) -> Self {
        // Keep credentials out of the shared trust configuration and the ticket pickup.
        let mut config = (*self.config).clone();
        config.client_auth_cert_resolver = identity.0.clone();
        config.resumption = rustls::client::Resumption::disabled();
        config.alpn_protocols = vec![HOST_ALPN.to_vec()];
        Self {
            name: self.name.clone(),
            config: Arc::new(config),
        }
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
        let tls = client
            .map(|client| {
                ClientConnection::new(Arc::clone(&client.config), client.name.clone())
                    .map(Connection::from)
            })
            .transpose()
            .map_err(invalid)?;
        Self::start(socket, tls, Instant::now() + ANSWER)
    }

    pub(crate) fn accept(
        socket: TcpStream,
        server: Option<&Server>,
        deadline: Instant,
    ) -> io::Result<Self> {
        let tls = server
            .map(|server| ServerConnection::new(Arc::clone(&server.config)).map(Connection::from))
            .transpose()
            .map_err(invalid)?;
        Self::start(socket, tls, deadline)
    }

    fn start(
        socket: TcpStream,
        mut tls: Option<Connection>,
        deadline: Instant,
    ) -> io::Result<Self> {
        if let Some(conn) = &mut tls {
            conn.complete_io(&mut Timed {
                socket: &socket,
                deadline,
            })?;
            if conn.is_handshaking() || !matches!(conn.alpn_protocol(), Some(ALPN | HOST_ALPN)) {
                return Err(invalid("the relay protocol was not negotiated"));
            }
        }
        Ok(Self {
            socket,
            tls: tls.map(|conn| Arc::new(Mutex::new(conn))),
        })
    }

    /// Only after a completed server handshake with the operator's client verifier.
    pub(crate) fn authenticated_host(&self) -> bool {
        self.tls.as_ref().is_some_and(|tls| {
            let conn = tls.lock().unwrap_or_else(PoisonError::into_inner);
            conn.alpn_protocol() == Some(HOST_ALPN)
                && conn
                    .peer_certificates()
                    .is_some_and(|chain| !chain.is_empty())
        })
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
        if let Some(tls) = &self.tls {
            let mut conn = tls.lock().unwrap_or_else(PoisonError::into_inner);
            conn.send_close_notify();
            self.flush(&mut conn, Instant::now() + ANSWER)?;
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
    use std::thread;

    use super::*;
    use crate::{Endpoint, Hosting, Joined, Limits, Room, relay};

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
        };
        (server_config(vec![cert], key, host_ca).unwrap(), client)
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

    fn host_identity() -> (CertificateDer<'static>, HostIdentity) {
        use rcgen::{
            BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
        };

        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        let signer = KeyPair::generate().unwrap();
        let root = ca.self_signed(&signer).unwrap();
        let issuer = Issuer::new(ca, signer);
        let mut host = CertificateParams::new(vec!["host.test".to_owned()]).unwrap();
        host.extended_key_usages
            .push(ExtendedKeyUsagePurpose::ClientAuth);
        let key = KeyPair::generate().unwrap();
        let cert = host.signed_by(&key, &issuer).unwrap();
        let der = PrivateKeyDer::from_pem_slice(key.serialize_pem().as_bytes()).unwrap();
        (
            root.der().clone(),
            HostIdentity::new(vec![cert.der().clone()], der).unwrap(),
        )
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

    fn wait_for_disconnect(relay: &crate::Relay) {
        let start = Instant::now();
        while relay.holds()[0] > 0 {
            assert!(start.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn pair(endpoint: &Endpoint<'_>, mut host: Hosting) {
        let pickup = host.pickup();
        let deadline = Instant::now() + Duration::from_secs(30);
        thread::scope(|scope| {
            let joining = scope.spawn(|| {
                let Joined::Paired(mut joined) = endpoint.join(ROOM).expect("joined") else {
                    panic!("the room has a host");
                };
                joined.stream.set_read_timeout(Some(ANSWER)).unwrap();
                joined.stream.write_all(b"joiner").unwrap();
                let mut came = [0; 4];
                joined.stream.read_exact(&mut came).unwrap();
                assert_eq!(&came, b"host");
                joined.token
            });
            let ticket = loop {
                assert!(!joining.is_finished() && Instant::now() < deadline);
                if let Some(ticket) = host.joiner().expect("ticket or keepalive") {
                    break ticket;
                }
            };
            let mut taken = pickup.take(&ticket).expect("ticket at the same TLS relay");
            taken.stream.set_read_timeout(Some(ANSWER)).unwrap();
            taken.stream.write_all(b"host").unwrap();
            let mut came = [0; 6];
            taken.stream.read_exact(&mut came).unwrap();
            assert_eq!(&came, b"joiner");
            assert_ne!(taken.token, joining.join().unwrap());
        });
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
            let stream = Control::accept(socket, Some(&server), Instant::now() + ANSWER).unwrap();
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
