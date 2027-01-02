use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::{BufReader, ErrorKind, Read as _};
use std::mem;
use std::net::TcpStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;

use gg_relay::Joined;

#[cfg(feature = "dev")]
use gg_core::math::DVec3;

use super::handshake::{Answer, PER_ADDRESS, executable};
use super::link::{DIRECT, KEEP, PROBE_BYTES, Reads, Trip, read_line};
use super::lockstep::LOCKSTEP;
#[cfg(feature = "dev")]
use super::lockstep::UNSENT;
use super::secure::{Opened, Sealer};
use super::*;
use crate::args::{Endpoint, Listen};
use crate::ecs::Operation;
use crate::layer::Stack;
use crate::package::Files;
use crate::player_input::WorldInputInternal;
use crate::testing::applying;
use crate::{
    Component, Context, Layer, Reflect, Tick, Ticker, Ticks, WorldInput, WorldPhysics, WorldRumble,
    WorldSleep,
};

#[derive(Clone, Component)]
pub(super) struct Score {
    pub(super) points: [u32; 2],
}

#[derive(Reflect)]
pub(super) enum Command {
    Add { player: u8, points: u32 },
}

/// How long a test waits in real time for what takes a moment on an idle machine.
///
/// A busy one can take many seconds. Only a test that fails waits this out.
pub(super) const PATIENCE: Duration = Duration::from_secs(120);

/// Two players whose commands add to their scores.
///
/// Loads the scene at `scene` and the script at `script`, if given.
#[derive(Default)]
pub(super) struct Game {
    scene: Option<PathBuf>,
    script: Option<(crate::Scripts, PathBuf)>,
    modded: bool,
    mods: Option<crate::Mods>,
    /// Whether its peers predict inputs (rollback), and what its link does to packets.
    rollback: bool,
    link: Option<Conditions>,
    /// The clock its peers read, in place of the one the test drives ([`test_clock`]).
    clock: Option<Clock>,
    networked: Rc<RefCell<Vec<(&'static str, bool)>>>,
}

impl Layer for Game {
    fn load(&mut self, cx: &mut Context) -> Result<()> {
        if self.modded {
            // Registered before the mods, because they ride on it.
            cx.world_mut().register::<Score>().expect("described");
        }
        if let Some((scripts, path)) = &mut self.script {
            if path.is_dir() {
                scripts.load_folder(cx, path).expect("loaded");
            } else {
                scripts.load(cx, path).expect("loaded");
            }
        }
        if self.modded {
            self.mods = Some(crate::Mods::load(cx, crate::Grant::all()));
        }
        Ok(())
    }

    fn attach(&mut self, cx: &mut Context) {
        let networked = cx.networked();
        self.networked.borrow_mut().push(("attach", networked));
        let score = cx.world_mut().spawn(Score { points: [0; 2] });
        if let Some(scene) = &self.scene {
            cx.load_scene_file(scene).expect("loaded");
        }
        if self.script.is_some() {
            cx.world_mut().add_default(score, "Spin").expect("added");
        }
    }

    fn restored(&mut self, cx: &mut Context) {
        let networked = cx.networked();
        self.networked.borrow_mut().push(("restored", networked));
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(Scoring {
            commands: Vec::new(),
            scripts: self.script.take().map(|(scripts, _)| scripts),
            mods: self.mods.take(),
        }))
    }
}

/// [`Game`]'s ticker, whose commands its peers fill.
struct Scoring {
    commands: Vec<Command>,
    scripts: Option<crate::Scripts>,
    mods: Option<crate::Mods>,
}

impl Ticker for Scoring {
    fn tick(&mut self, world: &mut World, _: Tick) {
        for Command::Add { player, points } in self.commands.drain(..) {
            for score in world.query_mut::<&mut Score>() {
                score.points[usize::from(player)] += points;
            }
            // Its player feels each, for longer than a test takes.
            let rumble = crate::Rumble {
                low: 1.0,
                high: 0.0,
                duration: Duration::from_secs(3_600),
            };
            world.rumble(player, rumble);
        }
        // A press of the menu's `play` is worth 1,000 to its presser.
        if let Some(player) = world.ui_pressed("menu", "play") {
            for score in world.query_mut::<&mut Score>() {
                score.points[usize::from(player)] += 1_000;
            }
        }
        // Each tick a player holds `Walk` is worth 1 to them.
        for player in 0..2 {
            if world.action(player, "Walk") != gg_core::math::Vec2::ZERO {
                for score in world.query_mut::<&mut Score>() {
                    score.points[usize::from(player)] += 1;
                }
            }
        }
        if let Some(scripts) = &mut self.scripts {
            scripts.run(world);
        }
        if let Some(mods) = &mut self.mods {
            mods.run(world);
        }
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

/// A script declaring `Spin`, which adds `step` to its count each tick and saves the count as
/// `spun` if `saves`.
pub(super) fn spin(step: u32, saves: bool) -> String {
    let save = if saves {
        "gg.save(\"spun\", { count = entity[Spin.count] })"
    } else {
        ""
    };
    format!(
        "local Spin = gg.declare(\"Spin\", {{ count = 0 }})\n\
         function Spin.tick(entity, dt)\n\
             entity[Spin.count] = entity[Spin.count] + {step}\n\
             {save}\n\
         end\n\
         return Spin\n"
    )
}

impl Game {
    /// A game that loads the script `text` from `scripts/spin.luau`, in a scratch folder named
    /// `name`, and that folder. The folder is for the run's root.
    pub(super) fn scripted(name: &str, text: &str) -> (crate::dirs::tests::Scratch, Self) {
        let dir = crate::dirs::tests::Scratch::new(name);
        std::fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
        let path = dir.0.join("scripts").join("spin.luau");
        std::fs::write(&path, text).expect("written");
        let scripts = crate::Scripts::new().expect("Luau starts");
        let game = Self {
            script: Some((scripts, path)),
            ..Self::default()
        };
        (dir, game)
    }
}

thread_local! {
    static TEST_CLOCK: Clock = Clock::driven();
}

/// The clock this thread's test drives, which its peers read unless their game says otherwise.
///
/// It stands still while a test only waits, so nothing that the engine gives up on in time, such
/// as a silent link ([`LOST`]), can pass for what the test waits for. It moves on in [`pause`] and
/// [`driven`]. Tests on the OS's clock check nothing that a late frame changes.
fn test_clock() -> Clock {
    TEST_CLOCK.with(Clock::clone)
}

struct Peer {
    stack: Stack,
    cx: Context,
    next: u64,
}

impl Peer {
    fn new(net: &Net, cx: Context, game: Game) -> Self {
        let (rollback, link, clock) = (game.rollback, game.link, game.clock.clone());
        let mut stack = Stack::default();
        stack.push_layer(game);
        let mut peer = Self::of(stack, net, cx, rollback, link);
        if let Some(clock) = clock {
            peer.net().clock = clock;
        }
        peer
    }

    fn of(
        mut stack: Stack,
        net: &Net,
        mut cx: Context,
        rollback: bool,
        link: Option<Conditions>,
    ) -> Self {
        let names = stack.names().to_vec();
        let mut lockstep = Lockstep::start(net, TESTED, "Tested", BUILD, &names).expect("started");
        if rollback {
            lockstep.predict();
        }
        if let Some(link) = link {
            lockstep.condition(link);
        }
        lockstep.clock = test_clock();
        // The link's losses and jitter are the same each run.
        lockstep.random = if matches!(net, Net::Host(_)) { 1 } else { 2 };
        stack.lockstep(lockstep);
        stack.attach(&mut cx).expect("loaded");
        Self { stack, cx, next: 0 }
    }

    fn host(cx: Context, game: Game, alone: u64) -> Self {
        let mut host = Self::new(&Net::Host(crate::args::Listen::at("127.0.0.1:0")), cx, game);
        for _ in 0..alone {
            host.turn();
        }
        assert_eq!(host.next, alone);
        host
    }

    fn joiner(host: &mut Self) -> Self {
        Self::joiner_in(host, Context::seeded(2))
    }

    /// Like [`joiner`](Self::joiner), in context `cx`.
    fn joiner_in(host: &mut Self, cx: Context) -> Self {
        let net = host.net();
        let address = net.listening.expect("listening").to_string();
        let game = Game {
            rollback: net.window > 0,
            link: net.conditions,
            clock: Some(net.clock.clone()),
            ..Game::default()
        };
        let joiner = Self::new(
            &Net::Join(crate::args::Endpoint::Address(address)),
            cx,
            game,
        );
        assert_eq!(joiner.cx.player(), Some(1));
        joiner
    }

    fn turn(&mut self) {
        self.wait();
        if self.stack.tick(&mut self.cx, Tick { number: self.next }) {
            self.next += 1;
        }
    }

    fn alone(seed: u64, game: Game, relay: &str) -> Self {
        let mut stack = Stack::default();
        let rollback = game.rollback;
        stack.push_layer(game);
        let mut cx = Context::seeded(seed);
        cx.session.own = crate::layer::OwnSessions {
            app: "Tested",
            build: Build::default(),
            layers: stack.names().to_vec(),
            relay: Some(relay.to_owned()),
            link: None,
            rollback,
            recorded: false,
        };
        stack.attach(&mut cx).expect("loaded");
        Self { stack, cx, next: 0 }
    }

    fn wait(&mut self) {
        self.stack.take_asked(&mut self.cx);
        if let Some(ticks) = self.stack.net_turn(&mut self.cx, self.next) {
            self.next = ticks;
        }
        self.cx.session.status = self.stack.session_status();
    }

    fn phase(&self) -> Option<SessionPhase> {
        self.cx.session().map(|status| status.phase().clone())
    }

    fn net(&mut self) -> &mut Lockstep {
        self.stack.net_mut().expect("a peer")
    }

    fn set(&mut self, author: &str, player: usize, points: u32) -> Edit {
        let world = self.cx.world();
        let score = world.query::<(crate::Entity, &Score)>().next();
        let id = world.id(score.expect("a score").0).expect("an ID");
        let set = Operation::Set {
            entity: id,
            component: "Score".into(),
            path: format!("points[{player}]"),
            value: Value::UInt(u64::from(points)),
        };
        Edit::Apply {
            author: author.to_owned(),
            operations: vec![set],
        }
    }

    fn score(&self) -> [u32; 2] {
        let mut scores = self.cx.world().query::<&Score>();
        scores.next().expect("a score").points
    }
}

/// The host holds its ticks until its world is sent. The joiner starts from that world at the
/// host's next tick.
fn join(host: &mut Peer, joiner: &mut Peer) {
    let at = host.next;
    let start = Instant::now();
    while host.net().from.is_none() {
        assert!(start.elapsed() < PATIENCE, "the joiner never connected");
        host.stack.net_turn(&mut host.cx, host.next);
        joiner.turn();
        pause(host);
    }
    until(host, joiner, |_, joiner| !joiner.net().waiting());
    assert!(joiner.next >= at, "{} {at}", joiner.next);
}

/// Turns both until each has taken its queued commands into its inputs.
///
/// Returns the first tick neither has sent for (its delay on from its next). None of those applies
/// after it.
fn sent(host: &mut Peer, joiner: &mut Peer) -> u64 {
    let taken = |peer: &mut Peer| {
        // Inputs that a falling delay holds back go out next turn, at whatever the delay is then.
        let held = peer.net().held.is_some();
        let queue = peer.stack.commands_of(0);
        !held && queue.is_none_or(|queue| queue.is_empty())
    };
    until(host, joiner, |host, joiner| taken(host) && taken(joiner));
    host.net().tagged.max(joiner.net().tagged)
}

fn until(host: &mut Peer, joiner: &mut Peer, mut done: impl FnMut(&mut Peer, &mut Peer) -> bool) {
    let start = Instant::now();
    while !done(host, joiner) {
        assert!(start.elapsed() < PATIENCE, "the peers never got there");
        host.turn();
        joiner.turn();
        pause(host);
    }
}

/// Turns both until each has timed its link, so packets go both ways.
///
/// The lines that prove the way come by the links' threads, which a busy machine runs late.
fn timed(host: &mut Peer, joiner: &mut Peer) {
    until(host, joiner, |host, joiner| {
        [host, joiner].into_iter().all(|peer| {
            let link = peer.net().link.as_ref();
            link.is_some_and(|link| link.trip.mean.is_some())
        })
    });
}

/// The one ahead waits at `at`, its frames turning without ticking.
fn meet(host: &mut Peer, joiner: &mut Peer, at: u64) {
    let start = Instant::now();
    while host.next < at || joiner.next < at {
        if start.elapsed() >= PATIENCE {
            let state = |peer: &mut Peer| {
                let next = peer.next;
                let net = peer.net();
                let (whole, acked) = (net.whole, net.acked);
                format!("at {next}, the other's inputs to {whole}, its own taken to {acked}")
            };
            panic!(
                "the peers never met at {at}: the host {}; the joiner {}",
                state(host),
                state(joiner)
            );
        }
        for peer in [&mut *host, &mut *joiner] {
            if peer.next < at {
                peer.turn();
            } else {
                peer.wait();
            }
        }
        pause(host);
    }
}

/// Meets at `at`, then waits until each peer has run every earlier tick on the other's inputs.
///
/// Peers roll back over mispredictions, so their worlds are those both peers' inputs make.
fn settle(host: &mut Peer, joiner: &mut Peer, at: u64) {
    meet(host, joiner, at);
    let start = Instant::now();
    let settled = |peer: &mut Peer| {
        let net = peer.net();
        net.whole >= at && net.predicted.is_empty()
    };
    while !(settled(host) && settled(joiner)) {
        assert!(start.elapsed() < PATIENCE, "the peers never settled");
        host.wait();
        joiner.wait();
        pause(host);
    }
}

/// Pauses a millisecond between turns, such as those of [`join`], [`until`], [`meet`] and
/// [`settle`].
///
/// If the test drives the peers' clock, the millisecond passes on that clock too, however long the
/// machine takes. So [`SLOW`]'s latency is some 20 turns, and a peer turning each time predicts
/// the other's inputs.
fn pause(host: &mut Peer) {
    let clock = &host.net().clock;
    if clock.is_driven() {
        clock.advance(Duration::from_millis(1));
    }
    thread::sleep(Duration::from_millis(1));
}

/// Turns both in real time for at least `least`, until `done` holds.
///
/// Each frame, each peer takes packets and runs the ticks owed since its last frame, paced like
/// [`Stepper::step`] does. [`turn`](Peer::turn) runs one tick per turn instead.
///
/// [`Stepper::step`]: crate::main_loop::Stepper::step
fn real_time(
    host: &mut Peer,
    joiner: &mut Peer,
    least: Duration,
    mut done: impl FnMut(&mut Peer, &mut Peer) -> bool,
) {
    let start = Instant::now();
    let mut peers = [host, joiner].map(|peer| {
        let mut stepper = crate::main_loop::Stepper::default();
        stepper.jump_to(peer.next);
        (peer, stepper, start)
    });
    loop {
        let [(host, ..), (joiner, ..)] = &mut peers;
        if start.elapsed() >= least && done(host, joiner) {
            break;
        }
        let late = start.elapsed().saturating_sub(least);
        assert!(late < PATIENCE, "the peers never got there");
        for (peer, stepper, last) in &mut peers {
            let frame = Instant::now();
            let dt = frame - mem::replace(last, frame);
            if let Some(ticks) = peer.stack.net_turn(&mut peer.cx, stepper.ticks) {
                stepper.jump_to(ticks);
            }
            let (stack, cx) = (&mut peer.stack, &mut peer.cx);
            let owed = stack.paced(dt);
            stepper.step(owed, |tick| stack.tick(cx, tick), || frame.elapsed());
            peer.next = stepper.ticks;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// Like [`real_time`], on the peers' driven clock.
///
/// Each turn moves the clock on a tick's time. Each peer paces and runs its owed ticks by that
/// clock. Then it turns both until each has taken every packet the other sent that turn. Late
/// frames on a busy machine change nothing the peers measure. It starts once both have [`timed`]
/// their link.
fn driven(
    host: &mut Peer,
    joiner: &mut Peer,
    time: Duration,
    each: &mut dyn FnMut(&mut Peer, &mut Peer),
) {
    let frame = |_, peer: &mut Peer, stepper: &mut crate::main_loop::Stepper| {
        if let Some(ticks) = peer.stack.net_turn(&mut peer.cx, stepper.ticks) {
            stepper.jump_to(ticks);
        }
        let (stack, cx) = (&mut peer.stack, &mut peer.cx);
        let owed = stack.paced(Tick::DT);
        stepper.step(owed, |tick| stack.tick(cx, tick), || Duration::ZERO);
    };
    driven_by(host, joiner, time, each, &frame);
}

/// Like [`driven`], with `frame` running each peer's frames, a tick's time apart. It gets the
/// player the peer plays.
fn driven_by(
    host: &mut Peer,
    joiner: &mut Peer,
    time: Duration,
    each: &mut dyn FnMut(&mut Peer, &mut Peer),
    frame: &dyn Fn(usize, &mut Peer, &mut crate::main_loop::Stepper),
) {
    let clock = host.net().clock.clone();
    assert!(clock.is_driven(), "the test drives the peers' clock");
    timed(host, joiner);
    let mut peers = [host, joiner].map(|peer| {
        let mut stepper = crate::main_loop::Stepper::default();
        stepper.jump_to(peer.next);
        (peer, stepper)
    });
    for _ in 0..time.as_nanos() / Tick::DT.as_nanos() {
        clock.advance(Tick::DT);
        let before = peers.each_mut().map(|(peer, _)| packets(peer));
        let [(host, _), (joiner, _)] = &mut peers;
        each(host, joiner);
        for (player, (peer, stepper)) in peers.iter_mut().enumerate() {
            frame(player, peer, stepper);
            peer.next = stepper.ticks;
        }
        // Loopback delivers in a moment, and a busy machine stretches it, so wait in real time.
        let start = Instant::now();
        loop {
            let [host, joiner] = peers.each_mut().map(|(peer, _)| packets(peer));
            let [(host_sent, host_got), (joiner_sent, joiner_got)] = before;
            // A link made anew has counted fewer. The tests check that none was lost.
            let delivered = joiner.1.saturating_sub(joiner_got) >= host.0.saturating_sub(host_sent)
                && host.1.saturating_sub(host_got) >= joiner.0.saturating_sub(joiner_sent);
            if delivered || start.elapsed() >= Duration::from_secs(1) {
                break;
            }
            for (peer, stepper) in &mut peers {
                if let Some(ticks) = peer.stack.net_turn(&mut peer.cx, stepper.ticks) {
                    stepper.jump_to(ticks);
                }
                peer.next = stepper.ticks;
            }
            thread::yield_now();
        }
    }
}

/// The packets `peer` has sent, and taken or lost to `--link`. None without a link.
fn packets(peer: &mut Peer) -> (u64, u64) {
    let Some(link) = &peer.net().link else {
        return (0, 0);
    };
    let traffic = &link.traffic;
    let [sent, taken] = [traffic.sent, traffic.taken].map(|[a, b]| a.packets + b.packets);
    (sent, taken + traffic.lost)
}

/// Queues a command for each peer's player, once per call.
///
/// Adds to `queued` what each score comes to once both have run every tick sent.
fn queue(host: &mut Peer, joiner: &mut Peer, queued: &mut [u32; 2]) {
    host.stack_commands(Command::Add {
        player: 0,
        points: 1,
    });
    joiner.stack_commands(Command::Add {
        player: 1,
        points: 10,
    });
    queued[0] += 1;
    queued[1] += 10;
}

/// A delay falls a tick at a time once the link has been fast for [`FALLS`].
#[test]
fn a_lockstep_session_s_delay_follows_its_link() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let game = Game { ..Game::default() };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let mut queued = [0; 2];
    let mut queuing = |host: &mut Peer, joiner: &mut Peer| queue(host, joiner, &mut queued);
    driven(
        &mut host,
        &mut joiner,
        Duration::from_millis(500),
        &mut queuing,
    );
    // 200 ms each way: more than the least delay covers.
    let way = Duration::from_millis(200);
    for peer in [&mut host, &mut joiner] {
        peer.net().condition(Conditions {
            latency: way,
            jitter: Duration::ZERO,
            loss: 0.0,
        });
    }
    let counts = |peer: &mut Peer| (peer.net().waits, peer.next);
    let slowed = [counts(&mut host), counts(&mut joiner)];
    driven(&mut host, &mut joiner, Duration::from_secs(1), &mut queuing);
    let before = [counts(&mut host), counts(&mut joiner)];
    for (waited, (waits, _)) in slowed.into_iter().zip(before) {
        assert!(waits > waited.0, "none waited as the link slowed");
    }
    driven(&mut host, &mut joiner, Duration::from_secs(2), &mut queuing);
    let mut risen = [0; 2];
    for (i, peer) in [&mut host, &mut joiner].into_iter().enumerate() {
        let ((waits, ticks), (waited, ran)) = (counts(peer), before[i]);
        let (waits, ticks) = (waits - waited, ticks - ran);
        // Waits as the delay rose, past the 200 ms the delay at first covered.
        assert!(waits * 4 < ticks, "{waits} of {ticks} ticks waited");
        risen[i] = peer.net().delay;
        assert!(
            Tick::DT * risen[i] as u32 > way && risen[i] <= MOST_DELAY,
            "{} ticks",
            risen[i]
        );
    }
    for peer in [&mut host, &mut joiner] {
        peer.net().conditions = None;
    }
    driven(
        &mut host,
        &mut joiner,
        FALLS + Duration::from_secs(2),
        &mut queuing,
    );
    // On loopback the delay falls to the least.
    for (i, peer) in [&mut host, &mut joiner].into_iter().enumerate() {
        let delay = peer.net().delay;
        assert!(
            Tick::DT * (delay as u32) < way,
            "{delay} ticks, from {}",
            risen[i]
        );
    }
    let at = sent(&mut host, &mut joiner) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.score(), queued);
    assert_eq!(joiner.score(), queued);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command", "net.lost"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// A rollback window follows its link past [`PREDICTED`].
///
/// The peer ahead slows, so neither runs more than a few ticks ahead. A host leads its joiner by
/// the time its world took to come and restore. Every command applies once on both.
#[test]
fn rollback_peers_predict_as_far_as_their_link_needs_and_keep_alike_in_time() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    // 75 ms each way and up to 30 more, a fiftieth lost.
    let link = Conditions {
        latency: Duration::from_millis(75),
        jitter: Duration::from_millis(30),
        loss: 0.02,
    };
    let game = Game {
        rollback: true,
        link: Some(link),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let joined = host.next as i64 - joiner.next as i64;
    let mut queued = [0; 2];
    let mut queuing = |host: &mut Peer, joiner: &mut Peer| queue(host, joiner, &mut queued);
    driven(&mut host, &mut joiner, Duration::from_secs(3), &mut queuing);
    let mut apart = Vec::new();
    driven(
        &mut host,
        &mut joiner,
        Duration::from_secs(1),
        &mut |host, joiner| {
            queuing(host, joiner);
            apart.push(host.next as i64 - joiner.next as i64);
        },
    );
    // Unpaced, they stay 6 to 9 ticks apart. Paced, they stay 0 or 1 apart.
    let most = apart.iter().map(|apart| apart.abs()).max();
    assert!(
        most.is_some_and(|most| most <= 3),
        "{joined} apart as the joiner joined, then {apart:?}"
    );
    for peer in [&mut host, &mut joiner] {
        let window = peer.net().window;
        assert!(window > PREDICTED, "{window} ticks");
    }
    let at = sent(&mut host, &mut joiner) + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(host.score(), queued);
    assert_eq!(joiner.score(), queued);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command", "net.lost"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// Here the host's delay was raised by its last link.
#[test]
fn a_joiner_s_inputs_go_out_from_the_tick_its_host_s_world_names() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    host.net().delay = 10;
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 30);
    let at = sent(&mut host, &mut joiner) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.score(), [30, 300]);
    assert_eq!(joiner.score(), [30, 300]);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
}

/// The flagship's whole world as a game: factory, power, colony and streamed tiles each tick.
struct Flagship {
    steps: Option<Steps>,
}

impl Flagship {
    const SCALE: crate::flagship::Scale = crate::flagship::Scale::SMALL;
}

impl Layer for Flagship {
    fn load(&mut self, cx: &mut Context) -> Result<()> {
        crate::flagship::register(cx.world_mut());
        let mods = crate::flagship::load_mod(cx);
        self.steps = Some(Steps { mods, whole: None });
        Ok(())
    }

    fn attach(&mut self, cx: &mut Context) {
        let whole = crate::flagship::Whole::spawn(cx.world_mut(), Self::SCALE);
        if let Some(steps) = &mut self.steps {
            steps.whole = Some(whole);
        }
    }

    fn restored(&mut self, cx: &mut Context) {
        if let Some(steps) = &mut self.steps {
            steps.restored(cx.world());
        }
    }

    fn ticks(&mut self) -> Option<Ticks> {
        self.steps.take().map(Ticks::new)
    }
}

/// [`Flagship`]'s ticker: the whole's steps, with the mod's data.
struct Steps {
    mods: crate::Mods,
    whole: Option<crate::flagship::Whole>,
}

impl Ticker for Steps {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        if let Some(whole) = &mut self.whole {
            whole.steps(world, &self.mods.data(), tick.number);
        }
    }

    /// Finds the whole again in the world that took the world's place, such as the host's.
    fn restored(&mut self, world: &World) {
        self.whole = crate::flagship::Whole::found(world, Flagship::SCALE);
    }
}

/// A joiner joins the flagship's whole world, at a hundredth, mid-game, and both peers' worlds hash
/// alike tick by tick after.
#[test]
fn a_joiner_joins_the_whole_mid_game_and_hashes_alike() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let peer = |net: &Net, seed: u64| {
        let mut stack = Stack::default();
        stack.push_layer(Flagship { steps: None });
        Peer::of(stack, net, Context::seeded(seed), false, None)
    };
    let mut host = peer(&Net::Host(crate::args::Listen::at("127.0.0.1:0")), 1);
    for _ in 0..90 {
        host.turn();
    }
    let crafted = |peer: &Peer| -> u32 {
        (peer.cx.world().query::<&crate::Machine>())
            .map(|machine| machine.made)
            .sum()
    };
    assert!(crafted(&host) > 0, "the factory runs before the join");
    // What the host sends: its world as a snapshot file, packed.
    let of = crate::snapshot::Of {
        world: host.cx.world(),
        scenes: &host.cx.scene.scenes.files,
        cached: &host.cx.scene.scenes.cached,
        open: &host.cx.scene.scenes.open,
        scripts: &host.cx.script.hosts.applied(),
        mods: &host.cx.script.mods.applied(),
        seen: None,
        took: false,
        sent: true,
        exposure: None,
    };
    let names = host.stack.names().to_vec();
    let text = crate::snapshot::write(&of, &crate::snapshot::Run::Playing, "Tested", &names, 0);
    let text = text.expect("written");
    let packed = pack_world(&text).expect("packed");
    let address = host.net().listening.expect("listening").to_string();
    let started = Instant::now();
    let mut joiner = peer(&Net::Join(crate::args::Endpoint::Address(address)), 2);
    join(&mut host, &mut joiner);
    let joined = started.elapsed();
    // The host may have run ahead as the joiner restored, as far as its inputs went. `meet` holds
    // the one ahead, so the peers compare at a tick both have reached.
    let from = host.next.max(joiner.next);
    for at in from + 1..from + 60 {
        meet(&mut host, &mut joiner, at);
        let hashes = [&host, &joiner].map(|peer| peer.cx.world().hash());
        if hashes[0] != hashes[1] {
            // Says whether a peer's kept terms went stale, and where the worlds part.
            let afresh = [&host, &joiner].map(|peer| peer.cx.world().hash_afresh(None));
            panic!(
                "tick {at}: the host's {:?} and the joiner's {:?}; afresh, {:?} and {:?}; first \
                 difference {:?}",
                hashes[0],
                hashes[1],
                afresh[0],
                afresh[1],
                host.cx.world().difference(joiner.cx.world()),
            );
        }
    }
    assert!(
        crafted(&joiner) > crafted(&host) / 2,
        "the joiner took the host's"
    );
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
    println!(
        "the join: {} bytes written, {} sent packed; joined in {joined:?} at tick {from}; 59 ticks \
         hash alike",
        text.len(),
        packed.len()
    );
}

/// Bodies, joints and characters in the plane and in space, which each tick's physics steps.
///
/// A joint, `Rope`, joins nothing at first: its second body has none. From tick `at`, as the test
/// sets it for both peers, its body gets one. Four ticks later, a chain of joints ties four boxes.
/// Four more, the rope and the hinge, a joint before it, go in one tick.
struct Physical {
    at: Arc<AtomicU64>,
}

impl Layer for Physical {
    fn attach(&mut self, cx: &mut Context) {
        use gg_core::math::{DVec3, Vec2, Vec3};

        use crate::{
            BodyType, BoxCollider2D, BoxCollider3D, CapsuleCollider3D, CharacterController2D,
            CharacterController3D, CircleCollider2D, Joint2D, Joint3D, JointKind2D, RigidBody2D,
            RigidBody3D, Transform,
        };
        let world = cx.world_mut();
        let at = |x: f64, y: f64, z: f64| Transform {
            translation: DVec3::new(x, y, z),
            ..Transform::IDENTITY
        };
        let fixed2 = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        let wide = BoxCollider2D {
            size: Vec2::new(40.0, 1.0),
            ..BoxCollider2D::default()
        };
        world.spawn((at(0.0, -0.5, 0.0), fixed2, wide));
        let mut boxes = Vec::new();
        for i in 0..12u8 {
            let (x, y) = (f64::from(i % 4) * 0.8 - 1.2, 1.5 + f64::from(i) * 0.7);
            let body = world.spawn((at(x, y, 0.0), RigidBody2D::default()));
            let shaped = if i % 3 == 2 {
                world.insert(body, CircleCollider2D::default())
            } else {
                world.insert(body, BoxCollider2D::default())
            };
            shaped.expect("alive");
            boxes.push(body);
        }
        let hinge = Joint2D {
            body_a: Some(boxes[0]),
            body_b: Some(boxes[1]),
            kind: JointKind2D::Revolute,
            anchor_a: Vec2::new(0.4, 0.0),
            anchor_b: Vec2::new(-0.4, 0.0),
            ..Joint2D::default()
        };
        world.spawn(hinge);
        let late = world.spawn(at(6.0, 2.0, 0.0));
        let rope = Joint2D {
            body_a: Some(boxes[3]),
            body_b: Some(late),
            kind: JointKind2D::Rope,
            length: 4.0,
            ..Joint2D::default()
        };
        world.spawn(rope);
        let walker = CharacterController2D {
            velocity: Vec2::new(1.5, 0.0),
            ..CharacterController2D::default()
        };
        let tall = BoxCollider2D {
            size: Vec2::new(1.0, 2.0),
            ..BoxCollider2D::default()
        };
        world.spawn((at(-8.0, 3.0, 0.0), walker, tall));
        let fixed3 = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        let floor = Transform {
            scale: Vec3::new(40.0, 1.0, 40.0),
            ..at(0.0, -0.5, 0.0)
        };
        world.spawn((floor, fixed3, BoxCollider3D::default()));
        let crates: Vec<_> = (0..6u8)
            .map(|i| {
                let at = at(f64::from(i) * 0.6, 1.0 + f64::from(i) * 1.1, 0.0);
                world.spawn((at, RigidBody3D::default(), BoxCollider3D::default()))
            })
            .collect();
        let rope = Joint3D {
            body_a: Some(crates[4]),
            body_b: Some(crates[5]),
            anchor_a: Vec3::new(0.0, 0.5, 0.0),
            anchor_b: Vec3::new(0.0, -0.5, 0.0),
            ..Joint3D::default()
        };
        world.spawn(rope);
        let walker = CharacterController3D {
            velocity: Vec3::new(0.0, 0.0, 1.5),
            ..CharacterController3D::default()
        };
        world.spawn((at(5.0, 3.0, -8.0), walker, CapsuleCollider3D::default()));
    }

    fn ticks(&mut self) -> Option<Ticks> {
        let at = Arc::clone(&self.at);
        Some(Ticks::each(move |world, tick| {
            use crate::{BoxCollider2D, Entity, Joint2D, JointKind2D, RigidBody2D};
            // The first joint of a kind, and the joint.
            let kind = |world: &World, kind| {
                let joints = world.query::<(Entity, &Joint2D)>();
                let mut of = joints.filter(|(_, joint)| joint.kind == kind);
                of.next().map(|(entity, &joint)| (entity, joint))
            };
            let since = tick.number.checked_sub(at.load(Ordering::Relaxed));
            if since == Some(0) {
                let (_, rope) = kind(world, JointKind2D::Rope).expect("spawned at attach");
                let late = rope.body_b.expect("named");
                world.insert(late, RigidBody2D::default()).expect("alive");
                world.insert(late, BoxCollider2D::default()).expect("alive");
            } else if since == Some(4) {
                let boxes: Vec<Entity> = (world.query::<(Entity, &RigidBody2D, &BoxCollider2D)>())
                    .filter(|(_, body, _)| body.body_type == crate::BodyType::Dynamic)
                    .map(|(entity, ..)| entity)
                    .take(4)
                    .collect();
                for pair in boxes.windows(2) {
                    let tie = Joint2D {
                        body_a: Some(pair[0]),
                        body_b: Some(pair[1]),
                        kind: JointKind2D::Spring,
                        length: 1.0,
                        stiffness: 40.0,
                        ..Joint2D::default()
                    };
                    world.spawn(tie);
                }
            } else if since == Some(8) {
                for of in [JointKind2D::Revolute, JointKind2D::Rope] {
                    let (joint, _) = kind(world, of).expect("spawned at attach");
                    world.despawn(joint).expect("alive");
                }
            }
            crate::step_physics(world);
        }))
    }
}

/// A joiner joins a world of falling bodies, joints and characters, and both peers' worlds hash
/// alike tick by tick after, as they land, roll and walk. In lockstep and in rollback.
///
/// The world sent holds none of rapier's state. Both peers make physics again from the world's
/// components at the join, so neither steps another run's rapier state.
///
/// The host warned of its rope joining nothing, and the joiner never did. After the join, the rope
/// joins, and goes in one tick with the hinge before it, once more joints tie boxes. The peers'
/// joints are in query order alike, so they take them out of rapier alike, and solve alike after.
#[test]
fn a_joiner_and_its_host_step_physics_alike_after_a_join() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    for rollback in [false, true] {
        let at = Arc::new(AtomicU64::new(u64::MAX));
        let peer = |net: &Net, seed: u64| {
            let mut stack = Stack::default();
            stack.push_layer(Physical { at: at.clone() });
            Peer::of(stack, net, Context::seeded(seed), rollback, None)
        };
        let mut host = peer(&Net::Host(crate::args::Listen::at("127.0.0.1:0")), 1);
        for _ in 0..40 {
            host.turn();
        }
        let of = crate::snapshot::Of {
            world: host.cx.world(),
            scenes: &host.cx.scene.scenes.files,
            cached: &host.cx.scene.scenes.cached,
            open: &host.cx.scene.scenes.open,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: true,
            exposure: None,
        };
        let names = host.stack.names().to_vec();
        let run = crate::snapshot::Run::Playing;
        let text = crate::snapshot::write(&of, &run, "Tested", &names, 0).expect("written");
        let rapier = |text: &[u8]| text.windows(11).any(|it| it == b"broad_phase");
        assert!(!rapier(&text), "the world sent holds rapier's state");
        let address = host.net().listening.expect("listening").to_string();
        let mut joiner = peer(&Net::Join(crate::args::Endpoint::Address(address)), 2);
        join(&mut host, &mut joiner);
        let from = host.next.max(joiner.next);
        at.store(from + 10, Ordering::Relaxed);
        for at in from + 1..from + 90 {
            meet(&mut host, &mut joiner, at);
            if rollback {
                settle(&mut host, &mut joiner, at);
            }
            let hashes = [&host, &joiner].map(|peer| peer.cx.world().hash());
            assert_eq!(
                hashes[0],
                hashes[1],
                "rollback {rollback}, tick {at}: first difference {:?}",
                host.cx.world().difference(joiner.cx.world())
            );
        }
        let resting = |peer: &Peer| peer.cx.world().contacts().count();
        assert!(resting(&joiner) > 0, "the bodies landed");
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
}

/// A peer whose frames stop a while (restoring a large world) doesn't make the link seem slow.
///
/// Two things are taken off the timing:
///
/// - what the peer took late, because only the latest packet times the way there and back;
/// - what the other peer held while this one sent nothing (its echo of the clock).
///
/// So neither delay rises.
#[test]
fn a_peer_whose_frames_stop_awhile_leaves_the_delay_as_it_was() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let clock = test_clock();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let play = |host: &mut Peer, joiner: &mut Peer, time| {
        driven(host, joiner, time, &mut |_, _| {});
    };
    play(&mut host, &mut joiner, Duration::from_millis(200));
    // The joiner's frames stop for half a second.
    for _ in 0..32 {
        clock.advance(Tick::DT);
        host.turn();
    }
    play(&mut host, &mut joiner, Duration::from_millis(300));
    // Timed by the stop, the joiner's delay would be the most, 16.
    let delays = [host.net().delay, joiner.net().delay];
    assert!(delays.iter().all(|&delay| delay <= DELAY), "{delays:?}");
    assert!(!logged.codes.try_iter().any(|code| code == "net.lost"));
}

/// While one peer's window is minimized, so that nobody sees its frames, neither peer waits for the
/// other, and both tick in real time.
fn a_minimized_peer_ticks_on(rollback: bool) {
    let _real_time = crate::testing::real_time();
    let game = Game {
        rollback,
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    for minimized in 0..2 {
        let frame = |player, peer: &mut Peer, stepper: &mut crate::main_loop::Stepper| {
            let (stack, cx) = (&mut peer.stack, &mut peer.cx);
            match player == minimized {
                true => crate::main_loop::run_unseen(stack, cx, Tick::DT, stepper),
                false => {
                    let pass = crate::main_loop::run_frame(stack, cx, Tick::DT, stepper, None);
                    assert!(pass.is_none());
                }
            }
        };
        let play = |host: &mut Peer, joiner: &mut Peer, time| {
            driven_by(host, joiner, time, &mut |_, _| {}, &frame);
        };
        // What they were behind by as they met is made up.
        play(&mut host, &mut joiner, Duration::from_millis(500));
        let before = [&mut host, &mut joiner].map(|peer| (peer.next, peer.net().waits));
        play(&mut host, &mut joiner, Duration::from_secs(1));
        for (peer, (next, waits)) in [&mut host, &mut joiner].into_iter().zip(before) {
            assert_eq!(
                peer.net().waits,
                waits,
                "waited, with {minimized} minimized"
            );
            let ran = peer.next - next;
            // The one ahead runs a little slower.
            assert!((60..=64).contains(&ran), "{ran} ticks in a second");
        }
    }
}

#[test]
fn a_minimized_lockstep_peer_ticks_on() {
    a_minimized_peer_ticks_on(false);
}

#[test]
fn a_minimized_rollback_peer_ticks_on() {
    a_minimized_peer_ticks_on(true);
}

/// A peer counts each stall its ticks make waiting for the other's inputs.
///
/// A stall runs from the first tick that waited to the next that ran. Here the joiner's frames stop
/// for 300 ms, and at least until the host waits. The host's stall time is then at least how long
/// it was waiting as the joiner resumed, and at most the time from the stop to that stall's end.
#[test]
fn a_peer_counts_its_stalls_and_their_time() {
    let _real_time = crate::testing::real_time();
    let game = Game {
        clock: Some(Clock::default()),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    real_time(
        &mut host,
        &mut joiner,
        Duration::from_millis(200),
        |_, _| true,
    );
    let counted = |peer: &mut Peer| (peer.net().stalls.count, peer.net().stalls.total);
    let stopped = Instant::now();
    let before = counted(&mut host);
    // A stall already under way counts from its start.
    let from = host.net().stalls.since.unwrap_or(stopped);
    // The host first runs the ticks the joiner's inputs cover, a tick a turn. Where a sleep of a
    // millisecond takes 15 or so, as on Windows, those turns take 100 ms or so.
    while stopped.elapsed() < Duration::from_millis(300) || host.net().stalls.since.is_none() {
        assert!(
            stopped.elapsed() < PATIENCE,
            "the host never waited for the joiner's inputs"
        );
        host.wait();
        if !host.stack.net_waits(host.next) {
            assert!(host.stack.tick(&mut host.cx, Tick { number: host.next }));
            host.next += 1;
        }
        thread::sleep(Duration::from_millis(1));
    }
    let (waiting, waits) = (
        host.net().stalls.since.expect("waiting"),
        counted(&mut host).0,
    );
    let resumed = Instant::now();
    real_time(&mut host, &mut joiner, Duration::ZERO, |host, _| {
        host.net().stalls.count > waits
    });
    let ended = Instant::now();
    let after = counted(&mut host);
    let stalled = after.1 - before.1;
    assert!(
        (resumed - waiting..=ended - from).contains(&stalled),
        "{stalled:?} in {} stalls: waiting {:?} as the joiner resumed, {:?} from the stop to the end",
        after.0 - before.0,
        resumed - waiting,
        ended - from
    );
}

/// A delay or window falls to the most the link needed in the last [`FALLS`].
///
/// It doesn't fall to what the link needs at a lull. Here the one-way time is 11 ticks, then 8 for
/// 2 s, then 5. The 8 counts until it is 2 s old. A higher need raises the delay or window at
/// once, to [`MARGIN`] deviations past the way.
#[test]
fn a_delay_falls_to_the_most_the_link_needed_in_the_last_two_seconds() {
    let _real_time = crate::testing::real_time();
    for rollback in [false, true] {
        let game = Game {
            rollback,
            ..Game::default()
        };
        let mut host = Peer::host(Context::seeded(1), game, 1);
        let mut joiner = Peer::joiner(&mut host);
        join(&mut host, &mut joiner);
        // The host's link still waits for its line when `join` returns.
        let net = joiner.net();
        // Sets the one-way time to `ticks`, deviating by `deviation` ticks, and follows it at `at`.
        let follow_deviating = |net: &mut Lockstep, ticks: u64, deviation: u64, at: Instant| {
            let tick = Tick::DT.as_secs_f64();
            net.link.as_mut().expect("joined").trip = Trip {
                mean: Some(2.0 * ticks as f64 * tick),
                deviation: deviation as f64 * tick,
            };
            net.follow_link(at);
            if rollback { net.window } else { net.delay }
        };
        let follow =
            |net: &mut Lockstep, ticks: u64, at: Instant| follow_deviating(net, ticks, 0, at);
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // A delay is a tick more than the way's, and a window two more, 8 at least.
        let [most, then, least] = if rollback { [13, 10, 8] } else { [12, 9, 6] };
        assert_eq!(follow(net, 11, at(0)), most);
        for ms in (100..=2000).step_by(100) {
            assert_eq!(follow(net, 8, at(ms)), most, "at {ms} ms");
        }
        let mut has = Vec::new();
        for ms in (2010..=4000).step_by(10) {
            has.push(follow(net, 5, at(ms)));
        }
        assert!(has.ends_with(&[then; 190]), "{has:?}");
        has.clear();
        for ms in (4010..=4200).step_by(10) {
            has.push(follow(net, 5, at(ms)));
        }
        assert!(has.ends_with(&[least; 10]), "{has:?}");
        assert_eq!(follow(net, 11, at(4210)), most);
        // One way plus two deviations: 8 ticks and 2 of 2 ticks make 12. That gives a delay of 13
        // and a window of 14. Four deviations would make 16, the most.
        let margin = if rollback { 14 } else { 13 };
        assert_eq!(follow_deviating(net, 8, 2, at(4220)), margin);
    }
}

/// Holds each packet 20 ms, and up to 10 more, and loses a fifth.
pub(super) const SLOW: Conditions = Conditions {
    latency: Duration::from_millis(20),
    jitter: Duration::from_millis(10),
    loss: 0.2,
};

/// Rollback peers over a slow link apply each command once and hash alike.
///
/// They run ahead on predicted-empty inputs and roll back to the first tick whose inputs held
/// something. Commands apply once though late, lost and out of order. Worlds hash alike at each
/// tick run on both peers' inputs.
#[test]
fn rollback_peers_over_a_slow_link_apply_each_command_once_and_hash_alike() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let game = Game {
        rollback: true,
        link: Some(SLOW),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    timed(&mut host, &mut joiner);
    // The host's player gives a command at each turn, and the joiner's at every third, like keys
    // change.
    let mut queued = [0; 2];
    for turn in 0..300 {
        host.stack_commands(Command::Add {
            player: 0,
            points: 1,
        });
        queued[0] += 1;
        if turn % 3 == 0 {
            joiner.stack_commands(Command::Add {
                player: 1,
                points: 10,
            });
            queued[1] += 10;
        }
        host.turn();
        joiner.turn();
        pause(&mut host);
    }
    // Past the ticks the last commands went out for.
    let at = host.next.max(joiner.next) + ROLLBACK_DELAY + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(host.score(), queued);
    assert_eq!(joiner.score(), queued);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let rolled = |peer: &mut Peer| peer.net().rolled;
    let ([rollbacks, again, most], [theirs, ..]) = (rolled(&mut host), rolled(&mut joiner));
    assert!(rollbacks > 0 && theirs > 0, "{rollbacks} {theirs}");
    assert!(
        again >= rollbacks && most <= MOST_PREDICTED,
        "{again} {most}"
    );
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command", "net.lost"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// Rollback peers over a slow link each feel their own player's rumbles alone, and each once,
/// though the ticks that queued them ran again.
#[test]
fn rollback_peers_feel_each_rumble_of_their_own_once() {
    let _real_time = crate::testing::real_time();
    let game = Game {
        rollback: true,
        link: Some(SLOW),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    timed(&mut host, &mut joiner);
    for peer in [&mut host, &mut joiner] {
        crate::rumble::tests::use_pad(&mut peer.cx, 0);
    }
    // Each peer's commands reach the other late, so both run those ticks again.
    for turn in 0..300 {
        if turn % 10 == 0 {
            host.stack_commands(Command::Add {
                player: 0,
                points: 1,
            });
        }
        if turn % 15 == 0 {
            joiner.stack_commands(Command::Add {
                player: 1,
                points: 1,
            });
        }
        host.turn();
        joiner.turn();
        pause(&mut host);
    }
    let at = host.next.max(joiner.next) + ROLLBACK_DELAY + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(host.score(), [30, 20]);
    let rolled = |peer: &mut Peer| peer.net().rolled[0];
    let (hosts, joiners) = (rolled(&mut host), rolled(&mut joiner));
    assert!(hosts > 0 && joiners > 0, "{hosts} {joiners}");
    let felt = [&host, &joiner].map(|peer| peer.cx.player.rumbles.count());
    assert_eq!(felt, [30, 20]);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
}

/// Rollback peers over a slow link take each of a joiner's UI presses once, at one tick.
///
/// The host runs ahead on the joiner's inputs predicted empty, then rolls back to the tick that
/// took the press.
#[test]
fn rollback_peers_take_each_ui_press_once() {
    use crate::player_input::PlayerInput;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let game = Game {
        rollback: true,
        link: Some(SLOW),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    timed(&mut host, &mut joiner);
    for _ in 0..5 {
        joiner.cx.player.queued.push(PlayerInput::Pressed {
            player: 1,
            ui: "menu".to_owned(),
            node: "play".to_owned(),
        });
        // Each press goes out with a tick's inputs of its own.
        until(&mut host, &mut joiner, |_, joiner| {
            joiner.cx.player.queued.is_empty()
        });
    }
    let at = host.next.max(joiner.next) + ROLLBACK_DELAY + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(host.score(), [0, 5_000]);
    assert_eq!(joiner.score(), [0, 5_000]);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let [rollbacks, ..] = host.net().rolled;
    assert!(rollbacks > 0, "the host rolled back");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command", "net.lost"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// Rollback peers over a slow link hold a joiner's action alike, from the tick it moved to the
/// tick it let go, after rolling back to each.
#[test]
fn rollback_peers_hold_a_joiner_s_action_alike() {
    use crate::player_input::PlayerInput;
    use gg_core::math::Vec2;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let game = Game {
        rollback: true,
        link: Some(SLOW),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    timed(&mut host, &mut joiner);
    for x in [1.0, 0.0] {
        joiner.cx.player.queued.push(PlayerInput::Action {
            player: 1,
            action: "Walk".into(),
            value: Vec2::new(x, 0.0),
        });
        until(&mut host, &mut joiner, |_, joiner| {
            joiner.cx.player.queued.is_empty()
        });
        let at = joiner.next + 6;
        meet(&mut host, &mut joiner, at);
    }
    let at = host.next.max(joiner.next) + ROLLBACK_DELAY + 1;
    settle(&mut host, &mut joiner, at);
    let walked = host.score()[1];
    assert!(walked >= 6, "walked {walked} ticks");
    assert_eq!(joiner.score(), host.score());
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let [rollbacks, ..] = host.net().rolled;
    assert!(rollbacks > 0, "the host rolled back");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command", "net.lost"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// Spawns a `Rewind` keeping its ticks, and a mover. Each tick plays the world back while `Rewind`
/// is held, else moves the mover a unit along x.
pub(super) struct Rewinding(pub(super) u16);

impl Layer for Rewinding {
    fn attach(&mut self, cx: &mut Context) {
        let seconds = f32::from(self.0) * Tick::SECONDS;
        let rewind = crate::Rewind {
            seconds,
            ..crate::Rewind::default()
        };
        cx.world_mut().spawn((rewind,));
        cx.world_mut().spawn((crate::Transform::IDENTITY,));
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::each(|world, _| {
            if crate::step_rewind(world) {
                return;
            }
            for transform in world.query_mut::<&mut crate::Transform>() {
                transform.translation.x += 1.0;
            }
        }))
    }
}

/// Peers running [`Rewinding`], keeping `ticks`, the host a lockstep one unless `rollback`.
fn rewinding(rollback: bool, ticks: u16) -> (Peer, Peer) {
    let peer = |net: &Net, seed: u64| {
        let mut stack = Stack::default();
        stack.push_layer(Rewinding(ticks));
        let link = rollback.then_some(SLOW);
        Peer::of(stack, net, Context::seeded(seed), rollback, link)
    };
    let mut host = peer(&Net::Host(Listen::at("127.0.0.1:0")), 1);
    for _ in 0..20 {
        host.turn();
    }
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = peer(&Net::Join(Endpoint::Address(address)), 2);
    join(&mut host, &mut joiner);
    (host, joiner)
}

/// Where the mover is.
fn moved(peer: &Peer) -> f64 {
    let mut transforms = peer.cx.world().query::<&crate::Transform>();
    transforms.next().expect("a mover").translation.x
}

/// A host that kept ticks before its joiner came drops them as it renews its world for the joiner,
/// which keeps none either: they keep alike after, and hash alike.
#[test]
fn a_lockstep_host_and_its_joiner_keep_alike_what_they_rewind() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (mut host, mut joiner) = rewinding(false, 640);
    let from = host.next.max(joiner.next);
    for at in from + 1..from + 10 {
        meet(&mut host, &mut joiner, at);
        let (ours, theirs) = (host.cx.world(), joiner.cx.world());
        let parted = ours.difference(theirs);
        assert!(ours.hash() == theirs.hash(), "tick {at}: {parted:?}");
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
}

/// A lockstep peer's full ring reuses its memory: the copies it keeps to compare hashes share none
/// of the ring, so no tick copies the world afresh.
#[test]
fn a_lockstep_peer_s_full_ring_reuses_its_memory() {
    let _real_time = crate::testing::real_time();
    let (mut host, mut joiner) = rewinding(false, 6);
    let from = host.next.max(joiner.next) + 6;
    for at in from..from + 20 {
        meet(&mut host, &mut joiner, at);
        for peer in [&host, &joiner] {
            assert_eq!(crate::rewind::shared(peer.cx.world()), 0, "tick {at}");
        }
    }
}

/// A lockstep peer's spares share none of the rewind ring, so they keep none of its replaced copies
/// alive.
///
/// A predicted tick's start goes among the spares as the tick settles or ends, and as a restore
/// replaces it. Desync reuses a spare at once only while the peers haven't parted and it keeps
/// fewer than [`MOST_WORLDS`](super::desync::MOST_WORLDS) copies.
#[test]
fn a_lockstep_peer_s_spares_share_none_of_the_ring() {
    use super::desync::MOST_WORLDS;
    let _real_time = crate::testing::real_time();
    let (mut host, mut joiner) = rewinding(false, 6);
    let at = host.next.max(joiner.next) + 8;
    meet(&mut host, &mut joiner, at);
    let world = host.cx.world().clone();
    assert!(
        crate::rewind::shared(&world) > 0,
        "the copy shares the ring"
    );
    let shared = |net: &Lockstep| {
        let spares = net.spares.iter();
        spares
            .map(|spare| crate::rewind::shared(&spare.world))
            .sum::<usize>()
    };
    let net = host.net();
    // Parted: a settled tick's start stays a spare.
    net.parted = true;
    net.keep(at - 1, &world);
    assert_eq!(net.settle(at, &world), None);
    assert!(net.predicted.is_empty(), "settled");
    assert_eq!(shared(net), 0, "settled while parted");
    // Keeping the most copies to compare: an ended tick's start stays a spare.
    net.parted = false;
    for tick in (at + 1000..).take(MOST_WORLDS) {
        net.finish(tick, &world, 0);
    }
    assert_eq!(net.worlds.len(), MOST_WORLDS);
    net.keep(at, &world);
    net.end_tick(at, &world);
    assert_eq!(shared(net), 0, "ended keeping the most");
    // A restore puts every start among the spares.
    net.keep(at + 1, &world);
    net.send_world(b"", (0, 0, 0, 0), at + 1);
    assert_eq!(shared(net), 0, "restored");
}

/// Rollback peers play a joiner's rewind back alike: the host's rollback takes back what it kept,
/// with the world, and reruns the ticks on the joiner's held action.
#[test]
fn rollback_peers_play_a_joiner_s_rewind_back_alike() {
    use crate::player_input::PlayerInput;
    use gg_core::math::Vec2;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (mut host, mut joiner) = rewinding(true, 640);
    let at = host.next.max(joiner.next) + 12;
    settle(&mut host, &mut joiner, at);
    for x in [1.0, 0.0] {
        joiner.cx.player.queued.push(PlayerInput::Action {
            player: 1,
            action: "Rewind".into(),
            value: Vec2::new(x, 0.0),
        });
        // No time passes, so the host runs the tick that takes this before it comes.
        for _ in 0..=ROLLBACK_DELAY {
            host.turn();
            joiner.turn();
        }
        let at = joiner.next + 6;
        settle(&mut host, &mut joiner, at);
    }
    let at = host.next.max(joiner.next) + ROLLBACK_DELAY + 1;
    settle(&mut host, &mut joiner, at);
    // A tick forward moves the mover a unit, and a tick played back takes a unit off.
    assert!(moved(&host) < at as f64 - 6.0, "played back");
    assert_eq!(moved(&joiner), moved(&host));
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    // Settled, no tick is predicted, and the copies kept to compare share none of the ring.
    for peer in [&host, &joiner] {
        assert_eq!(crate::rewind::shared(peer.cx.world()), 0, "settled");
    }
    let [rollbacks, ..] = host.net().rolled;
    assert!(rollbacks > 0, "the host rolled back");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command", "net.lost"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// [`Aimer`]'s command: a player's look. Its type takes back only a unit turn.
#[derive(Reflect)]
struct Aim {
    player: u8,
    turn: gg_core::math::Quat,
}

/// Queues aims from its frames, as a game's layer does, and scores its player a point for each.
struct Aimer(crate::Queue<Aim>);

impl Layer for Aimer {
    fn attach(&mut self, cx: &mut Context) {
        cx.world_mut().spawn(Score { points: [0; 2] });
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(applying(self.0.queued(), |world, _, aims| {
            for Aim { player, turn } in aims.drain() {
                assert!(turn.is_normalized());
                for score in world.query_mut::<&mut Score>() {
                    score.points[usize::from(player)] += 1;
                }
            }
        }))
    }
}

/// A rollback keeps what a layer queued for the next tick, except a command that its own type
/// refuses, such as a look that isn't a unit turn. The tick would refuse that one too.
#[test]
fn a_rollback_drops_a_queued_command_that_its_type_refuses() {
    use gg_core::math::Quat;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let queues = [crate::Queue::new(), crate::Queue::new()];
    let peer = |net: &Net, player: usize| {
        let mut stack = Stack::default();
        stack.push_layer(Aimer(queues[player].clone()));
        let cx = Context::seeded(player as u64 + 1);
        Peer::of(stack, net, cx, true, Some(SLOW))
    };
    let mut host = peer(&Net::Host(Listen::at("127.0.0.1:0")), 0);
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = peer(&Net::Join(Endpoint::Address(address)), 1);
    join(&mut host, &mut joiner);
    let at = host.next.max(joiner.next) + 12;
    settle(&mut host, &mut joiner, at);
    // No time passes, so the host runs the tick that takes the joiner's aim before it comes.
    let aim = |player: u8, turn: Quat| queues[usize::from(player)].push(Aim { player, turn });
    aim(1, Quat::IDENTITY);
    for _ in 0..=ROLLBACK_DELAY {
        host.turn();
        joiner.turn();
    }
    let [before, ..] = host.net().rolled;
    // A frame without a tick leaves both in the host's queue.
    aim(0, Quat::from_xyzw(0.0, 0.0, 0.0, 2.0));
    aim(0, Quat::IDENTITY);
    let (now, next) = (Instant::now(), host.next);
    (host.stack).run_ticks(&mut host.cx, next, 0, false, None, now, 1.0);
    let start = Instant::now();
    while host.net().rolled[0] == before {
        assert!(start.elapsed() < PATIENCE, "the host never rolled back");
        host.wait();
        joiner.wait();
        pause(&mut host);
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.iter().any(|code| code == "net.bad_command"));
    let at = host.next.max(joiner.next) + ROLLBACK_DELAY + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!((host.score(), joiner.score()), ([1, 1], [1, 1]));
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
}

/// [`Editor`]'s commands, which edit.
#[derive(Default)]
struct Edits(Vec<Command>);

impl Commands for Edits {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn value(&self, i: usize) -> Value {
        self.0[i].to_value()
    }

    fn push(&mut self, value: &Value) -> Result<()> {
        self.0.push(Command::from_value(value)?);
        Ok(())
    }

    fn edits(&self) -> bool {
        true
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// Adds its commands' points to the score it attaches, and counts them as applied.
///
/// It counts like an edit log does, so a rerun tick would count them again.
struct Editor {
    applied: Arc<AtomicU32>,
}

impl Layer for Editor {
    fn attach(&mut self, cx: &mut Context) {
        cx.world_mut().spawn(Score { points: [0; 2] });
    }

    fn ticks(&mut self) -> Option<Ticks> {
        let applied = Arc::clone(&self.applied);
        Some(applying(Edits::default(), move |world, _, queued| {
            for Command::Add { player, points } in queued.0.drain(..) {
                for score in world.query_mut::<&mut Score>() {
                    score.points[usize::from(player)] += points;
                }
                applied.fetch_add(1, Ordering::Relaxed);
            }
        }))
    }
}

/// In a rollback session, a tick applying an editing queue's command runs only once it has both
/// peers' inputs.
///
/// The peer whose command it is waits, and the other rolls back to the tick. So each command
/// applies once per peer, like a layer that counts what it did needs.
#[test]
fn rollback_peers_apply_each_edit_once() {
    let _real_time = crate::testing::real_time();
    let peer = |net: &Net, cx: Context| {
        let applied = Arc::new(AtomicU32::new(0));
        let mut stack = Stack::default();
        stack.push_layer(Editor {
            applied: Arc::clone(&applied),
        });
        (Peer::of(stack, net, cx, true, Some(SLOW)), applied)
    };
    let (mut host, by_host) = peer(
        &Net::Host(crate::args::Listen::at("127.0.0.1:0")),
        Context::seeded(1),
    );
    host.turn();
    let address = host.net().listening.expect("listening").to_string();
    let (mut joiner, by_joiner) = peer(
        &Net::Join(crate::args::Endpoint::Address(address)),
        Context::seeded(2),
    );
    join(&mut host, &mut joiner);
    let edit = |peer: &mut Peer, player: u8| {
        let queue = peer
            .stack
            .commands_of(0)
            .expect("the editor queues commands");
        let command = Command::Add { player, points: 1 };
        queue.push(&command.to_value()).expect("queued");
    };
    let mut queued = [0; 2];
    for turn in 0..200 {
        if turn % 7 == 0 {
            edit(&mut host, 0);
            queued[0] += 1;
        }
        if turn % 5 == 0 {
            edit(&mut joiner, 1);
            queued[1] += 1;
        }
        host.turn();
        joiner.turn();
        pause(&mut host);
    }
    let at = host.next.max(joiner.next) + ROLLBACK_DELAY + 1;
    settle(&mut host, &mut joiner, at);
    let all = queued[0] + queued[1];
    let applied = |by: &AtomicU32| by.load(Ordering::Relaxed);
    assert_eq!((applied(&by_host), applied(&by_joiner)), (all, all));
    assert_eq!(host.score(), queued);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
}

/// [`Stager`]'s command: asks for the scene at this path from the asset root.
#[derive(Reflect)]
struct Stage(String);

/// Loads `scenes/menu.ron` on attach. Each tick asks for the scenes its commands name.
struct Stager;

impl Layer for Stager {
    fn attach(&mut self, cx: &mut Context) {
        let root = cx.project.root.clone().expect("a root");
        cx.load_scene_file(root.join("scenes/menu.ron"))
            .expect("loaded");
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(applying(Vec::new(), |world, _, stages| {
            for Stage(scene) in stages.drain(..) {
                world.change_scene(&scene);
            }
        }))
    }
}

/// Lockstep peers (rolling back if `rollback`) change scenes in step, without a desync.
///
/// Each goes to a scene the other's command asked for, at the same tick. Both load the texture the
/// scene names, and hash alike.
fn peers_change_scenes_in_step(rollback: bool) {
    use std::fs;

    use crate::dirs::tests::Scratch;

    let logged = crate::testing::logged();
    let dir = Scratch::new(&format!("net-scene-change-{rollback}"));
    let root = dir.0.clone();
    fs::create_dir_all(root.join("scenes")).expect("a directory");
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    fs::write(root.join("moss.png"), png).expect("a PNG");
    let sprite = |id: u64, texture: &str| {
        format!(
            "        \"{id:016x}\": (\n            Sprite: (\n                texture: \
                 {texture},\n            ),\n        ),\n"
        )
    };
    let scene = |entities: &str| format!("(\n    entities: {{\n{entities}    }},\n)\n");
    let menu = scene(&sprite(1, "None"));
    let level = scene(&(sprite(2, "Some(\"moss.png\")") + &sprite(3, "None")));
    fs::write(root.join("scenes/menu.ron"), menu).expect("the menu");
    fs::write(root.join("scenes/level.ron"), level).expect("the level");
    let link = rollback.then_some(SLOW);
    let peer = |net: &Net, seed: u64| {
        let mut stack = Stack::default();
        stack.push_layer(Stager);
        Peer::of(
            stack,
            net,
            Context::seeded(seed).root(&root),
            rollback,
            link,
        )
    };
    let mut host = peer(&Net::Host(crate::args::Listen::at("127.0.0.1:0")), 1);
    host.turn();
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = peer(&Net::Join(crate::args::Endpoint::Address(address)), 2);
    join(&mut host, &mut joiner);
    let stage = |peer: &mut Peer, scene: &str| {
        let queue = peer
            .stack
            .commands_of(0)
            .expect("the stager queues commands");
        let command = Stage(scene.to_owned()).to_value();
        queue.push(&command).expect("queued");
    };
    let ids = |peer: &Peer| {
        let world = peer.cx.world();
        let mut ids: Vec<u64> = (world.query::<crate::Entity>())
            .map(|entity| world.id(entity).expect("alive").get())
            .collect();
        ids.sort_unstable();
        ids
    };
    for (by_joiner, scene, entities) in [
        (true, "scenes/level.ron", vec![2, 3]),
        (false, "scenes/menu.ron", vec![1]),
        (false, "scenes/level.ron", vec![2, 3]),
    ] {
        stage(if by_joiner { &mut joiner } else { &mut host }, scene);
        for _ in 0..20 {
            host.turn();
            joiner.turn();
            pause(&mut host);
        }
        let at = sent(&mut host, &mut joiner) + 1;
        settle(&mut host, &mut joiner, at);
        assert_eq!((ids(&host), ids(&joiner)), (entities.clone(), entities));
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    }
    for peer in [&host, &joiner] {
        assert!(peer.cx.world().assets().texture("moss.png").is_some());
    }
    // Each peer takes the last change as final as later ticks run. A rollback peer may have taken
    // it as predicted.
    let at = host.next.max(joiner.next) + 2;
    settle(&mut host, &mut joiner, at);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let replaced = (codes.iter())
        .filter(|code| *code == "scene.replaced")
        .count();
    assert_eq!(replaced, 6, "three on each peer: {codes:?}");
    let parted = [
        "net.desync",
        "net.bad_command",
        "net.lost",
        "asset.stand_in",
    ];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// Whether [`Vetoer`] vetoes scene changes.
///
/// It is a resource, so rollback takes it back with the world.
#[derive(Clone)]
struct Vetoed;

/// [`Vetoer`]'s command.
#[derive(Reflect)]
enum Stagehand {
    /// Vetoes every scene change from then on.
    Veto,
    /// Asks for the scene at this path from the asset root, unless vetoed.
    Go(String),
}

/// Loads `scenes/menu.ron` on attach and applies its commands each tick.
struct Vetoer;

impl Layer for Vetoer {
    fn attach(&mut self, cx: &mut Context) {
        let root = cx.project.root.clone().expect("a root");
        cx.load_scene_file(root.join("scenes/menu.ron"))
            .expect("loaded");
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(applying(Vec::new(), |world, _, commands| {
            for command in commands.drain(..) {
                match command {
                    Stagehand::Veto => {
                        world.insert_resource(Vetoed);
                    }
                    Stagehand::Go(scene) if world.resource::<Vetoed>().is_none() => {
                        world.change_scene(&scene);
                    }
                    Stagehand::Go(_) => {}
                }
            }
        }))
    }
}

/// A scene change that rollback takes back leaves nothing of it.
///
/// A rollback peer changed the scene at a tick run on the other's predicted inputs. The other's
/// actual inputs held a veto, so the peer takes the change back on rolling back. The world, its
/// scene file and the logs keep nothing of the change. Both hash alike, and no peer logs
/// `scene.replaced` for it.
#[test]
fn a_scene_change_rollback_takes_back_leaves_nothing_of_it() {
    use std::fs;

    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let dir = Scratch::new("net-scene-change-vetoed");
    let root = dir.0.clone();
    fs::create_dir_all(root.join("scenes")).expect("a directory");
    let scene = |id: u64| {
        format!(
            "(\n    entities: {{\n        \"{id:016x}\": (\n            Sprite: (),\n        \
                 ),\n    }},\n)\n"
        )
    };
    fs::write(root.join("scenes/menu.ron"), scene(1)).expect("the menu");
    fs::write(root.join("scenes/level.ron"), scene(2)).expect("the level");
    // A packet comes due the link's latency after its peer reads it, by the clock the test drives,
    // so a busy machine can't bring the host's veto early.
    let link = Conditions {
        latency: Duration::from_millis(80),
        jitter: Duration::ZERO,
        loss: 0.0,
    };
    let peer = |net: &Net, seed: u64| {
        let mut stack = Stack::default();
        stack.push_layer(Vetoer);
        let cx = Context::seeded(seed).root(&root);
        Peer::of(stack, net, cx, true, Some(link))
    };
    let mut host = peer(&Net::Host(crate::args::Listen::at("127.0.0.1:0")), 1);
    host.turn();
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = peer(&Net::Join(crate::args::Endpoint::Address(address)), 2);
    join(&mut host, &mut joiner);
    // Each then has the other's inputs before `at`, so the tick of the change is in the joiner's
    // window.
    let at = host.next.max(joiner.next) + 1;
    settle(&mut host, &mut joiner, at);
    let queue = |peer: &mut Peer, command: Stagehand| {
        let queue = peer
            .stack
            .commands_of(0)
            .expect("the vetoer queues commands");
        queue.push(&command.to_value()).expect("queued");
    };
    // Both for the same tick, the host's first.
    queue(&mut host, Stagehand::Veto);
    queue(&mut joiner, Stagehand::Go("scenes/level.ron".to_owned()));
    // The clock stands still, so the veto can't come before the joiner runs that tick on its
    // prediction.
    let change = at + ROLLBACK_DELAY;
    for _ in at..=change {
        host.turn();
        joiner.turn();
    }
    assert_eq!(
        joiner.next,
        change + 1,
        "the joiner ran the tick of its change"
    );
    let settled = host.next.max(joiner.next) + ROLLBACK_DELAY + 1;
    settle(&mut host, &mut joiner, settled);
    for peer in [&host, &joiner] {
        let world = peer.cx.world();
        assert_eq!(world.scene(), None);
        assert!(world.resource::<Vetoed>().is_some());
        let files: Vec<&str> = (peer.cx.scene.scenes.files.iter())
            .map(|file| file.author.as_str())
            .collect();
        assert_eq!(files, ["scenes/menu.ron"]);
    }
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let [rollbacks, ..] = joiner.net().rolled;
    assert!(rollbacks > 0, "the joiner rolled back");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        codes.iter().any(|code| code == "scene.entered"),
        "the joiner's prediction changed the scene: {codes:?}"
    );
    let parted = ["scene.replaced", "net.desync", "net.lost"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// [`peers_change_scenes_in_step`] in lockstep.
#[test]
fn lockstep_peers_change_scenes_in_step() {
    let _real_time = crate::testing::real_time();
    peers_change_scenes_in_step(false);
}

/// [`peers_change_scenes_in_step`] rolling back over a slow link.
#[test]
fn rollback_peers_change_scenes_in_step() {
    let _real_time = crate::testing::real_time();
    peers_change_scenes_in_step(true);
}

/// A peer of a [`Walker`](crate::cells::tests::Walker) world of cells, in asset root `root`.
///
/// It rolls back over a slow link if `rollback`.
fn walker(net: &Net, root: &std::path::Path, seed: u64, rollback: bool) -> Peer {
    let mut stack = Stack::default();
    stack.push_layer(crate::cells::tests::Walker);
    let cx = Context::seeded(seed).root(root);
    Peer::of(stack, net, cx, rollback, rollback.then_some(SLOW))
}

fn walk(peer: &mut Peer, walk: crate::cells::tests::Walk) {
    let queue = peer
        .stack
        .commands_of(0)
        .expect("the walker queues commands");
    queue.push(&walk.to_value()).expect("queued");
}

/// Lockstep peers (rolling back if `rollback`) stream cells in step.
///
/// They bring in and take out the same cells as each moves the streaming source or an entity in
/// turn. Cell 1 comes back from what it keeps. Worlds hash alike once both have run each tick on
/// both peers' inputs. That holds though rolling back reruns ticks across entries and exits.
fn peers_stream_cells_in_step(rollback: bool) {
    use crate::cells::tests::{Walk, id_of, project, xs};
    use crate::dirs::tests::Scratch;

    let logged = crate::testing::logged();
    let dir = Scratch::new(&format!("net-cells-{rollback}"));
    let root = project(&dir.0);
    let mut host = walker(
        &Net::Host(crate::args::Listen::at("127.0.0.1:0")),
        &root,
        1,
        rollback,
    );
    host.turn();
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = walker(
        &Net::Join(crate::args::Endpoint::Address(address)),
        &root,
        2,
        rollback,
    );
    join(&mut host, &mut joiner);
    timed(&mut host, &mut joiner);
    for (by_joiner, step, cells) in [
        (true, Walk::StreamingSource(25.0), vec![0, 1, 2, 3]),
        (false, Walk::Crate(12.0), vec![0, 1, 2, 3]),
        (true, Walk::StreamingSource(100.0), vec![]),
        (false, Walk::StreamingSource(5.0), vec![0, 1]),
    ] {
        walk(if by_joiner { &mut joiner } else { &mut host }, step);
        for _ in 0..20 {
            host.turn();
            joiner.turn();
            pause(&mut host);
        }
        let at = sent(&mut host, &mut joiner) + 1;
        settle(&mut host, &mut joiner, at);
        let (ours, theirs) = (host.cx.world(), joiner.cx.world());
        assert_eq!((xs(ours), xs(theirs)), (cells.clone(), cells), "{step:?}");
        assert_eq!(ours.hash(), theirs.hash(), "{step:?}");
    }
    for peer in [&host, &joiner] {
        let world = peer.cx.world();
        let entity = world.entity(id_of(1)).expect("in");
        let at = world.get::<crate::Transform>(entity).expect("placed");
        assert_eq!(at.translation.x, 12.0, "as it was left");
    }
    // A peer rolls back only where the other's command came after it ran that tick. One that was
    // waiting at that tick doesn't, so only one of them must.
    if rollback {
        let rollbacks = [&mut host, &mut joiner].map(|peer| peer.net().rolled[0]);
        assert!(rollbacks.iter().any(|&n| n > 0), "rollbacks {rollbacks:?}");
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command", "net.lost", "cells.refused"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// [`peers_stream_cells_in_step`] in lockstep.
#[test]
fn lockstep_peers_stream_cells_in_step() {
    let _real_time = crate::testing::real_time();
    peers_stream_cells_in_step(false);
}

/// [`peers_stream_cells_in_step`] rolling back over a slow link.
#[test]
fn rollback_peers_stream_cells_in_step() {
    let _real_time = crate::testing::real_time();
    peers_stream_cells_in_step(true);
}

/// A joiner whose cell file differs from its host's names the file and leaves.
///
/// Their worlds part as the cell comes in. The joiner leaves to retry later. It doesn't take the
/// host's world and part again at the next cell.
#[test]
fn a_joiner_whose_cell_file_differs_names_it_and_leaves() {
    use crate::cells::tests::{Walk, project};
    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let dirs = ["net-cell-file-host", "net-cell-file-joiner"].map(Scratch::new);
    let [host_root, joiner_root] = [&dirs[0], &dirs[1]].map(|dir| project(&dir.0));
    let two = joiner_root.join("cells/2_0_0.ron");
    let other = std::fs::read_to_string(&two).expect("a cell");
    std::fs::write(&two, other.replace("25.0", "26.0")).expect("written");
    let mut host = walker(
        &Net::Host(crate::args::Listen::at("127.0.0.1:0")),
        &host_root,
        1,
        false,
    );
    host.turn();
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = walker(
        &Net::Join(crate::args::Endpoint::Address(address)),
        &joiner_root,
        2,
        false,
    );
    join(&mut host, &mut joiner);
    walk(&mut joiner, Walk::StreamingSource(25.0));
    let started = Instant::now();
    let mut seen: Vec<String> = Vec::new();
    while !seen.iter().any(|code| code == "net.cell_file") {
        assert!(started.elapsed() < PATIENCE, "{seen:?}");
        host.turn();
        joiner.turn();
        pause(&mut host);
        seen.extend(logged.codes.try_iter());
    }
    assert!(seen.iter().any(|code| code == "net.desync"), "{seen:?}");
    assert!(seen.iter().any(|code| code == "net.lost"), "{seen:?}");
}

/// A joiner joining after its host's cells came and went takes what those cells keep.
///
/// It starts from the host's world, with what the cells keep. It brings the cells in again alike:
/// cell 1's entity is where the host left it.
#[test]
fn a_joiner_takes_what_its_host_s_cells_keep() {
    use crate::cells::tests::{Walk, id_of, project, xs};
    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let dir = Scratch::new("net-cells-joiner");
    let root = project(&dir.0);
    let mut host = walker(
        &Net::Host(crate::args::Listen::at("127.0.0.1:0")),
        &root,
        1,
        false,
    );
    for step in [
        Walk::StreamingSource(25.0),
        Walk::Crate(12.0),
        Walk::StreamingSource(100.0),
    ] {
        walk(&mut host, step);
        // Past the tick its commands go out for, `DELAY` on, like a lone peer's do.
        for _ in 0..=DELAY {
            host.turn();
        }
    }
    let kept = |peer: &Peer| {
        let world = peer.cx.world();
        world.resource::<crate::cells::CellState>().cloned()
    };
    let held = kept(&host).expect("the host's cells came in");
    assert_eq!((held.cells_in.len(), held.kept.len()), (0, 1));
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = walker(
        &Net::Join(crate::args::Endpoint::Address(address)),
        &root,
        2,
        false,
    );
    join(&mut host, &mut joiner);
    assert_eq!(kept(&joiner), Some(held), "the host's");
    walk(&mut joiner, Walk::StreamingSource(5.0));
    for _ in 0..20 {
        host.turn();
        joiner.turn();
        pause(&mut host);
    }
    let at = sent(&mut host, &mut joiner) + 1;
    settle(&mut host, &mut joiner, at);
    for peer in [&host, &joiner] {
        let world = peer.cx.world();
        assert_eq!(xs(world), [0, 1]);
        let entity = world.entity(id_of(1)).expect("in");
        let at = world.get::<crate::Transform>(entity).expect("placed");
        assert_eq!(at.translation.x, 12.0, "where the host left it");
    }
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
}

fn play(host: &mut Peer, joiner: &mut Peer, turns: usize) {
    for _ in 0..turns {
        host.stack_commands(Command::Add {
            player: 0,
            points: 1,
        });
        joiner.stack_commands(Command::Add {
            player: 1,
            points: 10,
        });
        host.turn();
        joiner.turn();
        pause(host);
    }
}

/// The fields of each `net.desync_field` event, by name, as text.
struct Partings(mpsc::Sender<BTreeMap<String, String>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Partings {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Fields(BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }
        }
        let mut fields = Fields(BTreeMap::new());
        event.record(&mut fields);
        if fields
            .0
            .get("code")
            .is_some_and(|code| code == "net.desync_field")
        {
            let _ = self.0.send(fields.0);
        }
    }
}

/// Peers give the Network overlay its numbers.
///
/// A host and its joiner say their roles, delays and links. They have sent and taken bytes once
/// they've played.
#[cfg(feature = "dev")]
#[test]
fn peers_give_the_network_overlay_their_roles_delays_and_traffic() {
    use super::{NetRole, NetStats};

    let _real_time = crate::testing::real_time();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    assert_eq!(
        host.stack.net_stats().map(|net| net.role),
        Some(NetRole::Host)
    );
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 20);
    let (ours, theirs): (NetStats, NetStats) = [&mut host, &mut joiner]
        .map(|peer| peer.stack.net_stats().expect("a session"))
        .into();
    assert_eq!((ours.role, theirs.role), (NetRole::Host, NetRole::Joiner));
    assert_eq!((ours.links, theirs.links), (1, 1));
    assert_eq!(ours.delay, Some(host.net().delay));
    assert_eq!(ours.window, 0);
    for net in [ours, theirs] {
        assert!(net.bytes.iter().all(|&bytes| bytes > 0), "{net:?}");
    }
    let alone = Stack::default();
    assert_eq!(alone.net_stats(), None);
}

/// Two peers run each tick on both players' inputs.
///
/// - A joiner joins within [`DELAY`] ticks of the host's start (it has sent no inputs before), and
///   starts from the host's world.
/// - Each tick runs on both players' commands on both peers, and the peers hash alike.
/// - Worlds that part are named at their tick once by each peer, and made the same again once. The
///   joiner names the field they parted at, with both values.
#[test]
fn two_peers_run_each_tick_on_both_players_inputs() {
    let _real_time = crate::testing::real_time();
    let (partings, parted) = mpsc::channel();
    let logged = crate::testing::logged_with(Partings(partings));
    // In real time, as players' peers are.
    let game = Game {
        clock: Some(Clock::default()),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 50);
    let at = sent(&mut host, &mut joiner) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.score(), joiner.score());
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let [ours, theirs] = host.score();
    assert!(ours > 0 && theirs > 0, "{ours} {theirs}");

    // The host's world changed behind the session's back between ticks. The first tick after the
    // change parts the worlds by player 1's points. Every hash before it has been compared, so the
    // joiner has room to keep its world of that tick.
    play(&mut host, &mut joiner, 10);
    let at = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, at);
    let start = Instant::now();
    while !(host.net().hashes[0].is_empty() && joiner.net().hashes[0].is_empty()) {
        assert!(start.elapsed() < PATIENCE, "the hashes never came");
        host.wait();
        joiner.wait();
        pause(&mut host);
    }
    #[cfg(feature = "dev")]
    let before = [&host, &joiner].map(|peer| peer.stack.peer_comparison().expect("a peer"));
    let (edited, points) = (host.next, host.score()[1]);
    let edit = host.set("cheat", 1, 5);
    host.cx.apply_edit(edit).expect("applied");
    // The host runs ahead as far as its joiner's inputs reach. The joiner runs past it as far as
    // the host's inputs reach. So the joiner runs ticks after the parting one before the host's
    // world after it comes, like over a link slower than loopback.
    for _ in 0..DELAY * 2 {
        host.stack_commands(Command::Add {
            player: 0,
            points: 1,
        });
        host.turn();
        pause(&mut host);
    }
    for _ in 0..DELAY * 4 {
        joiner.turn();
        pause(&mut host);
    }
    assert!(joiner.next > edited + 1, "{} {edited}", joiner.next);
    play(&mut host, &mut joiner, 100);
    let start = Instant::now();
    loop {
        let at = host.next.max(joiner.next) + 1;
        meet(&mut host, &mut joiner, at);
        if host.cx.world().hash() == joiner.cx.world().hash() {
            break;
        }
        assert!(
            start.elapsed() < PATIENCE,
            "the peers never came back together"
        );
    }
    assert_eq!(host.score(), joiner.score());
    #[cfg(feature = "dev")]
    {
        let [ours, theirs] =
            [&host, &joiner].map(|peer| peer.stack.peer_comparison().expect("a peer"));
        for (before, after) in before.iter().zip([&ours, &theirs]) {
            assert!(before.connected);
            let agreed = before.matched.expect("matched before the edit");
            assert!(agreed.first <= agreed.last && agreed.last < edited);
            let mismatch = after.mismatch.as_ref().expect("kept through resync");
            assert_eq!(
                (mismatch.epoch, mismatch.first, mismatch.tick),
                (before.epoch, agreed.first, edited)
            );
            assert_ne!(mismatch.host.content, mismatch.joiner.content);
            assert_eq!(mismatch.host.layout, mismatch.joiner.layout);
            assert_ne!(after.epoch, before.epoch);
            assert!(after.matched.is_none_or(|range| range.first > edited));
        }
        let ours = ours.mismatch.expect("host");
        let theirs = theirs.mismatch.expect("joiner");
        assert_eq!((ours.host, ours.joiner), (theirs.host, theirs.joiner));
    }
    let desyncs = logged.codes.try_iter().filter(|code| code == "net.desync");
    assert_eq!(desyncs.count(), 2);
    let partings: Vec<BTreeMap<String, String>> = parted.try_iter().collect();
    let [parting] = &partings[..] else {
        panic!("the joiner alone names it, once: {partings:?}");
    };
    let world = host.cx.world();
    let score = world.query::<(crate::Entity, &Score)>().next();
    let score = world.id(score.expect("a score").0).expect("an ID");
    assert_eq!(parting["tick"], edited.to_string(), "{parting:?}");
    assert_eq!(parting["entity"], score.to_string(), "{parting:?}");
    assert_eq!(parting["field"], "Score.points[1]", "{parting:?}");
    let value = |peer: &str| {
        let value = parting[peer].strip_prefix("UInt(");
        let value = value.and_then(|value| value.strip_suffix(')'));
        value.and_then(|value| value.parse::<i64>().ok())
    };
    let (Some(joiner), Some(host)) = (value("joiner"), value("host")) else {
        panic!("two points: {parting:?}");
    };
    assert_eq!(joiner - host, i64::from(points) - 5, "{parting:?}");
}

/// Hosts and joiners are networked as their layers attach and pick up.
///
/// - Hosts and joiners are networked as their layers attach.
/// - A joiner is networked as its layers pick up from its host's world.
/// - A host restarted from a snapshot (like `gg run` does) is networked too.
///
/// So a game keeps what only a run alone has (a player it plays itself) out of sessions' worlds.
#[test]
fn peers_are_networked_as_their_layers_attach_and_pick_up() {
    let _real_time = crate::testing::real_time();
    let seen = |game: &Game| Rc::clone(&game.networked);
    let game = Game::default();
    let host_saw = seen(&game);
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let address = host.net().listening.expect("listening").to_string();
    let game = Game::default();
    let joiner_saw = seen(&game);
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        Context::seeded(2),
        game,
    );
    join(&mut host, &mut joiner);
    assert_eq!(*host_saw.borrow(), [("attach", true)]);
    assert_eq!(*joiner_saw.borrow(), [("attach", true), ("restored", true)]);

    let of = crate::snapshot::Of {
        world: host.cx.world(),
        scenes: &host.cx.scene.scenes.files,
        cached: &host.cx.scene.scenes.cached,
        open: &host.cx.scene.scenes.open,
        scripts: &[],
        mods: &[],
        seen: None,
        took: false,
        sent: false,
        exposure: None,
    };
    let playing = &crate::snapshot::Run::Playing;
    let text = crate::snapshot::write(&of, playing, "Tested", host.stack.names(), host.next);
    let from = "the host's world".to_owned();
    let snapshot = crate::snapshot::Snapshot::parse(text.expect("written"), from, "Tested");
    let game = Game::default();
    let restarted_saw = seen(&game);
    let mut stack = Stack::default();
    stack.push_layer(game);
    let names = stack.names().to_vec();
    let net = Net::Host(crate::args::Listen::at("127.0.0.1:0"));
    stack.lockstep(Lockstep::start(&net, TESTED, "Tested", BUILD, &names).expect("started"));
    let mut cx = Context::seeded(3);
    cx.world_mut().register::<Score>().expect("described");
    let restored = stack.restore(&mut cx, &snapshot.expect("read"), false);
    restored.expect("restored");
    assert!(cx.networked());
    assert_eq!(*restarted_saw.borrow(), [("restored", true)]);
}

/// A script finds the same assets by the same names on a joiner as on a host that ran alone first:
/// none by the name of a file deleted by a restart of that run, which nothing used, and one by the
/// ID that came after it loaded.
#[cfg(feature = "dev")]
#[test]
fn a_joiner_finds_what_a_host_that_ran_alone_finds() {
    use std::fs;

    let _real_time = crate::testing::real_time();
    let script = "local Spin = gg.declare(\"Spin\", { count = 0 })\n\
         function Spin.tick(entity, dt)\n\
             entity[Spin.count] = entity[Spin.count] + 1\n\
             if entity[Spin.count] % 4 == 0 then\n\
                 for _, name in { \"gone.prefab\", \"00000000000000f0\" } do\n\
                     pcall(function() gg.spawn({ Name = name }, { prefab = name }) end)\n\
                 end\n\
             end\n\
         end\n\
         return Spin\n";
    let [(ours, first), (theirs, joining)] =
        ["host", "joiner"].map(|peer| Game::scripted(&format!("net-ran-alone-{peer}"), script));
    let gone = ours.0.join("gone.prefab");
    for path in [
        &gone,
        &ours.0.join("late.prefab"),
        &theirs.0.join("late.prefab"),
    ] {
        fs::write(path, "(entities: {\"00000000000000a1\": (Transform: ())})").expect("written");
    }
    let alone = |game: Game| {
        let mut stack = Stack::default();
        stack.push_layer(game);
        (stack, Context::seeded(1).root(&ours.0))
    };
    let (mut stack, mut cx) = alone(first);
    stack.attach(&mut cx).expect("loaded");
    cx.add_prefab("gone.prefab", &gone).expect("added");
    let of = crate::snapshot::Of {
        world: cx.world(),
        scenes: &[],
        cached: &[],
        open: &cx.scene.scenes.open,
        scripts: &[],
        mods: &[],
        seen: None,
        took: false,
        sent: false,
        exposure: None,
    };
    let playing = &crate::snapshot::Run::Playing;
    let text = crate::snapshot::write(&of, playing, "Tested", stack.names(), 0).expect("written");
    let snapshot = crate::snapshot::Snapshot::parse(text, "a file".to_owned(), "Tested");
    fs::remove_file(&gone).expect("removed");

    let (mut stack, mut cx) = alone(Game {
        script: Some((
            crate::Scripts::new().expect("Luau starts"),
            ours.0.join("scripts/spin.luau"),
        )),
        ..Game::default()
    });
    cx.world_mut().register::<Score>().expect("described");
    let restored = stack.restore(&mut cx, &snapshot.expect("read"), true);
    restored.expect("restored");
    let late = ours.0.join("late.prefab");
    cx.add_prefab("late.prefab", &late).expect("added");
    let id = "00000000000000f0";
    let meta = gg_api::asset::Meta::new(id.parse().expect("an ID"));
    fs::write(late.with_extension("prefab.meta"), meta.text()).expect("its ID file");
    cx.scan_assets(true);
    let mut host = Peer { stack, cx, next: 0 };
    host.turn();
    let net = Net::Host(crate::args::Listen::at("127.0.0.1:0"));
    let names = host.stack.names().to_vec();
    let mut session = Lockstep::start(&net, TESTED, "Tested", BUILD, &names).expect("started");
    session.clock = test_clock();
    host.stack.lockstep(session);
    host.turn();

    let address = host.net().listening.expect("listening").to_string();
    let logged = crate::testing::logged();
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        Context::seeded(2).root(&theirs.0),
        joining,
    );
    join(&mut host, &mut joiner);
    let from = host.next.max(joiner.next);
    for at in from + 1..from + 12 {
        meet(&mut host, &mut joiner, at);
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash(), "at {at}");
    }
    // The host tells the joiner the ID of a prefab that both add from then on.
    let new = "00000000000000f2";
    let meta = gg_api::asset::Meta::new(new.parse().expect("an ID"));
    fs::write(ours.0.join("new.prefab.meta"), meta.text()).expect("its ID file");
    for (peer, dir) in [(&mut host, &ours), (&mut joiner, &theirs)] {
        let path = dir.0.join("new.prefab");
        fs::copy(dir.0.join("late.prefab"), &path).expect("copied");
        peer.cx.scan_assets(false);
        peer.cx.add_prefab("new.prefab", &path).expect("added");
    }
    let from = host.next.max(joiner.next);
    for at in from + 1..from + 12 {
        meet(&mut host, &mut joiner, at);
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash(), "at {at}");
    }
    let found = |peer: &Peer| {
        let assets = peer.cx.world().assets();
        ["gone.prefab", id, new].map(|name| assets.prefab(name).is_some())
    };
    assert_eq!([found(&host), found(&joiner)], [[false, true, true]; 2]);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = |code: &String| code.starts_with("net.desync") || code == "asset.stand_in";
    assert!(!codes.iter().any(parted), "{codes:?}");
}

/// A joiner its host refuses (another app) closes its connection and retries only after
/// [`REFUSED`].
///
/// So the host refuses it once.
#[test]
fn a_refused_joiner_waits_before_trying_again() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let address = host.net().listening.expect("listening").to_string();
    let join = Net::Join(crate::args::Endpoint::Address(address));
    let mut other = Lockstep::start(&join, TESTED, "Other", BUILD, &["Game"]).expect("started");
    let refusals = || {
        let codes = logged.codes.try_iter();
        codes.filter(|code| code == "net.refused").count()
    };
    let refused = until_refused_and_after(|| {
        host.turn();
        let hosting = refusals();
        assert!(matches!(other.turn(0), Turn::None));
        [hosting, refusals()]
    });
    assert_eq!(refused, [1, 1]);
    assert!(other.link.is_none() && host.net().link.is_none());
}

/// A joiner given another code than its host's is refused in its handshake.
///
/// Both the host and the joiner itself refuse it. The refused joiner retries only after
/// [`REFUSED`], and never takes the joiner's place. A joiner given the host's code then joins.
#[test]
fn a_joiner_given_another_code_is_refused() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let address = host.net().listening.expect("listening").to_string();
    // Of the host's app and layers, so only its code differs.
    let layers = host.net().layers.clone();
    let layers: Vec<&str> = layers.split(' ').collect();
    let code = Given::Code("0000-0000-0000-0000-0000".parse().expect("a code"));
    let net = Net::Join(crate::args::Endpoint::Address(address));
    let mut other = Lockstep::start(&net, code, "Tested", BUILD, &layers).expect("started");
    let refusals = || {
        let codes = logged.codes.try_iter();
        codes.filter(|code| code == "net.refused").count()
    };
    let refused = until_refused_and_after(|| {
        host.turn();
        let hosting = refusals();
        assert!(matches!(other.turn(0), Turn::None));
        assert!(other.link.is_none() && host.net().link.is_none());
        [hosting, refusals()]
    });
    assert_eq!(refused, [1, 1]);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
}

/// Turns a refused joiner or client and its host or server until each side has logged a refusal,
/// then a fifth of a second more. Returns how many each logged.
///
/// `turn` turns each side, and returns how many each logged meanwhile. In that fifth of a second,
/// an end retrying sooner than [`REFUSED`] would be refused again.
pub(super) fn until_refused_and_after(mut turn: impl FnMut() -> [usize; 2]) -> [usize; 2] {
    let start = Instant::now();
    let (mut refused, mut both) = ([0; 2], None);
    while both.is_none_or(|both: Instant| both.elapsed() < Duration::from_millis(200)) {
        let more = turn();
        refused = [refused[0] + more[0], refused[1] + more[1]];
        assert!(start.elapsed() < PATIENCE, "{refused:?} refusals");
        if refused[0] > 0 && refused[1] > 0 {
            both.get_or_insert_with(Instant::now);
        }
        thread::sleep(Duration::from_millis(1));
    }
    refused
}

thread_local! {
    /// Whether this thread's test links ignore the other end's `at`.
    ///
    /// Their packets then stay on the relay, like behind routers that hole punching doesn't get
    /// through.
    pub(super) static UNPUNCHED: Cell<bool> = const { Cell::new(false) };
}

thread_local! {
    /// What this thread's test links' writing threads read for whether frames are held, in place
    /// of `api::frames_held`, if set.
    ///
    /// Other tests' loads and stops would otherwise hold every link's frames.
    pub(super) static HELD: Cell<Option<fn() -> bool>> = const { Cell::new(None) };
}

/// Sets [`HELD`] for this thread's links until dropped.
struct Held;

impl Held {
    fn new(held: fn() -> bool) -> Self {
        HELD.set(Some(held));
        Self
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.set(None);
    }
}

pub(super) struct Unpunched;

impl Unpunched {
    pub(super) fn new() -> Self {
        UNPUNCHED.set(true);
        Self
    }
}

impl Drop for Unpunched {
    fn drop(&mut self) {
        UNPUNCHED.set(false);
    }
}

thread_local! {
    /// How long the hosts and servers this thread starts give a connection's handshake and first
    /// frame, in place of [`HELLO`], if set.
    pub(super) static SHAKE: Cell<Option<Duration>> = const { Cell::new(None) };
}

/// Sets [`SHAKE`] for the hosts and servers this thread starts until dropped.
pub(super) struct Shake;

impl Shake {
    pub(super) fn new(within: Duration) -> Self {
        SHAKE.set(Some(within));
        Self
    }
}

impl Drop for Shake {
    fn drop(&mut self) {
        SHAKE.set(None);
    }
}

thread_local! {
    /// Whether the hangups this thread makes for its links fail, as with no descriptors left.
    pub(super) static HANGUPS_FAIL: Cell<bool> = const { Cell::new(false) };
}

/// Sets [`HANGUPS_FAIL`] for this thread until dropped.
pub(super) struct HangupsFail;

impl HangupsFail {
    pub(super) fn new() -> Self {
        HANGUPS_FAIL.set(true);
        Self
    }
}

impl Drop for HangupsFail {
    fn drop(&mut self) {
        HANGUPS_FAIL.set(false);
    }
}

/// Takes the next connection `listener` accepts, as the end that took it, with the session's code.
///
/// Turns with `turn` until one comes. Returns it once the handshake is done, with what seals
/// writes.
pub(super) fn taken(
    listener: &std::net::TcpListener,
    mut turn: impl FnMut(),
) -> (TcpStream, Sealer) {
    listener.set_nonblocking(true).expect("nonblocking");
    let start = Instant::now();
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => panic!("can't accept: {error}"),
        }
        assert!(start.elapsed() < PATIENCE, "nothing connected");
        turn();
        thread::sleep(Duration::from_millis(1));
    };
    // An accepted stream may take the listener's nonblocking.
    stream.set_nonblocking(false).expect("blocking");
    stream.set_read_timeout(Some(LOST)).expect("a timeout");
    let keys = secure::handshake(&mut stream, secure::End::Takes(&TESTED)).expect("a handshake");
    (stream, Sealer::new(Arc::new(keys)))
}

fn relay() -> (gg_relay::Relay, String) {
    let relay = gg_relay::serve("127.0.0.1:0", gg_relay::Limits::default()).expect("a relay");
    let at = relay.address().to_string();
    (relay, at)
}

/// Both sockets bind, but even the smallest sealed packet exceeds the relay's burst.
pub(super) fn relay_without_packets() -> (gg_relay::Relay, String) {
    let limits = gg_relay::Limits {
        datagram_bytes: gg_relay::Rate {
            per_second: 1,
            burst: 1,
        },
        ..gg_relay::Limits::default()
    };
    let relay = gg_relay::serve("127.0.0.1:0", limits).expect("a relay");
    let at = relay.address().to_string();
    (relay, at)
}

/// A relay at `ip`, at a random port from 16384 to 32767, where no other socket takes the port.
///
/// No OS picks ports below 32768 for sockets bound to port 0, and relays pick from 49152
/// ([`gg_relay::serve`]). At a dynamic port, another test's socket can take the port once it's
/// free. Beside a relay at `[::]`, a socket at the loopback can take what's sent there.
fn below_dynamic(ip: &str) -> gg_relay::Relay {
    (0..32)
        .find_map(|_| {
            let mut bytes = [0; 2];
            secure::random(&mut bytes).expect("random numbers");
            // 0x4000 to 0x7FFF: the low 14 bits pick one.
            let port = 0x4000 | (u16::from_le_bytes(bytes) & 0x3FFF);
            gg_relay::serve(&format!("{ip}:{port}"), gg_relay::Limits::default()).ok()
        })
        .expect("a relay below the dynamic ports")
}

fn relayed(at: &str, game: impl Fn() -> Game) -> (Peer, Peer) {
    let listen = Listen::through(at);
    let mut host = Peer::new(&Net::Host(listen), Context::seeded(1), game());
    assert_eq!(host.net().listening, None);
    let endpoint = Endpoint::Relay(at.into());
    let joiner = Peer::new(&Net::Join(endpoint), Context::seeded(2), game());
    (host, joiner)
}

/// The relay handshake covers the first inputs before either peer has a packet echo.
/// A slow joiner can't raise the delay past its bound or change a rollback peer's delay.
#[test]
fn a_relay_handshake_sizes_the_first_lockstep_inputs() {
    let _real_time = crate::testing::real_time();
    for (rollback, millis, expected) in [
        (false, 10, DELAY),
        (false, 260, 10),
        (false, 1200, MOST_DELAY),
        (true, 260, ROLLBACK_DELAY),
    ] {
        let (relay, at) = relay();
        let (mut host, mut joiner) = relayed(&at, || Game {
            rollback,
            ..Game::default()
        });
        // The host accepts the link one turn before it reads the hello.
        let start = Instant::now();
        while host.net().link.is_none() {
            assert!(start.elapsed() < PATIENCE, "the host never took the link");
            host.wait();
            joiner.wait();
            pause(&mut host);
        }
        let link = host.net().link.as_mut().expect("a link");
        link.relayed.as_mut().expect("relayed").first_trip = Duration::from_millis(millis);
        // Leave the world in flight while the host runs the ticks it has inputs for.
        while host.net().from.is_none() {
            assert!(start.elapsed() < PATIENCE, "the host never sent the world");
            host.wait();
            pause(&mut host);
        }
        assert_eq!(host.net().from, Some(expected));
        for _ in 0..expected {
            assert_eq!(host.net().pace(Tick::DT), Tick::DT);
            host.turn();
        }
        assert_eq!(host.next, expected);
        let owed = if rollback { Tick::DT } else { Duration::ZERO };
        assert_eq!(host.net().pace(Tick::DT), owed);
        until(&mut host, &mut joiner, |_, joiner| !joiner.net().waiting());
        assert_eq!(joiner.net().delay, expected);
        play(&mut host, &mut joiner, 20);
        let tick = sent(&mut host, &mut joiner) + 1;
        settle(&mut host, &mut joiner, tick);
        assert_eq!(host.score(), [20, 200]);
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
        // Losing the joiner releases the extra delay without losing any queued commands.
        host.net().lose("the joiner left");
        for _ in 0..2 * MOST_DELAY {
            host.stack_commands(Command::Add {
                player: 0,
                points: 1,
            });
            host.turn();
        }
        for _ in 0..DELAY {
            host.turn();
        }
        assert_eq!(host.score(), [20 + 2 * MOST_DELAY as u32, 200]);
        assert_eq!(
            host.net().delay,
            if rollback { ROLLBACK_DELAY } else { DELAY }
        );
        relay.stop();
    }
}

/// Waits until `peer`'s relay has forwarded every packet sent it so far.
///
/// The relay reads its packets in order, so it answers one sent now after those. This one asks to
/// bind an end of the pair from another socket, which the relay only asks for a proof. It asks
/// again until it's answered, because the relay drops asks past an end's rate.
fn relay_caught_up(peer: &mut Peer) {
    let link = peer.net().link.as_ref().expect("a link");
    let relayed = link.relayed.expect("relayed");
    let asks = std::net::UdpSocket::bind("127.0.0.1:0").expect("a socket");
    asks.set_read_timeout(Some(Duration::from_millis(250)))
        .expect("a timeout");
    let mut bind = Vec::new();
    gg_relay::bind(&relayed.token, None, &mut bind);
    let start = Instant::now();
    let mut answer = [0; 256];
    let size = loop {
        assert!(start.elapsed() < PATIENCE, "the relay never answered");
        asks.send_to(&bind, relayed.relay).expect("sent");
        if let Ok(size) = asks.recv(&mut answer) {
            break size;
        }
    };
    assert!(gg_relay::proof(&answer[..size]).is_some());
}

/// Plays both until each has logged `net.direct`.
fn until_direct(host: &mut Peer, joiner: &mut Peer, logged: &crate::testing::Logged) {
    let start = Instant::now();
    let mut direct = 0;
    while direct < 2 {
        assert!(start.elapsed() < PATIENCE, "never direct");
        play(host, joiner, 1);
        direct += logged
            .codes
            .try_iter()
            .filter(|code| code == "net.direct")
            .count();
    }
    assert_eq!(direct, 2);
}

/// Move the driven clock through relay probes before counting either transport's packets.
fn until_streaming(host: &mut Peer, joiner: &mut Peer, streaming: bool) {
    let clock = test_clock();
    until(host, joiner, |host, joiner| {
        clock.advance(Duration::from_millis(8));
        [host, joiner].into_iter().all(|peer| {
            let link = peer.net().link.as_ref().expect("still connected");
            link.streaming() == streaming && link.traffic.streamed_sent > 0
        })
    });
}

/// Peers meet through a relay by the code's room and play in step, worlds hashing alike.
///
/// The host registers alone at the relay. The joiner is given the relay's address and the code.
/// Their stream goes through the relay. Packets go direct once both see direct works, and the relay
/// forwards none after. With `unpunched` (like behind routers that hole punching doesn't get
/// through), all goes through the relay. The test drives the peers' clock, because a direct way
/// that a stalled thread leaves quiet goes back to the relay.
fn peers_meet_through_a_relay(rollback: bool, unpunched: bool) {
    let logged = crate::testing::logged();
    let _unpunched = unpunched.then(Unpunched::new);
    let (relay, at) = relay();
    let (mut host, mut joiner) = relayed(&at, || Game {
        rollback,
        ..Game::default()
    });
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 50);
    if unpunched {
        until_streaming(&mut host, &mut joiner, false);
    } else {
        until_direct(&mut host, &mut joiner, &logged);
        play(&mut host, &mut joiner, 10);
    }
    relay_caught_up(&mut host);
    let forwarded = relay.forwarded();
    play(&mut host, &mut joiner, 50);
    let at = sent(&mut host, &mut joiner) + 1;
    settle(&mut host, &mut joiner, at);
    relay_caught_up(&mut host);
    assert_eq!(host.score(), joiner.score());
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let [ours, theirs] = host.score();
    assert!(ours > 0 && theirs > 0, "{ours} {theirs}");
    for peer in [&mut host, &mut joiner] {
        let link = peer.net().link.as_ref().expect("a link");
        assert!(link.relayed.is_some() && link.reflexive.is_some());
        assert_eq!(link.via_relay(), unpunched);
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let count = |code: &str| codes.iter().filter(|logged| *logged == code).count();
    if unpunched {
        assert!(relay.forwarded() > forwarded);
        assert_eq!(count("net.direct"), 0, "{codes:?}");
    } else {
        assert_eq!(relay.forwarded(), forwarded);
        assert_eq!(count("net.relayed"), 0, "{codes:?}");
    }
    relay.stop();
}

#[test]
fn lockstep_peers_meet_through_a_relay() {
    let _real_time = crate::testing::real_time();
    peers_meet_through_a_relay(false, false);
}

#[test]
fn rollback_peers_meet_through_a_relay() {
    let _real_time = crate::testing::real_time();
    peers_meet_through_a_relay(true, false);
}

#[test]
fn peers_whose_routers_let_no_packet_through_play_through_the_relay() {
    let _real_time = crate::testing::real_time();
    peers_meet_through_a_relay(false, true);
}

/// A bind answer alone can't show that either end's packets get through. With no working
/// UDP path, peers exchange their inputs on the stream and apply each command once.
#[test]
fn peers_play_on_the_relay_stream_without_udp() {
    let _real_time = crate::testing::real_time();
    let _unpunched = Unpunched::new();
    for rollback in [false, true] {
        let (relay, at) = relay_without_packets();
        let (mut host, mut joiner) = relayed(&at, || Game {
            rollback,
            ..Game::default()
        });
        join(&mut host, &mut joiner);
        // A full queue sheds datagrams without sacrificing the next control line or the link.
        let link = host.net().link.as_mut().expect("a link");
        let limit = mem::replace(&mut link.most_unsent, MAX_PACKET_TEXT);
        link.send_packet(&[0xff; MAX_PACKET_TEXT]);
        assert_eq!(link.traffic.streamed_dropped, 1);
        link.most_unsent = limit;
        link.send("k\n".to_owned()).expect("control still fits");
        play(&mut host, &mut joiner, 50);
        let at = sent(&mut host, &mut joiner) + 1;
        settle(&mut host, &mut joiner, at);
        assert_eq!(host.score(), [50, 500]);
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
        for peer in [&mut host, &mut joiner] {
            let link = peer.net().link.as_ref().expect("a link");
            assert!(link.traffic.streamed_taken > 0);
            assert!(link.traffic.streamed_dropped <= 1);
        }
        assert_eq!(relay.forwarded(), 0);
        relay.stop();
    }
}

/// Three packets fit one tick each. The middle one alone is too large for the queue.
/// Keep it and the last tick for the retry, even when that last packet alone would fit.
#[test]
fn stream_pressure_retries_inputs_from_the_first_dropped_packet() {
    let _real_time = crate::testing::real_time();
    let _unpunched = Unpunched::new();
    let (relay, at) = relay_without_packets();
    let (mut host, mut joiner) = relayed(&at, Game::default);
    join(&mut host, &mut joiner);
    let link = host.net().link.as_mut().expect("a link");
    let start = Instant::now();
    while link.unsent() != 0 {
        assert!(start.elapsed() < PATIENCE, "the world never went out");
        thread::sleep(Duration::from_millis(1));
    }
    let commands = |bytes| Inputs {
        commands: vec![(0, "x".repeat(bytes))],
        ..Inputs::default()
    };
    let ticks = BTreeMap::from([(1, commands(250)), (2, commands(1000)), (3, commands(250))]);
    let (mut packet, mut lines) = (String::new(), String::new());
    let mut send = |link: &mut Link, first| {
        link.send_inputs(
            "a 0 0 0 - 0 - -\n",
            &mut packet,
            &mut lines,
            ticks.range(first..),
        )
    };
    let before = link.traffic.streamed_sent;
    let limit = mem::replace(&mut link.most_unsent, 900);
    assert_eq!(send(link, 1), Some(1));
    assert_eq!(link.traffic.streamed_dropped, 1);
    assert_eq!(link.traffic.streamed_sent, before + 1);
    link.most_unsent = limit;
    assert_eq!(send(link, 2), Some(3));
    assert_eq!(link.traffic.streamed_sent, before + 3);
    // A turn just before the next tick doesn't need a separate timing packet.
    test_clock().advance(Tick::DT);
    assert_eq!(send(link, 4), None);
    assert_eq!(link.traffic.streamed_sent, before + 3);
    test_clock().advance(Tick::DT);
    assert_eq!(send(link, 4), None);
    assert_eq!(link.traffic.streamed_sent, before + 4);
    relay.stop();
}

/// A one-way loss after play starts falls back in both directions. The same pair returns to
/// UDP after the loss stops, even though it can't go direct.
#[test]
fn peers_switch_to_the_relay_stream_and_back_after_one_way_loss() {
    let _real_time = crate::testing::real_time();
    let _unpunched = Unpunched::new();
    let (relay, at) = relay();
    let (mut host, mut joiner) = relayed(&at, Game::default);
    join(&mut host, &mut joiner);
    let counts = |host: &mut Peer, joiner: &mut Peer| {
        [host, joiner].map(|peer| {
            peer.net()
                .link
                .as_ref()
                .expect("a link")
                .traffic
                .streamed_sent
        })
    };
    until_streaming(&mut host, &mut joiner, false);
    let before = counts(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 10);
    assert_eq!(counts(&mut host, &mut joiner), before);
    host.net().conditions = Some(Conditions {
        loss: 1.0,
        latency: Duration::ZERO,
        jitter: Duration::ZERO,
    });
    until_streaming(&mut host, &mut joiner, true);
    play(&mut host, &mut joiner, 10);
    let during = counts(&mut host, &mut joiner);
    assert!(during[0] > before[0] && during[1] > before[1]);
    host.net().conditions = None;
    until_streaming(&mut host, &mut joiner, false);
    let after = counts(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 10);
    let at = sent(&mut host, &mut joiner) + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(counts(&mut host, &mut joiner), after);
    assert_eq!(host.score(), [30, 300]);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    relay.stop();
}

/// A socket on the loopback, read without waiting, and its address: a third party's.
pub(super) fn bystander() -> (std::net::UdpSocket, std::net::SocketAddr) {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("a socket");
    socket.set_nonblocking(true).expect("not waiting");
    let address = socket.local_addr().expect("an address");
    (socket, address)
}

/// Adds to `sizes` the size of each packet come to `socket`.
pub(super) fn came_to(socket: &std::net::UdpSocket, sizes: &mut Vec<usize>) {
    let mut buffer = [0; 2048];
    while let Ok(size) = socket.recv(&mut buffer) {
        sizes.push(size);
    }
}

/// The most probes one address gets as its link probes: one each [`REPROBE`](path::REPROBE) for
/// [`PUNCH`](path::PUNCH).
pub(super) const MOST_PROBES: usize =
    (path::PUNCH.as_millis() / path::REPROBE.as_millis()) as usize;

/// A peer's `at` aims nothing but probes at an address that never answers them.
///
/// Here the host's link is given an `at` naming a third party's socket, as a joiner with the code
/// could send. The socket gets only probes, [`PROBE_BYTES`] each, at most [`MOST_PROBES`]. The
/// peers play on through the relay.
#[test]
fn an_at_aims_only_probes_at_an_address_that_never_answers() {
    let _real_time = crate::testing::real_time();
    let _unpunched = Unpunched::new();
    let (relay, at) = relay();
    let (mut host, mut joiner) = relayed(&at, Game::default);
    join(&mut host, &mut joiner);
    let (bystander, aimed) = bystander();
    // This test's links ignore the `at`s their peers send, so their packets stay on the relay.
    UNPUNCHED.set(false);
    let link = host.net().link.as_mut().expect("a link");
    link.at(&format!("{aimed} {aimed}")).expect("an `at`");
    UNPUNCHED.set(true);
    let (clock, wall) = (test_clock(), Instant::now());
    let start = clock.now();
    let mut sizes = Vec::new();
    while clock.now() - start < path::PUNCH + Duration::from_millis(500) || sizes.is_empty() {
        assert!(wall.elapsed() < PATIENCE, "no probe came");
        play(&mut host, &mut joiner, 1);
        // Ten milliseconds a turn, because each takes one or more of real time.
        clock.advance(Duration::from_millis(9));
        came_to(&bystander, &mut sizes);
    }
    assert!(sizes.iter().all(|&size| size == PROBE_BYTES), "{sizes:?}");
    assert!(sizes.len() <= MOST_PROBES, "{sizes:?}");
    let at = sent(&mut host, &mut joiner) + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    relay.stop();
}

/// Packets from a forged source draw nothing but probes there.
///
/// Here a socket that isn't the joiner's sends the host packets sealed under the joiner's keys, as
/// a joiner that can forge its packets' source could. Each says it hears the host direct. Only the
/// host turns, so each is the latest the host has taken, while the host probes the joiner's
/// socket. The forger's socket gets only probes, one each [`REPROBE`](path::REPROBE) at most.
#[test]
fn a_forged_source_draws_only_probes() {
    let _real_time = crate::testing::real_time();
    let _unpunched = Unpunched::new();
    let (relay, at) = relay();
    let (mut host, mut joiner) = relayed(&at, Game::default);
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 10);
    let (forger, _) = bystander();
    let theirs = joiner.net().link.as_ref().expect("a link");
    let (keys, mut nonce) = (Arc::clone(&theirs.keys), theirs.nonce);
    let real = theirs.udp.local_addr().expect("an address");
    let link = host.net().link.as_mut().expect("a link");
    let to = link.udp.local_addr().expect("an address");
    // The joiner's own `at`, so that the host probes.
    UNPUNCHED.set(false);
    link.at(&format!("{real} {real}")).expect("an `at`");
    UNPUNCHED.set(true);
    let (mut sealed, mut sizes) = (Vec::new(), Vec::new());
    let (clock, wall) = (test_clock(), Instant::now());
    let start = clock.now();
    while clock.now() - start < Duration::from_secs(1) || sizes.is_empty() {
        assert!(wall.elapsed() < PATIENCE, "no probe came");
        // A packet the host reads and drops, because it names a world the peers don't share.
        secure::seal_packet(&keys, nonce, b"\x01a 999999 0 0 - 0 - -\n", &mut sealed);
        nonce += 1;
        forger.send_to(&sealed, to).expect("sent");
        host.wait();
        pause(&mut host);
        clock.advance(Duration::from_millis(3));
        came_to(&forger, &mut sizes);
    }
    assert!(sizes.iter().all(|&size| size == PROBE_BYTES), "{sizes:?}");
    let most = (clock.now() - start).as_millis() / path::REPROBE.as_millis() + 1;
    assert!(sizes.len() as u128 <= most, "{sizes:?}");
    relay.stop();
}

/// Packets from a forged source leave a direct way as it is.
///
/// Here the peers go direct through a relay. Then a socket that isn't the joiner's sends the host
/// packets sealed under the joiner's keys, as a joiner that can forge its packets' source could,
/// or an observer playing its packets again from another source. Each takes the joiner's next
/// nonce, so the joiner's own stay fresh. The host's packets stay direct to the joiner, with no
/// change of way logged, and the forger's socket gets nothing, probes included.
#[test]
fn a_forged_source_leaves_a_direct_way_as_it_is() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (relay, at) = relay();
    let (mut host, mut joiner) = relayed(&at, Game::default);
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 50);
    until_direct(&mut host, &mut joiner, &logged);
    play(&mut host, &mut joiner, 10);
    let (forger, _) = bystander();
    let keys = Arc::clone(&joiner.net().link.as_ref().expect("a link").keys);
    let to = host.net().link.as_ref().expect("a link").udp.local_addr();
    let to = to.expect("an address");
    relay_caught_up(&mut host);
    let forwarded = relay.forwarded();
    let (mut sealed, mut sizes) = (Vec::new(), Vec::new());
    // A second of the peers' clock, four milliseconds a turn.
    for _ in 0..250 {
        test_clock().advance(Duration::from_millis(3));
        let link = joiner.net().link.as_mut().expect("a link");
        let nonce = link.nonce;
        link.nonce += 1;
        // A packet the host reads and drops, because it names a world the peers don't share.
        secure::seal_packet(&keys, nonce, b"\x01a 999999 0 0 - 0 - -\n", &mut sealed);
        forger.send_to(&sealed, to).expect("sent");
        play(&mut host, &mut joiner, 1);
        came_to(&forger, &mut sizes);
    }
    assert!(sizes.is_empty(), "{sizes:?}");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let ways = ["net.direct", "net.relayed"];
    assert!(
        !codes.iter().any(|code| ways.contains(&&**code)),
        "{codes:?}"
    );
    relay_caught_up(&mut host);
    assert_eq!(relay.forwarded(), forwarded);
    let at = sent(&mut host, &mut joiner) + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    relay.stop();
}

/// A stranger who has the room but not the code is refused at the handshake.
///
/// A joiner given another code comes for another room, which no host holds. A joiner given only the
/// room (like one on the way to the relay sees it) is paired with the host. It is refused at the
/// handshake, and never takes the joiner's place. A joiner given the code then joins.
#[test]
fn a_stranger_who_has_the_room_but_not_the_code_is_refused_at_the_handshake() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (relay, at) = relay();
    let (mut host, mut joiner) = relayed(&at, Game::default);
    let other: Code = "0000-0000-0000-0000-0000".parse().expect("a code");
    let address = relay.address();
    let stranger = thread::spawn(move || {
        assert!(matches!(
            gg_relay::join(address, other.room()),
            Ok(Joined::Unhosted)
        ));
        let mut paired = loop {
            match gg_relay::join(address, TESTED.code().room()).expect("joined") {
                Joined::Paired(paired) => break paired,
                Joined::Unhosted => thread::sleep(Duration::from_millis(20)),
            }
        };
        paired
            .stream
            .set_read_timeout(Some(LOST))
            .expect("a timeout");
        secure::handshake(&mut paired.stream, secure::End::Makes(&other)).err()
    });
    let start = Instant::now();
    let mut refused = 0;
    while refused == 0 {
        assert!(start.elapsed() < PATIENCE, "never refused");
        host.turn();
        assert!(host.net().link.is_none());
        let codes = logged.codes.try_iter();
        refused += codes.filter(|code| code == "net.refused").count();
        thread::sleep(Duration::from_millis(1));
    }
    let error = stranger.join().expect("the stranger's").expect("refused");
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof, "{error}");
    join(&mut host, &mut joiner);
    relay.stop();
}

/// Takes a connection on `stream` as a run with the session's code that poses as its host, with a
/// key of its own. Returns why the joiner's first frame never came.
///
/// It reads the first message and answers it, because it holds the code. The joiner then refuses
/// its key, so no first frame comes.
fn pose(stream: &mut TcpStream) -> std::io::Error {
    let poser = Key::make().expect("a key");
    stream.set_read_timeout(Some(LOST)).expect("a timeout");
    let keys = secure::posing(stream, &TESTED.code(), &poser).expect("its part of the handshake");
    secure::first_frame(stream, &keys).expect_err("no first frame")
}

/// Whether `phase` is a joiner's refusal of a run that posed as its host.
fn refused_a_poser(phase: Option<SessionPhase>) -> bool {
    matches!(phase, Some(SessionPhase::Refused { why }) if why.contains("poses as the host"))
}

/// A run with the code but not the host's key can't pose as the host, direct or through the
/// relay.
///
/// - Direct, at the address a joiner is given: the joiner refuses its key (`net.not_host`).
/// - Through the relay, having taken the room before the host registered: each joiner and client
///   paired with it refuses it at the handshake, so it never gets a first frame. The host can't
///   register the room meanwhile. Once that run leaves, and the relay's kept time for its lease
///   passes, the host registers, and the joiner joins it.
#[test]
fn a_run_with_the_code_but_not_the_key_can_t_pose_as_the_host() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listening");
    let address = listener.local_addr().expect("an address").to_string();
    let direct = thread::spawn(move || pose(&mut listener.accept().expect("accepted").0));
    let endpoint = Endpoint::Address(address);
    let mut joiner = Peer::new(&Net::Join(endpoint), Context::seeded(2), Game::default());
    until_phase(&mut joiner, refused_a_poser);
    let never = direct.join().expect("the poser's");
    let closed = [ErrorKind::UnexpectedEof, ErrorKind::ConnectionReset];
    assert!(closed.contains(&never.kind()), "{never}");
    drop(joiner);

    let kept = Duration::from_millis(500);
    let relay = gg_relay::serve_keeping("127.0.0.1:0", gg_relay::Limits::default(), kept);
    let relay = relay.expect("a relay");
    let (address, at) = (relay.address(), relay.address().to_string());
    let (left, leave) = mpsc::channel::<()>();
    let squatter = thread::spawn(move || {
        let room = TESTED.code().room();
        let mut hosting = gg_relay::Hosting::start(address, room, None).expect("the room");
        let mut nevers = Vec::new();
        while leave.try_recv().is_err() {
            if let Some(ticket) = hosting.joiner().expect("the room held") {
                let mut paired = gg_relay::take(address, &ticket).expect("paired");
                nevers.push(pose(&mut paired.stream).kind());
            }
        }
        nevers
    });
    let endpoint = Endpoint::Relay(at.clone().into());
    let mut joiner = Peer::new(
        &Net::Join(endpoint.clone()),
        Context::seeded(2),
        Game::default(),
    );
    until_phase(&mut joiner, refused_a_poser);
    let looking = Looking::default();
    let client = connect(
        endpoint,
        "the server",
        Duration::ZERO,
        TESTED.code(),
        &looking,
    );
    let refused = client.recv_timeout(PATIENCE).expect("an end");
    let refused = refused.err().expect("refused");
    assert_eq!(refused.kind(), ErrorKind::PermissionDenied, "{refused}");
    let listen = Listen::through(at);
    let mut host = Peer::new(&Net::Host(listen), Context::seeded(1), Game::default());
    until_phase(&mut host, |phase| {
        matches!(phase, Some(SessionPhase::Unreachable { .. }))
    });
    left.send(()).expect("sent");
    let nevers = squatter.join().expect("the squatter's");
    assert!(nevers.len() >= 2, "{nevers:?}");
    assert!(
        nevers.iter().all(|never| closed.contains(never)),
        "{nevers:?}"
    );
    // The host registers within 5 s, and a refused joiner tries again within 5 s.
    let start = Instant::now();
    while host.net().from.is_none() {
        assert!(start.elapsed() < PATIENCE, "never joined");
        // Without a tick, so `join` finds the host at the tick its world went at.
        host.wait();
        joiner.turn();
        thread::sleep(Duration::from_millis(1));
    }
    join(&mut host, &mut joiner);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let posed = codes.iter().filter(|code| *code == "net.not_host").count();
    assert!(posed >= 2, "{codes:?}");
    relay.stop();
}

/// A server restarted with its key's file keeps its code, and gets its room back.
///
/// Its first run makes the key and keeps it. As it registers again, the relay keeps the room for
/// the lease of the run that left, and a client finds no server. Once that time passes, the server
/// registers again, and a client that comes for the room by the same code takes its key.
#[test]
fn a_server_restarted_with_its_key_s_file_keeps_its_code_and_its_room() {
    let _real_time = crate::testing::real_time();
    let kept = Duration::from_secs(4);
    let relay = gg_relay::serve_keeping("127.0.0.1:0", gg_relay::Limits::default(), kept);
    let relay = relay.expect("a relay");
    let at = relay.address().to_string();
    let listen = Listen::through(at.clone());
    let scratch = crate::dirs::tests::Scratch::new("restarted-server");
    let path = scratch.0.join("server.key");
    let kept_key = || match given(&Net::Serve(listen.clone()), None, Some(&path), false, None) {
        Ok(Given::Key(key)) => key,
        _ => panic!("a server's key"),
    };
    let key = kept_key();
    let code = key.code();
    let reach = || {
        let looking = Looking::default();
        let endpoint = Endpoint::Relay(at.clone().into());
        let client = connect(endpoint, "the server", Duration::ZERO, code, &looking);
        client.recv_timeout(PATIENCE).expect("an end").map(drop)
    };
    let server = Server::start(&listen, key, "Tested", BUILD, &[]).expect("started");
    reach().expect("the server");
    // Its thread that holds the room lets it go within a second, like a process that ends. The
    // relay then refuses the room to others as one it keeps.
    drop(server);
    let start = Instant::now();
    loop {
        let other = gg_relay::Hosting::start(at.as_str(), code.room(), None);
        let refused = other.err().expect("the room held or kept").to_string();
        if refused.contains("the room's host left it") {
            break;
        }
        assert!(refused.contains("another host holds the room"), "{refused}");
        assert!(start.elapsed() < PATIENCE, "{refused}");
        // Each check opens a connection. Leave room under the relay's 16 starts a second.
        thread::sleep(Duration::from_millis(100));
    }
    let again = kept_key();
    assert_eq!(again.code(), code);
    let _server = Server::start(&listen, again, "Tested", BUILD, &[]).expect("started");
    let found = gg_relay::join(at.as_str(), code.room()).expect("an answer");
    assert!(matches!(found, Joined::Unhosted), "the room kept");
    // It registers again 5 s after the relay refused it the room it kept.
    reach().expect("the server restarted");
    relay.stop();
}

fn until_phase(peer: &mut Peer, done: impl Fn(Option<SessionPhase>) -> bool) {
    let start = Instant::now();
    while !done(peer.phase()) {
        assert!(start.elapsed() < PATIENCE, "{:?}", peer.phase());
        peer.turn();
        thread::sleep(Duration::from_millis(1));
    }
}

/// Runs started alone host a session partway through, and join it by the host's code.
///
/// - They host through their relay and join, like a game's UI starts them.
/// - A joiner given a code no run hosts waits, unhosted, until it leaves.
/// - Then the peers play in step, worlds hashing alike.
/// - A leaving joiner plays on alone, and its host waits for another.
/// - A leaving host has its joiner lose it.
fn runs_alone_host_and_join_by_the_code(rollback: bool) {
    let logged = crate::testing::logged();
    let (relay, at) = relay();
    let networked = Rc::new(RefCell::new(Vec::new()));
    let game = || Game {
        rollback,
        networked: networked.clone(),
        ..Game::default()
    };
    let (mut host, mut joiner) = (Peer::alone(1, game(), &at), Peer::alone(2, game(), &at));
    for _ in 0..5 {
        host.turn();
        joiner.turn();
    }
    assert_eq!((host.next, joiner.next), (5, 5));
    assert!(host.phase().is_none() && !host.cx.networked());
    host.cx.host().expect("it hosts");
    let busy = host.cx.host().expect_err("one session at a time");
    assert_eq!(busy.code(), "net.busy");
    host.turn();
    assert!(host.cx.networked());
    assert_eq!(host.cx.player(), Some(0));
    assert_eq!(host.phase(), Some(SessionPhase::Waiting));
    assert_eq!(host.next, 6);
    let code = host.cx.session().expect("a session").code().to_string();
    // Cancel a join after letting go of a key in the same frame as Join.
    let walk = |value| crate::player_input::PlayerInput::Action {
        player: 0,
        action: "Walk".into(),
        value,
    };
    joiner.cx.queue_input(walk(gg_core::math::Vec2::X));
    joiner.turn();
    assert_eq!(joiner.score(), [1, 0]);
    joiner.cx.queue_input(walk(gg_core::math::Vec2::ZERO));
    joiner.cx.join("0000 0000 0000 0000 0000").expect("a code");
    until_phase(&mut joiner, |phase| phase == Some(SessionPhase::Unhosted));
    assert_eq!(joiner.cx.player(), Some(1));
    let waited = joiner.next;
    joiner.cx.leave();
    joiner.turn();
    assert!(joiner.phase().is_none() && !joiner.cx.networked());
    assert_eq!(joiner.score(), [1, 0], "no longer walking");
    assert_eq!((joiner.cx.player(), joiner.next), (None, waited + 1));
    // Enter confirms the invitation. The key and the layer's last command still name player 0.
    let mut actions = crate::Actions::default();
    let enter = crate::Binding::Button(crate::Source::Key(crate::Key::Enter));
    actions.bind("Join", enter).expect("bound");
    joiner.stack_commands(Command::Add {
        player: 0,
        points: 100,
    });
    for pressed in [true, false] {
        let event = crate::Event::key(crate::Key::Enter, pressed, false);
        actions.event_shared(&mut joiner.cx, &event, |_| {});
    }
    assert_eq!(joiner.cx.player.queued.len(), 2);
    // The code as a player might type it.
    joiner
        .cx
        .join(&code.to_lowercase().replace('-', " "))
        .expect("the code");
    until(&mut host, &mut joiner, |host, joiner| {
        let playing = Some(SessionPhase::Playing);
        host.phase() == playing && joiner.phase() == playing
    });
    assert_eq!(
        joiner.cx.session().map(SessionStatus::code),
        Some(code.as_str())
    );
    assert_eq!(networked.borrow().last(), Some(&("restored", true)));
    play(&mut host, &mut joiner, 30);
    let at = sent(&mut host, &mut joiner) + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    assert!(
        !logged
            .codes
            .try_iter()
            .any(|code| code == "net.bad_command")
    );
    let [ours, theirs] = host.score();
    assert!(ours > 0 && theirs > 0, "{ours} {theirs}");
    joiner.cx.leave();
    joiner.turn();
    assert!(joiner.phase().is_none() && joiner.cx.player().is_none());
    let next = joiner.next;
    joiner.turn();
    assert_eq!(joiner.next, next + 1);
    until_phase(&mut host, |phase| phase == Some(SessionPhase::Waiting));
    joiner.cx.join(&code).expect("the code");
    joiner.turn();
    // A scene file's save waits for the host's world again, whose files then replace its own.
    #[cfg(feature = "dev")]
    let saves = |peer: &mut Peer| {
        crate::scene_files::sync_watch(&mut peer.cx, &mut peer.stack);
        peer.cx.scene.scenes.dev.reloaded.len()
    };
    #[cfg(feature = "dev")]
    {
        let save = ("scenes/main.ron".to_owned(), Ok("(entities: {})".into()));
        joiner.cx.scene.scenes.dev.reloaded.push(save);
        assert_eq!(saves(&mut joiner), 1);
    }
    until(&mut host, &mut joiner, |_, joiner| {
        joiner.phase() == Some(SessionPhase::Playing)
    });
    #[cfg(feature = "dev")]
    assert_eq!(saves(&mut joiner), 0);
    host.cx.leave();
    host.turn();
    assert!(host.phase().is_none() && !host.cx.networked());
    until_phase(&mut joiner, |phase| phase == Some(SessionPhase::Lost));
    relay.stop();
}

#[test]
fn runs_alone_host_and_join_by_the_code_in_lockstep() {
    let _real_time = crate::testing::real_time();
    runs_alone_host_and_join_by_the_code(false);
}

#[test]
fn runs_alone_host_and_join_by_the_code_with_rollback() {
    let _real_time = crate::testing::real_time();
    runs_alone_host_and_join_by_the_code(true);
}

/// A thread that connects through a relay notes that no host holds its room.
///
/// It ends once what it looks for is gone, and comes for it no more. What a leaving joiner looks
/// for is gone once its channel closes.
#[test]
fn a_thread_that_connects_ends_with_its_session() {
    let _real_time = crate::testing::real_time();
    let (relay, at) = relay();
    let looking = Looking::default();
    let host = "the lockstep host";
    let connecting = connect(
        Endpoint::Relay(at.into()),
        host,
        Duration::ZERO,
        TESTED.code(),
        &looking,
    );
    let start = Instant::now();
    while !matches!(looking.heard.get(), Answer::Unhosted) {
        assert!(start.elapsed() < PATIENCE, "never unhosted");
        thread::sleep(Duration::from_millis(1));
    }
    drop(looking);
    let ended = connecting.recv_timeout(PATIENCE);
    assert!(matches!(ended, Err(RecvTimeoutError::Disconnected)));
    relay.stop();
}

/// A run starts a session of its own only where it can, and says why not.
///
/// - No relay.
/// - A recorded run.
/// - A code that isn't one. The error doesn't repeat the code.
///
/// A joiner whose relay can't be reached says so as it tries.
#[test]
fn a_run_starts_a_session_of_its_own_only_where_it_can() {
    let _real_time = crate::testing::real_time();
    let mut nowhere = Peer::alone(1, Game::default(), "127.0.0.1:1");
    nowhere.cx.session.own.relay = None;
    assert!(!nowhere.cx.can_invite());
    let no_relay = nowhere.cx.host().expect_err("no relay");
    assert_eq!(no_relay.code(), "net.no_relay");
    nowhere.cx.session.own.relay = Some("tls://relay.example.com:0".to_owned());
    assert!(!nowhere.cx.can_invite());
    nowhere.cx.session.own.relay = Some("tls://relay.example.com:7801".to_owned());
    assert!(nowhere.cx.can_invite());
    nowhere.cx.session.own.recorded = true;
    assert!(!nowhere.cx.can_invite());
    assert_eq!(
        nowhere.cx.host().expect_err("recorded").code(),
        "net.recorded"
    );
    nowhere.cx.session.own.recorded = false;
    nowhere.cx.session.own.relay = Some("127.0.0.1:1".to_owned());
    assert!(!nowhere.cx.can_invite());
    let typed = "7KQ2-9XMB-4TZD-P0WH-3RNU";
    let bad = nowhere.cx.join(typed).expect_err("U isn't a symbol");
    assert_eq!(bad.code(), "net.code");
    assert!(!format!("{bad:#}").contains("7KQ2"), "{bad:#}");
    assert!(nowhere.cx.join("7KQ2-9XMB-4TZD-P0WH").is_err());
    nowhere.cx.join("7KQ2-9XMB-4TZD-P0WH-3RNA").expect("a code");
    until_phase(&mut nowhere, |phase| {
        matches!(phase, Some(SessionPhase::Unreachable { .. }))
    });
}

/// A host on IPv4 and a joiner on IPv6 play through one relay at `[::]`.
///
/// Their packets cross between the families through the relay, because none goes direct. Skipped
/// where the loopback has no IPv6.
///
/// The relay's port is [`below_dynamic`]'s. At a dynamic port, another test's relay at the loopback
/// could take what the host sends there.
#[test]
fn peers_of_both_families_play_through_a_relay_at_both() {
    let _real_time = crate::testing::real_time();
    if std::net::UdpSocket::bind("[::1]:0").is_err() {
        return;
    }
    let _unpunched = Unpunched::new();
    let relay = below_dynamic("[::]");
    let port = relay.address().port();
    let listen = Listen::through(format!("127.0.0.1:{port}"));
    let mut host = Peer::new(&Net::Host(listen), Context::seeded(1), Game::default());
    let endpoint = Endpoint::Relay(format!("[::1]:{port}").into());
    let mut joiner = Peer::new(&Net::Join(endpoint), Context::seeded(2), Game::default());
    join(&mut host, &mut joiner);
    until_streaming(&mut host, &mut joiner, false);
    play(&mut host, &mut joiner, 50);
    let at = sent(&mut host, &mut joiner) + 1;
    settle(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let [ours, theirs] = host.score();
    assert!(ours > 0 && theirs > 0, "{ours} {theirs}");
    let families = [&mut host, &mut joiner].map(|peer| {
        let link = peer.net().link.as_ref().expect("a link");
        link.relayed.expect("relayed").relay.is_ipv6()
    });
    assert_eq!(families, [false, true]);
    assert!(relay.forwarded() > 0);
    relay.stop();
}

/// A session whose relay is replaced at its address goes on through the new relay.
///
/// Both peers lose their link. The host registers again within [`REGISTER`], and the joiner joins
/// again. The relay's port is [`below_dynamic`]'s, which no other socket takes while it's free.
#[test]
fn peers_meet_again_through_a_relay_replaced() {
    let _real_time = crate::testing::real_time();
    let relay = below_dynamic("127.0.0.1");
    let at = relay.address().to_string();
    let (mut host, mut joiner) = relayed(&at, Game::default);
    join(&mut host, &mut joiner);
    relay.stop();
    let again = gg_relay::serve(&at, gg_relay::Limits::default()).expect("the same address");
    let start = Instant::now();
    while host.net().link.is_some() || joiner.net().link.is_some() {
        assert!(start.elapsed() < PATIENCE, "never lost");
        host.turn();
        joiner.turn();
        thread::sleep(Duration::from_millis(1));
    }
    join(&mut host, &mut joiner);
    again.stop();
}

/// A link takes only the packets the other end sealed, each once.
///
/// These packets come from the other end's socket, and are dropped and warned of once
/// (`net.forged`):
///
/// - a repeat;
/// - one sealed under another link's keys;
/// - one sealed under a nonce of the stream's;
/// - one in plain text.
#[test]
fn a_link_takes_the_other_end_s_packets_alone_each_once() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let [(made, made_keys), (taken, taken_keys)] = secure::linked();
    let mut ours = Link::new(
        taken,
        Vec::new(),
        taken_keys,
        true,
        None,
        Clock::default(),
        Reads::PEER,
        None,
    )
    .expect("a link");
    let mut theirs = Link::new(
        made,
        Vec::new(),
        made_keys,
        false,
        None,
        Clock::default(),
        Reads::PEER,
        None,
    )
    .expect("a link");
    ours.packets_from(theirs.port());
    theirs.packets_from(ours.port());
    proven(&mut theirs, &mut ours);
    let (socket, to) = (theirs.udp.try_clone().expect("a socket"), theirs.other);
    let send = |packet: &[u8]| {
        socket
            .send_to(packet, to.expect("an address"))
            .expect("sent");
    };
    let mut sealed = Vec::new();
    secure::seal_packet(&theirs.keys, 0, b"a stream's nonce", &mut sealed);
    send(&sealed);
    theirs.send_packet(b"one");
    send(&theirs.sealed);
    let [(_, other), _] = secure::linked();
    secure::seal_packet(&other, theirs.nonce, b"another link's", &mut sealed);
    send(&sealed);
    send(b"a 0 0 0 - 0 - -\n");
    theirs.send_packet(b"two");
    let (mut buffer, mut random) = (vec![0; 1 << 16], 0);
    let mut taken = Vec::new();
    let start = Instant::now();
    while taken.len() < 2 {
        assert!(start.elapsed() < PATIENCE, "{taken:?}");
        taken.extend(ours.take(&mut buffer, None, &mut random, Instant::now()).1);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(taken, [b"one".to_vec(), b"two".to_vec()]);
    let forged = logged.codes.try_iter().filter(|code| code == "net.forged");
    assert_eq!(forged.count(), 1);
}

/// Has `link`, not through a relay, probe `other` until `other` answers, and takes the answer.
///
/// Only probes go meanwhile, because `link` loses its other packets until then.
fn proven(link: &mut Link, other: &mut Link) {
    let (mut buffer, mut random) = (vec![0; 1 << 16], 0);
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < PATIENCE, "never answered");
        link.send_packet(b"lost");
        let (_, packets, _) = other.take(&mut buffer, None, &mut random, Instant::now());
        assert!(packets.is_empty(), "{packets:?}");
        let (lines, ..) = link.take(&mut buffer, None, &mut random, Instant::now());
        if let Some(heard) = lines.iter().find_map(|line| line.strip_prefix("heard ")) {
            link.echoed(heard).expect("a challenge");
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// A link not through a relay sends its packets to the port the other end names only once the
/// other end answers a probe there.
///
/// - Here the port is first a third party's, at the other end's IP, as a hello or `world` could
///   name. That socket gets only probes, [`PROBE_BYTES`] each, one each
///   [`REPROBE`](path::REPROBE) at most.
/// - Then the port is the other end's own. Its packets go once it answers, and none before.
#[test]
fn a_link_without_a_relay_sends_to_a_port_once_a_probe_there_is_answered() {
    let _real_time = crate::testing::real_time();
    let [(made, made_keys), (taken, taken_keys)] = secure::linked();
    let mut ours = Link::new(
        taken,
        Vec::new(),
        taken_keys,
        true,
        None,
        Clock::default(),
        Reads::PEER,
        None,
    )
    .expect("a link");
    let mut theirs = Link::new(
        made,
        Vec::new(),
        made_keys,
        false,
        None,
        Clock::default(),
        Reads::PEER,
        None,
    )
    .expect("a link");
    theirs.packets_from(ours.port());
    let (bystander, aimed) = bystander();
    ours.packets_from(aimed.port());
    let mut sizes = Vec::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) || sizes.is_empty() {
        assert!(start.elapsed() < PATIENCE, "no probe came");
        ours.send_packet(b"t 1\n");
        came_to(&bystander, &mut sizes);
        thread::sleep(Duration::from_millis(1));
    }
    let most = start.elapsed().as_millis() / path::REPROBE.as_millis() + 1;
    came_to(&bystander, &mut sizes);
    assert!(sizes.iter().all(|&size| size == PROBE_BYTES), "{sizes:?}");
    assert!(sizes.len() as u128 <= most, "{sizes:?}");

    ours.packets_from(theirs.port());
    proven(&mut ours, &mut theirs);
    ours.send_packet(b"t 2\n");
    let (mut buffer, mut random) = (vec![0; 1 << 16], 0);
    let start = Instant::now();
    let mut packets = Vec::new();
    while packets.is_empty() {
        assert!(start.elapsed() < PATIENCE, "never came");
        packets = theirs
            .take(&mut buffer, None, &mut random, Instant::now())
            .1;
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(packets, [b"t 2\n".to_vec()]);
}

/// A `heard` names a probe's challenge in 16 hex digits.
///
/// Any other is refused, saying why, and drops its peer. One naming a challenge the link never
/// sent, such as one whose address has changed since, proves nothing and is no fault.
#[test]
fn a_heard_names_a_challenge_in_sixteen_hex_digits() {
    let _real_time = crate::testing::real_time();
    let [(made, made_keys), _] = secure::linked();
    let mut link = Link::new(
        made,
        Vec::new(),
        made_keys,
        false,
        None,
        Clock::default(),
        Reads::PEER,
        None,
    )
    .expect("a link");
    assert_eq!(link.echoed("0123456789abcdef"), Ok(()));
    for rest in [
        "",
        "12",
        "+123456789abcdef",
        "0123456789abcdeg",
        "0123456789abcdef0",
    ] {
        let why = format!("the other end's `heard` isn't one: heard {rest}");
        assert_eq!(link.echoed(rest), Err(why));
    }
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    lost_by(&mut host, &mut joiner, "heard 12\n");
}

/// What each end of a link counts it sent, the other end counts taken.
///
/// That holds on its stream and in packets, probes included. Stream bytes are counted as sealed,
/// which is more than their lines' bytes. Packets are counted with their bytes.
#[test]
fn each_end_of_a_link_counts_what_the_other_sent() {
    let _real_time = crate::testing::real_time();
    let [(made, made_keys), (taken, taken_keys)] = secure::linked();
    let mut ends = [
        Link::new(
            taken,
            Vec::new(),
            taken_keys,
            true,
            None,
            Clock::default(),
            Reads::PEER,
            None,
        )
        .expect("a link"),
        Link::new(
            made,
            Vec::new(),
            made_keys,
            false,
            None,
            Clock::default(),
            Reads::PEER,
            None,
        )
        .expect("a link"),
    ];
    let ports = [ends[0].port(), ends[1].port()];
    ends[0].packets_from(ports[1]);
    ends[1].packets_from(ports[0]);
    let [first, second] = &mut ends;
    proven(first, second);
    proven(second, first);
    // No probe goes after these, because each end's address is proven.
    let probes = [&ends[0], &ends[1]].map(|end| end.traffic.sent[DIRECT].packets);
    let lines = "t 1\n".repeat(100);
    for (sends, end) in [1, 2].into_iter().zip(&mut ends) {
        for _ in 0..sends {
            end.send(lines.clone()).expect("sent");
            end.send_packet(lines.as_bytes());
        }
    }
    let (mut buffer, mut random) = (vec![0; 1 << 16], 0);
    let ways = |ends: &[Link; 2]| {
        [(0, 1), (1, 0)].map(|(from, to)| {
            let [from, to] = [&ends[from].traffic, &ends[to].traffic];
            let stream = [&from.written, &to.read].map(|bytes| bytes.load(Ordering::Relaxed));
            let packets = [from.sent[DIRECT], to.taken[DIRECT]].map(|c| (c.packets, c.bytes));
            (stream, packets)
        })
    };
    // Until both ways are as asserted below. Counts that only match prove nothing, because they
    // match at zero, before the links' threads have written.
    let sent = [1, 2].into_iter().zip(probes);
    let done = |(sends, probes): (u64, u64), (stream, packets): ([u64; 2], [(u64, u64); 2])| {
        stream[0] == stream[1]
            && stream[0] > sends * lines.len() as u64
            && packets[0] == packets[1]
            && packets[0].0 == probes + sends
    };
    let start = Instant::now();
    let mut now = ways(&ends);
    while !(sent.clone().zip(now)).all(|(sent, way)| done(sent, way)) && start.elapsed() < PATIENCE
    {
        for end in &mut ends {
            end.take(&mut buffer, None, &mut random, Instant::now());
        }
        thread::sleep(Duration::from_millis(1));
        now = ways(&ends);
    }
    for ((sends, probes), (stream, packets)) in sent.zip(now) {
        assert_eq!(stream[0], stream[1], "the stream's bytes");
        assert!(stream[0] > sends * lines.len() as u64, "sealed: {stream:?}");
        assert_eq!(packets[0], packets[1], "the packets and their bytes");
        assert_eq!(packets[0].0, probes + sends);
    }
}

/// What a link writes on its stream is sealed.
///
/// The stream's bytes hold none of its lines. The other end's keys open them.
#[test]
fn a_link_s_stream_holds_none_of_its_lines() {
    let _real_time = crate::testing::real_time();
    // So its writing thread says no `k` first, however late the text.
    let _held = Held::new(|| false);
    let [(mut made, made_keys), (taken, taken_keys)] = secure::linked();
    let mut link = Link::new(
        taken,
        Vec::new(),
        taken_keys,
        true,
        None,
        Clock::default(),
        Reads::PEER,
        None,
    )
    .expect("a link");
    let text = "world 1234 1238 2 50124\ngg-snapshot 2\nend\n";
    link.send(text.to_owned()).expect("sent");
    let mut bytes = vec![0; 2 + text.len() + 16];
    made.set_read_timeout(Some(LOST)).expect("a timeout");
    made.read_exact(&mut bytes).expect("read");
    for line in text.lines() {
        let word = line.split(' ').next().expect("a word").as_bytes();
        let shows = bytes.windows(word.len()).any(|bytes| bytes == word);
        assert!(!shows, "{line}");
    }
    let mut opened = Opened::new(&bytes[..], Arc::new(made_keys));
    let mut read = String::new();
    opened.read_to_string(&mut read).expect("opened");
    assert_eq!(read, text);
}

/// A link's reading thread reads no further once the lines waiting for the main thread pass its
/// bound, until the main thread takes them.
///
/// So TCP holds the other end back, whatever the OS's buffers hold. Here the other end writes
/// lines of 1 KiB until told to stop, or 128 MiB of them, far past the bound and any OS's
/// buffers. While the main thread takes nothing, the writer gets no further once the buffers
/// fill. Then it's told to stop, and every line it wrote comes, in order, as the main thread
/// takes them.
#[test]
fn a_link_s_reader_stops_past_its_bound_until_its_lines_are_taken() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    let _real_time = crate::testing::real_time();
    let [(mut made, made_keys), (taken, taken_keys)] = secure::linked();
    let reads = Reads {
        line: 1 << 12,
        waiting: 1 << 16,
    };
    let mut link = Link::new(
        taken,
        Vec::new(),
        taken_keys,
        true,
        None,
        // Its reader waits as long as the test takes to have the buffers fill.
        Clock::driven(),
        reads,
        None,
    )
    .expect("a link");
    link.hello_came();
    const MOST: usize = 128 << 10;
    let (stop, written) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    );
    let writer = thread::spawn({
        let (stop, written) = (Arc::clone(&stop), Arc::clone(&written));
        move || {
            let mut sealer = Sealer::new(Arc::new(made_keys));
            let pad = "x".repeat(1015);
            let (mut at, mut batch) = (0, String::new());
            while at < MOST && !stop.load(Ordering::Acquire) {
                for _ in 0..32 {
                    batch.push_str(&format!("{at:08} {pad}\n"));
                    at += 1;
                }
                sealer.write(&mut made, batch.as_bytes()).expect("written");
                batch.clear();
                written.store(at, Ordering::Release);
            }
            sealer.write(&mut made, b"end\n").expect("written");
            made
        }
    });
    // Until the reader has stopped, its lines waiting past its bound.
    let start = Instant::now();
    while link.waiting() <= reads.waiting {
        assert!(start.elapsed() < PATIENCE, "never read");
        thread::sleep(Duration::from_millis(1));
    }
    // Until the writer gets no further for half a second: the OS's buffers are full.
    let mut was = written.load(Ordering::Acquire);
    loop {
        assert!(start.elapsed() < Duration::from_secs(60), "at line {was}");
        thread::sleep(Duration::from_millis(500));
        let now = written.load(Ordering::Acquire);
        if mem::replace(&mut was, now) == now {
            break;
        }
    }
    let waiting = link.waiting();
    assert!(waiting <= reads.waiting + 2 * reads.line, "{waiting}");
    assert!(
        !writer.is_finished(),
        "TCP holds the writer back at line {was}"
    );
    stop.store(true, Ordering::Release);
    let (mut buffer, mut random, mut next) = (vec![0; 1 << 16], 0, 0);
    let mut ended = false;
    while !ended {
        assert!(start.elapsed() < Duration::from_secs(60), "at line {next}");
        let (lines, _, lost) = link.take(&mut buffer, None, &mut random, Instant::now());
        assert_eq!(lost, None);
        for line in lines {
            assert!(!ended, "nothing after the end");
            if line == "end" {
                ended = true;
                continue;
            }
            assert_eq!(line[..8].parse::<usize>(), Ok(next), "in order");
            next += 1;
        }
    }
    let _made = writer.join().expect("the writer finished");
    assert_eq!(next, written.load(Ordering::Acquire), "every line came");
    assert_eq!(link.waiting(), 0);
}

/// A lockstep host loses a peer that doesn't read what it's sent, once its link would hold more
/// unsent than a link holds (`net.lost`).
///
/// Here the most is 1 MiB, and the host sends lines of 64 KiB, as a desync's world and parted world
/// would queue. So a peer that says it joined and desyncs again and again, reading nothing, holds
/// at most about a world of its host's memory.
#[test]
fn a_peer_that_reads_nothing_is_lost_past_what_its_link_holds_unsent() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let (mut stream, mut sealer) = stranger(&mut host);
    // Its first frame makes it the host's peer.
    sealer.write(&mut stream, b"k\n").expect("said it's there");
    let start = Instant::now();
    while host.net().link.is_none() {
        assert!(start.elapsed() < PATIENCE, "never linked");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    let most = 1 << 20;
    host.net().link.as_mut().expect("linked").most_unsent = most;
    let line = format!("{}\n", "x".repeat((1 << 16) - 1));
    let mut sent = 0;
    while host.net().link.is_some() {
        assert!(sent < 1 << 30, "never lost");
        let unsent = host.net().link.as_ref().map_or(0, Link::unsent);
        assert!(unsent <= most, "{unsent}");
        host.net().send(line.clone());
        sent += line.len();
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.iter().any(|code| code == "net.lost"), "{codes:?}");
    let at = host.next;
    host.turn();
    assert!(host.next > at, "the host plays on alone");
}

/// A non-peer connection to `host`'s session, given its code.
///
/// Returns its stream once the handshake is done (the host turning meanwhile), and what seals
/// writes.
fn stranger(host: &mut Peer) -> (TcpStream, Sealer) {
    let (stream, keys) = keyed_stranger(host);
    (stream, Sealer::new(keys))
}

/// Like [`stranger`], returning the handshake's keys.
fn keyed_stranger(host: &mut Peer) -> (TcpStream, Arc<secure::Keys>) {
    let address = host.net().listening.expect("listening");
    let made = thread::spawn(move || {
        let mut stream = TcpStream::connect(address)?;
        secure::handshake(&mut stream, secure::End::Makes(&TESTED.code()))
            .map(|keys| (stream, keys))
    });
    while !made.is_finished() {
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    let (stream, keys) = made.join().expect("made").expect("a handshake");
    (stream, Arc::new(keys))
}

/// A joiner's first handshake message, as one on its way records it.
///
/// It holds only the code's key and the joiner's own key, so no host need answer it.
pub(super) fn recorded_first_message() -> Vec<u8> {
    struct Recording(Vec<u8>);
    impl std::io::Read for Recording {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    impl std::io::Write for Recording {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut recording = Recording(Vec::new());
    let unanswered = secure::handshake(&mut recording, secure::End::Makes(&TESTED.code()));
    assert!(unanswered.is_err(), "nothing answers it");
    recording.0
}

/// Plays `first`, a recorded first handshake message, again on a new connection to `address`.
///
/// Returns the connection, held open, once its answer has come. The answer shows the handshake
/// passed.
pub(super) fn played_again(address: std::net::SocketAddr, first: &[u8]) -> TcpStream {
    use std::io::Write as _;
    let mut stream = TcpStream::connect(address).expect("connected");
    stream.set_read_timeout(Some(PATIENCE)).expect("a timeout");
    stream.write_all(first).expect("played again");
    // A frame of 48 bytes: a key and an empty payload's tag.
    let mut answer = [0; 50];
    stream.read_exact(&mut answer).expect("answered");
    stream
}

/// A first handshake message played again takes no joiner's place, and holds up no joiner.
///
/// NXpsk0's first message holds nothing fresh, so the host answers one recorded on the way. A
/// connection counts only once a frame sealed under the handshake's keys opens. The one playing
/// the message again can't seal one, because it lacks the key the message was made with.
#[test]
fn a_first_handshake_message_played_again_takes_no_joiner_s_place() {
    let _real_time = crate::testing::real_time();
    // So the replays outlast the test.
    let _shake = Shake::new(PATIENCE * 2);
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let address = host.net().listening.expect("listening");
    let first = recorded_first_message();
    // Played again and again, each on a connection held open.
    let mut replays = Vec::new();
    for _ in 0..3 {
        replays.push(played_again(address, &first));
        for _ in 0..30 {
            host.turn();
            assert!(
                host.net().link.is_none(),
                "a replay took the joiner's place"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    assert_eq!(
        under_way(&mut host),
        [replays.len(), 0],
        "the joiner waited out a replay"
    );
}

/// Writes `bytes` to `stream` a byte at a time, `every` apart, reading between them, until the
/// other end closes the connection.
///
/// Returns how long after `start` that was, or `None` if the connection was still open `most` after
/// it. Also returns how long after `start` byte `mark` was about to go, if it was.
fn trickle(
    mut stream: TcpStream,
    bytes: &[u8],
    every: Duration,
    most: Duration,
    start: Instant,
    mark: usize,
) -> (Option<Duration>, Option<Duration>) {
    use std::io::Write as _;
    stream.set_read_timeout(Some(every)).expect("a timeout");
    let mut answer = [0; 64];
    let (mut sent, mut marked) = (0, None);
    while start.elapsed() < most {
        if sent == mark {
            marked = Some(start.elapsed());
        }
        if stream.write_all(&[bytes[sent % bytes.len()]]).is_err() {
            return (Some(start.elapsed()), marked);
        }
        sent += 1;
        match stream.read(&mut answer) {
            Ok(0) => return (Some(start.elapsed()), marked),
            Ok(_) => {}
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return (Some(start.elapsed()), marked),
        }
    }
    (None, marked)
}

/// The handshakes under way at `host`: direct, and through its relay.
fn under_way(host: &mut Peer) -> [usize; 2] {
    match &host.net().find {
        super::lockstep::Find::Host(accepted) => accepted.under_way(),
        super::lockstep::Find::Join { .. } => panic!("a host"),
    }
}

/// Turns `host` until it has no handshakes under way.
fn until_none_under_way(host: &mut Peer) {
    let start = Instant::now();
    while under_way(host) != [0, 0] {
        let held = under_way(host);
        assert!(start.elapsed() < PATIENCE, "{held:?} under way");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
}

/// Turns with `turn` until the other end of `stream` closes its sending side, reading what comes
/// meanwhile, such as a refusal.
pub(super) fn until_closed(mut stream: &TcpStream, mut turn: impl FnMut()) {
    let start = Instant::now();
    stream
        .set_read_timeout(Some(Duration::from_millis(1)))
        .expect("a timeout");
    loop {
        match stream.read(&mut [0; 64]) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
        assert!(start.elapsed() < PATIENCE, "never closed");
        turn();
    }
}

/// Whether a write to `stream` fails within [`PATIENCE`], writing a frame that never ends a byte
/// every 20 ms.
///
/// The other end has closed its sending side. A write fails once the other end resets the
/// connection, which it does only once it no longer reads it. One that reads on would do so for as
/// long as the bytes come.
pub(super) fn resets(mut stream: &TcpStream) -> bool {
    use std::io::Write as _;
    let frame = [[0xff, 0xff].as_slice(), &[0; 64]].concat();
    let start = Instant::now();
    let mut sent = 0;
    loop {
        if stream.write_all(&frame[sent % frame.len()..][..1]).is_err() {
            return true;
        }
        if start.elapsed() >= PATIENCE {
            return false;
        }
        sent += 1;
        thread::sleep(Duration::from_millis(20));
    }
}

/// The last line that `stream`'s other end sends before it closes its sending side, while `turn`
/// runs that end.
///
/// A thread reads meanwhile, because one turn may both take a connection and refuse it, so that no
/// count of connections shows it.
fn last_line(stream: &TcpStream, keys: Arc<super::secure::Keys>, mut turn: impl FnMut()) -> String {
    let start = Instant::now();
    thread::scope(|scope| {
        let reading = scope.spawn(|| {
            let mut reading = Opened::new(BufReader::new(stream), keys);
            let mut last = String::new();
            while let Ok(Some(line)) = read_line(&mut reading, MAX_LINE) {
                last = line;
            }
            last
        });
        while !reading.is_finished() {
            assert!(start.elapsed() < PATIENCE, "never refused");
            turn();
            thread::sleep(Duration::from_millis(1));
        }
        reading.join().expect("the lines read")
    })
}

/// Whether the other end of `stream` closes it within `time`. What comes meanwhile is read.
fn closes(mut stream: &TcpStream, time: Duration) -> bool {
    let start = Instant::now();
    let mut bytes = [0; 64];
    while let Some(left) = time
        .checked_sub(start.elapsed())
        .filter(|left| !left.is_zero())
    {
        // macOS refuses to set options on a connection the other end reset.
        if stream.set_read_timeout(Some(left)).is_err() {
            return true;
        }
        match stream.read(&mut bytes) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return true,
        }
    }
    false
}

/// Connections that trickle bytes are closed by one deadline on the handshake and first frame.
///
/// A timeout on each read alone would let a byte at a time hold a connection's handshake for
/// minutes, and its first frame for days. Strangers trickle a first message that never ends, or
/// play a recorded one again and trickle the first frame. Others trickle the recorded message over
/// 0.8 of the deadline, then the frame, and are closed before a deadline that starts at the frame
/// would pass. A joiner joins after.
#[test]
fn connections_that_trickle_bytes_are_closed_by_their_deadline() {
    let _real_time = crate::testing::real_time();
    let within = Duration::from_secs(6);
    let _shake = Shake::new(within);
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let address = host.net().listening.expect("listening");
    let first = recorded_first_message();
    let frame = [[0xff, 0xff].as_slice(), &[0; 64]].concat();
    // A first message's frame of 48 bytes that come too slowly to end in time.
    let endless = [[0, 48].as_slice(), &[0; 48]].concat();
    let (slowly, most) = (within / 8, within + LOST);
    // The recorded message ends after 0.8 of the deadline. So the host may run 4.8 s late before
    // one deadline passes for two.
    let briskly = within.mul_f64(0.8) / first.len() as u32;
    let tricklers: Vec<_> = (0..6)
        .map(|at| {
            let (first, frame, endless) = (first.clone(), frame.clone(), endless.clone());
            thread::spawn(move || {
                // Before connecting, so the host's deadline starts after it, however slow the
                // machine.
                let start = Instant::now();
                match at % 3 {
                    0 => {
                        let stream = TcpStream::connect(address).expect("connected");
                        trickle(stream, &endless, slowly, most, start, usize::MAX)
                    }
                    1 => {
                        let stream = played_again(address, &first);
                        trickle(stream, &frame, slowly, most, start, usize::MAX)
                    }
                    _ => {
                        let stream = TcpStream::connect(address).expect("connected");
                        let last = first.len() - 1;
                        let bytes = [first, frame].concat();
                        trickle(stream, &bytes, briskly, most, start, last)
                    }
                }
            })
        })
        .collect();
    while tricklers.iter().any(|trickler| !trickler.is_finished()) {
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    for trickler in tricklers {
        let (closed, message) = trickler.join().expect("trickled");
        let closed = closed.expect("closed in time");
        assert!(closed >= within.mul_f64(0.9), "closed after {closed:?}");
        // A deadline of the frame's own would start no sooner than its message's last byte went.
        if let Some(message) = message {
            assert!(
                closed < message + within,
                "closed after {closed:?}, its message sent after {message:?}"
            );
        }
    }
    until_none_under_way(&mut host);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
}

/// A run takes at most [`PER_ADDRESS`] handshakes from one address at once, and closes the rest
/// as they come.
///
/// First messages played again fill the address's places. Each holds its place no longer than the
/// deadline, because none can seal a first frame. Once the places are free, a joiner joins.
#[test]
fn a_run_takes_at_most_its_cap_of_handshakes_from_one_address() {
    use std::io::Write as _;

    let _real_time = crate::testing::real_time();
    let within = Duration::from_secs(4);
    let _shake = Shake::new(within);
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let address = host.net().listening.expect("listening");
    let first = recorded_first_message();
    let held: Vec<TcpStream> = (0..PER_ADDRESS)
        .map(|_| played_again(address, &first))
        .collect();
    for _ in 0..4 {
        // A connection taken answers its first message. One refused is closed as it comes, which
        // can fail the write.
        let mut past = TcpStream::connect(address).expect("connected");
        let _ = past.write_all(&first);
        let mut answer = [0; 1];
        let timed = past.set_read_timeout(Some(PATIENCE));
        let answered = timed.is_ok() && matches!(past.read(&mut answer), Ok(1));
        assert!(!answered, "a connection past the cap was taken");
    }
    // One taken would hold a place until the host's next turn.
    assert_eq!(under_way(&mut host), [PER_ADDRESS, 0]);
    for replay in &held {
        let closed = closes(replay, within + PATIENCE);
        assert!(closed, "a replay held its place past its time");
    }
    until_none_under_way(&mut host);
    let logged = crate::testing::logged();
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(!codes.iter().any(|code| code == "net.refused"), "{codes:?}");
}

/// A joiner refused at the cap of handshakes joins once the places are free.
///
/// Its host closes its connection as it comes, as for a run without the code. The joiner tries
/// again after [`REFUSED`], by when the silent connections that held the places have had their
/// time. The host takes no turn before the joiner is refused, so they hold the places till then.
#[test]
fn a_joiner_refused_at_the_cap_joins_once_places_free() {
    let _real_time = crate::testing::real_time();
    let within = Duration::from_millis(1500);
    let _shake = Shake::new(within);
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let address = host.net().listening.expect("listening");
    let silent: Vec<TcpStream> = (0..PER_ADDRESS)
        .map(|_| TcpStream::connect(address).expect("connected"))
        .collect();
    let mut joiner = Peer::joiner(&mut host);
    let start = Instant::now();
    while !matches!(joiner.phase(), Some(SessionPhase::Refused { .. })) {
        assert!(start.elapsed() < PATIENCE, "never refused");
        joiner.turn();
        let link = &joiner.net().link;
        assert!(link.is_none(), "the joiner was taken past the cap");
        thread::sleep(Duration::from_millis(1));
    }
    join(&mut host, &mut joiner);
    drop(silent);
}

/// A flood of connections that close at once logs their refusals at a bounded rate.
///
/// So connecting and closing in a loop can't grow the log to its end. The count is the bucket's,
/// because the thread that accepts logs the connections past [`PER_ADDRESS`], and this thread's
/// capture holds none of those.
#[test]
fn a_flood_of_failed_handshakes_logs_within_a_rate() {
    let _real_time = crate::testing::real_time();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let address = host.net().listening.expect("listening");
    let refused = |host: &mut Peer| match &host.net().find {
        super::lockstep::Find::Host(accepted) => accepted.refusals_logged() as usize,
        super::lockstep::Find::Join { .. } => panic!("a host"),
    };
    let start = Instant::now();
    // Fewer than the 128 connections that wait at a listener while its thread is starved.
    for _ in 0..100 {
        drop(TcpStream::connect(address).expect("connected"));
        host.turn();
    }
    while refused(&mut host) < 10 {
        assert!(start.elapsed() < PATIENCE, "never refused");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    // The host accepts connections in order, so it has taken or refused all those before a joiner.
    until_none_under_way(&mut host);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    until_none_under_way(&mut host);
    let refused = refused(&mut host);
    let most = 11 + start.elapsed().as_secs() as usize;
    assert!(
        refused <= most,
        "{refused} refusals logged, of at most {most}"
    );
}

/// A second joiner the host refuses keeps none of its threads, however it trickles bytes.
///
/// A refused link's reading thread reads until the other end closes, or until nothing comes for
/// twice [`LOST`]. The host shuts the connection once the refusal is written. So a first frame that
/// ends no line, then bytes now and then, draw a reset instead of keeping a thread and a socket of
/// the host's.
#[test]
fn a_second_joiner_refused_keeps_none_of_the_host_s_threads() {
    let _real_time = crate::testing::real_time();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let (mut taken, mut sealer) = stranger(&mut host);
    sealer.write(&mut taken, b"k\n").expect("said it's there");
    until_taken(&mut host);
    let (mut refused, keys) = keyed_stranger(&mut host);
    let mut sealer = Sealer::new(Arc::clone(&keys));
    refused.set_read_timeout(Some(PATIENCE)).expect("a timeout");
    sealer.write(&mut refused, b"k").expect("began a line");
    let last = last_line(&refused, keys, || host.turn());
    assert!(last.starts_with("refused "), "the last line came: {last}");
    let reset = resets(&refused);
    assert!(reset, "the host kept reading a joiner it refused");
}

/// Turns `host` until it has taken a connection as its joiner's link.
fn until_taken(host: &mut Peer) {
    let start = Instant::now();
    while host.net().link.is_none() {
        assert!(start.elapsed() < PATIENCE, "never taken");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
}

/// A joiner the host loses keeps none of the host's threads or sockets, however it trickles bytes.
///
/// Here it says no hello in time. The host shuts the connection as it loses the joiner, so bytes
/// after draw a reset.
#[test]
fn a_lost_joiner_keeps_none_of_its_host_s_threads() {
    let _real_time = crate::testing::real_time();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let (mut joiner, mut sealer) = stranger(&mut host);
    sealer.write(&mut joiner, b"k\n").expect("said it's there");
    until_taken(&mut host);
    test_clock().advance(HELLO);
    until_closed(&joiner, || host.turn());
    assert!(host.net().link.is_none(), "the host kept the joiner");
    let reset = resets(&joiner);
    assert!(reset, "the host kept reading a joiner it lost");
}

/// A joiner whose hello the host refuses reads why, and keeps none of the host's threads.
///
/// The host shuts only the reading side of a joiner it refuses. Its link's writing thread writes
/// what was sent before, then the refusal, then shuts the sending side. Here 16 MiB were sent
/// before the hello, more than the connection holds unread. So the writing thread is still writing
/// as the host refuses the joiner, and shutting both sides would lose the refusal.
#[test]
fn a_refused_joiner_reads_why_and_keeps_none_of_its_host_s_threads() {
    use std::io::BufReader;

    let _real_time = crate::testing::real_time();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let (mut joiner, keys) = keyed_stranger(&mut host);
    let mut sealer = Sealer::new(Arc::clone(&keys));
    sealer.write(&mut joiner, b"k\n").expect("said it's there");
    until_taken(&mut host);
    let line = format!("{}\n", "x".repeat((1 << 16) - 1));
    for _ in 0..256 {
        host.net().send(line.clone());
    }
    let net = host.net();
    let said = hello(
        net.protocol(),
        net.app,
        "another-build",
        &net.layers,
        &net.data,
        9,
    );
    // Before the host can reset the connection: macOS then refuses to set options.
    joiner.set_read_timeout(Some(LOST)).expect("a timeout");
    sealer
        .write(&mut joiner, said.as_bytes())
        .expect("said hello");
    let start = Instant::now();
    while host.net().link.is_some() {
        assert!(start.elapsed() < PATIENCE, "never refused");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    let mut reading = Opened::new(BufReader::new(&joiner), keys);
    let mut last = String::new();
    while let Ok(Some(line)) = read_line(&mut reading, MAX_LINE) {
        last = line;
    }
    let shown = &last[..last.len().min(40)];
    assert!(last.starts_with("refused "), "the last line came: {shown}");
    let reset = resets(&joiner);
    assert!(reset, "the host kept reading a joiner it refused");
}

/// A joiner that says hello again is lost, and keeps none of the host's threads, however slowly it
/// reads.
///
/// A joiner says hello once a link. So no refusal follows the world its host queued: a refused
/// link's writing thread writes all that was queued, for as long as the joiner reads. Nor does a
/// hello of the host's own build queue the world again. Here 32 MiB wait to be written. Once its
/// host has lost it, the joiner reads 64 KiB, waits a second, then reads all that comes: only what
/// the connection held as the host shut it.
#[test]
fn a_joiner_that_says_hello_again_keeps_none_of_its_host_s_threads() {
    let _real_time = crate::testing::real_time();
    let queued = 32 << 20;
    for build in ["another-build", BUILD] {
        let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
        let (mut joiner, keys) = keyed_stranger(&mut host);
        let net = host.net();
        let said = |build: &str| hello(net.protocol(), net.app, build, &net.layers, &net.data, 9);
        let (first, again) = (said(&net.build), said(build));
        let mut sealer = Sealer::new(keys);
        sealer
            .write(&mut joiner, first.as_bytes())
            .expect("said hello");
        let start = Instant::now();
        while host.net().from.is_none() {
            assert!(start.elapsed() < PATIENCE, "no world went");
            host.turn();
            thread::sleep(Duration::from_millis(1));
        }
        // Stands for a large world, queued faster than the joiner reads.
        let line = format!("{}\n", "x".repeat((1 << 16) - 1));
        for _ in 0..queued >> 16 {
            host.net().send(line.clone());
        }
        // Before the host can reset the connection: macOS then refuses to set options.
        joiner.set_read_timeout(Some(PATIENCE)).expect("a timeout");
        sealer
            .write(&mut joiner, again.as_bytes())
            .expect("said hello again");
        let start = Instant::now();
        while host.net().link.is_some() {
            let kept = start.elapsed() >= PATIENCE;
            assert!(
                !kept,
                "the host kept a joiner that said hello again, of {build}"
            );
            host.turn();
            thread::sleep(Duration::from_millis(1));
        }
        let mut bytes = vec![0; 1 << 16];
        let mut read = joiner.read(&mut bytes).unwrap_or(0);
        thread::sleep(Duration::from_secs(1));
        let start = Instant::now();
        loop {
            match joiner.read(&mut bytes) {
                Ok(0) => break,
                Ok(size) => read += size,
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    panic!("the host's end stayed open, of {build}");
                }
                Err(_) => break,
            }
            assert!(start.elapsed() < PATIENCE, "{read} bytes came");
        }
        assert!(
            read < queued,
            "the host wrote {read} bytes to a joiner it lost, of {build}"
        );
    }
}

/// A host the joiner loses keeps none of the joiner's threads or sockets, however it trickles
/// bytes.
///
/// Here a host answers the hello with a world line that names nothing, then sends a byte now and
/// then. The joiner shuts the connection as it loses the host, so those bytes draw a reset. It
/// connects again at once, so each link it kept would add a thread and a socket.
#[test]
fn a_lost_host_keeps_none_of_its_joiner_s_threads() {
    let _real_time = crate::testing::real_time();
    let (listener, mut joiner) = joining();
    let (mut stream, mut sealer) = taken(&listener, || {
        joiner.turn(0);
    });
    sealer.write(&mut stream, b"world\n").expect("written");
    until_closed(&stream, || {
        joiner.turn(0);
    });
    assert!(joiner.link.is_none(), "the joiner kept its host");
    let reset = resets(&stream);
    assert!(reset, "the joiner kept reading a host it lost");
}

/// A listener for a test's own host, and a joiner of it.
fn joining() -> (std::net::TcpListener, Lockstep) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listening");
    let at = listener.local_addr().expect("an address").to_string();
    let net = Net::Join(Endpoint::Address(at));
    let mut joiner = Lockstep::start(&net, TESTED, "Tested", BUILD, &["Game"]).expect("started");
    joiner.clock = test_clock();
    (listener, joiner)
}

/// A host that can't make a link's hangup, such as with no descriptors left, takes no link.
///
/// It drops the connection with `net.link`, as a server does. So no link's threads outlast the
/// link unshut. A joiner joins once hangups can be made.
#[test]
fn a_host_that_can_t_make_a_hangup_takes_no_link() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let failing = HangupsFail::new();
    let (mut stranger, mut sealer) = stranger(&mut host);
    sealer
        .write(&mut stranger, b"k\n")
        .expect("said it's there");
    until_closed(&stranger, || host.turn());
    assert!(host.net().link.is_none(), "taken without a hangup");
    assert!(logged.codes.try_iter().any(|code| code == "net.link"));
    drop(failing);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
}

/// A joiner that can't make its link's hangup, such as with no descriptors left, takes no link.
///
/// It drops the connection with `net.link`, and connects again.
#[test]
fn a_joiner_that_can_t_make_a_hangup_takes_no_link() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (listener, mut joiner) = joining();
    let failing = HangupsFail::new();
    let (stream, _) = taken(&listener, || {
        joiner.turn(0);
    });
    until_closed(&stream, || {
        joiner.turn(0);
    });
    assert!(joiner.link.is_none(), "taken without a hangup");
    assert!(logged.codes.try_iter().any(|code| code == "net.link"));
    drop(failing);
    let (stream, _) = taken(&listener, || {
        joiner.turn(0);
    });
    let start = Instant::now();
    while joiner.link.is_none() {
        assert!(start.elapsed() < PATIENCE, "never linked");
        joiner.turn(0);
        thread::sleep(Duration::from_millis(1));
    }
    drop(stream);
}

/// A line as long as [`MAX_LINE`] is read.
///
/// A longer one drops the connection before its hello, freeing the joiner's place. A connection
/// that never ends its line sends one.
#[test]
fn a_line_past_the_most_drops_its_connection() {
    let _real_time = crate::testing::real_time();
    let mut most = vec![b'x'; MAX_LINE];
    most.push(b'\n');
    let read = read_line(&mut &most[..], MAX_LINE).expect("a line");
    assert_eq!(read.map(|line| line.len()), Some(MAX_LINE));

    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let (mut stranger, mut sealer) = stranger(&mut host);
    // Written while the host reads it, and the connection held open after.
    let writer = thread::spawn(move || {
        let _ = sealer.write(&mut stranger, &vec![b'x'; MAX_LINE + 1]);
        stranger
    });
    let start = Instant::now();
    while !logged.codes.try_iter().any(|code| code == "net.lost") {
        assert!(
            start.elapsed() < PATIENCE,
            "the connection was never dropped"
        );
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    let _stranger = writer.join().expect("written");
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
}

/// A connection that says no hello within [`HELLO`] of the host taking it is lost.
///
/// That frees the joiner's place. The host takes it once its first frame opens, here a `k`.
#[test]
fn a_connection_that_says_no_hello_is_lost() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let clock = test_clock();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let (mut stranger, mut sealer) = stranger(&mut host);
    sealer
        .write(&mut stranger, b"k\n")
        .expect("said it's there");
    until_taken(&mut host);
    clock.advance(HELLO - Duration::from_millis(1));
    host.turn();
    assert!(host.net().link.is_some(), "kept until its hello's time");
    clock.advance(Duration::from_millis(1));
    host.turn();
    assert!(host.net().link.is_none());
    assert!(logged.codes.try_iter().any(|code| code == "net.lost"));
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
}

/// A peer that says hello and then nothing (cut off, or stopped in a debugger) is lost.
///
/// It is lost once nothing has come by its link for [`LOST`], and the host plays on alone. Until
/// then it's kept.
#[test]
fn a_peer_nothing_comes_from_is_lost() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let clock = test_clock();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let (mut stranger, mut sealer) = stranger(&mut host);
    let net = host.net();
    let line = hello(
        net.protocol(),
        net.app,
        &net.build,
        &net.layers,
        &net.data,
        9,
    );
    sealer
        .write(&mut stranger, line.as_bytes())
        .expect("said hello");
    let start = Instant::now();
    while host.net().from.is_none() {
        assert!(start.elapsed() < PATIENCE, "never taken");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    clock.advance(LOST - Duration::from_millis(1));
    host.turn();
    assert!(host.net().link.is_some(), "kept until its silence");
    clock.advance(Duration::from_millis(1));
    host.turn();
    assert!(host.net().link.is_none(), "lost at its silence");
    assert!(logged.codes.try_iter().any(|code| code == "net.lost"));
    let at = host.next;
    for _ in 0..10 {
        host.turn();
    }
    assert!(host.next > at, "the host plays on alone");
}

/// A peer whose frames are held longer than its link's silence is kept by its link's thread.
///
/// Its frames may be held at a script's breakpoint, or while loading. It is kept because its link's
/// writing thread says it's there while frames are held. The peers go on in step once its frames
/// resume, even after longer than a proof of an address lasts
/// ([`CONSENT_EXPIRY`](path::CONSENT_EXPIRY)).
#[test]
fn a_peer_whose_frames_are_held_is_kept_by_its_link_s_thread() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let _held = Held::new(|| true);
    let clock = test_clock();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 10);
    // The joiner's thread writes a `k` after each `KEEP`. The host's clock passes as long for each.
    let silence = KEEP * 5 / 2;
    host.net().link.as_mut().expect("a link").silence = silence;
    let read = |host: &mut Peer| {
        let link = host.net().link.as_ref().expect("the joiner was lost");
        link.traffic.read.load(Ordering::Relaxed)
    };
    for _ in 0..4 {
        let (start, had) = (Instant::now(), read(&mut host));
        clock.advance(KEEP);
        while read(&mut host) == had {
            assert!(start.elapsed() < PATIENCE, "the joiner's thread went quiet");
            host.turn();
            thread::sleep(Duration::from_millis(1));
        }
    }
    let long = path::CONSENT_EXPIRY + path::PUNCH + KEEP;
    host.net().link.as_mut().expect("a link").silence = long * 2;
    for _ in 0..long.as_secs() {
        clock.advance(Duration::from_secs(1));
        host.turn();
    }
    assert!(host.net().link.is_some(), "the joiner was lost");
    play(&mut host, &mut joiner, 10);
    let at = sent(&mut host, &mut joiner) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.score(), joiner.score());
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(!codes.iter().any(|code| code == "net.lost"), "{codes:?}");
}

/// A peer whose main thread hangs while its link's threads run is lost, like one that stopped.
///
/// Its link's writing thread says it's there only while its frames count on. So it is lost once
/// nothing has come for the link's silence, and the host plays on alone.
#[test]
fn a_peer_whose_main_thread_hangs_is_lost() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let _held = Held::new(|| false);
    // In real time, as its writing thread says it's there.
    let game = Game {
        clock: Some(Clock::default()),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let hung = Instant::now();
    play(&mut host, &mut joiner, 10);
    let silence = KEEP * 5 / 2;
    host.net().link.as_mut().expect("a link").silence = silence;
    while host.net().link.is_some() {
        assert!(hung.elapsed() < PATIENCE, "never lost");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(hung.elapsed() >= silence, "kept until its silence");
    assert!(logged.codes.try_iter().any(|code| code == "net.lost"));
    let at = host.next;
    for _ in 0..10 {
        host.turn();
    }
    assert!(host.next > at, "the host plays on alone");
}

/// Returns the refusal the joiner received. Each peer must log its own refusal once.
fn refused_joiner(build: &str, data: &str) -> Arc<str> {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let address = host.net().listening.expect("listening").to_string();
    let layers = host.net().layers.clone();
    let layers: Vec<&str> = layers.split(' ').collect();
    let join = Net::Join(Endpoint::Address(address));
    let mut other = Lockstep::start(&join, TESTED, "Tested", build, &layers).expect("started");
    data.clone_into(&mut other.data);
    let refusals = || {
        logged
            .codes
            .try_iter()
            .filter(|code| code == "net.refused")
            .count()
    };
    let (mut hosting, mut joining) = (0, 0);
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < PATIENCE, "never refused");
        host.turn();
        hosting += refusals();
        other.turn(0);
        joining += refusals();
        if let SessionPhase::Refused { why } = other.phase() {
            assert_eq!((hosting, joining), (1, 1), "{why}");
            assert!(other.link.is_none() && host.net().link.is_none());
            return why;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// A joiner of another build is refused, because its simulation may differ.
///
/// The refusal of its hello names both builds. A build of the same source and another package is
/// refused too.
#[test]
fn a_joiner_of_another_build_is_refused() {
    let ours = [
        LOCKSTEP,
        "Tested",
        &engine(),
        "0123456789abcdef",
        "Game",
        "-",
    ];
    let theirs = hello(ours[0], ours[1], "fedcba9876543210", ours[4], ours[5], 9);
    let why = port_of(theirs.trim_end(), ours, "the host").expect_err("refused");
    assert!(
        why.contains("build fedcba9876543210") && why.contains("build 0123456789abcdef"),
        "{why}"
    );

    let other = "0123456789abcdef-0000000000000000";
    let why = refused_joiner(other, "-");
    assert!(why.contains(BUILD) && why.contains(other), "{why}");
}

/// A joiner whose mods' data differs from its host's is refused, as another build is.
///
/// Its recipes and machines would differ, so its ticks would. A joiner runs its host's mods, so
/// only data both peers' mods declare can differ.
#[test]
fn a_joiner_of_other_mods_data_is_refused() {
    let data = "00000000000000ff";
    let ours = [LOCKSTEP, "Tested", &engine(), BUILD, "Game", data];
    let theirs = hello(ours[0], ours[1], ours[3], ours[4], "-", 9);
    let why = port_of(theirs.trim_end(), ours, "the host").expect_err("refused");
    assert!(why.contains(data), "{why}");

    let why = refused_joiner(BUILD, data);
    assert!(why.contains(data), "{why}");
}

/// A run that names its source is named by its source and its package's bytes.
///
/// So two runs of one source and package are alike wherever their packages are, and a run of
/// another package isn't. A run that reads the disk is named only by its source. Its hello names
/// the run this way, not by its executable's digest.
#[test]
fn a_run_naming_its_source_is_named_by_it_and_its_package() {
    use crate::package::{Kind, Package, Writer};

    let dir = std::env::temp_dir().join(format!("gg-net-build-{}", std::process::id()));
    let files = |name: &str, scene: &[u8]| {
        let mut writer = Writer::new(".", Some("scenes/arena.ron"), None);
        (writer.add("scenes/arena.ron", None, Kind::File, scene.to_vec())).expect("added");
        let path = dir.join(name).join("game.ggpk");
        writer.write(&path).expect("written");
        let package = Package::open(&path).expect("opened");
        Files::package(Arc::new(package), dir.join(name))
    };
    let source = Some("3f8a6c2e9b1d4057");
    let named = |files| Build { source, files }.name().expect("named");
    let ours = files("ours", b"(speed: 2)");
    let bytes = std::fs::read(dir.join("ours").join("game.ggpk")).expect("read");
    let digest = crate::ecs::bytes_digest(&bytes);
    assert_eq!(
        named(ours.clone()),
        format!("3f8a6c2e9b1d4057-{digest:016x}")
    );
    let apart = named(files("apart", b"(speed: 2)"));
    assert_eq!(apart, named(ours.clone()), "the same bytes elsewhere");
    let theirs = named(files("theirs", b"(speed: 3)"));
    assert_ne!(theirs, named(ours.clone()), "another scene");
    assert_eq!(named(Files::default()), "3f8a6c2e9b1d4057--");
    let unnamed = Build::default().name().expect("named");
    assert_eq!(unnamed, executable().expect("digested"));

    let net = Net::Host(crate::args::Listen::at("127.0.0.1:0"));
    let build = Build {
        source,
        files: ours,
    };
    let session = Session::start(&net, TESTED.into(), "Tested", &build, &[]).expect("started");
    let Session::Peer(peer) = &session else {
        panic!("a peer");
    };
    assert_eq!(peer.build, format!("3f8a6c2e9b1d4057-{digest:016x}"));
    // Closed first, because Windows removes no open file.
    drop((session, build));
    std::fs::remove_dir_all(&dir).expect("removed");
}

/// A peer's command naming the other's player is refused by both peers.
///
/// The peers go on in step. The peer's command for its own player applies.
#[test]
fn a_peer_s_command_for_the_other_s_player_is_refused_by_both() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    joiner.stack_commands(Command::Add {
        player: 0,
        points: 100,
    });
    joiner.stack_commands(Command::Add {
        player: 1,
        points: 10,
    });
    let at = sent(&mut host, &mut joiner) + 2;
    meet(&mut host, &mut joiner, at);
    assert_eq!((host.score(), joiner.score()), ([0, 10], [0, 10]));
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let refused = codes.iter().filter(|code| *code == "net.bad_command");
    assert_eq!(refused.count(), 2, "one by each peer: {codes:?}");
    assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
}

/// A command naming another player at any depth is refused. One naming only its own, or none, is
/// taken.
///
/// A player is named by a field `player` holding an integer, or an option or one-field tuple struct
/// of one. The field may be the command's own, or a struct's, variant's, list's or option's within
/// it.
#[test]
fn a_command_naming_another_player_at_any_depth_is_refused() {
    let order = |player: Value| {
        let points = ("points".into(), Value::UInt(3));
        Value::Struct(vec![("player".into(), player), points])
    };
    let held = |name: &'static str, value: Value| vec![(name.into(), value)];
    let wraps: [&dyn Fn(Value) -> Value; 5] = [
        &|order| order,
        &|order| Value::Variant("Act".into(), held("0", order)),
        &|order| {
            let all = Value::List(vec![Value::Struct(Vec::new()), order]);
            Value::Variant("Orders".into(), held("all", all))
        },
        &|order| {
            let act = Value::Variant("Act".into(), held("order", order));
            Value::Option(Some(Box::new(act)))
        },
        &|order| Value::Struct(held("by", Value::Struct(held("seat", order)))),
    ];
    let names = |n: u8| {
        [
            Value::UInt(u64::from(n)),
            Value::Int(i64::from(n)),
            Value::Option(Some(Box::new(Value::UInt(u64::from(n))))),
            Value::Struct(held("0", Value::UInt(u64::from(n)))),
        ]
    };
    for wrap in wraps {
        for (own, other) in names(1).into_iter().zip(names(0)) {
            let own = wrap(order(own));
            assert!(steers_its_own(&own, 1).is_ok(), "{own:?}");
            let other = wrap(order(other));
            let refused = steers_its_own(&other, 1).expect_err("refused");
            assert_eq!(refused.code(), "net.bad_command", "{other:?}");
        }
    }
    // A field `player` of no integer names no player.
    for none in [
        Value::Option(None),
        Value::String("0".into()),
        Value::F32(0.0),
    ] {
        assert!(steers_its_own(&order(none), 1).is_ok());
    }
    // Its own player named first and another after is refused all the same.
    let both = Value::List(vec![order(Value::UInt(1)), order(Value::UInt(0))]);
    let both = Value::Variant("All".into(), held("0", both));
    assert!(steers_its_own(&both, 1).is_err());
}

/// A joiner's UI press is read by both peers' ticks as player 1's. Its press naming the host's
/// player is refused by both.
#[test]
fn a_joiner_s_ui_press_is_read_by_both_peers_as_its_player_s() {
    use crate::player_input::PlayerInput;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let press = |player| PlayerInput::Pressed {
        player,
        ui: "menu".to_owned(),
        node: "play".to_owned(),
    };
    joiner.cx.player.queued.extend([press(0), press(1)]);
    // A command of the game's own, so `sent` waits for the inputs to go out.
    joiner.stack_commands(Command::Add {
        player: 1,
        points: 10,
    });
    let at = sent(&mut host, &mut joiner) + 2;
    meet(&mut host, &mut joiner, at);
    assert_eq!((host.score(), joiner.score()), ([0, 1_010], [0, 1_010]));
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let refused = codes.iter().filter(|code| *code == "net.bad_command");
    assert_eq!(refused.count(), 2, "one by each peer: {codes:?}");
    assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
}

/// Actions hold on both peers from tick to tick, each as its player's.
///
/// The host's action, held as the joiner joins, holds in the joiner's world too. The joiner's
/// holds as player 1's until it lets go. Its action naming the host's player is refused by both.
#[test]
fn actions_hold_on_both_peers_as_their_player_s() {
    use crate::player_input::PlayerInput;
    use gg_core::math::Vec2;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let walk = |player, x| PlayerInput::Action {
        player,
        action: "Walk".into(),
        value: Vec2::new(x, 0.0),
    };
    let mut host = Peer::host(Context::seeded(1), Game::default(), 0);
    host.cx.player.queued.push(walk(0, 1.0));
    // The action applies at the tick the input delay puts it at.
    while host.score()[0] < 2 {
        assert!(host.next < 100, "the host never walked");
        host.turn();
    }
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    joiner.cx.player.queued.extend([walk(0, 0.0), walk(1, 1.0)]);
    joiner.stack_commands(Command::Add {
        player: 1,
        points: 0,
    });
    let at = sent(&mut host, &mut joiner) + 4;
    meet(&mut host, &mut joiner, at);
    joiner.cx.player.queued.push(walk(1, 0.0));
    joiner.stack_commands(Command::Add {
        player: 1,
        points: 0,
    });
    let at = sent(&mut host, &mut joiner) + 2;
    meet(&mut host, &mut joiner, at);
    let ([host_walked, walked], from) = (host.score(), host.next);
    let at = host.next.max(joiner.next) + 4;
    meet(&mut host, &mut joiner, at);
    assert!(walked >= 4, "the joiner walked {walked} ticks");
    let ticks = u32::try_from(host.next - from).expect("a few ticks");
    assert_eq!(
        host.score(),
        [host_walked + ticks, walked],
        "the host walks on"
    );
    assert_eq!(host.score(), joiner.score());
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let refused = codes.iter().filter(|code| *code == "net.bad_command");
    assert_eq!(refused.count(), 2, "one by each peer: {codes:?}");
    assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
}

/// Offered edits and scene saves apply on both peers before the same tick.
///
/// Here the joiner offers an edit, and a scene file the host's game loaded is saved. Each is
/// answered to its offerer. The joiner doesn't look at files. It applies the save like the host
/// does, and keeps the file's text.
#[cfg(feature = "dev")]
#[test]
fn offered_edits_and_scene_saves_apply_on_both_peers() {
    use std::fs;

    use crate::Transform;
    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let dir = Scratch::new("net-scene");
    fs::create_dir_all(dir.0.join("scenes")).expect("a directory");
    let path = dir.0.join("scenes").join("level.ron");
    // Seeded apart from the peers, because their worlds would have its entity's ID already.
    let mut file = World::seeded(3);
    let a = file.spawn(Transform::IDENTITY);
    fs::write(&path, file.save_scene(&[a]).expect("saved")).expect("written");
    let game = Game {
        scene: Some(path.clone()),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1).root(&dir.0), game, 10);
    // The joiner's files are at their authors' paths under its own root, here the host's.
    let mut joiner = Peer::joiner_in(&mut host, Context::seeded(2).root(&dir.0));
    join(&mut host, &mut joiner);
    assert_eq!(joiner.cx.scene.scenes.files, host.cx.scene.scenes.files);

    let edit = joiner.set("agent", 0, 1000);
    let ticket = joiner.net().offer(edit);
    until(&mut host, &mut joiner, |_, joiner| {
        joiner.net().is_done(ticket)
    });
    let (_, done) = joiner.net().done(ticket).expect("done");
    assert!(matches!(done, Ok(Done::Applied(_))), "{done:?}");
    let at = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.score(), [1000, 0]);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());

    // Saved before either peer's first look. That look finds the file changed from the text it
    // loaded as.
    let moved = Transform {
        translation: DVec3::new(1.0, 2.0, 3.0),
        ..Transform::IDENTITY
    };
    file.insert(a, moved).expect("alive");
    let saved = file.save_scene(&[a]).expect("saved");
    fs::write(&path, &saved).expect("written");
    crate::scene_files::look_now(&mut joiner.cx, &mut joiner.stack);
    assert!(joiner.net().offered.is_empty());
    crate::scene_files::look_now(&mut host.cx, &mut host.stack);
    assert_eq!(host.net().offered.len(), 1);
    let at = |peer: &Peer| *peer.cx.world().query::<&Transform>().next().expect("one");
    until(&mut host, &mut joiner, |host, joiner| {
        at(host) == moved && at(joiner) == moved
    });
    let met = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, met);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    for peer in [&host, &joiner] {
        assert_eq!(&*peer.cx.scene.scenes.files[0].text, saved);
        let logs = peer.cx.scene.authors.logs(peer.cx.world());
        let authors: Vec<&str> = logs.map(|(author, _)| author).collect();
        assert!(authors.contains(&"scenes/level.ron"), "{authors:?}");
    }

    // A save the host itself wrote, of a scene the worlds hold already, sets back neither.
    let transform = file.get_mut::<Transform>(a).expect("alive");
    transform.translation.x = 5.0;
    let wrote = file.save_scene(&[a]).expect("saved");
    let author = "scenes/level.ron".to_owned();
    host.net().offer_save(author, wrote.clone(), Some(0));
    until(&mut host, &mut joiner, |host, joiner| {
        [host, joiner].map(|peer| *peer.cx.scene.scenes.files[0].text == wrote) == [true; 2]
    });
    let met = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, met);
    assert_eq!((at(&host), at(&joiner)), (moved, moved));
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
}

/// A joiner runs its host's scripts, at any content of its own files.
///
/// The scripts come with the host's world. Only the host looks at a script's save. The save
/// reloads on both peers before the same tick.
#[cfg(feature = "dev")]
#[test]
fn a_joiner_runs_its_host_s_scripts_which_reload_on_both_peers_as_they_re_saved() {
    use std::fs;

    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let spin = |fields: &str, step: u32| {
        format!(
            "local Spin = gg.declare(\"Spin\", {{ count = 0{fields} }})\n\
                 function Spin.tick(entity, dt)\n\
                     entity[Spin.count] = entity[Spin.count] + {step}\n\
                 end\n\
                 return Spin\n"
        )
    };
    let game = |name: &str, text: &str| {
        let dir = Scratch::new(name);
        fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
        let path = dir.0.join("scripts").join("spin.luau");
        fs::write(&path, text).expect("written");
        let scripts = crate::Scripts::new().expect("Luau starts");
        let game = Game {
            script: Some((scripts, path.clone())),
            ..Game::default()
        };
        (dir, path, game)
    };
    let (host_dir, path, ours) = game("net-script-host", &spin("", 1));
    let mut host = Peer::host(Context::seeded(1).root(&host_dir.0), ours, 10);
    let (joiner_dir, _, theirs) = game("net-script-joiner", &spin("", 100));
    let address = host.net().listening.expect("listening").to_string();
    let cx = Context::seeded(2).root(&joiner_dir.0);
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        cx,
        theirs,
    );
    join(&mut host, &mut joiner);
    assert_eq!(
        joiner.cx.script.hosts.applied(),
        host.cx.script.hosts.applied()
    );
    let at = host.next.max(joiner.next) + 5;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());

    // Saved with one more field. The joiner doesn't look for it.
    let saved = spin(", turned = true", 2);
    fs::write(&path, &saved).expect("written");
    crate::luau::look(&mut joiner.cx, &mut joiner.stack);
    assert!(joiner.net().offered.is_empty());
    crate::luau::look(&mut host.cx, &mut host.stack);
    assert_eq!(host.net().offered.len(), 1);
    let turned = |peer: &Peer| {
        let world = peer.cx.world();
        let spun = world.entities(Some("Spin")).expect("a type").next();
        world
            .get_field(spun.expect("one"), "Spin", "turned")
            .is_ok()
    };
    until(&mut host, &mut joiner, |host, joiner| {
        turned(host) && turned(joiner)
    });
    let met = host.next.max(joiner.next) + 5;
    meet(&mut host, &mut joiner, met);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let applied = vec![("scripts/spin.luau".to_owned(), saved)];
    assert_eq!(host.cx.script.hosts.applied(), applied);
    assert_eq!(joiner.cx.script.hosts.applied(), applied);
}

/// A joiner without `dev` refuses a host whose scripts differ from its own.
///
/// It refuses before it takes anything of the host's world, so its scripts stay its own and its
/// saves file stays writable. It says why (`net.scripts_differ`), and tries again only after
/// [`REFUSED`], as a joiner its host refused does. Its host's text never runs as its game code.
#[cfg(not(feature = "dev"))]
#[test]
fn a_joiner_without_dev_refuses_a_host_whose_scripts_differ() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (host_dir, ours) = Game::scripted("net-foreign-scripts-host", &spin(100, false));
    let mut host = Peer::host(Context::seeded(1).root(&host_dir.0), ours, 10);
    let (joiner_dir, theirs) = Game::scripted("net-foreign-scripts-joiner", &spin(1, false));
    let address = host.net().listening.expect("listening").to_string();
    let joining = Net::Join(crate::args::Endpoint::Address(address));
    let mut joiner = Peer::new(&joining, Context::seeded(2).root(&joiner_dir.0), theirs);
    let own = joiner.cx.script.hosts.applied();
    let refused = |peer: &Peer| matches!(peer.phase(), Some(SessionPhase::Refused { .. }));
    let start = Instant::now();
    while !refused(&joiner) {
        assert!(start.elapsed() < PATIENCE, "{:?}", joiner.phase());
        host.stack.net_turn(&mut host.cx, host.next);
        joiner.turn();
        pause(&mut host);
    }
    let Some(SessionPhase::Refused { why }) = joiner.phase() else {
        unreachable!("refused")
    };
    assert!(why.contains("scripts/spin.luau"), "{why}");
    assert_eq!(joiner.cx.script.hosts.applied(), own);
    assert!(!joiner.cx.session.took_world);
    // Turned a fifth of a second more, it doesn't try again.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(200) {
        host.stack.net_turn(&mut host.cx, host.next);
        joiner.turn();
        pause(&mut host);
    }
    assert!(refused(&joiner), "{:?}", joiner.phase());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let differ = codes.iter().filter(|code| *code == "net.scripts_differ");
    assert_eq!(differ.count(), 1, "{codes:?}");
}

/// A joiner's edits of a script's or a scene file's text, its renewal and its scene file's save are
/// refused on both peers, because only the host watches files. So a joiner's text never runs as
/// its host's game code, which could write the host's saves file.
///
/// Such an edit is refused before the textures it names load.
#[cfg(feature = "dev")]
#[test]
fn a_joiner_s_host_only_edits_and_saves_are_refused_on_both_peers() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (host_dir, ours) = Game::scripted("net-script-edit-host", &spin(1, false));
    let mut host = Peer::host(Context::seeded(1).root(&host_dir.0), ours, 10);
    let (joiner_dir, theirs) = Game::scripted("net-script-edit-joiner", &spin(1, false));
    let address = host.net().listening.expect("listening").to_string();
    let cx = Context::seeded(2).root(&joiner_dir.0);
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        cx,
        theirs,
    );
    join(&mut host, &mut joiner);
    let applied = host.cx.script.hosts.applied();
    let scene = || ("scenes/main.ron".to_owned(), "(entities: {})".to_owned());
    let edits = [
        Edit::Script {
            path: "scripts/spin.luau".to_owned(),
            text: spin(100, true),
        },
        Edit::Scene {
            path: scene().0,
            text: scene().1,
        },
        Edit::Renew,
    ];
    let tickets: Vec<_> = (edits.into_iter())
        .map(|edit| joiner.net().offer(edit))
        .collect();
    let (author, text) = scene();
    joiner.net().offer_save(author, text, None);
    until(&mut host, &mut joiner, |_, joiner| {
        tickets.iter().all(|&ticket| joiner.net().is_done(ticket))
    });
    for &ticket in &tickets {
        let (_, done) = joiner.net().done(ticket).expect("done");
        assert_eq!(
            done.err().map(|error| error.code().as_str()),
            Some("net.bad_command")
        );
    }
    // A forged edit naming a texture, which the host would load as a stand-in. It's for a tick 16
    // past the joiner's inputs sent, which it marks whole, so the host takes it. Inputs coming
    // first would mark the tick whole, and the host would drop the forged line unseen. So neither
    // ticks until it has come.
    let tick = joiner.net().tagged + 16;
    joiner.net().send(format!(
        "e {tick} Variant(\"Script\", [(\"path\", String(\"scripts/spin.luau\")), (\"text\", \
         String(\"\")), (\"x\", Texture(\"forged.png\"))])\nt {tick}\n"
    ));
    let start = Instant::now();
    while !(host.net().theirs.get(&tick)).is_some_and(|inputs| inputs.whole) {
        assert!(start.elapsed() < PATIENCE, "the forged edit never came");
        host.wait();
        joiner.wait();
        pause(&mut host);
    }
    let at = (host.next.max(joiner.next) + 2).max(tick + 2);
    meet(&mut host, &mut joiner, at);
    assert_eq!(
        host.cx.script.hosts.applied(),
        applied,
        "the host's own scripts"
    );
    assert_eq!(joiner.cx.script.hosts.applied(), applied);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let forged = host.cx.world().assets().texture("forged.png");
    assert!(forged.is_none(), "its texture never loaded");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let refused = codes.iter().filter(|code| *code == "net.bad_command");
    assert_eq!(
        refused.count(),
        9,
        "four by each peer, and the forged edit by the host: {codes:?}"
    );
}

/// A script added to the host's folder of scripts loads on both peers before the same tick. The
/// joiner's folder lacks the file, and the joiner doesn't look.
///
/// Before that, the joiner's own scripts give way to the host's, with their components: one of the
/// same component, in a file the host renamed, and one of the component of a mod of the host's.
#[cfg(feature = "dev")]
#[test]
fn a_script_added_to_the_host_s_folder_loads_on_both_peers() {
    use std::fs;

    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let game = |name: &str, seed: u64, mods: &Scratch, files: &[(&str, &str)]| {
        let dir = Scratch::new(name);
        let folder = dir.0.join("scripts");
        fs::create_dir_all(&folder).expect("a directory");
        for (file, text) in files {
            fs::write(folder.join(file), text).expect("written");
        }
        let (cx, game) = modded(mods, seed);
        let scripts = crate::Scripts::new().expect("Luau starts");
        let game = Game {
            script: Some((scripts, folder.clone())),
            ..game
        };
        (cx.root(&dir.0), game, folder, dir)
    };
    let installed = installed_tally("net-folder-mods");
    let none = Scratch::new("net-folder-no-mods");
    let files = [("spin.luau", &*spin(1, false))];
    let (cx, ours, folder, _host_dir) = game("net-folder-host", 1, &installed, &files);
    let mut host = Peer::host(cx, ours, 10);
    let files = [
        ("old.luau", &*spin(100, false)),
        ("rain.luau", "return gg.declare(\"Rain\", {})\n"),
        ("tally.luau", "return gg.declare(\"Tally\", {})\n"),
    ];
    let (cx, theirs, _, _joiner_dir) = game("net-folder-joiner", 2, &none, &files);
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        cx,
        theirs,
    );
    join(&mut host, &mut joiner);
    assert_eq!(
        joiner.cx.script.hosts.applied(),
        host.cx.script.hosts.applied()
    );
    let at = host.next.max(joiner.next) + 5;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());

    // It rides on `Spin`, so the spinner gets it as the scripts run.
    let hop = "local Hop = gg.declare(\"Hop\", { count = 0 }, { on = \"Spin\" })\n\
         function Hop.tick(entity, dt)\n\
             entity[Hop.count] = entity[Hop.count] + 1\n\
         end\n\
         return Hop\n";
    fs::write(folder.join("hop.luau"), hop).expect("written");
    // It names a component only the joiner's script declared, so both refuse it.
    let cloud = "gg.component(\"Rain\")\nreturn gg.declare(\"Cloud\", {})\n";
    fs::write(folder.join("cloud.luau"), cloud).expect("written");
    crate::luau::look(&mut host.cx, &mut host.stack);
    assert_eq!(host.net().offered.len(), 2);
    let hops = |peer: &Peer| {
        let world = peer.cx.world();
        world
            .entities(Some("Hop"))
            .is_ok_and(|mut hops| hops.next().is_some())
    };
    until(&mut host, &mut joiner, |host, joiner| {
        hops(host) && hops(joiner)
    });
    let met = host.next.max(joiner.next) + 5;
    meet(&mut host, &mut joiner, met);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let applied = host.cx.script.hosts.applied();
    assert_eq!(applied.len(), 2, "{applied:?}");
    assert_eq!(joiner.cx.script.hosts.applied(), applied);
    assert!(!logged.codes.try_iter().any(|code| code == "net.desync"));
}

/// Installs mod `tally` for [`Game`] in a scratch folder named `name`, and returns the folder. The
/// mod counts each tick in its own component, riding on the score.
pub(super) fn installed_tally(name: &str) -> crate::dirs::tests::Scratch {
    let installed = crate::dirs::tests::Scratch::new(name);
    let folder = installed.0.join("tally");
    std::fs::create_dir_all(&folder).expect("a directory");
    let manifest = "(name: \"tally\", version: \"1.0.0\", game: \"Tested\", \
            capabilities: [\"read:Score\"], scripts: [\"tally.luau\"])";
    std::fs::write(folder.join("mod.ron"), manifest).expect("written");
    let script = "local Tally = gg.declare(\"Tally\", { count = 0 }, { on = \"Score\" })\n\
            function Tally.tick(entity, dt)\n\
                entity[Tally.count] = entity[Tally.count] + 1\n\
            end\n\
            return Tally\n";
    std::fs::write(folder.join("tally.luau"), script).expect("written");
    installed
}

/// A context of `seed` whose installed mods are those in `dir`, and a game that loads them.
pub(super) fn modded(dir: &crate::dirs::tests::Scratch, seed: u64) -> (Context, Game) {
    let mut cx = Context::seeded(seed);
    cx.script.mods.game = "Tested".to_owned();
    cx.script.mods.dir = Some(dir.0.clone());
    let game = Game {
        modded: true,
        ..Game::default()
    };
    (cx, game)
}

/// What mod `tally` has counted in `cx`'s world.
pub(super) fn tallied(cx: &Context) -> f64 {
    let world = cx.world();
    let tallied = world.entities(Some("Tally")).expect("a type").next();
    match world.get_field(tallied.expect("one"), "Tally", "count") {
        Ok(Value::F64(count)) => count,
        other => panic!("a count: {other:?}"),
    }
}

/// A joiner without its host's mod runs the host's mod, which comes with the host's world.
#[test]
fn a_joiner_without_its_host_s_mod_runs_the_host_s() {
    let _real_time = crate::testing::real_time();
    let installed = installed_tally("net-mods-host");
    let none = crate::dirs::tests::Scratch::new("net-mods-joiner");
    let (cx, game) = modded(&installed, 1);
    let mut host = Peer::host(cx, game, 10);
    let address = host.net().listening.expect("listening").to_string();
    let (cx, game) = modded(&none, 2);
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        cx,
        game,
    );
    assert!(joiner.cx.script.mods.applied().is_empty());
    join(&mut host, &mut joiner);
    assert_eq!(
        joiner.cx.script.mods.applied(),
        host.cx.script.mods.applied()
    );
    assert_eq!(host.cx.script.mods.applied().len(), 1);
    let at = host.next.max(joiner.next) + 5;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    assert_eq!(tallied(&joiner.cx), at as f64);
}

/// Peers of [`modded`] games with mod `tally`, joined.
fn tallying(name: &str, rollback: bool) -> (crate::dirs::tests::Scratch, Peer, Peer) {
    let installed = installed_tally(name);
    let game = |seed| {
        let (cx, game) = modded(&installed, seed);
        (cx, Game { rollback, ..game })
    };
    let (cx, ours) = game(1);
    let mut host = Peer::host(cx, ours, 10);
    let address = host.net().listening.expect("listening").to_string();
    let (cx, ours) = game(2);
    let joining = Net::Join(crate::args::Endpoint::Address(address));
    let mut joiner = Peer::new(&joining, cx, ours);
    join(&mut host, &mut joiner);
    (installed, host, joiner)
}

/// Checks that `late`, whose clock just turned mod `tally` off in a tick, has left its session and
/// plays on alone, and that the `other` peer loses it without a desync.
fn left_for_its_deadline(late: &mut Peer, other: &mut Peer, logged: &crate::testing::Logged) {
    assert!(late.stack.session_mut().is_none(), "left as the tick ended");
    late.turn();
    assert!(!late.cx.networked() && late.cx.player().is_none());
    let (next, count) = (late.next, tallied(&late.cx));
    for _ in 0..5 {
        late.turn();
    }
    assert_eq!(late.next, next + 5, "it plays on alone");
    assert_eq!(tallied(&late.cx), count, "without the mod, its count kept");
    late.cx.session.own.relay = Some("127.0.0.1:1".to_owned());
    let refused = [late.cx.host(), late.cx.join("7KQ2-9XMB-4TZD-P0WH-3RNA")];
    for refused in refused {
        assert_eq!(refused.expect_err("a rejoin").code(), "net.mod_off");
    }
    // The other takes all that was sent before the link closed.
    let start = Instant::now();
    while other.net().link.is_some() {
        assert!(start.elapsed() < PATIENCE, "never lost it");
        other.turn();
        thread::sleep(Duration::from_millis(1));
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let count = |code: &str| codes.iter().filter(|logged| *logged == code).count();
    assert_eq!(count("mod.deadline"), 1, "{codes:?}");
    assert_eq!(count("net.mod_deadline"), 1, "{codes:?}");
    assert_eq!(count("net.lost"), 1, "{codes:?}");
    assert_eq!(count("net.desync"), 0, "{codes:?}");
    assert!(!other.cx.script.mods.any_off());
}

/// A lockstep peer whose clock turns a mod off leaves its session as that tick ends, host or
/// joiner. It sends no hash of the tick, so the other logs no desync.
///
/// An edit it had offered gets an answer, though the session took its result along: else the tool
/// that sent it would wait for good.
#[test]
fn a_lockstep_peer_past_a_mod_s_deadline_plays_on_alone() {
    let _real_time = crate::testing::real_time();
    for hosts in [true, false] {
        let logged = crate::testing::logged();
        let (_installed, mut host, mut joiner) = tallying("net-mods-deadline", false);
        let at = host.next.max(joiner.next) + 5;
        meet(&mut host, &mut joiner, at);
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
        let (late, other) = match hosts {
            true => (&mut host, &mut joiner),
            false => (&mut joiner, &mut host),
        };
        #[cfg(feature = "dev")]
        let ticket = late.net().offer(Edit::Apply {
            author: "agent".to_owned(),
            operations: Vec::new(),
        });
        late.cx.script.mods.limit_deadline(Some(Duration::ZERO));
        let start = Instant::now();
        while !late.cx.script.mods.any_off() {
            assert!(start.elapsed() < PATIENCE, "never late");
            late.turn();
            other.turn();
            pause(other);
        }
        left_for_its_deadline(late, other, &logged);
        #[cfg(feature = "dev")]
        {
            assert!(late.stack.offered_is_done(ticket));
            let (_, done) = late.stack.offered(ticket).expect("an answer");
            assert_eq!(
                done.map_err(|error| error.code().as_str()).err(),
                Some("net.ended")
            );
        }
    }
}

/// A rollback peer whose clock turns a mod off as a rollback reruns several ticks finishes them,
/// then leaves its session. It sends no hash of any of them, though both peers' inputs have come
/// for them, and the other has run them on both.
#[test]
fn a_rollback_past_a_mod_s_deadline_finishes_its_reruns_and_plays_on_alone() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (_installed, mut late, mut other) = tallying("net-mods-deadline-rollback", true);
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < PATIENCE, "never late");
        // Ticks on the other's inputs predicted, while each of those holds something, which no
        // prediction does.
        for _ in 0..5 {
            let tick = Tick { number: late.next };
            if late.stack.tick(&mut late.cx, tick) {
                late.next += 1;
            }
        }
        for _ in 0..6 {
            other.stack_commands(Command::Add {
                player: 1,
                points: 1,
            });
            other.turn();
            pause(&mut other);
        }
        let predicted = &late.net().predicted;
        let first = predicted.first_key_value().map(|(&first, _)| first);
        let ran = |first: u64| other.next > first + 2 && other.net().whole > first + 2;
        let ready = predicted.len() >= 3 && first.is_some_and(ran);
        if ready {
            late.cx.script.mods.limit_deadline(Some(Duration::ZERO));
        }
        let next = late.next;
        late.wait();
        if late.cx.script.mods.any_off() {
            assert_eq!(late.next, next);
            assert_eq!(late.cx.world().now(), next - 1, "each tick ran again");
            break;
        }
        (late.cx.script.mods).limit_deadline(Some(Duration::from_secs(60)));
    }
    left_for_its_deadline(&mut late, &mut other, &logged);
}

/// What a run kept of its scripts' saves before it joined: a file that isn't the host's.
pub(super) const OWN_SAVES: &str = "[(name: \"own\", value: (kept: true))]";

/// A joiner's world takes its host's saves, so its scripts load what the host's do. The joiner
/// writes no saves file, though: its own file stays as it was, and it says so once
/// (`script.unsaved`). The host, which never joined, writes its own.
#[test]
fn a_joiner_writes_no_saves_file_while_its_world_takes_its_host_s_saves() {
    use std::fs;

    use crate::luau::saves;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (host_dir, ours) = Game::scripted("net-saves-host", &spin(1, true));
    let mut cx = Context::seeded(1).root(&host_dir.0);
    cx.keep_state_in(host_dir.0.join("state"));
    let mut host = Peer::host(cx, ours, 10);
    let host_file = host_dir.0.join("state").join(saves::FILE);
    assert!(host_file.exists(), "the host keeps its saves");
    let (joiner_dir, theirs) = Game::scripted("net-saves-joiner", &spin(1, true));
    let state = joiner_dir.0.join("state");
    fs::create_dir_all(&state).expect("a directory");
    let joiner_file = state.join(saves::FILE);
    fs::write(&joiner_file, OWN_SAVES).expect("written");
    let mut cx = Context::seeded(2).root(&joiner_dir.0);
    cx.keep_state_in(state);
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        cx,
        theirs,
    );
    join(&mut host, &mut joiner);
    let at = host.next.max(joiner.next) + 5;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let saved = saves::line(host.cx.world()).expect("saves");
    assert_eq!(saves::line(joiner.cx.world()).as_ref(), Some(&saved));
    let read = |file: &std::path::Path| fs::read_to_string(file).expect("a file");
    assert_eq!(read(&joiner_file), OWN_SAVES, "the joiner's own, as it was");
    assert_eq!(
        read(&host_file),
        saved,
        "the host's, as its last tick left them"
    );
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let unsaved = codes.iter().filter(|code| *code == "script.unsaved");
    assert_eq!(unsaved.count(), 1, "the joiner's, once: {codes:?}");
}

/// A joiner whose host's world fails to restore writes no saves file either.
///
/// It took the host's scripts before the world failed, and they play on once the player leaves the
/// lost session. Their saves leave the joiner's own file as it was.
#[test]
fn a_joiner_whose_host_s_world_fails_to_restore_writes_no_saves_file() {
    use std::fs;

    use crate::luau::saves;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    // The host's scripts save as `hostile`, which the joiner's never do. A joiner without `dev`
    // refuses a host whose scripts differ, so there its own save so too.
    let hostile = spin(1, true).replace("\"spun\"", "\"hostile\"");
    let (host_dir, ours) = Game::scripted("net-failed-restore-host", &hostile);
    let mut host = Peer::host(Context::seeded(1).root(&host_dir.0), ours, 10);
    let own = if cfg!(feature = "dev") {
        spin(1, true)
    } else {
        hostile.clone()
    };
    let (joiner_dir, theirs) = Game::scripted("net-failed-restore-joiner", &own);
    let state = joiner_dir.0.join("state");
    fs::create_dir_all(&state).expect("a directory");
    let joiner_file = state.join(saves::FILE);
    fs::write(&joiner_file, OWN_SAVES).expect("written");
    let mut cx = Context::seeded(2).root(&joiner_dir.0);
    cx.keep_state_in(state);
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        cx,
        theirs,
    );
    // The host owes its world. It sends one whose header and scripts read, but whose world's bytes
    // aren't a world's.
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < PATIENCE, "never owed");
        let next = host.next;
        if matches!(host.net().turn(next), Turn::Send) {
            break;
        }
        joiner.turn();
        pause(&mut host);
    }
    let scripts = host.cx.script.hosts.applied();
    let mods = host.cx.script.mods.applied();
    let (app, names) = (host.net().app(), host.stack.names().to_vec());
    let of = crate::snapshot::Of {
        world: host.cx.world(),
        scenes: &host.cx.scene.scenes.files,
        cached: &host.cx.scene.scenes.cached,
        open: &host.cx.scene.scenes.open,
        scripts: &scripts,
        mods: &mods,
        seen: None,
        took: false,
        sent: true,
        exposure: None,
    };
    let playing = crate::snapshot::Run::Playing;
    let mut text = crate::snapshot::write(&of, &playing, app, &names, host.next).expect("written");
    let at = text
        .windows(7)
        .position(|w| w == b"\nworld ")
        .expect("a world line")
        + 1;
    let eol = at
        + text[at..]
            .iter()
            .position(|&b| b == b'\n')
            .expect("its end");
    let line = std::str::from_utf8(&text[at..eol]).expect("text");
    let bytes: usize = line
        .split(' ')
        .nth(1)
        .expect("a count")
        .parse()
        .expect("a number");
    text[eol + 1..eol + 1 + bytes].fill(0xff);
    let next = host.next;
    host.net().send_world(&text, (0, 0, 0, 0), next);
    let start = Instant::now();
    while joiner.phase() != Some(SessionPhase::Lost) {
        assert!(start.elapsed() < PATIENCE, "{:?}", joiner.phase());
        joiner.turn();
        let next = host.next;
        let _ = host.net().turn(next);
        pause(&mut host);
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        codes.iter().any(|code| code == "snapshot.syntax"),
        "{codes:?}"
    );
    assert!(joiner.cx.session.took_world);
    // The player leaves the lost session, and plays on alone.
    joiner.cx.leave();
    for _ in 0..5 {
        joiner.turn();
    }
    let read = fs::read_to_string(&joiner_file).expect("a file");
    assert_eq!(read, OWN_SAVES, "the joiner's own, as it was");
}

/// A run restored alone from a snapshot of a joiner's world writes no saves file either.
///
/// That's how `gg run` restarts a run whose game's menu joined. The snapshot says the world came
/// from another run, so the restored run's scripts' saves leave the player's own file as it was. It
/// says so once (`script.unsaved`), as the joiner did.
#[test]
fn a_run_restored_alone_from_a_joiner_s_snapshot_writes_no_saves_file() {
    use std::fs;

    use crate::luau::saves;
    use crate::snapshot::{Run, Snapshot};

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (host_dir, ours) = Game::scripted("net-took-host", &spin(1, true));
    let mut host = Peer::host(Context::seeded(1).root(&host_dir.0), ours, 10);
    let (joiner_dir, theirs) = Game::scripted("net-took-joiner", &spin(1, true));
    let state = joiner_dir.0.join("state");
    fs::create_dir_all(&state).expect("a directory");
    let joiner_file = state.join(saves::FILE);
    fs::write(&joiner_file, OWN_SAVES).expect("written");
    let keeping = || {
        let mut cx = Context::seeded(2).root(&joiner_dir.0);
        cx.keep_state_in(state.clone());
        cx
    };
    let address = host.net().listening.expect("listening").to_string();
    let joining = Net::Join(crate::args::Endpoint::Address(address));
    let mut joiner = Peer::new(&joining, keeping(), theirs);
    join(&mut host, &mut joiner);
    let at = host.next.max(joiner.next) + 5;
    meet(&mut host, &mut joiner, at);
    // The joiner's snapshot, as the tool API writes it.
    let (scripts, mods) = (
        joiner.cx.script.hosts.applied(),
        joiner.cx.script.mods.applied(),
    );
    let names = joiner.stack.names().to_vec();
    let of = crate::snapshot::Of {
        world: joiner.cx.world(),
        scenes: &joiner.cx.scene.scenes.files,
        cached: &joiner.cx.scene.scenes.cached,
        open: &joiner.cx.scene.scenes.open,
        scripts: &scripts,
        mods: &mods,
        seen: None,
        took: joiner.cx.session.took_world,
        sent: false,
        exposure: None,
    };
    let playing = Run::Playing;
    let text = crate::snapshot::write(&of, &playing, "Tested", &names, joiner.next);
    let from = "the joiner's snapshot".to_owned();
    let snapshot = Snapshot::parse(text.expect("written"), from, "Tested").expect("read");
    drop(joiner);
    let script = joiner_dir.0.join("scripts").join("spin.luau");
    let game = Game {
        script: Some((crate::Scripts::new().expect("Luau starts"), script)),
        ..Game::default()
    };
    let mut stack = Stack::default();
    stack.push_layer(game);
    let mut cx = keeping();
    let (ticks, _) = stack.restore(&mut cx, &snapshot, false).expect("restored");
    for number in ticks..ticks + 3 {
        assert!(stack.tick(&mut cx, Tick { number }), "ticked");
    }
    let read = fs::read_to_string(&joiner_file).expect("a file");
    assert_eq!(read, OWN_SAVES, "the player's own, as it was");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let unsaved = codes
        .iter()
        .filter(|code| *code == "script.unsaved")
        .count();
    assert_eq!(unsaved, 2, "the joiner's and this run's: {codes:?}");
}

/// A joiner refuses a host's world that no run sends, and loses the session, as for any world
/// refused. One is a file of version 2, whose world is text, and one has a `paused` line. Both read
/// as a run's own file.
#[test]
fn a_joiner_refuses_a_world_no_host_sends() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    for paused in [false, true] {
        let mut host = Peer::host(Context::seeded(1), Game::default(), 10);
        let mut joiner = Peer::joiner(&mut host);
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < PATIENCE, "never owed");
            let next = host.next;
            if matches!(host.net().turn(next), Turn::Send) {
                break;
            }
            joiner.turn();
            pause(&mut host);
        }
        let (app, names) = (host.net().app(), host.stack.names().to_vec());
        let of = crate::snapshot::Of {
            world: host.cx.world(),
            scenes: &host.cx.scene.scenes.files,
            cached: &host.cx.scene.scenes.cached,
            open: &host.cx.scene.scenes.open,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: true,
            exposure: None,
        };
        let playing = crate::snapshot::Run::Playing;
        let next = host.next;
        let playback = crate::snapshot::Playback {
            paused,
            ..crate::snapshot::Playback::default()
        };
        let file = crate::snapshot::write_paused(&of, &playing, playback, app, &names, next);
        let mut file = file.expect("written");
        if !paused {
            // As version 2: the world's text lines in place of its `world` line and bytes.
            let at = file.windows(7).position(|w| w == b"\nworld ");
            let at = at.expect("a world line") + 1;
            let line = file[at..].split(|&b| b == b'\n').next().expect("its line");
            let line = std::str::from_utf8(line).expect("text");
            let count = line
                .split(' ')
                .nth(1)
                .and_then(|count| count.parse::<usize>().ok());
            let after = at + line.len() + 1 + count.expect("a byte count") + 1;
            let head = std::str::from_utf8(&file[..at]).expect("text");
            let mut text = head.replacen("gg-snapshot 3", "gg-snapshot 2", 1);
            host.cx.world().save_whole(&mut text).expect("saved");
            text.push_str(std::str::from_utf8(&file[after..]).expect("text"));
            file = text.into_bytes();
        }
        let own = crate::snapshot::Snapshot::parse(file.clone(), "a file".to_owned(), app);
        own.expect("read as a run's own");
        host.net().send_world(&file, (0, 0, 0, 0), next);
        let start = Instant::now();
        while joiner.phase() != Some(SessionPhase::Lost) {
            assert!(start.elapsed() < PATIENCE, "{:?}", joiner.phase());
            joiner.turn();
            let next = host.next;
            let _ = host.net().turn(next);
            pause(&mut host);
        }
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let refused = codes.iter().filter(|&code| code == "snapshot.format");
        assert_eq!(refused.count(), 1, "{codes:?}");
    }
}

/// `gg run` gives patches to both peers alike.
///
/// - The host's patch, while it plays alone, applies before the tick its delay on from its next.
/// - The joiner's patch, got before it joined, applies before the first tick of its host's world.
/// - Once joined, the host's next patch applies on both before the tick the host chose. The joiner
///   waits there for its own patch. In rollback, the joiner is there or past it on predicted
///   inputs, and rolls back once its patch comes.
///
/// Each patch is answered with the tick it applied before. Here the answer is a refusal, because
/// no process takes a test's tables.
#[cfg(feature = "dev")]
#[test]
fn patches_apply_on_both_peers_before_the_ticks_the_host_chooses() {
    let _real_time = crate::testing::real_time();
    for rollback in [false, true] {
        patches_apply_before_the_ticks_the_host_chooses(rollback);
    }
}

#[cfg(feature = "dev")]
fn patches_apply_before_the_ticks_the_host_chooses(rollback: bool) {
    fn patch(peer: &mut Peer, table: subsecond::JumpTable) -> Ticket {
        let Ok(ticket) = peer.stack.offer_patch(table) else {
            panic!("a peer offers its patches");
        };
        ticket
    }
    let table = || subsecond::JumpTable {
        lib: std::env::temp_dir().join("gg-net-patch.dll"),
        map: Default::default(),
        aslr_reference: u64::MAX,
        new_base_address: 0,
        ifunc_count: 0,
    };
    let refused = |done: Result<Done>| {
        let code = done.err().map(|error| error.code().as_str());
        assert_eq!(code, Some("api.patch"));
    };
    let game = Game {
        rollback,
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1), game, 10);
    let first = patch(&mut host, table());
    let chosen = host.next + host.net().delay;
    while host.next <= chosen {
        host.turn();
    }
    let (at, done) = host.net().done(first).expect("applied");
    assert_eq!(at, chosen);
    refused(done);

    // The joiner's patch, from before it joined, applies as the first tick of its host's world
    // runs. It waits until the host's inputs for that tick have come, and they follow the world.
    let mut joiner = Peer::joiner(&mut host);
    let theirs = patch(&mut joiner, table());
    let world = host.next;
    join(&mut host, &mut joiner);
    until(&mut host, &mut joiner, |_, joiner| {
        joiner.net().is_done(theirs)
    });
    let (at, done) = joiner.net().done(theirs).expect("applied");
    assert_eq!(at, world);
    refused(done);

    // The host's next patch. The joiner waits for its own patch from `gg run`, though it has the
    // host's inputs for the tick.
    let second = patch(&mut host, table());
    let due = |host: &mut Peer| host.net().patches.due.last().map(|&(_, at)| at);
    until(&mut host, &mut joiner, |host, _| due(host) != Some(UNSENT));
    let chosen = due(&mut host).expect("due");
    until(&mut host, &mut joiner, |_, joiner| joiner.next >= chosen);
    until(&mut host, &mut joiner, |host, joiner| {
        let inputs = joiner.net().theirs.get(&chosen);
        host.next > chosen && inputs.is_some_and(|inputs| inputs.whole)
    });
    if rollback {
        let next = joiner.next;
        let predicted = &joiner.net().predicted;
        let past = (chosen..next).all(|tick| predicted.contains_key(&tick));
        assert!(
            past,
            "run past it, to {next}, on the host's inputs predicted alone"
        );
    } else {
        assert_eq!(joiner.next, chosen);
    }
    let theirs = patch(&mut joiner, table());
    until(&mut host, &mut joiner, |host, joiner| {
        host.net().is_done(second) && joiner.net().is_done(theirs)
    });
    for (peer, ticket) in [(&mut host, second), (&mut joiner, theirs)] {
        let (at, done) = peer.net().done(ticket).expect("applied");
        assert_eq!(at, chosen);
        refused(done);
    }
    let at = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
}

/// A restart in place offered to both lockstep peers falls due before the same tick.
///
/// - The host chooses the tick, and the tick waits for the restart on both peers.
/// - Each peer then writes its snapshot, of the world the tick before left.
/// - Each tears down. It drops its world copies with its layers, but keeps its session.
/// - Built again and restored, each runs that tick next, with its layers told of the session. The
///   joiner's world is still its host's, so it still writes no saves.
/// - The worlds hash alike after.
///
/// A rollback peer refuses the restart. Here the patch itself doesn't apply, because no process
/// takes a test's tables.
#[cfg(feature = "dev")]
#[test]
fn restarts_in_place_fall_due_on_both_lockstep_peers_before_the_tick_the_host_chooses() {
    let _real_time = crate::testing::real_time();
    let table = || subsecond::JumpTable {
        lib: std::env::temp_dir().join("gg-net-restart.dll"),
        map: Default::default(),
        aslr_reference: u64::MAX,
        new_base_address: 0,
        ifunc_count: 0,
    };
    let dir = std::env::temp_dir();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 10);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let together = host.next.max(joiner.next) + 5;
    meet(&mut host, &mut joiner, together);
    let mut tickets = Vec::new();
    for (peer, name) in [(&mut host, "host"), (&mut joiner, "joiner")] {
        let snapshot = dir.join(format!("gg-net-restart-{name}.snapshot"));
        let Ok(ticket) = peer.stack.offer_restart(table(), snapshot.clone()) else {
            panic!("a lockstep peer offers its restarts");
        };
        tickets.push((ticket, snapshot));
    }
    let due = |peer: &Peer| peer.stack.due_restart().is_some();
    until(&mut host, &mut joiner, |host, joiner| {
        due(host) && due(joiner)
    });
    let chosen = host.next;
    assert_eq!(joiner.next, chosen, "due before the same tick");
    for _ in 0..20 {
        host.turn();
        joiner.turn();
        pause(&mut host);
    }
    assert_eq!(
        [host.next, joiner.next],
        [chosen; 2],
        "the tick waits for it"
    );
    for (player, (peer, (ticket, path))) in [&mut host, &mut joiner]
        .into_iter()
        .zip(tickets)
        .enumerate()
    {
        let due = peer.stack.take_due_restart().expect("due");
        assert_eq!((due.ticket, &due.snapshot), (ticket, &path));
        let hash = peer.cx.world().hash();
        let game = Game::default();
        let networked = game.networked.clone();
        let ticks = peer.restart_in_place(game, Context::seeded(7));
        let net = peer.net();
        assert!(
            net.worlds.is_empty() && net.spares.is_empty(),
            "the copies went"
        );
        assert_eq!(ticks, chosen, "the ticks carry on");
        assert_eq!(peer.cx.world().hash(), hash);
        assert_eq!(peer.cx.player(), Some(player as u8));
        assert_eq!(
            peer.cx.session.took_world,
            player == 1,
            "the joiner's alone"
        );
        assert_eq!(*networked.borrow(), [("restored", true)]);
    }
    let at = chosen + 10;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    assert!(!host.net().parted && !joiner.net().parted, "no desync");
    let rolling = Peer::host(
        Context::seeded(3),
        Game {
            rollback: true,
            ..Game::default()
        },
        0,
    );
    let refused = rolling.stack.restart_refusal();
    assert_eq!(refused, Some(crate::layer::ROLLBACK_RESTART));
    assert_eq!(host.stack.restart_refusal(), None);
}

/// A lockstep host restarted in place takes its scripts from its snapshot, like its joiner does.
///
/// It doesn't take them from its files, which here hold a save and a new script its watch hasn't
/// looked at yet. Its watch then offers both, and they apply like any other save.
#[cfg(feature = "dev")]
#[test]
fn a_host_restarted_in_place_takes_its_scripts_from_its_snapshot_and_offers_its_files_after() {
    use std::fs;

    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let spin = |fields: &str, step: u32| {
        format!(
            "local Spin = gg.declare(\"Spin\", {{ count = 0{fields} }})\n\
                 function Spin.tick(entity, dt)\n\
                     entity[Spin.count] = entity[Spin.count] + {step}\n\
                 end\n\
                 return Spin\n"
        )
    };
    let dir = Scratch::new("net-restart-scripts");
    let folder = dir.0.join("scripts");
    fs::create_dir_all(&folder).expect("a directory");
    let path = folder.join("spin.luau");
    let game = || Game {
        script: Some((crate::Scripts::new().expect("Luau starts"), folder.clone())),
        ..Game::default()
    };
    let first = spin("", 1);
    fs::write(&path, &first).expect("written");
    let mut host = Peer::host(Context::seeded(1).root(&dir.0), game(), 10);
    crate::luau::look(&mut host.cx, &mut host.stack);
    // Saved just before the restart, before the watch looked.
    let saved = spin(", turned = true", 2);
    fs::write(&path, &saved).expect("written");
    let hop = "return gg.declare(\"Hop\", {})\n";
    fs::write(folder.join("hop.luau"), hop).expect("written");
    let logged = crate::testing::logged();
    host.restart_in_place(game(), Context::seeded(7).root(&dir.0));
    let applied = |peer: &Peer| peer.cx.script.hosts.applied();
    let name = "scripts/spin.luau".to_owned();
    assert_eq!(applied(&host), [(name.clone(), first)], "the snapshot's");
    let differ = (logged.codes.try_iter()).find(|code| code == "net.scripts_differ");
    assert_eq!(differ, None, "it's the host");
    crate::luau::look(&mut host.cx, &mut host.stack);
    assert_eq!(host.net().offered.len(), 2, "the files' saves, offered");
    let start = Instant::now();
    let hop = ("scripts/hop.luau".to_owned(), hop.to_owned());
    while applied(&host) != [hop.clone(), (name.clone(), saved.clone())] {
        assert!(start.elapsed() < PATIENCE, "never applied");
        host.turn();
    }

    // One saved as the host leaves applies too, though no tick of the session's took it.
    let last = spin("", 3);
    let (stack, cx) = (&mut host.stack, &mut host.cx);
    stack.offer_script(cx, name.clone(), last.clone());
    cx.leave();
    stack.take_asked(cx);
    assert_eq!(applied(&host), [hop, (name, last)]);
}

/// A restart in place keeps the names a host gives the textures it adds.
///
/// As it tears down, the host sends the names added since its inputs last went out. A joiner keeps
/// the names it was given for its restored context.
#[cfg(feature = "dev")]
#[test]
fn a_restart_in_place_keeps_the_names_a_host_gives_its_textures() {
    use std::fs;

    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let dir = Scratch::new("net-restart-names");
    fs::create_dir_all(&dir.0).expect("a directory");
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    fs::write(dir.0.join("moss.png"), png).expect("a PNG");
    let mut host = Peer::host(Context::seeded(1).root(&dir.0), Game::default(), 10);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let together = host.next.max(joiner.next) + 3;
    meet(&mut host, &mut joiner, together);
    // Loaded like an offered edit that names it would load it, before the host's inputs go out.
    let (id, path): (Arc<str>, Arc<str>) = ("00000000000000aa".into(), "moss.png".into());
    host.cx
        .add_texture("moss", dir.0.join("moss.png"))
        .expect("a texture");
    host.cx.name_as([(id.clone(), path.clone())]);
    host.stack.tearing_down(&mut host.cx);
    let named = (id.clone(), path.clone());
    let start = Instant::now();
    while !joiner.net().names.contains(&named) {
        assert!(start.elapsed() < PATIENCE, "never named");
        let next = joiner.next;
        let _ = joiner.net().turn(next);
        thread::sleep(Duration::from_millis(1));
    }
    // Taken into its context, then kept as it tears down.
    joiner.wait();
    assert!(joiner.net().names.is_empty());
    joiner.stack.tearing_down(&mut joiner.cx);
    assert_eq!(joiner.net().names, [named]);
}

impl Peer {
    /// Restarts the peer in place, like a due restart does except the patch.
    ///
    /// It writes its snapshot, tears down, treats `game` as the app built again, and restores into
    /// `cx`. Returns the ticks it goes on from.
    #[cfg(feature = "dev")]
    fn restart_in_place(&mut self, game: Game, mut cx: Context) -> u64 {
        let ours = &self.cx;
        let (scripts, mods) = (ours.script.hosts.applied(), ours.script.mods.applied());
        let of = crate::snapshot::Of {
            world: ours.world(),
            scenes: &ours.scene.scenes.files,
            cached: &ours.scene.scenes.cached,
            open: &ours.scene.scenes.open,
            scripts: &scripts,
            mods: &mods,
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let names = self.stack.names().to_vec();
        let run = crate::snapshot::Run::Playing;
        let text = crate::snapshot::write(&of, &run, "Tested", &names, self.next).expect("written");
        crate::restart::Restart::tear_down(&mut self.stack, &mut self.cx);
        let mut built = Stack::default();
        built.push_layer(game);
        self.stack.take_layers(built);
        // Like a game's load registers what its world holds.
        cx.world_mut().register::<Score>().expect("described");
        self.cx = cx;
        let snapshot = crate::snapshot::Snapshot::parse(text, "a test".into(), "Tested");
        let snapshot = snapshot.expect("a snapshot");
        let (ticks, _) = (self.stack.restore(&mut self.cx, &snapshot, true)).expect("restored");
        self.stack.restarted(&self.cx);
        self.next = ticks;
        ticks
    }

    fn stack_commands(&mut self, command: Command) {
        let queue = self.stack.commands_of(0).expect("the game queues commands");
        queue
            .push(&command.to_value())
            .expect("the game takes its commands");
    }
}

/// [`Painter`]'s command: spawns a sprite of this texture.
#[cfg(feature = "dev")]
#[derive(Reflect)]
struct Paint(crate::Texture);

/// Loads `assets/stone.png` under its context's root and attaches a sprite of it.
///
/// Its ticker spawns a sprite of each texture its commands give.
#[cfg(feature = "dev")]
#[derive(Default)]
struct Painter {
    stone: Option<crate::Texture>,
}

/// Spawns a sprite of `texture`.
#[cfg(feature = "dev")]
fn paint(world: &mut World, texture: crate::Texture) {
    let sprite = crate::Sprite {
        texture: Some(texture),
        ..crate::Sprite::default()
    };
    world.spawn((crate::Transform::IDENTITY, sprite));
}

#[cfg(feature = "dev")]
impl Layer for Painter {
    fn load(&mut self, cx: &mut Context) -> Result<()> {
        let root = cx.project.root.clone().expect("a root");
        let stone = cx.add_texture("stone", root.join("assets/stone.png"));
        self.stone = Some(stone.expect("a texture"));
        Ok(())
    }

    fn attach(&mut self, cx: &mut Context) {
        paint(cx.world_mut(), self.stone.expect("loaded"));
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(applying(Vec::new(), |world, _, paints| {
            for Paint(texture) in paints.drain(..) {
                paint(world, texture);
            }
        }))
    }
}

/// A joiner names its textures like its host does.
///
/// It does so though its disk holds none of the host's ID files. The joiner's disk may be another
/// machine's checkout, or the files not yet committed.
///
/// - Textures the joiner loaded are named as the host's world comes.
/// - A texture both add after it joined is named as the host's line says, before the command
///   naming it.
/// - A texture only the host loaded, where text named it, is loaded by the joiner as it reads that
///   command.
#[cfg(feature = "dev")]
#[test]
fn a_joiner_names_textures_as_its_host_does() {
    use std::fs;

    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let dir = Scratch::new("net-named");
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let [ours, theirs] = ["host", "joiner"].map(|peer| dir.0.join(peer));
    for root in [&ours, &theirs] {
        fs::create_dir_all(root.join("assets")).expect("a directory");
        for name in ["stone.png", "late.png", "named.png"] {
            fs::write(root.join("assets").join(name), &png).expect("a PNG");
        }
    }
    let (stone, late, named) = ("5f3c9a1e07b2d846", "0a1b2c3d4e5f6071", "7e6d5c4b3a291807");
    for (name, id) in [("stone", stone), ("late", late), ("named", named)] {
        let meta = gg_api::asset::Meta::new(id.parse().expect("an ID"));
        let file = ours.join("assets").join(format!("{name}.png.meta"));
        fs::write(file, meta.text()).expect("its ID file");
    }
    let peer = |net: &Net, mut cx: Context| {
        let mut stack = Stack::default();
        stack.push_layer(Painter::default());
        let names = stack.names().to_vec();
        stack.lockstep(Lockstep::start(net, TESTED, "Tested", BUILD, &names).expect("started"));
        stack.attach(&mut cx).expect("loaded");
        Peer { stack, cx, next: 0 }
    };
    let mut host = peer(
        &Net::Host(crate::args::Listen::at("127.0.0.1:0")),
        Context::seeded(1).root(&ours),
    );
    host.turn();
    let address = host.net().listening.expect("listening").to_string();
    // Like a joiner's run starts: its textures are named by path until its host's world comes.
    let mut cx = Context::seeded(2).root(&theirs);
    cx.name_as([]);
    let mut joiner = peer(&Net::Join(crate::args::Endpoint::Address(address)), cx);
    join(&mut host, &mut joiner);
    let textured = |peer: &Peer, path: &str| {
        let assets = peer.cx.world().assets();
        let texture = assets.texture(path)?;
        assets.name(texture).map(str::to_owned)
    };
    assert_eq!(
        textured(&joiner, "assets/stone.png").as_deref(),
        Some(stone)
    );

    let add = |peer: &mut Peer| {
        let root = peer.cx.project.root.clone().expect("a root");
        let added = peer.cx.add_texture("late", root.join("assets/late.png"));
        added.expect("a texture")
    };
    let paint = |peer: &mut Peer, texture| {
        let queue = peer.stack.commands_of(0);
        let queue = queue.expect("the painter queues commands");
        queue
            .push(&Paint(texture).to_value())
            .expect("the painter takes its commands");
    };
    let texture = add(&mut host);
    add(&mut joiner);
    let path = "assets/late.png";
    assert_eq!(textured(&joiner, path).as_deref(), Some(path));
    paint(&mut host, texture);
    let at = sent(&mut host, &mut joiner) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(textured(&joiner, path).as_deref(), Some(late));
    // A texture the host loaded where text named it, like through its tool API. The joiner's layers
    // never add it. It loads on the joiner as the command naming it is read.
    host.cx
        .load_named([crate::assets::Asset::Texture(named)], false);
    let texture = host.cx.world().assets().texture(named);
    paint(&mut host, texture.expect("loaded"));
    let at = sent(&mut host, &mut joiner) + 1;
    meet(&mut host, &mut joiner, at);
    let path = "assets/named.png";
    assert_eq!(textured(&joiner, path).as_deref(), Some(named));
    let sprites = |peer: &Peer| peer.cx.world().query::<&crate::Sprite>().count();
    assert_eq!((sprites(&host), sprites(&joiner)), (3, 3));
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

/// A joiner loads the textures its host's scene saves name.
///
/// A scene file's save may name textures no layer added. The host loads them before offering the
/// save, so their names go out first. The joiner has none of the ID files. It loads each texture by
/// the path the host's name gives, or stands in for one it hasn't. A save naming a texture the host
/// can't load isn't offered, because the joiner might stand in for it.
#[cfg(feature = "dev")]
#[test]
fn a_joiner_loads_the_textures_its_hosts_scene_saves_name() {
    use std::fs;

    use crate::dirs::tests::Scratch;
    use crate::scene_files::tests::{look_now, save};

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let dir = Scratch::new("net-loaded");
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let [ours, theirs] = ["host", "joiner"].map(|peer| dir.0.join(peer));
    let (late, gone, set) = ("0a1b2c3d4e5f6071", "1d2c3b4a59687f0e", "2b3c4d5e6f708192");
    for (root, names) in [
        (&ours, &["late", "set", "gone"][..]),
        (&theirs, &["late", "set"]),
    ] {
        fs::create_dir_all(root.join("assets")).expect("a directory");
        fs::create_dir_all(root.join("scenes")).expect("a directory");
        for name in names {
            fs::write(root.join("assets").join(format!("{name}.png")), &png).expect("a PNG");
        }
    }
    for (name, id) in [("late", late), ("gone", gone), ("set", set)] {
        let meta = gg_api::asset::Meta::new(id.parse().expect("an ID"));
        let file = ours.join("assets").join(format!("{name}.png.meta"));
        fs::write(file, meta.text()).expect("its ID file");
    }
    let scene = |names: &[&str]| {
        let mut text = "(\n    entities: {\n".to_owned();
        text += "        \"0000000000003000\": (\n            Name: (\"a\"),\n        ),\n";
        for (i, name) in names.iter().enumerate() {
            text += &format!(
                "        \"{:016x}\": (\n            Sprite: (\n                texture: \
                     Some(\"{name}\"),\n            ),\n        ),\n",
                0x3001 + i
            );
        }
        text + "    },\n)\n"
    };
    let path = ours.join("scenes/level.ron");
    fs::write(&path, scene(&[late])).expect("written");
    let game = Game {
        scene: Some(path.clone()),
        ..Game::default()
    };
    let mut host = Peer::host(Context::seeded(1).root(&ours), game, 10);
    let address = host.net().listening.expect("listening").to_string();
    let mut cx = Context::seeded(2).root(&theirs);
    cx.name_as([]);
    let mut joiner = Peer::new(
        &Net::Join(crate::args::Endpoint::Address(address)),
        cx,
        Game::default(),
    );
    join(&mut host, &mut joiner);

    save(&path, &scene(&["assets/none.png"]), 1);
    look_now(&mut host.cx, &mut host.stack);
    assert!(
        host.net().offered.is_empty(),
        "a texture the host can't load"
    );
    save(&path, &scene(&[late, gone]), 2);
    look_now(&mut host.cx, &mut host.stack);
    assert_eq!(host.net().offered.len(), 1);
    let sprites = |peer: &Peer| peer.cx.world().query::<&crate::Sprite>().count();
    until(&mut host, &mut joiner, |host, joiner| {
        sprites(host) == 2 && sprites(joiner) == 2
    });
    let at = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());

    host.cx
        .load_named([crate::assets::Asset::Texture(set)], false);
    let texture = host.cx.world().assets().texture(set).expect("loaded");
    let operation = Operation::Set {
        entity: "0000000000003001".parse().expect("an ID"),
        component: "Sprite".into(),
        path: "texture".to_owned(),
        value: Value::Option(Some(Box::new(Value::Texture(texture)))),
    };
    let edit = Edit::Apply {
        author: "agent".to_owned(),
        operations: vec![operation],
    };
    let ticket = host.net().offer(edit);
    until(&mut host, &mut joiner, |host, _| host.net().is_done(ticket));
    let (_, done) = host.net().done(ticket).expect("done");
    assert!(matches!(done, Ok(Done::Applied(_))), "{done:?}");
    let at = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let assets = joiner.cx.world().assets();
    let loaded = |name| {
        assets
            .texture(name)
            .and_then(|texture| assets.path(texture))
    };
    let paths = (loaded(late), loaded(set));
    assert_eq!(paths, (Some("assets/late.png"), Some("assets/set.png")));
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["net.desync", "net.bad_command"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
    let stood_in = codes.iter().filter(|code| *code == "asset.stand_in");
    assert_eq!(stood_in.count(), 1, "{codes:?}");
}

/// A peer keeps the other's inputs within a second of ticks past the first it hasn't had whole.
///
/// A packet holding inputs past that, like a hostile peer's may, is rejected and loses the other
/// peer. So is a packet holding a tick no run reaches. The ticks before it stay taken.
#[test]
fn a_peer_keeps_the_other_s_inputs_to_a_second() {
    let _real_time = crate::testing::real_time();
    let net = Net::Join(crate::args::Endpoint::Address("127.0.0.1:1".to_owned()));
    let mut peer = Lockstep::start(&net, TESTED, "Tested", BUILD, &[]).expect("started");
    let now = Instant::now();
    assert!(
        peer.read_ticks(b"a 0 0 0 - 0 - -\nt 0\nt 63\n", now)
            .is_some()
    );
    peer.came_whole();
    assert_eq!(peer.whole, 1);
    let far = [
        "a 0 0 0 - 0 - -\nt 2\nt 65\n",
        "a 0 18446744073709551615 0 - 0 - -\n",
    ];
    for far in far {
        assert!(peer.read_ticks(far.as_bytes(), now).is_none(), "{far}");
    }
    let kept: Vec<u64> = peer.theirs.keys().copied().collect();
    assert_eq!(kept, [0, 2, 63]);
}

/// A joiner reads its host's world where theirs parted within a world from another run's budget.
/// A world whose rows' room passes it is refused before a row is read.
#[test]
fn a_joiner_reads_a_parted_world_within_the_budget() {
    let logged = crate::testing::logged();
    let net = Net::Join(crate::args::Endpoint::Address("127.0.0.1:1".to_owned()));
    let mut peer = Lockstep::start(&net, TESTED, "Tested", BUILD, &[]).expect("started");
    let mut ours = World::seeded(4);
    ours.register::<crate::testing::Huge>().expect("registered");
    peer.worlds.insert(
        7,
        super::lockstep::Copied {
            world: ours,
            room: 0,
        },
    );
    peer.name_parting(7, &crate::testing::huge_rows());
    let codes = logged.codes.try_iter();
    let refused: Vec<String> = codes.filter(|code| code.starts_with("snapshot.")).collect();
    assert_eq!(refused, ["snapshot.too_large"]);
    assert_eq!(peer.spares.len(), 1, "its world kept for reuse");
}

/// Shows a texture.
#[derive(Reflect)]
struct Show(crate::Texture);

/// A tick's commands fill their layer's queue each on its own.
///
/// - A command that isn't one, or that the layer refuses, is refused and logged with its player.
///   The commands after it are still queued.
/// - A server's client's commands name only assets the server has loaded. One naming another asset
///   is refused before anything loads that asset.
/// - A peer's command loads what it names, and stands in for what can't be loaded.
#[test]
fn commands_fill_their_queue_each_alone_a_client_s_naming_only_what_s_loaded() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(1);
    let missing = "assets/missing.png";
    let shows = format!("Struct([(\"0\", Texture(\"{missing}\"))])");
    let queued = |player: u8, remote: bool, text: &str| Queued {
        layer: 0,
        player: Some(player),
        remote,
        text: text.to_owned(),
    };
    let fill = |commands: Vec<Queued>, cx: &mut Context| {
        let merged = Merged {
            commands,
            ..Merged::default()
        };
        let mut queue: Vec<Show> = Vec::new();
        merged.fill(0, "Shows", &mut queue, cx);
        queue.len()
    };
    let loaded = |cx: &Context| cx.world().assets().has(&Asset::Texture(missing));
    let refused = [queued(1, true, "Struct("), queued(2, true, &shows)];
    assert_eq!(fill(refused.into(), &mut cx), 0);
    assert!(!loaded(&cx), "a client's command loads nothing");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let bad = codes.iter().filter(|code| *code == "net.bad_command");
    assert_eq!(bad.count(), 1, "one for the layer and tick: {codes:?}");
    let taken = [
        queued(1, false, "UInt(3)"),
        queued(0, false, &shows),
        queued(2, true, &shows),
    ];
    assert_eq!(fill(taken.into(), &mut cx), 2);
    assert!(loaded(&cx), "a peer's command stands in for it");
}

/// A joiner and its host spawn entities into the same slots after it joins.
///
/// Code that orders by [`Entity`] needs this. The host's authors' logs go as it sends its world,
/// with a warning of how many edits went. The slots the logs kept vacant for undos are freed, like
/// the joiner's load frees them. No undo reaches past the joiner's starting world.
#[test]
fn a_joiner_and_its_host_spawn_into_the_same_slots() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    // Entities made and deleted between ticks, behind the session's back, like a peer's edits do.
    let edit = |peer: &mut Peer, operations: Vec<Operation>| {
        let edit = Edit::Apply {
            author: "editor".to_owned(),
            operations,
        };
        match peer.cx.apply_edit(edit).expect("applied") {
            Done::Applied(made) => made,
            Done::Stepped(_) => panic!("an apply"),
        }
    };
    let create = || Operation::Create {
        entity: None,
        parent: None,
        components: Vec::new(),
    };
    let spawned = |peer: &mut Peer| {
        let made = edit(peer, vec![create(), create(), create(), create()]);
        let world = peer.cx.world();
        let made = made.into_iter().map(|id| world.entity(id).expect("alive"));
        made.collect::<Vec<_>>()
    };
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let gone = edit(&mut host, vec![create(), create(), create()]);
    let delete = gone.into_iter().map(|entity| Operation::Delete { entity });
    edit(&mut host, delete.collect());
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let at = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let undo = Edit::Undo {
        author: "editor".to_owned(),
        force: false,
    };
    let undone = host.cx.apply_edit(undo).expect("stepped");
    assert_eq!(undone, Done::Stepped(None));
    assert_eq!(spawned(&mut host), spawned(&mut joiner));
    let cleared = logged
        .codes
        .try_iter()
        .filter(|code| code == "edits.history_cleared");
    assert_eq!(cleared.count(), 1);
}

/// A renewal refuses the entries of every earlier log, a layer's among them.
///
/// A lockstep host renews when it sends its joiner its world. An earlier log's undo is refused. Its
/// clear frees nothing the renewal freed, so no two entities take one slot. A renewal is an edit,
/// so a recording keeps it, and a replay renews its world where the run did.
#[test]
fn a_renewal_refuses_every_log_s_entries_from_before() {
    let mut cx = Context::seeded(1);
    let world = cx.world_mut();
    let gone = world.spawn(crate::Transform::IDENTITY);
    let id = world.id(gone).expect("an ID");
    let mut log = crate::ecs::Log::default();
    let delete = Operation::Delete { entity: id };
    log.apply(world, delete).expect("deleted");
    let renew = Edit::from_value(&Edit::Renew.to_value()).expect("an edit");
    cx.apply_edit(renew).expect("renewed");
    let world = cx.world_mut();
    assert!(log.undo(world).is_err(), "refused");
    log.clear(world);
    let [a, b] = [0, 1].map(|_| world.spawn(crate::Transform::IDENTITY));
    assert_ne!(a.slot(), b.slot());
    assert!(world.entity(id).is_none());
}

/// A peer holds at most its most bytes of the other's inputs for ticks it hasn't run.
///
/// The inputs of ticks run are let go, and stop counting. A peer that sends more is dropped,
/// warned of as `net.flooded`, and the host plays on alone.
#[test]
fn a_peer_holds_the_other_s_inputs_to_a_most_in_bytes() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 50);
    let held = host.net().theirs_held;
    assert!(held < 16 << 10, "{held}");
    assert_eq!(host.net().most_held, MAX_HELD);
    host.net().most_held = 1 << 16;
    // Past the ticks whose inputs the joiner sent already, which come meanwhile.
    let tick = joiner.net().tagged + 8;
    let line = format!("c {tick} 0 String(\"{}\")\n", "x".repeat(1 << 10));
    joiner.net().send(line.repeat(64));
    let start = Instant::now();
    while host.net().link.is_some() {
        assert!(start.elapsed() < PATIENCE, "never dropped");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.iter().any(|code| code == "net.flooded"), "{codes:?}");
    let at = host.next;
    for _ in 0..10 {
        host.turn();
    }
    assert!(host.next > at, "the host plays on alone");
}

/// Turns `host` until it loses its joiner, which `line` should make it do. No time passes, so the
/// joiner's silence can't.
fn lost_by(host: &mut Peer, joiner: &mut Peer, line: &str) {
    joiner.net().send(line.to_owned());
    let start = Instant::now();
    while host.net().link.is_some() {
        assert!(start.elapsed() < PATIENCE, "never dropped by {line:?}");
        host.turn();
        thread::sleep(Duration::from_millis(1));
    }
}

/// A build without `dev` drops a peer that sends an edit or a scene save, and applies neither.
///
/// Only development builds offer them. Both peers would apply a forged one alike, unseen by the
/// hashes.
#[cfg(not(feature = "dev"))]
#[test]
fn a_build_without_dev_drops_a_peer_that_sends_an_edit_or_a_scene_save() {
    let _real_time = crate::testing::real_time();
    for line in [
        "e {tick} Variant(\"Renew\", [])\n",
        "s {tick} [\"a\", \"b\"]\n",
    ] {
        let logged = crate::testing::logged();
        let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
        let mut joiner = Peer::joiner(&mut host);
        join(&mut host, &mut joiner);
        play(&mut host, &mut joiner, 10);
        let tick = host.net().whole + 2;
        lost_by(
            &mut host,
            &mut joiner,
            &line.replace("{tick}", &tick.to_string()),
        );
        assert!(
            host.net()
                .theirs
                .values()
                .all(|inputs| inputs.edits.is_empty())
        );
        assert!(logged.codes.try_iter().any(|code| code == "net.lost"));
    }
}

/// A hash for a tick far past those near is a bad line, which drops its peer.
///
/// Kept, it would pop every hash of the other peer's as unmatched, and no tick would be compared
/// after.
#[test]
fn a_hash_for_a_tick_far_ahead_drops_its_peer() {
    let _real_time = crate::testing::real_time();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 10);
    // Past the ticks whose inputs the joiner sent already, which come meanwhile.
    let far = host.net().whole + 100 * AHEAD;
    lost_by(&mut host, &mut joiner, &format!("h {far} 0 0\n"));
}

/// A peer keeps at most [`MOST_WORLDS`](super::desync::MOST_WORLDS) copies of its world for ticks
/// the other hasn't hashed.
///
/// It drops a peer that sends no hash for [`MOST_UNCOMPARED`](super::desync::MOST_UNCOMPARED)
/// ticks, warning `net.flooded`.
#[test]
fn a_peer_that_withholds_its_hashes_is_dropped_keeping_few_worlds_meanwhile() {
    use super::desync::{MOST_UNCOMPARED, MOST_WORLDS};
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let world = World::default();
    // Ticks past any the joiner has hashed.
    let first = host.next + 1000;
    let uncompared = host.net().hashes[0].len();
    let last = first + (MOST_UNCOMPARED - uncompared) as u64;
    for tick in first..last {
        host.net().finish(tick, &world, 0);
        assert!(host.net().worlds.len() <= MOST_WORLDS);
    }
    assert!(host.net().link.is_some(), "kept to the most");
    host.net().finish(last, &world, 0);
    assert!(host.net().link.is_none(), "dropped past the most");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.iter().any(|code| code == "net.flooded"), "{codes:?}");
}

/// What `world` measures for a peer's copies, as a fresh measure walks it: its measure, the
/// room of its slots, IDs and tables, dynamic physics state, and what Luau scripts keep beside it
/// ([`Lockstep::measure`]).
fn measured(world: &World) -> u64 {
    let [slots, ids] = world.index_bytes();
    let physics2d = world
        .resource::<crate::Physics2D>()
        .map_or(0, crate::Physics2D::state_bytes);
    let physics3d = world
        .resource::<crate::Physics3D>()
        .map_or(0, crate::Physics3D::state_bytes);
    let room = (slots as u64)
        .saturating_add(ids as u64)
        .saturating_add(world.tables_unmeasured())
        .saturating_add(physics2d)
        .saturating_add(physics3d)
        .saturating_add(crate::luau::beside(world));
    world
        .measure(&mut crate::ecs::Measured::default())
        .saturating_add(room)
}

/// A peer that withholds its hashes holds the other's copies to compare within their budget in
/// bytes, warned of as `net.copies_full`.
///
/// Here the budget holds three of the world's copies, and the ticks past them keep none. Without
/// it, the peer would keep a copy for each of [`MOST_WORLDS`](super::desync::MOST_WORLDS) ticks,
/// whatever the world holds. The world held 2^18 entities, all despawned: its measure counts none
/// of their slots, yet each copy holds them, and counts them.
#[test]
fn a_peer_that_withholds_its_hashes_holds_the_copies_within_their_budget() {
    use super::desync::MOST_WORLDS;
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let mut world = host.cx.world().clone();
    let gone: Vec<crate::Entity> = (0..1 << 18)
        .map(|_| world.spawn(crate::Transform::IDENTITY))
        .collect();
    for entity in gone {
        world.despawn(entity).expect("alive");
    }
    for _ in 0..4 {
        world.spawn(crate::Name("x".repeat(1 << 18)));
    }
    let bytes = measured(&world);
    let [slots, _] = world.index_bytes();
    assert!(
        bytes > 1 << 20 && slots > 1 << 20,
        "{bytes}, of slots {slots}"
    );
    let net = host.net();
    assert_eq!(net.most_copied, MAX_WORLD as u64);
    // Beside the copies kept since the join, of ticks whose hashes the joiner may not have sent.
    net.most_copied = net.compared() + 3 * bytes;
    // Ticks past any the joiner has hashed.
    let first = net.whole + 1000;
    for tick in (first..).take(MOST_WORLDS) {
        let measure = net.measure(&world);
        net.finish(tick, &world, measure);
        let held: u64 = net.worlds.values().map(|copy| measured(&copy.world)).sum();
        assert!(held <= net.most_copied, "{held} at tick {tick}");
    }
    assert_eq!(net.worlds.range_from(first).count(), 3);
    assert!(net.link.is_some(), "kept");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let full = codes.iter().filter(|code| *code == "net.copies_full");
    assert_eq!(full.count(), 1, "{codes:?}");
}

/// A peer's copies to compare count each table's room, empty or not, so a world of many empty
/// tables holds its copies within their budget as they allocate.
///
/// Here 14 types a script declared make 16,384 tables, all empty. Each copy allocates about 20 MB
/// for its tables, more than the measure counts for them (measure.rs's `TABLE_BYTES` a table and
/// `COLUMN_BYTES` a column). A copy counts at least what it allocates. The budget holds three
/// copies as the allocator counts them, and the ticks past what fits keep none.
#[test]
fn a_world_of_empty_tables_holds_its_copies_within_their_budget() {
    use super::desync::MOST_WORLDS;
    let _real_time = crate::testing::real_time();
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let mut world = host.cx.world().clone();
    let names: Vec<String> = (0..14).map(|at| format!("Bit{at}")).collect();
    for name in &names {
        world.declare(name, "", Vec::new()).expect("declared");
    }
    for set in 1u32..1 << names.len() {
        let entity = world.spawn(());
        for (bit, name) in names.iter().enumerate() {
            if set & 1 << bit != 0 {
                world.add_default(entity, name).expect("added");
            }
        }
        world.despawn(entity).expect("alive");
    }
    assert!(world.tables().len() >= 1 << 14);
    let (copy, _) = crate::allocations::bytes(|| world.clone());
    let content = world.measure(&mut crate::ecs::Measured::default());
    assert!(
        copy > 1 << 24 && content < copy,
        "{copy}, measuring {content}"
    );
    let net = host.net();
    net.spares.clear();
    let most = 3 * copy;
    // Beside the copies kept since the join, of ticks whose hashes the joiner may not have sent.
    net.most_copied = net.compared() + most;
    let bytes = net.measure(&world);
    assert!(bytes >= copy, "{bytes} counted for {copy}");
    // Ticks past any the joiner has hashed.
    let first = net.whole + 1000;
    let mut allocated = 0;
    for tick in (first..).take(MOST_WORLDS) {
        let (bytes, ()) = crate::allocations::bytes(|| net.finish(tick, &world, bytes));
        allocated += bytes;
        assert!(allocated <= most, "{allocated} at tick {tick}, past {most}");
    }
    assert!(net.worlds.range_from(first).count() > 0, "copies kept");
}

/// A rollback peer predicts no further than its predicted starts' budget in bytes allows, and
/// stays in sync with the other.
///
/// Here only the host turns, so the joiner's inputs stop. Its budget holds three starts of a world
/// that keeps a `Rewind`'s ring, each counted twice for the ring's copy it keeps alive. So the host
/// predicts three ticks and waits, short of its window, warning `net.copies_full`. Once the joiner
/// turns again, both settle on one world.
#[test]
fn rollback_past_its_budget_predicts_no_further_and_stays_in_sync() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (mut host, mut joiner) = rewinding(true, 64);
    let at = host.next.max(joiner.next) + 4;
    settle(&mut host, &mut joiner, at);
    let bytes = measured(host.cx.world());
    let net = host.net();
    assert_eq!(net.most_predicted, MAX_WORLD as u64);
    net.most_predicted = 3 * 2 * bytes;
    let window = net.window;
    assert!(window > 3, "{window}");
    // The joiner's last inputs are still on their way, and may come on any turn. They settle two
    // ticks at once, and a turn predicts one.
    let start = Instant::now();
    for turn in 1.. {
        host.turn();
        let predicted = host.net().predicted.len();
        assert!(predicted <= 3, "{predicted} predicted, past the budget");
        if turn >= 4 * MOST_PREDICTED && predicted == 3 {
            break;
        }
        assert!(
            start.elapsed() < PATIENCE,
            "{predicted} predicted, within the budget and the window {window}"
        );
        pause(&mut host);
    }
    let next = host.next;
    let net = host.net();
    let counted: u64 = (net.predicted.values())
        .map(|start| 2 * measured(&start.start.world))
        .sum();
    assert!(counted <= net.most_predicted, "{counted}");
    assert!(!net.ready(next), "it waits");
    let later = next + 2 * MOST_PREDICTED;
    settle(&mut host, &mut joiner, later);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
    assert!(
        codes.iter().any(|code| code == "net.copies_full"),
        "{codes:?}"
    );
}

/// A predicted start takes a spare only if the spare's room fits its budget beside the ring's copy
/// the start keeps alive, and a tick that settles from the next's start counts that start among
/// what the spares are freed past.
///
/// Here the world keeps a `Rewind`'s ring, so a start counts its measure twice. A spare of twice
/// the measure fits what's left of the budget, but not beside the ring's copy, so the start is a
/// new copy. Then the budgets shrink to hold the next start and less than one copy more, and a
/// tick settles: its copy to compare goes among the spares once compared, and is freed.
#[test]
fn predicted_starts_and_spares_count_what_the_ring_keeps() {
    use super::lockstep::Copied;
    let _real_time = crate::testing::real_time();
    let (mut host, mut joiner) = rewinding(false, 6);
    let at = host.next.max(joiner.next) + 8;
    meet(&mut host, &mut joiner, at);
    let world = host.cx.world().clone();
    assert!(crate::rewind::shared(&world) > 0, "it keeps a ring");
    let net = host.net();
    net.worlds.clear();
    net.spares.clear();
    net.hashes = Default::default();
    let bytes = net.measure(&world);
    let tick = net.whole - 1;
    net.most_predicted = bytes * 5 / 2;
    net.spares.push(Copied {
        world: World::default(),
        room: 2 * bytes,
    });
    net.keep(tick, &world);
    assert_eq!(net.predicted[&tick].start.room, bytes, "a new copy");
    assert!(net.spares.is_empty(), "the spare past the budget freed");
    net.most_predicted = MAX_WORLD as u64;
    net.keep(tick + 1, &world);
    // The next start counts 2 × `bytes`, and its tick's copy to compare `bytes` more.
    (net.most_copied, net.most_predicted) = (bytes, 2 * bytes - 1);
    net.hashes[1].insert(tick, world.hash());
    assert_eq!(net.settle(tick + 2, &world), None);
    assert!(net.worlds.is_empty(), "compared");
    assert_eq!(net.predicted.keys().collect::<Vec<_>>(), [&(tick + 1)]);
    assert!(net.spares.is_empty(), "the copy compared freed");
}

/// A link through a relay stays direct while the joiner restores the world its host sent.
///
/// The joiner sends no packets while it restores. Its host doesn't count that as the way going
/// quiet. Here the joiner's frames stop for twice the least quiet as the host sends its world
/// again, like a resync's restore that takes long.
#[test]
fn a_link_stays_direct_while_the_joiner_restores() {
    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let (relay, at) = relay();
    let clock = test_clock();
    let (mut host, mut joiner) = relayed(&at, Game::default);
    join(&mut host, &mut joiner);
    play(&mut host, &mut joiner, 50);
    until_direct(&mut host, &mut joiner, &logged);
    play(&mut host, &mut joiner, 10);
    host.net().owed = true;
    host.turn();
    assert!(!host.net().link.as_ref().expect("a link").joined);
    let stopped = clock.now();
    while clock.now() - stopped < path::QUIET * 2 {
        clock.advance(Tick::DT);
        host.turn();
    }
    until(&mut host, &mut joiner, |host, joiner| {
        !joiner.net().waiting() && host.net().link.as_ref().is_some_and(|link| link.joined)
    });
    play(&mut host, &mut joiner, 50);
    let at = sent(&mut host, &mut joiner) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let count = |code: &str| codes.iter().filter(|logged| *logged == code).count();
    assert_eq!(count("net.relayed"), 0, "{codes:?}");
    assert_eq!(count("net.lost"), 0, "{codes:?}");
    relay.stop();
}

/// A world goes to a joiner or a client packed, and unpacks to its text.
///
/// - Packed, it is a fraction of its text, in base64 lines of at most [`PACKED_LINE`] characters.
/// - Each line but the last holds a multiple of four characters.
/// - Lines that aren't base64, or text that isn't the size given, are refused.
#[test]
fn a_world_goes_packed() {
    let mut text = String::from("gg-snapshot 2\n");
    for row in 0..20_000 {
        let line = format!(
            "row {row} {:016x} List([Struct([(\"points\", List([UInt({}), UInt(0)]))])])\n",
            row * 7919,
            row % 13
        );
        text.push_str(&line);
    }
    text.push_str("end\n");
    let packed = pack_world(text.as_bytes()).expect("packed");
    assert!(
        packed.len() * 4 < text.len(),
        "{} {}",
        packed.len(),
        text.len()
    );
    let lines: Vec<&str> = packed.lines().collect();
    assert!(lines.len() > 1, "{}", lines.len());
    let (last, whole) = lines.split_last().expect("lines");
    assert!(whole.iter().all(|line| line.len() == PACKED_LINE));
    assert!(last.len().is_multiple_of(4) && last.len() <= PACKED_LINE);
    assert_eq!(
        unpack_world(&packed, text.len()).expect("unpacked"),
        text.as_bytes()
    );
    for size in [text.len() - 1, text.len() + 1] {
        assert!(unpack_world(&packed, size).is_err(), "{size}");
    }
    let changed = packed.replacen(|c: char| c.is_ascii_alphanumeric(), "*", 1);
    assert!(unpack_world(&changed, text.len()).is_err());
    let tiny = pack_world(b"end\n").expect("packed");
    assert_eq!(unpack_world(&tiny, 4).expect("unpacked"), b"end\n");
}

/// A joiner that joins after its host's texture was renamed loads it from where its file is.
///
/// The host loaded the texture by ID, where text named it. Its file was renamed with its ID file
/// before the joiner joined. The joiner's disk holds the file only by its new name, and no ID
/// files. The host's world names the texture's path now, so the joiner stands in for nothing.
#[cfg(feature = "dev")]
#[test]
fn a_joiner_loads_a_texture_renamed_before_it_joined_from_where_its_file_is() {
    use std::fs;

    use crate::dirs::tests::Scratch;

    let _real_time = crate::testing::real_time();
    let logged = crate::testing::logged();
    let dir = Scratch::new("net-renamed");
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let [ours, theirs] = ["host", "joiner"].map(|peer| dir.0.join(peer));
    let files = [
        (&ours, ["stone.png", "named.png"]),
        (&theirs, ["stone.png", "renamed.png"]),
    ];
    for (root, names) in files {
        fs::create_dir_all(root.join("assets")).expect("a directory");
        for name in names {
            fs::write(root.join("assets").join(name), &png).expect("a PNG");
        }
    }
    let named = "7e6d5c4b3a291807";
    let meta = gg_api::asset::Meta::new(named.parse().expect("an ID"));
    let file = ours.join("assets/named.png.meta");
    fs::write(file, meta.text()).expect("its ID file");
    let peer = |net: &Net, mut cx: Context| {
        let mut stack = Stack::default();
        stack.push_layer(Painter::default());
        let names = stack.names().to_vec();
        stack.lockstep(Lockstep::start(net, TESTED, "Tested", BUILD, &names).expect("started"));
        stack.attach(&mut cx).expect("loaded");
        Peer { stack, cx, next: 0 }
    };
    let mut host = peer(
        &Net::Host(crate::args::Listen::at("127.0.0.1:0")),
        Context::seeded(1).root(&ours),
    );
    host.turn();
    host.cx
        .load_named([crate::assets::Asset::Texture(named)], false);
    let texture = host.cx.world().assets().texture(named).expect("loaded");
    let queue = host.stack.commands_of(0);
    queue
        .expect("the painter queues commands")
        .push(&Paint(texture).to_value())
        .expect("the painter takes its commands");
    // Past its delay, which its commands go ahead by alone too.
    for _ in 0..=MOST_DELAY {
        host.turn();
    }
    let sprites = |peer: &Peer| peer.cx.world().query::<&crate::Sprite>().count();
    assert_eq!(sprites(&host), 2);
    let assets = ours.join("assets");
    for name in ["named.png", "named.png.meta"] {
        let to = assets.join(name.replace("named", "renamed"));
        fs::rename(assets.join(name), to).expect("moved");
    }
    host.cx.scan_assets(false);

    let address = host.net().listening.expect("listening").to_string();
    let mut cx = Context::seeded(2).root(&theirs);
    cx.name_as([]);
    let mut joiner = peer(&Net::Join(crate::args::Endpoint::Address(address)), cx);
    let _ = logged.codes.try_iter().count();
    join(&mut host, &mut joiner);
    let path = |peer: &Peer| {
        let assets = peer.cx.world().assets();
        let texture = assets.texture(named)?;
        assets.path(texture).map(str::to_owned)
    };
    assert_eq!(path(&joiner).as_deref(), Some("assets/renamed.png"));
    assert_eq!(sprites(&joiner), 2);
    let at = host.next.max(joiner.next) + 1;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let parted = ["asset.stand_in", "net.desync", "snapshot.changed"];
    assert!(
        !codes.iter().any(|code| parted.contains(&code.as_str())),
        "{codes:?}"
    );
}

thread_local! {
    /// How far player 1 has walked at the exit.
    static EXIT: Cell<u32> = const { Cell::new(u32::MAX) };
}

/// Opens the next level as player 1 is at the [`EXIT`].
struct Exits;

impl Layer for Exits {
    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::each(|world, _| {
            let at = world.query::<&Score>().next().expect("a score").points[1];
            if at == EXIT.get() {
                world.open_level("scenes/next.ron");
                crate::WorldAudio::set_volume(world, crate::Bus::Music, 0.0, Duration::ZERO);
            }
        }))
    }
}

/// A rollback host and its joiner, who walks. The host has the joiner's inputs up to now.
fn walkers() -> (Peer, Peer) {
    EXIT.set(u32::MAX);
    let peer = |net: &Net, seed: u64| {
        let mut stack = Stack::default();
        stack.push_layer(Game::default());
        stack.push_layer(Exits);
        Peer::of(stack, net, Context::seeded(seed), true, None)
    };
    let mut host = peer(&Net::Host(crate::args::Listen::at("127.0.0.1:0")), 1);
    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = peer(&Net::Join(crate::args::Endpoint::Address(address)), 2);
    join(&mut host, &mut joiner);
    joiner.cx.player.queued.push(walks(1.0));
    until(&mut host, &mut joiner, |host, joiner| {
        host.score()[1] > 5 && joiner.score()[1] > 5
    });
    let at = host.next.max(joiner.next) + 2;
    settle(&mut host, &mut joiner, at);
    (host, joiner)
}

fn walks(x: f32) -> crate::player_input::PlayerInput {
    crate::player_input::PlayerInput::Action {
        player: 1,
        action: "Walk".into(),
        value: gg_core::math::Vec2::new(x, 0.0),
    }
}

#[test]
fn leaving_a_peer_carries_a_delayed_release_into_solo_play() {
    let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
    let walk = |x| crate::player_input::PlayerInput::Action {
        player: 0,
        action: "Walk".into(),
        value: gg_core::math::Vec2::new(x, 0.0),
    };
    host.cx.player.queued.push(walk(1.0));
    for _ in 0..=DELAY {
        host.turn();
    }
    host.cx.player.queued.push(walk(0.0));
    host.turn();
    let at = host.score()[0];
    assert!(at > 0);
    host.cx.leave();
    host.turn();
    assert!(!host.cx.networked());
    assert_eq!(host.score()[0], at);
}

/// A tick that a rollback takes back asks for no level. The joiner lets go before the exit, and the
/// host walks them on to it until it hears.
#[test]
fn a_mispredicted_tick_opens_no_level() {
    let _real_time = crate::testing::real_time();
    let (mut host, mut joiner) = walkers();
    let walked = host.score()[1];
    assert_eq!(walked, joiner.score()[1]);
    EXIT.set(walked + 3);
    joiner.cx.player.queued.push(walks(0.0));
    for _ in 0..4 {
        host.turn();
    }
    assert!(
        host.score()[1] >= walked + 3,
        "the host thinks they're there"
    );
    assert_eq!(host.cx.ui.front.goes, None, "but isn't sure");
    assert_eq!(host.cx.volume(crate::Bus::Music), 1.0);
    let at = host.next.max(joiner.next) + 4;
    settle(&mut host, &mut joiner, at);
    assert!(host.score()[1] == joiner.score()[1] && host.score()[1] < walked + 3);
    assert_eq!(host.cx.ui.front.goes, None, "nobody reached the exit");
    assert_eq!(host.cx.volume(crate::Bus::Music), 1.0);
}

/// A tick that asks and runs again, or that was predicted right and doesn't, asks once.
#[test]
fn a_predicted_tick_asks_once_its_final() {
    let _real_time = crate::testing::real_time();
    for again in [false, true] {
        let (mut host, mut joiner) = walkers();
        EXIT.set(host.score()[1] + 3);
        if again {
            // It changes nothing, and has the host run its ticks again.
            joiner.stack_commands(Command::Add {
                player: 1,
                points: 0,
            });
        }
        let mut asks = 0;
        for _ in 0..4 {
            host.turn();
            asks += u32::from(host.cx.ui.front.goes.take().is_some());
        }
        // Until those ticks are final, and a while on.
        let (at, start, mut after) = (host.next, Instant::now(), 0);
        while after < 20 {
            assert!(start.elapsed() < PATIENCE, "never settled");
            joiner.turn();
            host.wait();
            asks += u32::from(host.cx.ui.front.goes.take().is_some());
            pause(&mut host);
            let net = host.net();
            after += u32::from(net.whole >= at && net.predicted.is_empty());
        }
        assert_eq!(asks, 1, "run again: {again}");
        assert_eq!(host.cx.volume(crate::Bus::Music), 0.0);
    }
}

/// A joiner reads its host's stream, and a host its joiner's, without a panic at any bytes.
///
/// The bytes are split into lines as a link's reader splits them ([`read_line`]). A joiner unpacks
/// a world into no more than what came, whatever size its line names, and gathers a parted world
/// within [`MAX_WORLD`]. A host reads hellos of any parts.
#[test]
fn hostile_lines_of_a_peer_fail_without_a_panic() {
    let world = "gg-snapshot 3\nthe host's world\n".repeat(40);
    let packed = pack_world(world.as_bytes()).expect("packed");
    let add = "Variant(\"Add\", [(\"player\", UInt(0)), (\"points\", UInt(3))])";
    let joiner_lines = format!(
        "k\nat 203.0.113.7:40312 192.168.1.5:50123\nheard 9c41e07d3b2f8a65\n\
         world 1234 1238 2 50124 {}\n{packed}end\nc 1238 0 {add}\nt 1238\n\
         h 1234 58183b6352a09a44 fb695ce29daa8479\nparted 1234\nstream 3f8a6c2e9b1d4057\n\
         table 1 Score\nrow 1 Struct([(\"points\", List([UInt(1), UInt(2)]))])\nend\n\
         n List([String(\"5f3c9a1e07b2d846\"), String(\"assets/a.png\")])\n\
         refused it's of another build\n",
        world.len()
    );
    let hello = super::handshake::hello(LOCKSTEP, "Tested", BUILD, "Game", "-", 50123);
    let host_lines =
        format!("{hello}k\njoined 5\nc 5 0 {add}\nt 5\nh 5 0123456789abcdef 0123456789abcdef\n");
    let corpus = [joiner_lines.as_bytes(), host_lines.as_bytes()];
    let hosting = Net::Host(Listen::at("127.0.0.1:0"));
    let mut host = Lockstep::start(&hosting, TESTED, "Tested", BUILD, &["Game"]).expect("started");
    let joining = Net::Join(Endpoint::Address("127.0.0.1:1".to_owned()));
    // A world's unpacking makes room for up to a MiB at once, whatever its line claims.
    let most = |len: usize| (4 << 20) + 64 * len as u64;
    let (mut worlds, mut owed) = (0, 0);
    crate::mutation::fuzz(1, &corpus, 8000, most, |input| {
        let mut joiner =
            Lockstep::start(&joining, TESTED, "Tested", BUILD, &["Game"]).expect("started");
        host.owed = false;
        let mut reader = input;
        while let Ok(Some(line)) = read_line(&mut reader, MAX_LINE) {
            if let Some((_, world)) = joiner.read(&line) {
                assert!(world.len() <= input.len() * 1000, "{}", world.len());
                worlds += 1;
            }
            host.read(&line);
        }
        owed += usize::from(host.owed);
    });
    // The corpus's and some mutations' worlds unpacked, and hellos were taken.
    assert!(worlds > 100 && owed > 100, "{worlds} worlds, {owed} hellos");
}

/// A peer reads the other's packets of inputs, once opened, without a panic at any bytes.
///
/// It holds the inputs of no tick [`AHEAD`] or more past the first it hasn't had whole, and no
/// more bytes of them than it holds at most.
#[test]
fn hostile_packets_of_a_peer_fail_without_a_panic() {
    let add = "Variant(\"Add\", [(\"player\", UInt(1)), (\"points\", UInt(3))])";
    let packets = [
        "a 0 0 0 - 0 - -\n".to_owned(),
        format!("a 0 0 3 2 1500 1499 4\nc 1 0 {add}\nt 1\nt 2\nc 3 1 UInt(7)\nc 3 0 {add}\nt 3\n"),
        "a 0 5 9 -3 77 - -\nt 9\nt 10\nt 63\n".to_owned(),
    ];
    let corpus: Vec<&[u8]> = packets.iter().map(|packet| packet.as_bytes()).collect();
    let joining = Net::Join(Endpoint::Address("127.0.0.1:1".to_owned()));
    let now = Instant::now();
    let most = |len: usize| (1 << 20) + 64 * len as u64;
    let mut read = 0;
    crate::mutation::fuzz(2, &corpus, 10_000, most, |input| {
        let mut joiner =
            Lockstep::start(&joining, TESTED, "Tested", BUILD, &["Game"]).expect("started");
        read += usize::from(joiner.read_ticks(input, now).is_some() && !joiner.theirs.is_empty());
        let ticks = joiner.theirs.keys();
        assert!(ticks.max().is_none_or(|&tick| tick < AHEAD));
        assert!(joiner.theirs_held <= joiner.most_held);
    });
    assert!(read > 100, "{read} packets held inputs");
}

/// Commands from another run, as text, are each read, checked for the player they name and pushed
/// to their layer's queue, or refused, without a panic at any bytes.
#[test]
fn hostile_commands_fail_without_a_panic() {
    use gg_core::math::Vec2;

    use crate::Entity;
    use crate::player_input::PlayerInput;

    /// The kinds of fields games' commands hold beside [`Command`]'s.
    #[derive(Reflect)]
    enum Varied {
        Select {
            unit: Option<Entity>,
            units: Vec<Entity>,
        },
        Area {
            corners: [Vec2; 4],
            colors: [[f32; 3]; 2],
            queue: bool,
        },
        Named {
            text: String,
            lines: f32,
        },
        Swarm(u32),
    }

    let mut cx = Context::seeded(1);
    let mut spawn = || cx.world_mut().spawn((crate::Transform::IDENTITY,));
    let [a, b] = [spawn(), spawn()];
    let entity = |entity| Value::Entity(entity);
    let varied = [
        Value::Variant(
            "Select".into(),
            vec![
                ("unit".into(), Value::Option(Some(Box::new(entity(a))))),
                ("units".into(), Value::List(vec![entity(a), entity(b)])),
            ],
        ),
        Value::Variant(
            "Area".into(),
            vec![
                (
                    "corners".into(),
                    Value::List(vec![Value::Vec2(Vec2::ONE); 4]),
                ),
                (
                    "colors".into(),
                    Value::List(vec![Value::List(vec![Value::F32(0.5); 3]); 2]),
                ),
                ("queue".into(), Value::Bool(true)),
            ],
        ),
        Value::Variant(
            "Named".into(),
            vec![
                ("text".into(), Value::String("é \"x\"\n".to_owned())),
                ("lines".into(), Value::F32(-2.5)),
            ],
        ),
        Value::Variant("Swarm".into(), vec![("0".into(), Value::UInt(10_000))]),
    ];
    let texts = varied.map(|value| {
        let mut text = String::new();
        crate::recording::text::write(&mut text, &value, cx.world());
        text
    });
    let mut pushes = Vec::<Varied>::new();
    for text in &texts {
        let read = Text::parse(text, 1).expect("a value").value(cx.world());
        Commands::push(&mut pushes, &read).expect("pushed");
    }
    assert_eq!(pushes.len(), 4);
    let texts = texts.iter().map(String::as_str).chain([
        "Variant(\"Add\", [(\"player\", UInt(1)), (\"points\", UInt(3))])",
        "Variant(\"Add\", [(\"player\", Int(1)), (\"points\", UInt(4294967295))])",
        "Struct([(\"0\", Texture(\"assets/a.png\"))])",
        "Variant(\"Act\", [(\"0\", Struct([(\"player\", UInt(0))]))])",
        "List([Option(Some(Struct([(\"player\", UInt(1))]))), F32(1.5), String(\"\\n\")])",
        "Variant(\"Pressed\", [(\"player\", UInt(1)), (\"ui\", String(\"menu\")), \
         (\"node\", String(\"play\"))])",
        "Variant(\"Scene\", [(\"player\", UInt(1)), (\"scene\", String(\"scenes/a.ron\"))])",
    ]);
    let texts: Vec<&str> = texts.collect();
    let corpus: Vec<&[u8]> = texts.iter().map(|text| text.as_bytes()).collect();
    let most = |len: usize| (1 << 20) + 256 * len as u64;
    let mut pushed = 0;
    crate::mutation::fuzz(3, &corpus, 4000, most, |input| {
        let Ok(text) = std::str::from_utf8(input) else {
            return;
        };
        // A peer's command loads what it names, and a client's names only what's loaded. A peer's
        // that names an asset is left out, so no test reads a file a mutation names.
        let named = Text::parse(text, 1).is_ok_and(|text| {
            let mut names = Vec::new();
            text.assets(&mut names);
            !names.is_empty()
        });
        let commands = [true, false].into_iter().filter(|&remote| remote || !named);
        let commands = commands.map(|remote| Queued {
            layer: 0,
            player: Some(1),
            remote,
            text: text.to_owned(),
        });
        let merged = Merged {
            commands: commands.collect(),
            ..Merged::default()
        };
        let mut adds = Vec::<Command>::new();
        merged.fill(0, "Game", &mut adds, &mut cx);
        let mut inputs = Vec::<PlayerInput>::new();
        merged.fill(0, PLAYER_INPUT, &mut inputs, &mut cx);
        let mut varied = Vec::<Varied>::new();
        merged.fill(0, "Varied", &mut varied, &mut cx);
        merged.fill(0, "Shows", &mut Vec::<Show>::new(), &mut cx);
        pushed += adds.len() + inputs.len() + varied.len();
    });
    assert!(pushed > 100, "{pushed} commands pushed");
}

/// Records the largest field value logged by any tracing event.
struct MaxField(Arc<std::sync::atomic::AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for MaxField {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Measure<'a>(&'a std::sync::atomic::AtomicUsize);
        impl tracing::field::Visit for Measure<'_> {
            fn record_str(&mut self, _: &tracing::field::Field, value: &str) {
                self.0.fetch_max(value.len(), Ordering::Relaxed);
            }
            fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                let len = format!("{value:?}").len();
                self.0.fetch_max(len, Ordering::Relaxed);
            }
        }
        event.record(&mut Measure(&self.0));
    }
}

/// A lockstep host takes `joined` only once after sending its world, with a valid tick.
///
/// Pre-hello, pre-world, duplicate, malformed, and oversized `joined` lines drop the peer without
/// setting `joined` or logging unbounded payloads.
#[test]
fn a_lockstep_host_rejects_premature_duplicate_and_malformed_joined() {
    use std::sync::atomic::AtomicUsize;

    let _real_time = crate::testing::real_time();
    let max_logged = Arc::new(AtomicUsize::new(0));
    let logged = crate::testing::logged_with(MaxField(Arc::clone(&max_logged)));
    let hosting = Net::Host(Listen::at("127.0.0.1:0"));
    let linked = || {
        let [other, (stream, keys)] = super::secure::linked();
        let link = Link::new(
            stream,
            Vec::new(),
            keys,
            true,
            None,
            Clock::default(),
            Reads::PEER,
            None,
        );
        (link.expect("a link"), other)
    };
    let huge = format!("joined {}", "x".repeat(64 << 10));

    // Pre-hello: rejected without setting `joined`.
    let mut host = Lockstep::start(&hosting, TESTED, "Tested", BUILD, &[]).expect("started");
    let (link, _other) = linked();
    assert!(link.unhello.is_some());
    host.link = Some(link);
    host.read("joined 0");
    assert!(host.link.is_none(), "pre-hello joined dropped");

    // Post-hello, before world is sent (`owed == true`, `from == None`): rejected.
    let mut host = Lockstep::start(&hosting, TESTED, "Tested", BUILD, &[]).expect("started");
    let (mut link, _other) = linked();
    link.hello_came();
    host.link = Some(link);
    host.owed = true;
    host.read("joined 0");
    assert!(host.link.is_none(), "pre-world joined dropped");

    // After world is sent: malformed and oversized `joined` lines are rejected cleanly.
    for bad in ["joined", "joined abc", "joined 9223372036854775808", &huge] {
        let mut host = Lockstep::start(&hosting, TESTED, "Tested", BUILD, &[]).expect("started");
        let (mut link, _other) = linked();
        link.hello_came();
        host.link = Some(link);
        host.owed = false;
        host.from = Some(4);
        host.read(bad);
        assert!(host.link.is_none(), "bad joined dropped");
    }

    // Valid `joined` sets `link.joined`; duplicate `joined` (normal or oversized) drops the peer.
    for dup in ["joined 0", &huge] {
        let mut host = Lockstep::start(&hosting, TESTED, "Tested", BUILD, &[]).expect("started");
        let (mut link, _other) = linked();
        link.hello_came();
        host.link = Some(link);
        host.owed = false;
        host.from = Some(4);
        host.read("joined 0");
        assert!(host.link.as_ref().is_some_and(|link| link.joined));
        host.read(dup);
        assert!(host.link.is_none(), "duplicate joined dropped");
    }
    assert!(logged.codes.try_iter().any(|code| code == "net.lost"));
    assert!(
        max_logged.load(Ordering::Relaxed) < 1024,
        "oversized payload reached logs: {}",
        max_logged.load(Ordering::Relaxed)
    );
}

/// A server drops clients that send `joined` before hello, before their world is sent, or with an
/// oversized payload, without logging unbounded text.
#[test]
fn a_server_drops_clients_sending_premature_or_oversized_joined() {
    use std::sync::atomic::AtomicUsize;

    let _real_time = crate::testing::real_time();
    let max_logged = Arc::new(AtomicUsize::new(0));
    let logged = crate::testing::logged_with(MaxField(Arc::clone(&max_logged)));
    let listen = Listen::at("127.0.0.1:0");
    let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
    server.time = test_clock();
    let address = server.listening.expect("listening");
    let valid_hello = hello(super::server::PROTOCOL, "Tested", BUILD, "", "-", 1);
    let huge = format!("joined {}\n", "x".repeat(64 << 10));
    let pipelined = format!("{valid_hello}joined 0\n");
    let mut next = 0;
    for payload in ["joined 0\n", &pipelined, &huge] {
        let mut stream = TcpStream::connect(address).expect("connected");
        let end = super::secure::End::Makes(&TESTED.code());
        let keys = super::secure::handshake(&mut stream, end).expect("a handshake");
        let mut sealer = Sealer::new(Arc::new(keys));
        sealer.write(&mut stream, payload.as_bytes()).expect("sent");
        until_closed(&stream, || {
            let _ = server.turn(next);
            next += 1;
        });
    }
    assert!(logged.codes.try_iter().any(|code| code == "net.lost"));
    assert!(
        max_logged.load(Ordering::Relaxed) < 1024,
        "oversized payload reached logs: {}",
        max_logged.load(Ordering::Relaxed)
    );
}

/// [`wire_preview`](super::wire_preview) keeps short text unchanged and clips longer text on a
/// UTF-8 character boundary.
#[test]
fn wire_preview_truncates_on_utf8_boundaries() {
    use std::borrow::Cow;

    use super::{MAX_WIRE_LOG, wire_preview};

    assert_eq!(wire_preview(""), Cow::Borrowed(""));
    let exact = "a".repeat(MAX_WIRE_LOG);
    assert_eq!(wire_preview(&exact), Cow::Borrowed(exact.as_str()));

    let over = "b".repeat(MAX_WIRE_LOG + 100);
    let clipped = wire_preview(&over);
    assert!(matches!(clipped, Cow::Owned(_)));
    assert!(clipped.starts_with(&"b".repeat(MAX_WIRE_LOG)));
    assert!(clipped.contains(&format!("of {}", over.len())), "{clipped}");

    // Multi-byte UTF-8 characters straddling `MAX_WIRE_LOG` never panic or split a code point.
    for (prefix_len, ch) in [
        (MAX_WIRE_LOG - 1, 'é'),
        (MAX_WIRE_LOG - 1, '€'),
        (MAX_WIRE_LOG - 2, '€'),
        (MAX_WIRE_LOG - 1, '🦀'),
        (MAX_WIRE_LOG - 3, '🦀'),
    ] {
        let mut text = "x".repeat(prefix_len);
        for _ in 0..8 {
            text.push(ch);
        }
        let clipped = wire_preview(&text);
        assert!(clipped.starts_with(&"x".repeat(prefix_len)));
        assert!(!clipped.starts_with(&format!("{}{ch}", "x".repeat(prefix_len))));
        assert!(clipped.len() < MAX_WIRE_LOG + 64, "{clipped}");
    }
}

/// Repeated refused peer edits/scenes throttle `net.bad_command`, and oversized payloads stay
/// bounded in logs.
#[test]
fn bad_peer_edits_and_scenes_are_rate_limited_and_bounded() {
    use std::sync::atomic::AtomicUsize;

    let max_logged = Arc::new(AtomicUsize::new(0));
    let logged = crate::testing::logged_with(MaxField(Arc::clone(&max_logged)));
    let clock = Clock::driven();
    let hosting = Net::Host(Listen::at("127.0.0.1:0"));
    let mut host = Lockstep::start(&hosting, TESTED, "Tested", BUILD, &[]).expect("started");
    host.clock = clock.clone();
    host.whole = 10;

    let mut cx = Context::seeded(1);
    let burst = super::handshake::WARNING_BURST as usize;
    let inputs = host.theirs.entry_or_default(0);
    inputs.whole = true;
    for _ in 0..(burst + 15) {
        inputs.edits.push((None, "not valid ron(".to_owned()));
    }
    let _ = host.inputs(0, &mut cx);
    let first: Vec<_> = logged
        .codes
        .try_iter()
        .filter(|code| code == "net.bad_command")
        .collect();
    assert_eq!(first.len(), burst, "throttled to the token bucket burst");

    // Once time advances, one more warning logs and an oversized malformed scene stays clipped.
    clock.advance(Duration::from_secs(2));
    let inputs = host.theirs.entry_or_default(1);
    inputs.whole = true;
    inputs.scenes.push((None, "x".repeat(64 << 10)));
    let _ = host.inputs(1, &mut cx);
    let second: Vec<_> = logged
        .codes
        .try_iter()
        .filter(|code| code == "net.bad_command")
        .collect();
    assert_eq!(second.len(), 1, "refilled after advancing the clock");
    assert!(
        max_logged.load(Ordering::Relaxed) < 1024,
        "oversized scene payload reached logs: {}",
        max_logged.load(Ordering::Relaxed)
    );
}

/// A `refused` line from a host or server logs `net.refused` once, clips long reasons, and does
/// not double-log `net.lost`.
#[test]
fn refused_peer_logs_net_refused_without_duplicate_net_lost() {
    use std::sync::atomic::AtomicUsize;

    let _real_time = crate::testing::real_time();
    let max_logged = Arc::new(AtomicUsize::new(0));
    let logged = crate::testing::logged_with(MaxField(Arc::clone(&max_logged)));
    let huge_refusal = format!("refused {}", "r".repeat(64 << 10));

    let check_refusal = |peer: &str| {
        let codes: Vec<_> = logged
            .codes
            .try_iter()
            .filter(|code| code == "net.refused" || code == "net.lost")
            .collect();
        assert_eq!(codes, ["net.refused"], "{peer}");
    };

    let join = Net::Join(Endpoint::Address("127.0.0.1:1".to_owned()));
    let mut joiner = Lockstep::start(&join, TESTED, "Tested", BUILD, &[]).expect("started");
    let [_other, (stream, keys)] = super::secure::linked();
    let link = Link::new(
        stream,
        Vec::new(),
        keys,
        false,
        None,
        Clock::default(),
        Reads::PEER,
        None,
    )
    .expect("a link");
    joiner.link = Some(link);
    joiner.read(&huge_refusal);
    assert!(joiner.link.is_none());
    check_refusal("lockstep joiner");

    let mut client = Client::start(
        &Endpoint::Address("127.0.0.1:1".to_owned()),
        TESTED.code(),
        "Tested",
        BUILD,
        &[],
    )
    .expect("started");
    let [_other_client, (stream, keys)] = super::secure::linked();
    let link = Link::new(
        stream,
        Vec::new(),
        keys,
        false,
        None,
        Clock::default(),
        Reads::PEER,
        None,
    )
    .expect("a link");
    client.link = Some(link);
    let _ = client.read(&huge_refusal, Instant::now());
    assert!(client.link.is_none());
    check_refusal("client");
    assert!(
        max_logged.load(Ordering::Relaxed) < 1024,
        "oversized refusal reached logs: {}",
        max_logged.load(Ordering::Relaxed)
    );
}

/// Pre-hello refusal, lost, bad-line, traffic, and server-full logs all share the listener's
/// refusal token bucket so a flood cannot bypass the rate limit.
#[test]
fn pre_hello_flood_logs_stay_within_the_refusal_bucket() {
    let _real_time = crate::testing::real_time();
    let burst = super::handshake::WARNING_BURST as usize;
    let noisy = ["net.refused", "net.lost", "net.bad_line", "net.traffic"];

    // 1. Lockstep host: flood bad hellos, unrecognized pre-hello lines, and invalid UTF-8 lines.
    {
        let logged = crate::testing::logged();
        let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
        let net = host.net();
        let bad_hello = hello(
            net.protocol(),
            net.app,
            "another-build",
            &net.layers,
            &net.data,
            9,
        );
        let start = Instant::now();
        for i in 0..24usize {
            let (mut stream, mut sealer) = stranger(&mut host);
            let payload: &[u8] = match i % 3 {
                0 => bad_hello.as_bytes(),
                1 => b"joined 0\n",
                _ => b"\xff\xfe\xfd\n",
            };
            let _ = sealer.write(&mut stream, payload);
            until_closed(&stream, || host.turn());
            // Its place comes back once its link's writing thread has let it go.
            until_none_under_way(&mut host);
        }
        let elapsed = start.elapsed().as_secs() as usize;
        let bucket_logged = match &host.net().find {
            super::lockstep::Find::Host(accepted) => accepted.refusals_logged() as usize,
            super::lockstep::Find::Join { .. } => panic!("a host"),
        };
        let count = logged
            .codes
            .try_iter()
            .filter(|code| noisy.contains(&code.as_str()))
            .count();
        let cap = burst + elapsed + 2;
        assert!(
            bucket_logged >= burst && bucket_logged <= cap,
            "lockstep pre-hello flood consumed {bucket_logged} bucket tokens (expected {burst}..={cap})"
        );
        assert!(
            count <= cap,
            "lockstep pre-hello flood logged {count} main-thread events (cap {cap})"
        );
    }

    // 2. Server: flood bad hellos, unrecognized pre-hello lines, and invalid UTF-8 lines.
    {
        let logged = crate::testing::logged();
        let listen = Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        server.time = test_clock();
        let address = server.listening.expect("listening");
        let bad_hello = hello(
            super::server::PROTOCOL,
            "Tested",
            "another-build",
            "",
            "-",
            1,
        );
        let start = Instant::now();
        let mut next = 0u64;
        for i in 0..24usize {
            let mut stream = TcpStream::connect(address).expect("connected");
            let end = super::secure::End::Makes(&TESTED.code());
            let keys = super::secure::handshake(&mut stream, end).expect("a handshake");
            let mut sealer = Sealer::new(Arc::new(keys));
            let payload: &[u8] = match i % 3 {
                0 => bad_hello.as_bytes(),
                1 => b"junk-pre-hello\n",
                _ => b"\xff\xfe\xfd\n",
            };
            let _ = sealer.write(&mut stream, payload);
            let mut turn = || {
                let _ = server.turn(next);
                next += 1;
            };
            until_closed(&stream, &mut turn);
            while server.under_way() > 0 {
                assert!(start.elapsed() < PATIENCE, "its place never came back");
                server.turn(next);
                next += 1;
                thread::sleep(Duration::from_millis(1));
            }
        }
        let elapsed = start.elapsed().as_secs() as usize;
        let bucket_logged = server.refusals_logged() as usize;
        let codes: Vec<_> = logged.codes.try_iter().collect();
        let warnings = codes
            .iter()
            .filter(|code| matches!(code.as_str(), "net.refused" | "net.lost" | "net.bad_line"))
            .count();
        let traffic = codes
            .iter()
            .filter(|code| code.as_str() == "net.traffic")
            .count();
        let cap = burst + elapsed + 2;
        assert!(
            bucket_logged >= burst && bucket_logged <= cap,
            "server pre-hello flood consumed {bucket_logged} bucket tokens (expected {burst}..={cap})"
        );
        assert!(
            warnings <= cap && traffic <= cap,
            "server pre-hello flood logged {warnings} warnings and {traffic} traffic lines (cap {cap} each)"
        );
    }
}

/// A refused peer or client that sends trailing bytes immediately after its bad hello still reads
/// the full `refused` line cleanly, and then draws a reset if it keeps trickling bytes.
#[test]
fn a_refused_peer_sending_trailing_bytes_reads_its_refusal_then_resets() {
    let _real_time = crate::testing::real_time();
    // Send each probe byte promptly, as Link does, even with a previous write unacknowledged.
    let probes = |stream: &TcpStream| {
        stream
            .set_nodelay(true)
            .expect("send probes without batching")
    };
    let trailing = format!("at 127.0.0.1:9999 127.0.0.1:9999\n{}\n", "z".repeat(4096));

    // 1. Lockstep host.
    {
        let mut host = Peer::host(Context::seeded(1), Game::default(), 1);
        let (mut joiner, keys) = keyed_stranger(&mut host);
        probes(&joiner);
        let mut sealer = Sealer::new(Arc::clone(&keys));
        let net = host.net();
        let said = hello(
            net.protocol(),
            net.app,
            "another-build",
            &net.layers,
            &net.data,
            9,
        );
        joiner.set_read_timeout(Some(LOST)).expect("a timeout");
        sealer
            .write(&mut joiner, said.as_bytes())
            .expect("said hello");
        sealer
            .write(&mut joiner, trailing.as_bytes())
            .expect("sent trailing bytes");
        let last = last_line(&joiner, keys, || host.turn());
        assert!(
            last.starts_with("refused "),
            "lockstep joiner lost its refusal under trailing bytes: {last:?}"
        );
        let reset = resets(&joiner);
        assert!(reset, "lockstep host did not reset after refusal drain");
    }

    // 2. Server.
    {
        let listen = Listen::at("127.0.0.1:0");
        let mut server = Server::start(&listen, TESTED, "Tested", BUILD, &[]).expect("started");
        let address = server.listening.expect("listening");
        let mut stream = TcpStream::connect(address).expect("connected");
        probes(&stream);
        let end = super::secure::End::Makes(&TESTED.code());
        let keys = Arc::new(super::secure::handshake(&mut stream, end).expect("a handshake"));
        let mut sealer = Sealer::new(Arc::clone(&keys));
        let said = hello(
            super::server::PROTOCOL,
            "Tested",
            "another-build",
            "",
            "-",
            1,
        );
        stream.set_read_timeout(Some(LOST)).expect("a timeout");
        sealer
            .write(&mut stream, said.as_bytes())
            .expect("said hello");
        sealer
            .write(&mut stream, trailing.as_bytes())
            .expect("sent trailing bytes");
        let mut next = 0u64;
        let last = last_line(&stream, keys, || {
            let _ = server.turn(next);
            next += 1;
        });
        assert!(
            last.starts_with("refused "),
            "server client lost its refusal under trailing bytes: {last:?}"
        );
        let reset = resets(&stream);
        assert!(reset, "server did not reset after refusal drain");
    }
}

/// A refused link's drain ends its reading thread, which would take the bytes that the drain waits
/// for. A peer trickles bytes to both.
#[test]
fn a_drain_ends_the_reading_thread_beside_it() {
    use std::io::Write as _;

    let _real_time = crate::testing::real_time();
    let linger = Duration::from_millis(200);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bound");
    let address = listener.local_addr().expect("an address");
    let mut peer = TcpStream::connect(address).expect("connected");
    let (mut ours, _) = listener.accept().expect("accepted");
    let mut reading = ours.try_clone().expect("a clone");
    let (ended, end) = mpsc::channel();
    let reader = thread::spawn(move || {
        while matches!(reading.read(&mut [0]), Ok(1)) {}
        ended.send(()).expect("the test waits");
    });
    let (stop, stopped) = mpsc::channel::<()>();
    let trickle = thread::spawn(move || {
        while stopped.recv_timeout(Duration::from_millis(5)) == Err(RecvTimeoutError::Timeout) {
            peer.write_all(&[0]).expect("the connection stays open");
        }
    });
    super::link::drain(&mut ours, linger, 64 << 10);
    // The connection is open and the peer still sends, so only the drain can have ended it.
    let ended = end.recv_timeout(PATIENCE);
    drop(stop);
    trickle.join().expect("the peer ends");
    drop(ours);
    assert_eq!(ended, Ok(()), "the reading thread kept reading");
    reader.join().expect("the reading thread ends");
}

/// [`TickMap`](super::lockstep::TickMap) maintains sorted tick order across sequential,
/// out-of-order, overwrite, removal, sparse-jump, and zero-allocation `trim_before` operations.
#[test]
fn tick_map_handles_out_of_order_trim_and_sparse_jumps() {
    use super::lockstep::TickMap;

    let mut map: TickMap<u64> = TickMap::with_capacity(32);
    for tick in 0..10u64 {
        assert_eq!(map.insert(tick, tick * 10), None);
    }
    assert_eq!(map.first_key_value(), Some((&0, &0)));
    assert_eq!(map.last_key_value(), Some((&9, &90)));
    assert_eq!(map.pop_first(), Some((0, 0)));
    assert_eq!(map.remove(&5), Some(50));
    assert_eq!(map.remove(&9), Some(90));
    assert_eq!(map.remove(&999), None);

    // Out-of-order inserts, sparse jumps, and overwrites.
    assert_eq!(map.insert(1000, 10_000), None);
    assert_eq!(map.insert(500, 5_000), None);
    assert_eq!(map.insert(5, 55), None);
    assert_eq!(map.insert(500, 5_555), Some(5_000));
    assert_eq!(map[&500], 5_555);
    *map.entry_or_default(750) = 7_500;
    assert_eq!(map.get(&750), Some(&7_500));

    let keys: Vec<u64> = map.keys().copied().collect();
    assert!(keys.windows(2).all(|w| w[0] < w[1]), "unsorted: {keys:?}");
    let tail: Vec<u64> = map.range_from(500).map(|(&k, _)| k).collect();
    assert_eq!(tail, vec![500, 750, 1000]);

    // `trim_before` pops from the front in place without allocating.
    let (allocs, ()) = crate::allocations::counted(|| {
        map.trim_before(500);
    });
    assert_eq!(allocs, 0, "trim_before allocated {allocs} times");
    assert_eq!(
        map.keys().copied().collect::<Vec<_>>(),
        vec![500, 750, 1000]
    );
    assert_eq!(map.pop_first(), Some((500, 5_555)));
    assert_eq!(map.len(), 2);
}

/// Command-free peer turns and ticks allocate nothing once their buffers and copies have room.
#[test]
fn a_steady_state_command_free_peer_tick_does_not_allocate() {
    use crate::allocations::counted;

    let _real_time = crate::testing::real_time();
    for rollback in [false, true] {
        let game = Game {
            rollback,
            ..Game::default()
        };
        let mut host = Peer::host(Context::seeded(1), game, 2);
        let mut joiner = Peer::joiner(&mut host);
        join(&mut host, &mut joiner);

        // A late reader can make the next tick need another world to compare, and a late writer
        // another string. Start each batch with every hash compared, both peers holding all the
        // inputs the other has sent, and the host's writer done with its strings.
        let exchange = |host: &mut Peer, joiner: &mut Peer| {
            let start = Instant::now();
            let mut allocs = 0;
            while host.net().whole < joiner.net().tagged
                || joiner.net().whole < host.net().tagged
                || !host.net().hashes[0].is_empty()
                || !joiner.net().hashes[0].is_empty()
                || host.net().link.as_ref().expect("a link").spares() < DELAY as usize
            {
                assert!(start.elapsed() < PATIENCE, "exchange stalled");
                allocs += counted(|| host.wait()).0;
                joiner.wait();
                pause(host);
            }
            allocs
        };
        let at = host.next.max(joiner.next) + 8;
        settle(&mut host, &mut joiner, at);
        exchange(&mut host, &mut joiner);

        // The host runs four ticks first, or fewer in lockstep once its delay falls, as it does
        // when a late thread draws an exchange out. In rollback it must predict the last two, then
        // settle them from the saved worlds when the joiner catches up.
        let mut batch = || {
            let next = match rollback {
                true => host.next + DELAY,
                false => host.net().tagged.min(joiner.net().tagged),
            };
            let ticks = next - host.next;
            assert!(ticks >= LEAST_DELAY, "{ticks} ticks");
            let (allocs, ()) = counted(|| {
                for _ in 0..ticks {
                    host.turn();
                }
            });
            assert_eq!(host.next, next);
            if rollback {
                assert_eq!(host.net().predicted.len() as u64, DELAY - ROLLBACK_DELAY);
            }
            for _ in 0..ticks {
                joiner.turn();
            }
            assert_eq!(joiner.next, next);
            allocs + exchange(&mut host, &mut joiner)
        };
        batch();
        for _ in 0..5 {
            assert_eq!(batch(), 0, "rollback={rollback}: command-free host ticks");
        }
    }
}

/// A peer's world copies count dynamic 2D/3D physics state and Luau beside-world state against
/// their byte budgets ([`Lockstep::measure`]).
#[test]
fn a_peer_s_copies_count_physics_state_against_their_budget() {
    let _real_time = crate::testing::real_time();
    let mut host = Peer::host(
        Context::seeded(1),
        Game {
            rollback: true,
            ..Game::default()
        },
        1,
    );
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);

    let mut world = host.cx.world().clone();
    let floor = crate::Transform {
        translation: gg_core::math::DVec3::new(0.0, -0.5, 0.0),
        scale: gg_core::math::Vec3::new(16.0, 1.0, 16.0),
        ..crate::Transform::IDENTITY
    };
    let fixed2d = crate::RigidBody2D {
        body_type: crate::BodyType::Static,
        ..crate::RigidBody2D::default()
    };
    world.spawn((floor, fixed2d, crate::BoxCollider2D::default()));
    for i in 0..8 {
        let at = crate::Transform {
            translation: gg_core::math::DVec3::new(f64::from(i) * 0.5, 0.5, 0.0),
            ..crate::Transform::IDENTITY
        };
        world.spawn((
            at,
            crate::RigidBody2D::default(),
            crate::BoxCollider2D::default(),
        ));
    }
    let fixed3d = crate::RigidBody3D {
        body_type: crate::BodyType::Static,
        ..crate::RigidBody3D::default()
    };
    world.spawn((floor, fixed3d, crate::BoxCollider3D::default()));
    for i in 0..4 {
        let at = crate::Transform {
            translation: gg_core::math::DVec3::new(f64::from(i) * 0.5, 0.5, 0.0),
            ..crate::Transform::IDENTITY
        };
        world.spawn((
            at,
            crate::RigidBody3D::default(),
            crate::BoxCollider3D::default(),
        ));
    }
    for _ in 0..5 {
        crate::step_physics(&mut world);
    }

    let p2d = world
        .resource::<crate::Physics2D>()
        .map_or(0, crate::Physics2D::state_bytes);
    let p3d = world
        .resource::<crate::Physics3D>()
        .map_or(0, crate::Physics3D::state_bytes);
    assert!(
        p2d > 0 && p3d > 0,
        "physics state populated: 2d={p2d}, 3d={p3d}"
    );

    let base_without_physics = {
        let [slots, ids] = world.index_bytes();
        world
            .measure(&mut crate::ecs::Measured::default())
            .saturating_add(slots as u64)
            .saturating_add(ids as u64)
            .saturating_add(world.tables_unmeasured())
    };
    let net = host.net();
    let full = net.measure(&world);
    assert_eq!(full, measured(&world));
    assert!(
        full >= base_without_physics + p2d + p3d,
        "Lockstep::measure ({full}) omitted physics state (base={base_without_physics}, 2d={p2d}, 3d={p3d})"
    );

    // Budget sized for 2 copies using the full physics-inclusive measure caps desync copies at 2.
    net.most_copied = net.compared() + 2 * full;
    let first = net.whole + 1000;
    for tick in first..first + 5 {
        let measure = net.measure(&world);
        net.finish(tick, &world, measure);
    }
    assert_eq!(net.worlds.range_from(first).count(), 2);
}

/// An offered `Edit::Undo` queued across a joiner's join stays in lockstep without desyncing,
/// both when undoing a pre-join `Apply` (cleared by `Edit::Renew`) and when both `Apply` and
/// `Undo` sit in `ours[next..from]`.
#[cfg(feature = "dev")]
#[test]
fn an_offered_undo_queued_across_a_join_does_not_desync() {
    let _real_time = crate::testing::real_time();

    // Case 1: pre-join `Apply` already applied on host + `Undo` queued in `ours[next..from]`.
    {
        let logged = crate::testing::logged();
        let mut host = Peer::host(Context::seeded(1), Game::default(), 2);
        let apply = host.set("editor", 0, 77);
        let applied_ticket = host.net().offer(apply);
        while !host.net().is_done(applied_ticket) {
            host.turn();
        }
        assert_eq!(host.score(), [77, 0]);

        // Raise delay so `Undo` sits in `ours[next..from]` when the joiner connects.
        host.net().delay = 4;
        let undo_ticket = host.net().offer(Edit::Undo {
            author: "editor".to_owned(),
            force: false,
        });
        // Run one tick so `Undo` moves from `offered` into `ours[at]` with `at > host.next`.
        host.turn();
        assert!(!host.net().is_done(undo_ticket));
        let next = host.next;
        assert!(
            host.net()
                .ours
                .range_from(next)
                .any(|(_, inputs)| !inputs.edits.is_empty()),
            "undo queued in ours[next..]"
        );

        let mut joiner = Peer::joiner(&mut host);
        join(&mut host, &mut joiner);
        until(&mut host, &mut joiner, |host, _| {
            host.net().is_done(undo_ticket)
        });
        let (_, done) = host.net().done(undo_ticket).expect("undo done");
        assert_eq!(done.expect("stepped"), Done::Stepped(None));
        let at = host.next.max(joiner.next) + 4;
        meet(&mut host, &mut joiner, at);
        assert_eq!(host.score(), [77, 0]);
        assert_eq!(joiner.score(), [77, 0]);
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
        let codes: Vec<_> = logged.codes.try_iter().collect();
        assert!(!codes.iter().any(|c| c == "net.desync"), "{codes:?}");
    }

    // Case 2: both `Apply` and `Undo` queued in `ours[next..from]` across join.
    {
        let logged = crate::testing::logged();
        let mut host = Peer::host(Context::seeded(1), Game::default(), 2);
        host.net().delay = 4;
        let apply = host.set("editor", 0, 99);
        let apply_ticket = host.net().offer(apply);
        let undo_ticket = host.net().offer(Edit::Undo {
            author: "editor".to_owned(),
            force: false,
        });
        // Run one tick so both edits move into `ours[at]` with `at > host.next`.
        host.turn();
        assert!(!host.net().is_done(apply_ticket));
        assert!(!host.net().is_done(undo_ticket));

        let mut joiner = Peer::joiner(&mut host);
        join(&mut host, &mut joiner);
        until(&mut host, &mut joiner, |host, _| {
            host.net().is_done(apply_ticket) && host.net().is_done(undo_ticket)
        });
        let (_, applied) = host.net().done(apply_ticket).expect("apply done");
        assert!(matches!(applied, Ok(Done::Applied(_))), "{applied:?}");
        let (_, undone) = host.net().done(undo_ticket).expect("undo done");
        assert!(matches!(undone, Ok(Done::Stepped(Some(_)))), "{undone:?}");
        let at = host.next.max(joiner.next) + 4;
        meet(&mut host, &mut joiner, at);
        assert_eq!(host.score(), [0, 0]);
        assert_eq!(joiner.score(), [0, 0]);
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
        let codes: Vec<_> = logged.codes.try_iter().collect();
        assert!(!codes.iter().any(|c| c == "net.desync"), "{codes:?}");
    }
}

/// A gesture that turns from the host's playing copy alone to both its worlds is two edits on the
/// joiner too, so an undo parts nothing.
///
/// So are a gesture of each peer's with one number, because each run's own Inspector numbers its
/// gestures from 1.
#[cfg(feature = "dev")]
#[test]
fn a_gesture_that_turns_from_the_hosts_copy_splits_on_both_peers() {
    let _real_time = crate::testing::real_time();
    for by_joiner in [false, true] {
        let logged = crate::testing::logged();
        let mut host = Peer::host(Context::seeded(1), Game::default(), 0);
        host.stack.play(&mut host.cx, 0);
        let mut joiner = Peer::joiner(&mut host);
        join(&mut host, &mut joiner);
        for (points, play) in [(100, true), (200, false)] {
            let peer = if by_joiner && !play {
                &mut joiner
            } else {
                &mut host
            };
            let Edit::Apply { author, operations } = peer.set("inspector", 0, points) else {
                unreachable!("a set");
            };
            let gesture = 1;
            let edit = Edit::Amend {
                author,
                gesture,
                operations,
            };
            peer.stack.offer(&mut peer.cx, edit, play);
            until(&mut host, &mut joiner, |host, joiner| {
                [host.score(), joiner.score()] == [[points, 0]; 2]
            });
        }
        let kept = |host: &Peer| {
            let edited = &host.cx.dev.edited.as_ref().expect("a copy plays").world;
            edited.query::<&Score>().next().expect("a score").points
        };
        assert_eq!(kept(&host), [200, 0]);
        let undo = Edit::Undo {
            author: "inspector".to_owned(),
            force: false,
        };
        host.stack.offer(&mut host.cx, undo, false);
        until(&mut host, &mut joiner, |host, _| host.score() != [200, 0]);
        // Until each has compared its hash with the other's.
        let at = host.next.max(joiner.next) + 20;
        meet(&mut host, &mut joiner, at);
        assert_eq!([host.score(), joiner.score()], [[100, 0]; 2]);
        assert_eq!(kept(&host), [0, 0]);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
    }
}

/// Loads the scene at this path from the asset root on attach, and changes scene as [`Stager`] does.
#[cfg(feature = "dev")]
struct Starting(&'static str);

#[cfg(feature = "dev")]
impl Layer for Starting {
    fn attach(&mut self, cx: &mut Context) {
        let root = cx.project.root.clone().expect("a root");
        cx.load_scene_file(root.join(self.0)).expect("loaded");
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Stager.ticks()
    }
}

/// Peers (rolling back if `rollback`) whose ticks change to a scene with the host's unsaved edits
/// keep alike. The host's copy plays from scene `start`.
///
/// - Until a joiner comes, the copy shows the edits.
/// - Then both play the scene as its file has it. The host warns once of a change, and of none to a
///   scene that is as its file has it, however that is written.
/// - The host's save gives both the edits, in the scene as it plays.
#[cfg(feature = "dev")]
fn peers_change_to_a_scene_with_unsaved_edits(rollback: bool, start: &'static str) {
    use std::fs;

    use crate::Transform;
    use crate::dirs::tests::Scratch;
    use crate::scene_files::tests::{create, look_now, project, set_x};

    let logged = crate::testing::logged();
    let dir = Scratch::new(&format!("net-scene-change-edited-{rollback}"));
    let (_, ids) = project(&dir.0, 1);
    fs::write(dir.0.join("scenes/menu.ron"), "(entities: {})\n").expect("the menu");
    let main = dir.0.join("scenes/main.ron");
    let text = fs::read_to_string(&main).expect("read");
    fs::write(&main, format!("// By hand.\n{text}")).expect("written");
    let link = rollback.then_some(SLOW);
    let peer = |net: &Net, seed: u64| {
        let mut stack = Stack::default();
        stack.push_layer(Starting(start));
        let cx = Context::seeded(seed).project(&dir.0).expect("the project");
        Peer::of(stack, net, cx, rollback, link)
    };
    let mut host = peer(&Net::Host(crate::args::Listen::at("127.0.0.1:0")), 1);
    host.stack.play(&mut host.cx, 0);
    let enter = |host: &mut Peer| {
        let queue = host.stack.commands_of(0).expect("it queues commands");
        let main = Stage("scenes/main.ron".to_owned());
        queue.push(&main.to_value()).expect("queued");
    };
    let edit = |host: &mut Peer, operation: Operation| {
        let edit = Edit::Apply {
            author: "gg".to_owned(),
            operations: vec![operation],
        };
        host.stack.offer(&mut host.cx, edit, false);
    };
    let x = |world: &World| {
        let transform = world.get::<Transform>(world.entity(ids[0])?);
        Some(transform.expect("placed").translation.x)
    };
    let keeping = |host: &Peer| {
        let keeper = host.cx.keeper_made().expect("edited");
        x(host.cx.kept_world(keeper))
    };
    // The scenes that went in as saved since the last call, and the saves applied.
    let counted = || {
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(!codes.iter().any(|code| code == "net.desync"), "{codes:?}");
        ["scene.as_saved", "scene.applied"]
            .map(|counted| codes.iter().filter(|code| *code == counted).count())
    };
    let alone = |host: &mut Peer| (0..30).for_each(|_| host.turn());
    enter(&mut host);
    alone(&mut host);
    edit(&mut host, set_x(ids[0], 5.0));
    alone(&mut host);
    enter(&mut host);
    alone(&mut host);
    assert_eq!((x(host.cx.world()), counted()), (Some(5.0), [0, 0]));
    edit(&mut host, set_x(ids[0], 0.0));
    alone(&mut host);

    let address = host.net().listening.expect("listening").to_string();
    let mut joiner = peer(&Net::Join(crate::args::Endpoint::Address(address)), 2);
    join(&mut host, &mut joiner);
    let shown = |host: &mut Peer, joiner: &mut Peer| {
        let at = host.next.max(joiner.next) + 30;
        settle(host, joiner, at);
        assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
        let world = host.cx.world();
        (x(world), world.query::<crate::Entity>().count())
    };
    enter(&mut host);
    assert_eq!(shown(&mut host, &mut joiner), (Some(0.0), 1));
    assert_eq!(counted(), [0, 0], "as its file has it");
    edit(&mut host, set_x(ids[0], 5.0));
    edit(&mut host, create());
    assert_eq!(shown(&mut host, &mut joiner), (Some(5.0), 2));
    // A joiner's edit, which has a host that predicted none run the change again.
    edit(&mut joiner, set_x(ids[0], 5.0));
    for _ in 0..3 {
        host.turn();
        joiner.turn();
        pause(&mut host);
    }
    enter(&mut host);
    assert_eq!(shown(&mut host, &mut joiner), (Some(0.0), 1));
    assert_eq!((keeping(&host), counted()), (Some(5.0), [1, 0]));

    crate::scene_files::save(&mut host.cx, None, true).expect("saved");
    look_now(&mut host.cx, &mut host.stack);
    assert_eq!(shown(&mut host, &mut joiner), (Some(5.0), 2));
    assert_eq!((keeping(&host), counted()), (Some(5.0), [0, 2]));
    // From then on both hold what the host saves.
    edit(&mut host, set_x(ids[0], 6.0));
    assert_eq!(shown(&mut host, &mut joiner), (Some(6.0), 2));
    crate::scene_files::save(&mut host.cx, None, true).expect("saved");
    look_now(&mut host.cx, &mut host.stack);
    assert_eq!(shown(&mut host, &mut joiner), (Some(6.0), 2));
    enter(&mut host);
    assert_eq!(shown(&mut host, &mut joiner), (Some(6.0), 2));
    assert_eq!(counted(), [0, 0]);

    // The host plays on alone once the joiner is gone.
    edit(&mut host, set_x(ids[0], 7.0));
    assert_eq!(shown(&mut host, &mut joiner), (Some(7.0), 2));
    host.net().lose("the test has it gone");
    drop(joiner);
    enter(&mut host);
    alone(&mut host);
    assert_eq!((x(host.cx.world()), counted()), (Some(7.0), [0, 0]));
}

/// [`peers_change_to_a_scene_with_unsaved_edits`], the open scene, in lockstep.
#[cfg(feature = "dev")]
#[test]
fn lockstep_peers_change_to_a_scene_with_unsaved_edits_alike() {
    peers_change_to_a_scene_with_unsaved_edits(false, "scenes/main.ron");
}

/// [`peers_change_to_a_scene_with_unsaved_edits`], another than the open scene, with rollback.
#[cfg(feature = "dev")]
#[test]
fn rollback_peers_change_to_a_scene_with_unsaved_edits_alike() {
    peers_change_to_a_scene_with_unsaved_edits(true, "scenes/menu.ron");
}

/// A host defers a resync (`Turn::Send`) while an announced patch is in flight until the host has
/// applied that patch at its chosen tick, then resyncs cleanly.
#[cfg(feature = "dev")]
#[test]
fn a_resync_defers_until_an_announced_patch_applies() {
    let _real_time = crate::testing::real_time();
    let table = || subsecond::JumpTable {
        lib: std::env::temp_dir().join("gg-net-resync-patch.dll"),
        map: Default::default(),
        aslr_reference: u64::MAX,
        new_base_address: 0,
        ifunc_count: 0,
    };

    let mut host = Peer::host(Context::seeded(1), Game::default(), 5);
    let mut joiner = Peer::joiner(&mut host);
    join(&mut host, &mut joiner);
    let settled = host.next.max(joiner.next) + 3;
    meet(&mut host, &mut joiner, settled);

    // Give enough delay so the announced patch tick `chosen` is strictly ahead of `host.next`.
    host.net().delay = 5;
    let Ok(host_ticket) = host.stack.offer_patch(table()) else {
        panic!("host offers patch");
    };
    let due = |host: &mut Peer| host.net().patches.due.last().copied();
    until(&mut host, &mut joiner, |host, _| {
        due(host).is_some_and(|(_, at)| at != UNSENT)
    });
    let (number, chosen) = due(&mut host).expect("patch announced");
    assert!(
        host.next < chosen,
        "expected host ({}) before announced patch tick ({chosen})",
        host.next
    );
    assert!(host.net().patch_in_flight());

    // Trigger a resync before the patch applies: `Turn::Send` must defer while `patch_in_flight()`.
    host.net().owed = true;
    host.wait();
    assert!(
        host.net().owed,
        "resync must defer while announced patch {number} at tick {chosen} is in flight"
    );

    // Once the joiner also offers its patch and the host reaches and applies tick `chosen`, the
    // deferred resync sends and both peers finish on the same patch number and world hash.
    let Ok(joiner_ticket) = joiner.stack.offer_patch(table()) else {
        panic!("joiner offers patch");
    };
    until(&mut host, &mut joiner, |host, joiner| {
        host.net().is_done(host_ticket)
            && joiner.net().is_done(joiner_ticket)
            && !host.net().owed
            && !joiner.net().waiting()
    });
    assert!(!host.net().patch_in_flight());
    assert_eq!(host.net().patches.applied, number);
    assert_eq!(joiner.net().patches.applied, number);
    let at = host.next.max(joiner.next) + 2;
    meet(&mut host, &mut joiner, at);
    assert_eq!(host.cx.world().hash(), joiner.cx.world().hash());
}
