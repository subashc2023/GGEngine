use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, UdpSocket};
use std::thread;

use super::relay::{DYNAMIC, HOST_LINES, PICKS, REFUSAL_LOGS, Refusals, Times, key, serve_within};
use super::*;

const ROOM: Room = Room([7; 16]);

/// [`ANSWER`] or [`TAKE`] in the tests that wait them out.
const WAITED: Duration = Duration::from_secs(1);

/// How long [`relay`]'s relays keep a room whose host left, so that tests see them empty soon.
const KEPT_BRIEFLY: Duration = Duration::from_millis(200);

/// Each check opens a new connection. Stay below the default 16 starts a second per address.
const POLL_ROOM: Duration = Duration::from_millis(100);

/// How long a test waits for what must come, such as a datagram or a connection's end, before it
/// fails as hung.
///
/// It's long, because a loaded runner can leave a relay's threads unscheduled for seconds. What a
/// test checks never depends on how soon anything comes within it.
const PATIENCE: Duration = Duration::from_secs(30);

/// The default limits, except at most `most` connections.
fn most(most: usize) -> Limits {
    Limits {
        most,
        ..Limits::default()
    }
}

/// A relay on the loopback held to `limits`, which keeps a room [`KEPT_BRIEFLY`].
fn relay(limits: Limits) -> Relay {
    let times = Times {
        kept: KEPT_BRIEFLY,
        ..Times::default()
    };
    serve_within("127.0.0.1:0", limits, times).expect("a relay")
}

/// A relay at `ip`, at a random port from 16384 to 32767, where no other socket takes the port.
///
/// No OS picks ports below 32768 for sockets bound to port 0: Linux picks from 32768, Windows and
/// macOS from 49152. Relays pick from [`DYNAMIC`]. At a dynamic port, another process's socket can
/// take the port once it's free, as Windows hands those ports out in turn. Beside a relay at an
/// unspecified address, a socket can take what's sent to the loopback at its port (`owns`).
fn below_dynamic(ip: &str) -> Relay {
    (0..PICKS)
        .find_map(|_| {
            let [low, high, ..] = random().expect("random numbers");
            // 0x4000 to 0x7FFF: the low 14 bits pick one.
            let port = 0x4000 | (u16::from_le_bytes([low, high]) & 0x3FFF);
            serve(&format!("{ip}:{port}"), most(16)).ok()
        })
        .expect("a relay below the dynamic ports")
}

/// Waits until `done`, failing with `what` after [`PATIENCE`].
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until `relay` holds nothing.
fn until_empty(relay: &Relay) {
    let start = Instant::now();
    while relay.holds() != [0; 7] {
        assert!(start.elapsed() < PATIENCE, "{:?}", relay.holds());
        thread::sleep(Duration::from_millis(10));
    }
}

/// A UDP socket on the loopback, connected to the relay at `at`, whose reads wait up to 300 ms.
///
/// Connected, so that it sends only to `at` and reads only what comes from there.
fn socket(at: SocketAddr) -> UdpSocket {
    let loopback: IpAddr = match at {
        SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
        SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
    };
    let socket = UdpSocket::bind(SocketAddr::new(loopback, 0)).expect("bound");
    socket.connect(at).expect("connected");
    socket
        .set_read_timeout(Some(Duration::from_millis(300)))
        .expect("timed");
    socket
}

/// Sends `request` from `socket` until the relay answers, and returns the answer.
///
/// - The request goes again after each read that times out, because a datagram can be lost.
/// - Each request sent again gets an answer of its own. Those are read too, as far as they come,
///   so that none comes later in another request's place.
/// - The pair's datagrams that come meanwhile are skipped. Each answer has fewer bytes than its
///   request.
fn ask(socket: &UdpSocket, request: &[u8]) -> Vec<u8> {
    let start = Instant::now();
    let mut buffer = [0; 2048];
    let mut sent = 0;
    let answered = loop {
        socket.send(request).expect("sent");
        sent += 1;
        if let Some(size) = next_answer(socket, request, &mut buffer) {
            break buffer[..size].to_vec();
        }
        assert!(start.elapsed() < PATIENCE, "never answered");
    };
    let mut answers = 1;
    while answers < sent && start.elapsed() < PATIENCE {
        if next_answer(socket, request, &mut buffer).is_some() {
            answers += 1;
        }
    }
    answered
}

/// The size of the relay's next answer to come to `socket`, read into `buffer`, or `None` once a
/// read times out. Skips the pair's datagrams.
fn next_answer(socket: &UdpSocket, request: &[u8], buffer: &mut [u8]) -> Option<usize> {
    loop {
        let size = socket.recv(buffer).ok()?;
        if buffer[..size].starts_with(DATAGRAM) {
            assert!(size < request.len(), "{:?}", &buffer[..size]);
            return Some(size);
        }
    }
}

/// Binds `socket` to the end of a pair that `token` names, as a link does. Returns how many proofs
/// the relay asked for.
fn bind_at(socket: &UdpSocket, token: &Token) -> usize {
    bind_echoing(socket, token, None)
}

/// [`bind_at`], echoing `echoed` first, then each proof the relay sends, until the relay answers
/// that it's bound.
///
/// A proof that comes back too late is answered with a newer one, so a slow relay only takes more
/// rounds.
fn bind_echoing(socket: &UdpSocket, token: &Token, mut echoed: Option<Proof>) -> usize {
    let start = Instant::now();
    let mut request = Vec::new();
    let mut proofs = 0;
    loop {
        assert!(start.elapsed() < PATIENCE, "never bound");
        bind(token, echoed.as_ref(), &mut request);
        let answer = ask(socket, &request);
        if let Some(bound) = bound(&answer) {
            assert_eq!(bound, socket.local_addr().expect("an address"));
            return proofs;
        }
        echoed = Some(proof(&answer).expect("a proof, or bound"));
        proofs += 1;
    }
}

/// Whether a datagram that `wanted` takes comes to `socket` before a read times out, in 300 ms.
/// Others that come meanwhile are skipped.
fn came(socket: &UdpSocket, wanted: impl Fn(&[u8]) -> bool) -> bool {
    let mut buffer = [0; 2048];
    while let Ok(size) = socket.recv(&mut buffer) {
        if wanted(&buffer[..size]) {
            return true;
        }
    }
    false
}

/// Sends `datagram` from `from` until it comes to `to`, again after each read that times out.
/// Returns how many times it went.
///
/// A datagram can be lost, and one sent again can come twice, so `to` skips what else comes.
fn cross(from: &UdpSocket, to: &UdpSocket, datagram: &[u8]) -> u64 {
    let start = Instant::now();
    let mut sent = 0;
    loop {
        from.send(datagram).expect("sent");
        sent += 1;
        if came(to, |what| what == datagram) {
            return sent;
        }
        assert!(start.elapsed() < PATIENCE, "{datagram:?} never crossed");
    }
}

/// Checks that `relay` counts each of the `crossed` datagrams that came, and no more than the
/// `sent` that were meant to cross, each of which it forwards at most once.
///
/// The relay counts a datagram after sending it, so the last can come before its count.
fn counted(relay: &Relay, crossed: u64, sent: u64) {
    until("a datagram that came was never counted", || {
        relay.forwarded() >= crossed
    });
    let forwarded = relay.forwarded();
    assert!(
        forwarded <= sent,
        "{forwarded} forwarded of {sent} meant to cross"
    );
}

/// Pairs a host of `room` with a joiner at `relay`: the joiner's end, then the host's.
///
/// Each end's reads wait up to [`PATIENCE`], set before anything can shut its stream
/// ([`read_to_end`]).
fn pair(relay: &Relay, room: Room) -> (Paired, Paired) {
    let at = relay.address();
    let mut hosting = Hosting::start(at, room, None).expect("hosting");
    let joining = thread::spawn(move || join(at, room));
    let ticket = loop {
        if let Some(ticket) = hosting.joiner().expect("the relay there") {
            break ticket;
        }
    };
    let host = take(at, &ticket).expect("taken");
    let joiner = match joining.join().expect("joined").expect("paired") {
        Joined::Paired(joiner) => joiner,
        Joined::Unhosted => panic!("the room hosted"),
    };
    for end in [&joiner, &host] {
        end.stream.set_read_timeout(Some(PATIENCE)).expect("timed");
    }
    (joiner, host)
}

/// Reads `stream` to its end, failing after [`PATIENCE`] without a byte.
///
/// The timeout is the stream's own, set as it was made. Setting it here could fail: macOS refuses
/// to set one on a socket shut both ways (`EINVAL`), as once both ends have shut their writes.
fn read_to_end(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut read = Vec::new();
    stream.read_to_end(&mut read).map(|_| read)
}

fn refusal(error: &io::Error) -> String {
    assert_eq!(error.kind(), ErrorKind::ConnectionRefused, "{error}");
    error.to_string()
}

/// Each end gets its own token. Its bytes reach the other end in order, including those right after
/// `paired`. After one end shuts its writes, the other reads what came, then the end, and can still
/// write back.
#[test]
fn a_host_and_a_joiner_are_paired_and_their_bytes_cross() {
    let relay = relay(most(16));
    let (mut joiner, mut host) = pair(&relay, ROOM);
    assert_ne!(joiner.token, host.token);
    // Written at once, because a joiner's handshake follows its `paired`.
    joiner
        .stream
        .write_all(b"from the joiner")
        .expect("written");
    host.stream.write_all(b"from the host").expect("written");
    let mut came = [0; 15];
    host.stream.read_exact(&mut came).expect("read");
    assert_eq!(&came, b"from the joiner");
    let mut came = [0; 13];
    joiner.stream.read_exact(&mut came).expect("read");
    assert_eq!(&came, b"from the host");

    host.stream.write_all(b"last").expect("written");
    host.stream.shutdown(Shutdown::Write).expect("shut");
    assert_eq!(read_to_end(&mut joiner.stream).expect("read"), b"last");
    joiner.stream.write_all(b"after").expect("written");
    joiner.stream.shutdown(Shutdown::Write).expect("shut");
    assert_eq!(read_to_end(&mut host.stream).expect("read"), b"after");
    relay.stop();
}

#[test]
fn only_listed_addresses_can_host_but_any_address_can_join() {
    let start = |ip: &str| {
        let options = parse([OsString::from(format!("--host-ip={ip}"))])
            .unwrap()
            .unwrap();
        relay::serve_for(
            "127.0.0.1:0",
            options.limits,
            Times::default(),
            options.host_ips,
            None,
        )
        .expect("a relay")
    };
    let relay = start("192.0.2.1");
    let at = relay.address();
    for lease in [None, Some(&Lease([1; 32]))] {
        let error = Hosting::start(at, ROOM, lease).err().expect("refused");
        assert!(refusal(&error).contains("may not host"), "{error}");
    }
    assert!(matches!(join(at, ROOM), Ok(Joined::Unhosted)));
    relay.stop();

    let relay = start("::ffff:127.0.0.1");
    let (joiner, host) = pair(&relay, ROOM);
    drop((joiner, host));
    relay.stop();
}

#[test]
fn a_room_is_its_first_host_s_alone_and_a_joiner_finds_none_without_one() {
    let relay = relay(most(16));
    let at = relay.address();
    assert!(matches!(join(at, ROOM), Ok(Joined::Unhosted)));
    let first = Hosting::start(at, ROOM, None).expect("hosting");
    let second = Hosting::start(at, ROOM, None).err().expect("refused");
    assert!(
        refusal(&second).contains("another host holds the room"),
        "{second}"
    );
    drop(first);
    // Free once the relay has seen the first go, and kept its room for its lease briefly.
    let start = Instant::now();
    let second = loop {
        match Hosting::start(at, ROOM, None) {
            Ok(second) => break second,
            Err(error) => {
                refusal(&error);
                assert!(start.elapsed() < PATIENCE, "never freed");
                thread::sleep(POLL_ROOM);
            }
        }
    };
    drop(second);
    // Another room has its own host.
    let (mut joiner, mut host) = pair(&relay, Room([8; 16]));
    joiner.stream.write_all(b"1").expect("written");
    host.stream.read_exact(&mut [0]).expect("read");
    // Nothing of the rooms and the pair is kept once their connections have closed.
    drop((joiner, host));
    until_empty(&relay);
    relay.stop();
}

/// A room stays its host's lease's after its host's connection ends.
///
/// - The lease takes nothing from a host still there.
/// - Once the host has gone, a host without the lease or with another is refused, as a run with
///   the code would be. A joiner finds no host.
/// - The lease takes the room back, and keeps it. Joiners pair with the host that took it back.
///
/// The relay keeps the room for its 30 s, far longer than these checks take.
#[test]
fn a_room_is_kept_for_its_host_s_lease_after_its_host_leaves() {
    let relay = serve("127.0.0.1:0", most(16)).expect("a relay");
    let at = relay.address();
    let first = Hosting::start(at, ROOM, None).expect("hosting");
    let lease = first.lease();
    let error = Hosting::start(at, ROOM, Some(&lease))
        .err()
        .expect("refused");
    assert!(
        refusal(&error).contains("another host holds the room"),
        "{error}"
    );
    drop(first);
    let kept_for_its_lease = |error: io::Error| {
        let why = refusal(&error);
        assert!(
            why.contains("keeps it for that host's lease for 30 s"),
            "{why}"
        );
    };
    let start = Instant::now();
    loop {
        let error = Hosting::start(at, ROOM, None).err().expect("refused");
        if !refusal(&error).contains("another host holds the room") {
            kept_for_its_lease(error);
            break;
        }
        assert!(start.elapsed() < PATIENCE, "never left");
        thread::sleep(POLL_ROOM);
    }
    let another = Lease([9; 32]);
    kept_for_its_lease(
        Hosting::start(at, ROOM, Some(&another))
            .err()
            .expect("refused"),
    );
    assert!(matches!(join(at, ROOM), Ok(Joined::Unhosted)));

    assert!(!relay.begin_idle_exit(Duration::ZERO), "the lease is live");
    let mut back = Hosting::start(at, ROOM, Some(&lease)).expect("taken back");
    assert_eq!(back.lease(), lease);
    let joining = thread::spawn(move || join(at, ROOM));
    let ticket = loop {
        if let Some(ticket) = back.joiner().expect("the relay there") {
            break ticket;
        }
    };
    let host = take(at, &ticket).expect("taken");
    let joined = joining.join().expect("joined").expect("paired");
    assert!(matches!(joined, Joined::Paired(_)));
    drop((back, host, joined));
    relay.stop();
}

/// Once the relay's kept time has passed since a room's host left, anyone takes the room, with a
/// new lease. Nothing of the room is kept after.
#[test]
fn a_kept_room_goes_to_anyone_once_the_kept_time_passes() {
    let relay = relay(most(16));
    let at = relay.address();
    let first = Hosting::start(at, ROOM, None).expect("hosting");
    let lease = first.lease();
    // Before the relay sees the host leave, which the kept time counts from.
    let start = Instant::now();
    drop(first);
    let after = loop {
        match Hosting::start(at, ROOM, None) {
            Ok(after) => break after,
            Err(error) => {
                refusal(&error);
                assert!(start.elapsed() < PATIENCE, "never freed");
                thread::sleep(POLL_ROOM);
            }
        }
    };
    assert!(start.elapsed() >= KEPT_BRIEFLY, "{:?}", start.elapsed());
    assert_ne!(after.lease(), lease);
    drop(after);
    until_empty(&relay);
    relay.stop();
}

#[test]
fn a_relay_refuses_tickets_it_didn_t_give_joiners_left_waiting_and_connections_past_its_most() {
    let relay = serve_within(
        "127.0.0.1:0",
        most(3),
        Times {
            take: WAITED,
            ..Times::default()
        },
    )
    .expect("a relay");
    let at = relay.address();
    let error = take(at, &Ticket([1; 32])).err().expect("refused");
    assert!(refusal(&error).contains("no joiner waits"), "{error}");

    let mut hosting = Hosting::start(at, ROOM, None).expect("hosting");
    // Before the joiner comes, so that what's measured holds the relay's whole wait for the take.
    let start = Instant::now();
    let joining = thread::spawn(move || join(at, ROOM));
    let ticket = loop {
        if let Some(ticket) = hosting.joiner().expect("the relay there") {
            break ticket;
        }
    };
    let error = joining.join().expect("joined").err().expect("refused");
    assert!(
        refusal(&error).contains("didn't take it within 1 s"),
        "{error}"
    );
    assert!(start.elapsed() >= WAITED, "{:?}", start.elapsed());
    let error = take(at, &ticket).err().expect("refused");
    assert!(refusal(&error).contains("no joiner waits"), "{error}");

    // Only the host's connection is left once the relay has seen the takes' and the joiner's close.
    // Before then, a connection opened here could itself be refused as full.
    until("connections besides the host's stayed open", || {
        relay.holds()[0] == 1
    });
    // With the host's one connection and two more held, the next connection is one past the most.
    // The relay accepts connections in the order they come, so it takes both held ones first.
    let held = [open(at).expect("open"), open(at).expect("open")];
    let error = take(at, &Ticket([1; 32])).err().expect("refused");
    assert!(refusal(&error).contains("full"), "{error}");
    drop((held, hosting));
    relay.stop();
}

/// A first line that's late, too long, unknown or of another version closes the connection. If the
/// line speaks the protocol, the relay says why.
#[test]
fn a_connection_whose_first_line_isn_t_one_is_closed() {
    let waiting = |answer| {
        let times = Times {
            answer,
            ..Times::default()
        };
        serve_within("127.0.0.1:0", most(16), times).expect("a relay")
    };
    // Waits for a first line far longer than a send here takes, however slowly the test runs.
    let patient = waiting(PATIENCE);
    let hasty = waiting(WAITED);
    let send = |relay: &Relay, text: &[u8]| {
        let mut stream = TcpStream::connect(relay.address()).expect("connected");
        stream.set_read_timeout(Some(PATIENCE)).expect("timed");
        stream.write_all(text).expect("written");
        read_to_end(&mut stream)
    };
    // Closed, or reset if bytes went unread, but not left open until the read gave up.
    let ended = |read: io::Result<Vec<u8>>| match read {
        Ok(read) => assert!(read.is_empty(), "{read:?}"),
        Err(error) => assert!(
            !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
            "{error}"
        ),
    };
    ended(send(&patient, b"GET / HTTP/1.1\n"));
    ended(send(&patient, &[b'g'; MAX_LINE + 10]));
    let host = b"gg-relay 3 host 07070707070707070707070707070707\n";
    let answer = String::from_utf8(send(&patient, host).expect("read")).expect("text");
    assert_eq!(
        answer,
        "refused it speaks gg-relay 3, and the relay gg-relay 2\n"
    );
    let answer = send(&patient, b"gg-relay 2 dance\n").expect("read");
    assert_eq!(answer, b"refused its first line isn't one\n");
    let answer = send(&patient, b"gg-relay 2 host 0707\n").expect("read");
    assert_eq!(answer, b"refused a room is 32 hex digits\n");

    // Before the connection, which the relay's time for a first line counts from.
    let start = Instant::now();
    ended(send(&hasty, b""));
    assert!(start.elapsed() >= WAITED, "{:?}", start.elapsed());
    patient.stop();
    hasty.stop();
}

/// A client that trickles bytes after its refusal is still closed once the answer's time is up.
#[test]
fn a_refused_connection_closes_on_time_while_its_client_trickles_bytes() {
    let relay = serve_within(
        "127.0.0.1:0",
        most(16),
        Times {
            answer: WAITED,
            ..Times::default()
        },
    )
    .expect("a relay");
    let start = Instant::now();
    // A first line that comes after the relay's time for one, as when this thread stalls, gets no
    // refusal. So this connects again.
    let mut stream = loop {
        let socket = TcpStream::connect(relay.address()).expect("connected");
        let stream = Control::connect(socket, None).unwrap();
        let refusal = stream
            .write_line("gg-relay 2 dance")
            .and_then(|()| answer(&stream, PATIENCE));
        match refusal {
            Ok(refusal) => {
                assert_eq!(refusal, "refused its first line isn't one");
                break stream.into_socket();
            }
            Err(error) => assert!(start.elapsed() < PATIENCE, "never refused: {error}"),
        }
    };
    let start = Instant::now();
    // Each byte comes well within the per-read timeout the relay once used, which a trickle kept
    // open for as long as it lasted.
    while relay.holds()[0] > 0 {
        assert!(
            start.elapsed() < PATIENCE,
            "still open after {:?}",
            start.elapsed()
        );
        // Fails once the relay has closed the connection.
        let _ = stream.write_all(b"x");
        thread::sleep(Duration::from_millis(100));
    }
    relay.stop();
}

/// Refusals log at info up to the rate's burst, then at debug. The next at info counts those.
#[test]
fn refusals_log_at_info_up_to_their_rate() {
    let start = Instant::now();
    let mut refusals = Refusals::new(start);
    for _ in 0..REFUSAL_LOGS.burst {
        assert_eq!(refusals.log(start), Some(0));
    }
    assert_eq!(refusals.log(start), None);
    assert_eq!(refusals.log(start), None);
    let later = start + Duration::from_secs(1) / REFUSAL_LOGS.per_second as u32;
    assert_eq!(refusals.log(later), Some(2));
    assert_eq!(refusals.log(later), None);
}

/// A host that sends `k` far faster than a client does is read at the throttled rate. The host's
/// line that isn't `k` ends the host only after the lines before it.
#[test]
fn a_host_s_lines_are_read_at_a_bounded_rate() {
    let relay = relay(most(16));
    let socket = TcpStream::connect(relay.address()).expect("connected");
    let stream = Control::connect(socket, None).unwrap();
    stream
        .write_line(&format!("{VERSION} host {ROOM}"))
        .expect("written");
    let hosting = answer(&stream, PATIENCE).expect("answered");
    let mut stream = stream.into_socket();
    assert!(hosting.starts_with("hosting "), "{hosting}");
    let lines = HOST_LINES.burst + 2 * HOST_LINES.per_second;
    let start = Instant::now();
    stream
        .write_all("k\n".repeat(lines as usize).as_bytes())
        .expect("written");
    stream.write_all(b"x\n").expect("written");
    until("the host was never dropped", || relay.holds()[2] == 0);
    // Two seconds of lines past the burst.
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(1800), "{took:?}");
    relay.stop();
}

/// A bind is answered with a proof, and the bind that echoes it with its sender's address.
/// Datagrams cross between a pair's bound sockets. The relay's own datagrams, a stranger's, and any
/// after the pair ends don't cross. A bind with an unknown token gets no answer.
#[test]
fn a_pair_s_bound_sockets_datagrams_cross_and_no_one_else_s() {
    let relay = relay(most(16));
    let at = relay.address();
    let (joiner, host) = pair(&relay, ROOM);
    let (ours, theirs, stranger) = (socket(at), socket(at), socket(at));
    bind_at(&ours, &joiner.token);
    bind_at(&theirs, &host.token);
    let mut datagram = Vec::new();
    bind(&Token([3; 32]), None, &mut datagram);
    stranger.send(&datagram).expect("sent");
    assert!(
        !came(&stranger, |_| true),
        "an unknown token's bind answered"
    );

    let sent = cross(&ours, &theirs, b"\x80 across") + cross(&theirs, &ours, b"\x81 back");
    let relays = b"gg-relay bound 1.2.3.4:5";
    ours.send(relays).expect("sent");
    assert!(!came(&theirs, |what| what == relays));
    stranger.send(b"\x80 in").expect("sent");
    assert!(!came(&ours, |what| what == b"\x80 in"));
    assert!(!came(&theirs, |what| what == b"\x80 in"));
    counted(&relay, 2, sent);

    joiner.stream.shutdown(Shutdown::Write).expect("shut");
    host.stream.shutdown(Shutdown::Write).expect("shut");
    until("the pair never ended", || relay.holds()[4] == 0);
    ours.send(b"\x80 after").expect("sent");
    assert!(!came(&theirs, |what| what == b"\x80 after"));
    // Nothing of the pair is kept: its connections, its tokens, its sockets.
    drop((joiner, host));
    until_empty(&relay);
    relay.stop();
}

/// A bind binds only an address that echoes the proof the relay sent there.
///
/// - Other sockets send binds with an end's token, as a bind with a forged source, or a token seen
///   on the way, would. Each gets only a proof, fewer bytes than its bind.
/// - A proof sent to another address, or made for another end, binds nothing. A bind with a token
///   the relay didn't give gets no answer.
/// - Meanwhile the pair's datagrams keep to the end's socket.
/// - A socket that echoes the proof sent to it is bound in the end's place, as after the end's
///   router maps it anew. The end's old socket then gets nothing, and sends nothing across.
#[test]
fn a_bind_binds_only_an_address_that_echoes_the_proof_sent_there() {
    let relay = relay(most(16));
    let at = relay.address();
    let (joiner, host) = pair(&relay, ROOM);
    let (ours, theirs, aimed, forger) = (socket(at), socket(at), socket(at), socket(at));
    // A first bind is asked for a proof. A bind soon after isn't.
    assert!(bind_at(&ours, &joiner.token) >= 1);
    assert_eq!(bind_at(&ours, &joiner.token), 0);
    bind_at(&theirs, &host.token);

    let mut request = Vec::new();
    let mut unbound = |socket: &UdpSocket, token: &Token, echoed: Option<&Proof>| {
        bind(token, echoed, &mut request);
        let answer = ask(socket, &request);
        assert_eq!(bound(&answer), None, "{answer:?}");
        proof(&answer).expect("a proof")
    };
    let aimed_proof = unbound(&aimed, &joiner.token, None);
    let forged = unbound(&forger, &joiner.token, None);
    assert_ne!(forged, aimed_proof);
    unbound(&aimed, &joiner.token, Some(&forged));
    unbound(&aimed, &host.token, Some(&aimed_proof));
    let mut datagram = Vec::new();
    bind(&Token([3; 32]), Some(&aimed_proof), &mut datagram);
    aimed.send(&datagram).expect("sent");
    assert!(!came(&aimed, |_| true), "an unknown token's bind answered");

    let mut sent =
        cross(&theirs, &ours, b"\x80 to ours") + cross(&ours, &theirs, b"\x81 to theirs");
    assert!(!came(&aimed, |_| true) && !came(&forger, |_| true));

    bind(&joiner.token, Some(&aimed_proof), &mut request);
    let answer = ask(&aimed, &request);
    assert_eq!(
        bound(&answer),
        Some(aimed.local_addr().expect("an address"))
    );
    sent += cross(&theirs, &aimed, b"\x80 to aimed");
    assert!(!came(&ours, |what| what == b"\x80 to aimed"));
    ours.send(b"\x81 from the old socket").expect("sent");
    assert!(!came(&theirs, |what| what == b"\x81 from the old socket"));
    counted(&relay, 3, sent);
    relay.stop();
}

/// An address bound to one end is that end's no longer once another end's proof binds it.
#[test]
fn an_address_is_bound_to_one_end_at_a_time() {
    let relay = relay(most(16));
    let at = relay.address();
    let (first, first_host) = pair(&relay, ROOM);
    let (second, second_host) = pair(&relay, Room([8; 16]));
    let (shared, first_theirs, second_theirs) = (socket(at), socket(at), socket(at));
    bind_at(&shared, &first.token);
    bind_at(&first_theirs, &first_host.token);
    assert!(bind_at(&shared, &second.token) >= 1);
    bind_at(&second_theirs, &second_host.token);
    first_theirs.send(b"\x80 first").expect("sent");
    assert!(!came(&shared, |what| what == b"\x80 first"));
    cross(&second_theirs, &shared, b"\x80 second");
    cross(&shared, &second_theirs, b"\x81 back");
    assert!(!came(&first_theirs, |what| what == b"\x81 back"));
    relay.stop();
}

/// A proof binds only in the period it was made in and the next. A proof older than that is
/// answered with a new one, which binds.
#[test]
fn a_proof_binds_only_within_its_period_and_the_next() {
    let period = Duration::from_millis(500);
    let times = Times {
        proof: period,
        ..Times::default()
    };
    let relay = serve_within("127.0.0.1:0", most(16), times).expect("a relay");
    let at = relay.address();
    let (joiner, _host) = pair(&relay, ROOM);
    let ours = socket(at);
    let mut request = Vec::new();
    bind(&joiner.token, None, &mut request);
    let stale = proof(&ask(&ours, &request)).expect("a proof");
    // Two whole periods after the relay made it, at least.
    thread::sleep(period * 5 / 2);
    bind(&joiner.token, Some(&stale), &mut request);
    let answer = ask(&ours, &request);
    assert_eq!(bound(&answer), None, "{answer:?}");
    let fresh = proof(&answer).expect("a proof");
    assert_ne!(fresh, stale);
    // Binds if the echo comes within the fresh proof's period or the next. A later echo is answered
    // with a proof of a later period, which the next echo takes.
    bind_echoing(&ours, &joiner.token, Some(fresh));
    relay.stop();
}

/// The relay forwards nothing to an address proved a period or more before, nor from one. A bind
/// from it is then asked for a proof, which binds it again, and datagrams cross again.
#[test]
fn a_bound_address_gets_nothing_once_its_proof_lapses() {
    let period = Duration::from_secs(1);
    let times = Times {
        proof: period,
        ..Times::default()
    };
    let relay = serve_within("127.0.0.1:0", most(16), times).expect("a relay");
    let at = relay.address();
    let (joiner, host) = pair(&relay, ROOM);
    let (ours, theirs) = (socket(at), socket(at));
    // Both ends bind again before each send, so that their proofs hold as it crosses, however
    // slowly the test runs.
    let proved_cross = |datagram: &[u8]| {
        let start = Instant::now();
        let mut sent = 0;
        loop {
            bind_at(&ours, &joiner.token);
            bind_at(&theirs, &host.token);
            ours.send(datagram).expect("sent");
            sent += 1;
            if came(&theirs, |what| what == datagram) {
                return sent;
            }
            assert!(start.elapsed() < PATIENCE, "{datagram:?} never crossed");
        }
    };
    let mut sent = proved_cross(b"\x80 proved");
    // Past both ends' last proofs by more than a period.
    thread::sleep(period + period / 4);
    ours.send(b"\x80 lapsed").expect("sent");
    assert!(!came(&theirs, |what| what == b"\x80 lapsed"));
    assert!(bind_at(&theirs, &host.token) >= 1);
    ours.send(b"\x80 sender still lapsed").expect("sent");
    assert!(!came(&theirs, |what| what == b"\x80 sender still lapsed"));
    counted(&relay, 1, sent);
    assert!(bind_at(&ours, &joiner.token) >= 1);
    sent += proved_cross(b"\x80 proved again");
    counted(&relay, 2, sent);
    relay.stop();
}

/// Disconnected `Host::Left` leases evict oldest-first past `most_kept` when new hosts leave,
/// without capping live `Host::Here` rooms below `Limits::most`.
#[test]
fn oldest_left_rooms_evict_at_capacity_while_live_hosts_follow_limits_most() {
    let times = Times {
        kept: Duration::from_secs(30),
        most_kept: 2,
        ..Times::default()
    };
    let relay = serve_within("127.0.0.1:0", most(16), times).expect("a relay");
    let at = relay.address();
    let (r1, r2, r3, r4) = (Room([1; 16]), Room([2; 16]), Room([3; 16]), Room([4; 16]));

    let wait_left = |room: Room| {
        let start = Instant::now();
        loop {
            let err = Hosting::start(at, room, None).err().expect("still held");
            if refusal(&err).contains("keeps it for that host's lease") {
                break;
            }
            assert!(start.elapsed() < PATIENCE, "{err}");
            thread::sleep(POLL_ROOM);
        }
    };

    let h1 = Hosting::start(at, r1, None).expect("r1");
    drop(h1);
    wait_left(r1);

    let h2 = Hosting::start(at, r2, None).expect("r2");
    let lease2 = h2.lease();
    drop(h2);
    wait_left(r2);

    // `most_kept` (2) caps disconnected `Host::Left` rooms, not live `Host::Here` hosts.
    let h3 = Hosting::start(at, r3, None).expect("r3 live");
    let lease3 = h3.lease();
    let h4 = Hosting::start(at, r4, None).expect("r4 live past most_kept");

    // When `h3` disconnects, `r1` (the oldest `Host::Left`) is evicted so `[r2, r3]` keep their
    // leases.
    drop(h3);
    wait_left(r3);
    let h1 = Hosting::start(at, r1, None).expect("r1 evicted and free to register");
    let h2 = Hosting::start(at, r2, Some(&lease2)).expect("r2 kept its lease");
    let h3 = Hosting::start(at, r3, Some(&lease3)).expect("r3 kept its lease");

    drop((h1, h2, h3, h4));
    relay.stop();
}

/// The refusal says why. Once one connection closes, another is taken. The address's count goes
/// once all have closed.
#[test]
fn a_relay_refuses_connections_past_its_most_from_one_address() {
    let relay = relay(Limits {
        per_address: 3,
        ..most(16)
    });
    let at = relay.address();
    let mut held = vec![
        open(at).expect("open"),
        open(at).expect("open"),
        open(at).expect("open"),
    ];
    // A take is answered once its connection is taken. Otherwise it's refused before that.
    let error = take(at, &Ticket([1; 32])).err().expect("refused");
    assert!(
        refusal(&error).contains("its address holds 3 connections, the most the relay holds"),
        "{error}"
    );
    held.pop();
    let start = Instant::now();
    loop {
        let error = take(at, &Ticket([1; 32])).err().expect("refused");
        if refusal(&error).contains("no joiner waits") {
            break;
        }
        assert!(start.elapsed() < PATIENCE, "never taken: {error}");
        thread::sleep(Duration::from_millis(10));
    }
    drop(held);
    until_empty(&relay);
    relay.stop();
}

#[test]
fn an_address_counts_as_itself_or_its_64() {
    let ip = |text: &str| text.parse::<IpAddr>().expect("an address");
    assert_eq!(key(ip("203.0.113.7")), ip("203.0.113.7"));
    assert_eq!(key(ip("::ffff:203.0.113.7")), ip("203.0.113.7"));
    assert_eq!(key(ip("2001:db8:1:2:3:4:5:6")), ip("2001:db8:1:2::"));
    assert_eq!(key(ip("2001:db8:1:2:ffff::1")), ip("2001:db8:1:2::"));
    assert_ne!(key(ip("2001:db8:1:3::1")), ip("2001:db8:1:2::"));
}

/// For datagrams and for their bytes, the burst passes, then the rate, and the rest drop. The other
/// end's datagrams still go, because its rates are its own.
#[test]
fn a_relay_drops_an_end_s_datagrams_past_its_rates() {
    let rate = |per_second, burst| Rate { per_second, burst };
    let lots = rate(1 << 20, 1 << 20);
    for (limits, size, burst, per_second) in [
        (rate(100, 50), lots, 1, 50, 100),
        (lots, rate(20_000, 40_000), 1000, 40, 20),
    ]
    .map(|(datagrams, datagram_bytes, size, burst, per_second)| {
        let limits = Limits {
            datagrams,
            datagram_bytes,
            ..most(16)
        };
        (limits, size, burst, per_second)
    }) {
        let relay = relay(limits);
        let at = relay.address();
        let (joiner, host) = pair(&relay, ROOM);
        let (ours, theirs) = (socket(at), socket(at));
        bind_at(&ours, &joiner.token);
        bind_at(&theirs, &host.token);
        // A few a millisecond, so that the relay's socket holds all it hasn't read yet.
        let datagram = vec![0x80; size];
        let start = Instant::now();
        for sent in 0..500 {
            ours.send(&datagram).expect("sent");
            if sent % 10 == 9 {
                thread::sleep(Duration::from_millis(1));
            }
        }
        // The burst passes however late the relay reads it.
        until("the burst never passed", || relay.forwarded() >= burst);
        // Read before the time that bounds what has passed since the first datagram.
        let forwarded = relay.forwarded();
        let at_most = burst as f64 + per_second as f64 * start.elapsed().as_secs_f64() + 1.0;
        assert!(
            forwarded as f64 <= at_most,
            "{forwarded} forwarded of 500, where the burst is {burst} and at most {at_most} pass"
        );
        cross(&theirs, &ours, &datagram);
        drop((joiner, host));
        relay.stop();
    }
}

/// The whole stream arrives in order, held to the rate past the burst.
#[test]
fn a_relay_holds_an_end_s_stream_to_its_rate() {
    let stream = Rate {
        per_second: 64 << 10,
        burst: 16 << 10,
    };
    let relay = relay(Limits { stream, ..most(16) });
    let (mut joiner, mut host) = pair(&relay, ROOM);
    let sent: Vec<u8> = (0..128 << 10).map(|i| (i % 251) as u8).collect();
    let start = Instant::now();
    let writing = {
        let sent = sent.clone();
        thread::spawn(move || joiner.stream.write_all(&sent).map(|()| joiner))
    };
    let mut came = vec![0; sent.len()];
    host.stream.read_exact(&mut came).expect("read");
    let took = start.elapsed();
    assert!(came == sent, "the bytes came otherwise");
    // 112 KiB past the burst, at 64 KiB a second (~1.75 s). Far slower would be held past the rate.
    assert!(
        took >= Duration::from_millis(1600) && took < PATIENCE,
        "{took:?}"
    );
    drop(writing.join().expect("written").expect("written"));
    relay.stop();

    let error = serve(
        "127.0.0.1:0",
        Limits {
            stream: Rate {
                per_second: 0,
                burst: 1,
            },
            ..Limits::default()
        },
    )
    .err()
    .expect("refused");
    assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
}

/// A relay at `[::]` pairs an end on IPv4 with one on IPv6.
///
/// Each bind's answer gives its socket's address in its own family, never IPv4-mapped. Datagrams
/// cross between the families both ways, each from the relay's address in its receiver's family.
/// Skipped where the loopback has no IPv6.
///
/// The relay's port is [`below_dynamic`]'s. At a dynamic port, another test's relay at the loopback
/// could take what this test sends there, such as its host's take.
#[test]
fn a_relay_at_both_families_pairs_an_ipv4_end_with_an_ipv6_end() {
    if UdpSocket::bind("[::1]:0").is_err() {
        return;
    }
    let relay = below_dynamic("[::]");
    assert_eq!(relay.address().ip(), IpAddr::V6(Ipv6Addr::UNSPECIFIED));
    let port = relay.address().port();
    let (v4, v6) = (
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    );
    let mut hosting = Hosting::start(v4, ROOM, None).expect("hosting on IPv4");
    assert_eq!(hosting.relay(), v4);
    let joining = thread::spawn(move || join(v6, ROOM));
    let ticket = loop {
        if let Some(ticket) = hosting.joiner().expect("the relay there") {
            break ticket;
        }
    };
    let host = take(hosting.relay(), &ticket).expect("taken");
    let Ok(Joined::Paired(joiner)) = joining.join().expect("joined") else {
        panic!("not paired");
    };
    assert_eq!((host.relay, joiner.relay), (v4, v6));

    let (ours, theirs) = (socket(v4), socket(v6));
    bind_at(&ours, &host.token);
    bind_at(&theirs, &joiner.token);
    let sent = cross(&ours, &theirs, b"\x80 to IPv6") + cross(&theirs, &ours, b"\x81 to IPv4");
    counted(&relay, 2, sent);
    relay.stop();
}

/// A relay at `[::]` doesn't take a port where another socket takes what's sent to the loopback,
/// as Windows lets a socket at a specific address do, and macOS for TCP.
///
/// Linux refuses each such bind itself. The IPv6 cases are skipped where the loopback has no IPv6.
#[test]
fn a_relay_at_both_families_refuses_a_port_whose_loopback_another_socket_takes() {
    let refused = |port: u16| {
        let error = serve(&format!("[::]:{port}"), most(16))
            .err()
            .expect("refused");
        assert_eq!(error.kind(), ErrorKind::AddrInUse, "{error}");
    };
    for loopback in [
        IpAddr::from(Ipv4Addr::LOCALHOST),
        Ipv6Addr::LOCALHOST.into(),
    ] {
        if TcpListener::bind(SocketAddr::new(loopback, 0)).is_err() {
            continue;
        }
        let (_listener, port) = holding(loopback, TcpListener::bind);
        refused(port);
        let (_udp, port) = holding(loopback, UdpSocket::bind);
        refused(port);
    }
}

/// What `hold` binds on `loopback`, at a dynamic port that TCP and UDP both bind on each loopback,
/// and the port.
///
/// The OS's own pick for port 0 won't do. Windows can pick a port it excludes for the other
/// protocol, where a relay fails as forbidden, not as taken (`listen`).
fn holding<T>(loopback: IpAddr, hold: impl Fn(SocketAddr) -> io::Result<T>) -> (T, u16) {
    let free = |ip: IpAddr, port| {
        let at = SocketAddr::new(ip, port);
        // A loopback that can't be bound, as `::1` on a host without IPv6, binds no relay either.
        UdpSocket::bind(SocketAddr::new(ip, 0)).is_err()
            || (TcpListener::bind(at).is_ok() && UdpSocket::bind(at).is_ok())
    };
    for _ in 0..PICKS {
        let [low, high, ..] = random().expect("random numbers");
        // The dynamic ports are 0xC000 to 0xFFFF: the low 14 bits pick one.
        let port = DYNAMIC | (u16::from_le_bytes([low, high]) & 0x3FFF);
        if free(Ipv4Addr::LOCALHOST.into(), port)
            && free(Ipv6Addr::LOCALHOST.into(), port)
            && let Ok(held) = hold(SocketAddr::new(loopback, port))
        {
            return (held, port);
        }
    }
    panic!("no dynamic port that TCP and UDP both bind in {PICKS} picks");
}

/// An end tries a relay's IPv4 addresses first, and goes on to the next address when one fails.
/// When all fail, the error names each.
#[test]
fn an_end_tries_each_of_a_relay_s_addresses_ipv4_first() {
    let at = |text: &str| text.parse::<SocketAddr>().expect("an address");
    let (v6, v4) = (at("[2001:db8::7]:7800"), at("203.0.113.7:7800"));
    let other = at("198.51.100.1:7800");
    assert_eq!(preferred(vec![v6, v4, other]), [v4, other, v6]);

    let relay = relay(most(16));
    // Nothing listens at port 1.
    let gone = at("127.0.0.1:1");
    let hosting = Hosting::start(&[gone, relay.address()][..], ROOM, None).expect("hosting");
    assert_eq!(hosting.relay(), relay.address());
    let error = join(&[gone, gone][..], ROOM).err().expect("unreachable");
    assert_eq!(
        error.to_string().matches("127.0.0.1:1: ").count(),
        2,
        "{error}"
    );
    let error = join(&[][..], ROOM).err().expect("no address");
    assert_eq!(error.kind(), ErrorKind::NotFound);
    relay.stop();
}

/// Another relay can then take the port, which no other socket takes meanwhile ([`below_dynamic`]).
#[test]
fn a_relay_stopped_closes_its_connections_and_its_port() {
    let relay = below_dynamic("127.0.0.1");
    let at = relay.address();
    let mut hosting = Hosting::start(at, ROOM, None).expect("hosting");
    relay.stop();
    let start = Instant::now();
    while hosting.joiner().is_ok() {
        assert!(start.elapsed() < PATIENCE, "never closed");
    }
    let again = serve(&at.to_string(), most(16)).expect("the same port");
    Hosting::start(at, ROOM, None).expect("hosting again");
    again.stop();
}

#[test]
fn idle_exit_keeps_waiting_hosts_tickets_and_pairs_even_after_the_room_expires() {
    let times = Times {
        answer: PATIENCE,
        kept: Duration::ZERO,
        take: PATIENCE,
        ..Times::default()
    };
    let relay = serve_within("127.0.0.1:0", most(16), times).expect("a relay");
    let at = relay.address();
    let mut hosting = Hosting::start(at, ROOM, None).expect("hosting");
    assert!(!relay.begin_idle_exit(Duration::ZERO));
    let joining = thread::spawn(move || join(at, ROOM));
    let ticket = loop {
        if let Some(ticket) = hosting.joiner().expect("the relay there") {
            break ticket;
        }
    };
    drop(hosting);
    until("room never expired", || relay.holds()[2] == 0);
    assert!(!relay.begin_idle_exit(Duration::ZERO));
    let host = take(at, &ticket).expect("taken");
    let joined = joining.join().expect("joined").expect("paired");
    assert!(matches!(joined, Joined::Paired(_)));
    assert!(!relay.begin_idle_exit(Duration::ZERO));
    drop((host, joined));
    until_empty(&relay);
    let mut probe = TcpStream::connect(at).expect("probe");
    probe.set_read_timeout(Some(PATIENCE)).expect("timed");
    until("probe never admitted", || relay.holds()[0] == 1);
    assert!(relay.begin_idle_exit(Duration::ZERO));
    // Even a connection already admitted can't register once shutdown wins the lock.
    writeln!(probe, "{VERSION} host {ROOM}").expect("registration");
    assert_eq!(probe.read(&mut [0]).expect("closed"), 0);
    relay.stop();
}

#[test]
fn a_registration_between_idle_checks_restarts_the_whole_interval() {
    let relay = relay(most(16));
    let idle = Duration::from_millis(20);
    assert!(!relay.begin_idle_exit(idle));
    let host = Hosting::start(relay.address(), ROOM, None).expect("hosting");
    drop(host);
    until_empty(&relay);
    let last = Instant::now();
    assert!(!relay.begin_idle_exit(idle));
    relay.wait_until_idle(idle);
    assert!(last.elapsed() >= idle);
}

#[test]
fn a_relay_s_arguments() {
    let parsed = |args: &[&str]| parse(args.iter().map(OsString::from));
    let default = Options {
        listen: LISTEN.to_owned(),
        host_ips: HashSet::new(),
        host_ca: None,
        host_crl: None,
        host_crl_state: None,
        tls_cert: None,
        tls_key: None,
        limits: Limits::default(),
        idle_exit: None,
        logs: None,
        journal: false,
    };
    assert_eq!(parsed(&[]), Ok(Some(default)));
    let given = parsed(&[
        "--listen",
        "127.0.0.1:7801",
        "--tls-cert=chain.pem",
        "--tls-key",
        "key.pem",
        "--host-ca=hosts.pem",
        "--host-crl",
        "revoked.pem",
        "--host-crl-state=history",
        "--host-ip=::1",
        "--host-ip",
        "127.0.0.1",
        "--most=2",
        "--per-address",
        "3",
        "--starts=100",
        "--starts-per-address",
        "5",
        "--idle-exit",
        "300",
        "--logs",
        "/var/log/gg-relay",
    ]);
    let expected = Options {
        listen: "127.0.0.1:7801".to_owned(),
        tls_cert: Some("chain.pem".into()),
        tls_key: Some("key.pem".into()),
        host_ca: Some("hosts.pem".into()),
        host_crl: Some("revoked.pem".into()),
        host_crl_state: Some("history".into()),
        host_ips: HashSet::from([
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
        ]),
        limits: Limits {
            most: 2,
            per_address: 3,
            starts: Rate {
                per_second: 100,
                burst: 200,
            },
            starts_per_address: Rate {
                per_second: 5,
                burst: 10,
            },
            ..Limits::default()
        },
        idle_exit: Some(Duration::from_secs(300)),
        logs: Some(PathBuf::from("/var/log/gg-relay")),
        journal: false,
    };
    assert_eq!(given, Ok(Some(expected)));
    let journal = Options {
        listen: LISTEN.to_owned(),
        host_ips: HashSet::new(),
        host_ca: None,
        host_crl: None,
        host_crl_state: None,
        tls_cert: None,
        tls_key: None,
        limits: Limits::default(),
        idle_exit: None,
        logs: None,
        journal: true,
    };
    assert_eq!(parsed(&["--journal"]), Ok(Some(journal)));
    assert_eq!(parsed(&["--help"]), Ok(None));
    for bad in [
        &["--most", "0"][..],
        &["--most", "many"],
        &["--tls-cert=chain.pem"],
        &["--tls-key=key.pem"],
        &["--tls-key=", "--tls-cert=chain.pem"],
        &["--tls-key=k", "--tls-cert=c", "--tls-key=k"],
        &["--host-ca=hosts.pem"],
        &["--tls-key=k", "--tls-cert=c", "--host-ca="],
        &["--tls-key=k", "--tls-cert=c", "--host-ca=a", "--host-ca=b"],
        &["--tls-key=k", "--tls-cert=c", "--host-crl=r"],
        &["--tls-key=k", "--tls-cert=c", "--host-ca=a", "--host-crl"],
        &["--tls-key=k", "--tls-cert=c", "--host-ca=a", "--host-crl="],
        &[
            "--tls-key=k",
            "--tls-cert=c",
            "--host-ca=a",
            "--host-crl-state=d",
        ],
        &[
            "--tls-key=k",
            "--tls-cert=c",
            "--host-ca=a",
            "--host-crl=r",
            "--host-crl-state=",
        ],
        &[
            "--tls-key=k",
            "--tls-cert=c",
            "--host-ca=a",
            "--host-crl=r",
            "--host-crl-state=d",
            "--host-crl-state=e",
        ],
        &[
            "--tls-key=k",
            "--tls-cert=c",
            "--host-ca=a",
            "--host-crl",
            "--journal",
        ],
        &[
            "--tls-key=k",
            "--tls-cert=c",
            "--host-ca=a",
            "--host-crl=r",
            "--host-crl=s",
        ],
        &["--host-ip"],
        &["--host-ip="],
        &["--host-ip", "example.org"],
        &["--host-ip", "127.0.0.1", "--host-ip=::1/64"],
        &["--per-address", "0"],
        &["--per-address", "some"],
        &["--starts", "0"],
        &["--starts-per-address", "0"],
        &["--idle-exit"],
        &["--idle-exit=0"],
        &["--idle-exit=1.5"],
        &["--idle-exit=1", "--idle-exit=2"],
        &["--logs", ""],
        &["--logs"],
        &["--journal", "--logs", "/var/log/gg-relay"],
        &["--journal=yes"],
        &["--listen"],
        &["--port", "1"],
    ] {
        assert!(parsed(bad).is_err(), "{bad:?}");
    }
}
