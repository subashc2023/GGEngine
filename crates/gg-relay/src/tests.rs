use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, UdpSocket};
use std::thread;

use super::relay::{HOST_LINES, REFUSAL_LOGS, Refusals, Times, key, serve_within};
use super::*;

const ROOM: Room = Room([7; 16]);

/// [`ANSWER`], [`TAKE`] or [`KEPT`] in the tests that wait them out.
const WAITED: Duration = Duration::from_secs(1);

/// How long [`relay`]'s relays keep a room whose host left, so that tests see them empty soon.
const KEPT_BRIEFLY: Duration = Duration::from_millis(200);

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

/// Waits until `relay` holds nothing, failing after 5 s.
fn until_empty(relay: &Relay) {
    let start = Instant::now();
    while relay.holds() != [0; 7] {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            relay.holds()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// A UDP socket on the loopback whose reads wait up to 300 ms.
fn socket() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bound");
    socket
        .set_read_timeout(Some(Duration::from_millis(300)))
        .expect("timed");
    socket
}

/// How long a test waits for a datagram it expects, such as a bind's answer.
///
/// A loaded runner may leave the relay's thread unscheduled for longer than a read's 300 ms.
const DATAGRAM_WAIT: Duration = Duration::from_secs(5);

/// Binds `socket` at the relay `at` to the end of a pair `token` names, as a link does: echoing
/// each proof the relay sends, until the relay answers that it's bound.
///
/// The bind is sent again after each read that times out, until [`DATAGRAM_WAIT`] passes. A bind
/// sent again binds the same socket, so the relay answers it alike. Each answer has fewer bytes
/// than its bind. Returns how many proofs the relay asked for.
fn bind_at(socket: &UdpSocket, at: SocketAddr, token: &Token) -> usize {
    let mut datagram = Vec::new();
    let (mut echoed, mut proofs) = (None, 0);
    let mut answer = [0; 128];
    let start = Instant::now();
    loop {
        bind(token, echoed.as_ref(), &mut datagram);
        socket.send_to(&datagram, at).expect("sent");
        let (size, from) = match socket.recv_from(&mut answer) {
            Ok(answered) => answered,
            Err(error) if start.elapsed() >= DATAGRAM_WAIT => panic!("answered: {error:?}"),
            Err(_) => continue,
        };
        assert_eq!(from, at);
        let answer = &answer[..size];
        assert!(answer.len() < datagram.len(), "{answer:?}");
        if let Some(bound) = bound(answer) {
            assert_eq!(bound, socket.local_addr().expect("an address"));
            return proofs;
        }
        echoed = Some(proof(answer).expect("a proof, or bound"));
        proofs += 1;
    }
}

/// Sends a bind for `token`, echoing `echoed`, from `socket` to the relay `at`, and returns the
/// answer that comes within [`DATAGRAM_WAIT`].
fn bind_once(socket: &UdpSocket, at: SocketAddr, token: &Token, echoed: Option<&Proof>) -> Vec<u8> {
    let mut datagram = Vec::new();
    bind(token, echoed, &mut datagram);
    socket.send_to(&datagram, at).expect("sent");
    let (answer, from) = came_within(socket);
    assert_eq!(from, at);
    assert!(answer.len() < datagram.len(), "{answer:?}");
    answer
}

/// The datagram that comes to `socket` next, within [`DATAGRAM_WAIT`], and where it came from.
fn came_within(socket: &UdpSocket) -> (Vec<u8>, SocketAddr) {
    let short = socket.read_timeout().expect("a timeout");
    socket.set_read_timeout(Some(DATAGRAM_WAIT)).expect("timed");
    let mut buffer = [0; 2048];
    let (size, from) = socket.recv_from(&mut buffer).expect("came");
    socket.set_read_timeout(short).expect("timed");
    (buffer[..size].to_vec(), from)
}

/// Pairs a host of `room` with a joiner at `relay`: the joiner's end, then the host's.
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
    match joining.join().expect("joined").expect("paired") {
        Joined::Paired(joiner) => (joiner, host),
        Joined::Unhosted => panic!("the room hosted"),
    }
}

/// Reads `stream` to its end, within 10 s.
fn read_to_end(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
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
                assert!(start.elapsed() < Duration::from_secs(5), "never freed");
                thread::sleep(Duration::from_millis(10));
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

/// A room stays its host's lease's after its host's connection ends, until the relay's kept time
/// passes.
///
/// - The lease takes nothing from a host still there.
/// - Once the host has gone, a host without the lease or with another is refused, as a run with
///   the code would be. A joiner finds no host.
/// - The lease takes the room back, and keeps it. Joiners pair with the host that took it back.
/// - Once the kept time passes, anyone takes the room, with a new lease. Nothing of it is kept
///   after.
#[test]
fn a_room_is_kept_for_its_host_s_lease_after_its_host_leaves() {
    let kept = WAITED * 2;
    let times = Times {
        kept,
        ..Times::default()
    };
    let relay = serve_within("127.0.0.1:0", most(16), times).expect("a relay");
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
            why.contains("keeps it for that host's lease for 2 s"),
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
        assert!(start.elapsed() < Duration::from_secs(5), "never left");
        thread::sleep(Duration::from_millis(10));
    }
    let another = Lease([9; 32]);
    kept_for_its_lease(
        Hosting::start(at, ROOM, Some(&another))
            .err()
            .expect("refused"),
    );
    assert!(matches!(join(at, ROOM), Ok(Joined::Unhosted)));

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

    let start = Instant::now();
    let after = loop {
        match Hosting::start(at, ROOM, None) {
            Ok(after) => break after,
            Err(error) => {
                refusal(&error);
                assert!(
                    start.elapsed() < kept + Duration::from_secs(5),
                    "never freed"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    assert!(start.elapsed() >= kept / 2, "{:?}", start.elapsed());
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
    let joining = thread::spawn(move || join(at, ROOM));
    let ticket = loop {
        if let Some(ticket) = hosting.joiner().expect("the relay there") {
            break ticket;
        }
    };
    let start = Instant::now();
    let error = joining.join().expect("joined").err().expect("refused");
    assert!(
        refusal(&error).contains("didn't take it within 1 s"),
        "{error}"
    );
    let waited = start.elapsed();
    assert!(
        waited >= WAITED * 4 / 5 && waited < WAITED + Duration::from_secs(4),
        "{waited:?}"
    );
    let error = take(at, &ticket).err().expect("refused");
    assert!(refusal(&error).contains("no joiner waits"), "{error}");

    // Only the host's connection is left once the relay has seen the takes' and the joiner's close.
    // Before then, a connection opened here could itself be refused as full.
    let start = Instant::now();
    while relay.holds()[0] != 1 {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            relay.holds()
        );
        thread::sleep(Duration::from_millis(10));
    }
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
    let relay = serve_within(
        "127.0.0.1:0",
        most(16),
        Times {
            answer: WAITED,
            ..Times::default()
        },
    )
    .expect("a relay");
    let at = relay.address();
    let send = |text: &[u8]| {
        let mut stream = TcpStream::connect(at).expect("connected");
        stream.write_all(text).expect("written");
        read_to_end(&mut stream)
    };
    // Closed, or reset if bytes went unread, but not left open.
    let ended = |read: io::Result<Vec<u8>>| match read {
        Ok(read) => assert!(read.is_empty(), "{read:?}"),
        Err(error) => assert_ne!(error.kind(), ErrorKind::WouldBlock, "{error}"),
    };
    ended(send(b"GET / HTTP/1.1\n"));
    ended(send(&[b'g'; MAX_LINE + 10]));
    let answer = send(b"gg-relay 3 host 07070707070707070707070707070707\n").expect("read");
    let answer = String::from_utf8(answer).expect("text");
    assert_eq!(
        answer,
        "refused it speaks gg-relay 3, and the relay gg-relay 2\n"
    );
    let answer = send(b"gg-relay 2 dance\n").expect("read");
    assert_eq!(answer, b"refused its first line isn't one\n");
    let answer = send(b"gg-relay 2 host 0707\n").expect("read");
    assert_eq!(answer, b"refused a room is 32 hex digits\n");

    let start = Instant::now();
    ended(send(b""));
    let waited = start.elapsed();
    assert!(
        waited >= WAITED * 4 / 5 && waited < WAITED + Duration::from_secs(4),
        "{waited:?}"
    );
    relay.stop();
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
    let mut stream = TcpStream::connect(relay.address()).expect("connected");
    stream.write_all(b"gg-relay 2 dance\n").expect("written");
    let refusal = answer(&mut stream, Duration::from_secs(5)).expect("refused");
    assert_eq!(refusal, "refused its first line isn't one");
    let start = Instant::now();
    // Each byte comes well within the per-read timeout the relay once used.
    while relay.holds()[0] > 0 {
        assert!(
            start.elapsed() < WAITED + Duration::from_secs(3),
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
    let mut stream = TcpStream::connect(relay.address()).expect("connected");
    stream
        .write_all(format!("{VERSION} host {ROOM}\n").as_bytes())
        .expect("written");
    let hosting = answer(&mut stream, Duration::from_secs(5)).expect("answered");
    assert!(hosting.starts_with("hosting "), "{hosting}");
    let lines = HOST_LINES.burst + 2 * HOST_LINES.per_second;
    let start = Instant::now();
    stream
        .write_all("k\n".repeat(lines as usize).as_bytes())
        .expect("written");
    stream.write_all(b"x\n").expect("written");
    while relay.holds()[2] > 0 {
        assert!(start.elapsed() < Duration::from_secs(6), "never dropped");
        thread::sleep(Duration::from_millis(10));
    }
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
    let (ours, theirs, stranger) = (socket(), socket(), socket());
    let mut buffer = [0; 2048];
    let mut came = |socket: &UdpSocket| {
        socket
            .recv_from(&mut buffer)
            .ok()
            .map(|(size, from)| (buffer[..size].to_vec(), from))
    };
    bind_at(&ours, at, &joiner.token);
    bind_at(&theirs, at, &host.token);
    let mut datagram = Vec::new();
    bind(&Token([3; 32]), None, &mut datagram);
    stranger.send_to(&datagram, at).expect("sent");
    assert_eq!(came(&stranger), None);

    ours.send_to(b"\x80 across", at).expect("sent");
    assert_eq!(came_within(&theirs), (b"\x80 across".to_vec(), at));
    theirs.send_to(b"\x81 back", at).expect("sent");
    assert_eq!(came_within(&ours), (b"\x81 back".to_vec(), at));
    ours.send_to(b"gg-relay bound 1.2.3.4:5", at).expect("sent");
    assert_eq!(came(&theirs), None);
    stranger.send_to(b"\x80 in", at).expect("sent");
    assert_eq!((came(&ours), came(&theirs)), (None, None));
    assert_eq!(relay.forwarded(), 2);

    joiner.stream.shutdown(Shutdown::Write).expect("shut");
    host.stream.shutdown(Shutdown::Write).expect("shut");
    let start = Instant::now();
    loop {
        ours.send_to(b"\x80 after", at).expect("sent");
        if came(&theirs).is_none() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the pair never ended"
        );
    }
    // Nothing of the pair is kept: its connections, its tokens, its sockets.
    drop((joiner, host));
    until_empty(&relay);
    relay.stop();
}

/// The datagram that comes to `socket` within its read's timeout, 300 ms, if any.
fn came_soon(socket: &UdpSocket) -> Option<Vec<u8>> {
    let mut buffer = [0; 2048];
    let (size, _) = socket.recv_from(&mut buffer).ok()?;
    Some(buffer[..size].to_vec())
}

/// A bind binds only an address that echoes the proof the relay sent there.
///
/// - Other sockets send binds with an end's token, as a bind with a forged source, or a token seen
///   on the way, would. Each gets only a proof, fewer bytes than its bind.
/// - A proof sent to another address, or made for another end, binds nothing.
/// - Meanwhile the pair's datagrams keep to the end's socket.
/// - A socket that echoes the proof sent to it is bound in the end's place, as after the end's
///   router maps it anew. The end's old socket then gets nothing, and sends nothing across.
#[test]
fn a_bind_binds_only_an_address_that_echoes_the_proof_sent_there() {
    let relay = relay(most(16));
    let at = relay.address();
    let (joiner, host) = pair(&relay, ROOM);
    let (ours, theirs, aimed, forger) = (socket(), socket(), socket(), socket());
    // A first bind is asked for a proof. A bind soon after isn't.
    assert_eq!(bind_at(&ours, at, &joiner.token), 1);
    assert_eq!(bind_at(&ours, at, &joiner.token), 0);
    bind_at(&theirs, at, &host.token);

    let unbound = |answer: &[u8]| {
        assert_eq!(bound(answer), None, "{answer:?}");
        proof(answer).expect("a proof")
    };
    let aimed_proof = unbound(&bind_once(&aimed, at, &joiner.token, None));
    let forged = unbound(&bind_once(&forger, at, &joiner.token, None));
    assert_ne!(forged, aimed_proof);
    unbound(&bind_once(&aimed, at, &joiner.token, Some(&forged)));
    unbound(&bind_once(&aimed, at, &host.token, Some(&aimed_proof)));
    let mut datagram = Vec::new();
    bind(&Token([3; 32]), Some(&aimed_proof), &mut datagram);
    aimed.send_to(&datagram, at).expect("sent");
    assert_eq!(came_soon(&aimed), None);

    theirs.send_to(b"\x80 to ours", at).expect("sent");
    assert_eq!(came_within(&ours), (b"\x80 to ours".to_vec(), at));
    ours.send_to(b"\x81 to theirs", at).expect("sent");
    assert_eq!(came_within(&theirs), (b"\x81 to theirs".to_vec(), at));
    assert_eq!((came_soon(&aimed), came_soon(&forger)), (None, None));

    let answer = bind_once(&aimed, at, &joiner.token, Some(&aimed_proof));
    assert_eq!(
        bound(&answer),
        Some(aimed.local_addr().expect("an address"))
    );
    theirs.send_to(b"\x80 to aimed", at).expect("sent");
    assert_eq!(came_within(&aimed), (b"\x80 to aimed".to_vec(), at));
    assert_eq!(came_soon(&ours), None);
    let forwarded = relay.forwarded();
    ours.send_to(b"\x81 from the old socket", at).expect("sent");
    assert_eq!(came_soon(&theirs), None);
    assert_eq!(relay.forwarded(), forwarded);
    relay.stop();
}

/// An address bound to one end is that end's no longer once another end's proof binds it.
#[test]
fn an_address_is_bound_to_one_end_at_a_time() {
    let relay = relay(most(16));
    let at = relay.address();
    let (first, first_host) = pair(&relay, ROOM);
    let (second, second_host) = pair(&relay, Room([8; 16]));
    let (shared, first_theirs, second_theirs) = (socket(), socket(), socket());
    bind_at(&shared, at, &first.token);
    bind_at(&first_theirs, at, &first_host.token);
    assert_eq!(bind_at(&shared, at, &second.token), 1);
    bind_at(&second_theirs, at, &second_host.token);
    first_theirs.send_to(b"\x80 first", at).expect("sent");
    second_theirs.send_to(b"\x80 second", at).expect("sent");
    assert_eq!(came_within(&shared), (b"\x80 second".to_vec(), at));
    assert_eq!(came_soon(&shared), None);
    shared.send_to(b"\x81 back", at).expect("sent");
    assert_eq!(came_within(&second_theirs), (b"\x81 back".to_vec(), at));
    assert_eq!(came_soon(&first_theirs), None);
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
    let ours = socket();
    let stale = proof(&bind_once(&ours, at, &joiner.token, None)).expect("a proof");
    // Two whole periods later, at least.
    thread::sleep(period * 5 / 2);
    let answer = bind_once(&ours, at, &joiner.token, Some(&stale));
    assert_eq!(bound(&answer), None);
    let fresh = proof(&answer).expect("a proof");
    assert_ne!(fresh, stale);
    let answer = bind_once(&ours, at, &joiner.token, Some(&fresh));
    assert_eq!(bound(&answer), Some(ours.local_addr().expect("an address")));
    relay.stop();
}

/// The relay forwards nothing to an address proved a period or more before. A bind from it is then
/// asked for a proof, which binds it again, and datagrams cross again.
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
    let (ours, theirs) = (socket(), socket());
    bind_at(&ours, at, &joiner.token);
    bind_at(&theirs, at, &host.token);
    ours.send_to(b"\x80 proved", at).expect("sent");
    assert_eq!(came_within(&theirs), (b"\x80 proved".to_vec(), at));
    thread::sleep(period + period / 4);
    let forwarded = relay.forwarded();
    ours.send_to(b"\x80 lapsed", at).expect("sent");
    assert_eq!(came_soon(&theirs), None);
    assert_eq!(relay.forwarded(), forwarded);
    assert_eq!(bind_at(&theirs, at, &host.token), 1);
    ours.send_to(b"\x80 sender still lapsed", at).expect("sent");
    assert_eq!(came_soon(&theirs), None);
    assert_eq!(relay.forwarded(), forwarded);
    assert_eq!(bind_at(&ours, at, &joiner.token), 1);
    ours.send_to(b"\x80 proved again", at).expect("sent");
    assert_eq!(came_within(&theirs), (b"\x80 proved again".to_vec(), at));
    relay.stop();
}

/// An expired sender socket forwards nothing even when the receiver's proof is still fresh.
#[test]
fn a_sender_whose_proof_lapsed_forwards_nothing_to_a_fresh_receiver() {
    let period = Duration::from_millis(800);
    let times = Times {
        proof: period,
        ..Times::default()
    };
    let relay = serve_within("127.0.0.1:0", most(16), times).expect("a relay");
    let at = relay.address();
    let (joiner, host) = pair(&relay, ROOM);
    let (ours, theirs) = (socket(), socket());
    bind_at(&ours, at, &joiner.token);
    bind_at(&theirs, at, &host.token);

    // Past `period / 2`, only `theirs` re-proves; past `period`, `ours` is lapsed while `theirs`
    // remains freshly proved.
    thread::sleep(Duration::from_millis(500));
    assert_eq!(bind_at(&theirs, at, &host.token), 1);
    thread::sleep(Duration::from_millis(450));

    let forwarded = relay.forwarded();
    ours.send_to(b"\x80 from expired sender", at).expect("sent");
    assert_eq!(came_soon(&theirs), None);
    assert_eq!(relay.forwarded(), forwarded);

    assert_eq!(bind_at(&ours, at, &joiner.token), 1);
    ours.send_to(b"\x80 after sender rebind", at).expect("sent");
    assert_eq!(
        came_within(&theirs),
        (b"\x80 after sender rebind".to_vec(), at)
    );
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
            assert!(start.elapsed() < Duration::from_secs(5), "{err}");
            thread::sleep(Duration::from_millis(10));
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
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "never taken: {error}"
        );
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
        let (ours, theirs) = (socket(), socket());
        bind_at(&ours, at, &joiner.token);
        bind_at(&theirs, at, &host.token);
        // A few a millisecond, so that none are lost on the way to the relay.
        let datagram = vec![0x80; size];
        let start = Instant::now();
        for sent in 0..500 {
            ours.send_to(&datagram, at).expect("sent");
            if sent % 10 == 9 {
                thread::sleep(Duration::from_millis(1));
            }
        }
        // Waits for the relay to take the last, so that all are forwarded before the bound is
        // reckoned.
        thread::sleep(Duration::from_millis(50));
        let at_most = burst as f64 + per_second as f64 * start.elapsed().as_secs_f64() + 1.0;
        let forwarded = relay.forwarded();
        assert!(
            forwarded >= burst && forwarded as f64 <= at_most,
            "{forwarded} forwarded of 500, where the burst is {burst} and at most {at_most} pass"
        );
        theirs.send_to(&datagram, at).expect("sent");
        let (came, _) = came_within(&ours);
        assert_eq!(came.len(), size, "the other end's");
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
    host.stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timed");
    host.stream.read_exact(&mut came).expect("read");
    let took = start.elapsed();
    assert!(came == sent, "the bytes came otherwise");
    // 112 KiB past the burst, at 64 KiB a second.
    assert!(
        took >= Duration::from_millis(1740) && took < Duration::from_secs(5),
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
/// cross between the families both ways. Skipped where the loopback has no IPv6.
#[test]
fn a_relay_at_both_families_pairs_an_ipv4_end_with_an_ipv6_end() {
    let Ok(theirs) = UdpSocket::bind("[::1]:0") else {
        return;
    };
    theirs
        .set_read_timeout(Some(Duration::from_millis(300)))
        .expect("timed");
    let relay = serve("[::]:0", most(16)).expect("a relay");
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

    let ours = socket();
    bind_at(&ours, v4, &host.token);
    bind_at(&theirs, v6, &joiner.token);
    ours.send_to(b"\x80 to IPv6", v4).expect("sent");
    assert_eq!(came_within(&theirs), (b"\x80 to IPv6".to_vec(), v6));
    theirs.send_to(b"\x81 to IPv4", v6).expect("sent");
    assert_eq!(came_within(&ours), (b"\x81 to IPv4".to_vec(), v4));
    // The relay counts a datagram after it sends it, so the second may come before its count.
    let start = Instant::now();
    while relay.forwarded() < 2 && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(relay.forwarded(), 2);
    relay.stop();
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

/// Another relay can then take the port.
#[test]
fn a_relay_stopped_closes_its_connections_and_its_port() {
    let relay = relay(most(16));
    let at = relay.address();
    let mut hosting = Hosting::start(at, ROOM, None).expect("hosting");
    relay.stop();
    let start = Instant::now();
    while hosting.joiner().is_ok() {
        assert!(start.elapsed() < Duration::from_secs(5), "never closed");
    }
    let again = serve(&at.to_string(), most(16)).expect("the same port");
    Hosting::start(at, ROOM, None).expect("hosting again");
    again.stop();
}

#[test]
fn a_relay_s_arguments() {
    let parsed = |args: &[&str]| parse(args.iter().map(OsString::from));
    let default = Options {
        listen: LISTEN.to_owned(),
        limits: Limits::default(),
        logs: None,
        journal: false,
    };
    assert_eq!(parsed(&[]), Ok(Some(default)));
    let given = parsed(&[
        "--listen",
        "127.0.0.1:7801",
        "--most=2",
        "--per-address",
        "3",
        "--logs",
        "/var/log/gg-relay",
    ]);
    let expected = Options {
        listen: "127.0.0.1:7801".to_owned(),
        limits: Limits {
            most: 2,
            per_address: 3,
            ..Limits::default()
        },
        logs: Some(PathBuf::from("/var/log/gg-relay")),
        journal: false,
    };
    assert_eq!(given, Ok(Some(expected)));
    let journal = Options {
        listen: LISTEN.to_owned(),
        limits: Limits::default(),
        logs: None,
        journal: true,
    };
    assert_eq!(parsed(&["--journal"]), Ok(Some(journal)));
    assert_eq!(parsed(&["--help"]), Ok(None));
    for bad in [
        &["--most", "0"][..],
        &["--most", "many"],
        &["--per-address", "0"],
        &["--per-address", "some"],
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
