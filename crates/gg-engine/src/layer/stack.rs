//! The layer stack, which drives the layers through a run: their ticks, updates, UI and events.

use std::any::type_name;
use std::mem;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use gg_core::{Error, Result};
#[cfg(feature = "dev")]
use gg_world::WorldInternal;
#[cfg(feature = "dev")]
use subsecond::HotFn;
use tracing::{error, info, warn};

#[cfg(feature = "dev")]
use super::Edited;
#[cfg(doc)]
use super::Ticker;
use super::here::{Away, Here, Hop};
use super::named::StandIn;
use super::queued::PLAYER_INPUT;
#[cfg(feature = "dev")]
use super::through::{Passed, Through};
use super::tick_thread::TickThread;
use super::{Asked, Commands, Context, Layer, LookMotion, Share, Tick, Ticks};
#[cfg(feature = "dev")]
use crate::DevUi;
use crate::codes;
use crate::edits::Edit;
#[cfg(feature = "dev")]
use crate::edits::{Authors, Done};
#[cfg(doc)]
use crate::game_ui::GameUi;
use crate::hang::{self, Region};
use crate::main_loop::Stepper;
#[cfg(feature = "dev")]
use crate::net::Ticket;
use crate::net::{Merged, Outside, Session, SessionStatus, Turn};
use crate::player_input::{PlayerInput, WorldInputInternal};
use crate::recording::Recorder;
use crate::reflect::Value;
use crate::snapshot::{Run, Snapshot};
use crate::sync_test::SyncTest;
use crate::{Controls, Event, World};
use crate::{WorldSleep, scene_files};

/// Why a rollback peer doesn't restart in place. `gg run` says this too.
#[cfg(feature = "dev")]
pub(crate) const ROLLBACK_RESTART: &str = "its peers roll back, and either may have run past the \
                                           tick a restart in place would apply before, on \
                                           predictions";

/// Layers from the bottom up, with the overlays above the layers.
#[derive(Default)]
pub(crate) struct Stack {
    layers: Vec<Box<dyn Layer>>,
    /// What ticks run and what keeps them: the tick thread takes it for a batch of ticks.
    ticking: Ticking,
    /// The thread the ticks run on where they can, once the run has started it
    /// ([`tick_away`](Self::tick_away)).
    thread: Option<TickThread>,
    /// Each layer's type's name, in the same order. A recording names layers by it.
    names: Vec<&'static str>,
    /// Each layer's type's full name. It tells a layer's own default `dev_ui` from another layer's
    /// `dev_ui` that it calls.
    #[cfg(feature = "dev")]
    types: Vec<&'static str>,
    /// Where the overlays start.
    overlays: usize,
    /// Whether a layer called [`Context::fail`]. The context tells it as the layers detach.
    failed: bool,
    /// Whether a lockstep host's or a server's world has taken the place of the run's own
    /// ([`SessionPart::took_world`](super::SessionPart::took_world)). It lasts the run, so a
    /// restart in place's context takes it too ([`tell_session`](Self::tell_session)). A
    /// snapshot's `took` line carries it to a run restored from the snapshot.
    took_world: bool,
    /// Whether the world of the session's own host or server has come.
    #[cfg(feature = "dev")]
    world_came: bool,
    /// A lockstep peer's restart in place due before the next tick. The tick waits for it
    /// ([`take_due_restart`](Self::take_due_restart)).
    #[cfg(feature = "dev")]
    due_restart: Option<crate::net::DueRestart>,
    /// Set as a lockstep peer restarts in place, until it restores, to what its prefabs held, by
    /// path. Meanwhile its scripts and mods come from its snapshot, which is the session's, rather
    /// than from its files.
    #[cfg(feature = "dev")]
    in_place: Option<Vec<(String, String)>>,
    /// A restart in place keeps the API connections. Their counters stay with the stack
    /// while the context drops, without crossing into a snapshot for another run.
    #[cfg(feature = "dev")]
    counts: Option<super::RevisionCounts>,
    /// What became past the playing copy of the edit [`offer`](Self::offer) last applied, or
    /// [`offered`](Self::offered) last answered. Its answer takes the refusal.
    #[cfg(feature = "dev")]
    passed: Passed,
}

/// The stack's half that ticks: each layer's ticker, and what records, carries and checks ticks.
///
/// The tick thread takes it for a batch of ticks, with the world. The layers stay with the frames.
#[derive(Default)]
pub(crate) struct Ticking {
    /// Each layer's ticker, in the stack's order, once the layers have attached or picked up from
    /// a snapshot ([`Layer::ticks`]). `None` for a layer that changes nothing at ticks.
    tickers: Vec<Option<Ticks>>,
    /// The stack's layers' names, in its order, for the recording and the session.
    names: Vec<&'static str>,
    recorder: Option<Recorder>,
    /// A lockstep session's peer, a server, or a server's client.
    net: Option<Session>,
    /// Runs each tick again, if sync-tested, until one goes another way.
    sync_test: Option<SyncTest>,
    unstepped: Unstepped,
    #[cfg(feature = "dev")]
    pub(super) trial: Option<Box<crate::api::Trial>>,
}

impl Ticking {
    /// Runs tick `tick` away from the main thread, like [`Stack::tick`] outside a session, or
    /// returns `false` until the cells it brings in are prepared.
    ///
    /// The layers' commands came in as the batch was lent ([`Stack::run_ticks`]), and so did what
    /// players did. The tick takes `part` of the frame's motion ([`Commands::share`]).
    pub(crate) fn tick_away(
        &mut self,
        away: &mut Away,
        hop: &mut dyn Hop,
        tick: Tick,
        part: f32,
    ) -> bool {
        let _zone = gg_core::zone!();
        let here = &mut Here::Away(away, hop);
        if !here.cells_ready() {
            return false;
        }
        share(&mut self.tickers, part);
        let Ticking {
            tickers,
            names,
            recorder,
            net,
            sync_test,
            unstepped,
            ..
        } = self;
        debug_assert!(net.is_none(), "a session's ticks run on the main thread");
        // A session's peer leaves for the mods turned off, and no session ticks here.
        Stack::run(tickers, names, recorder, None, sync_test, here, tick);
        unstepped.look(here.world(), tick);
        true
    }
}

impl Ticking {
    /// Has `cx`'s frames draw views turned by the motion the layers look by that the world, as
    /// these ticks have left it, lacks ([`Context::look_ahead`]).
    ///
    /// Not in a session, where the world's looks may be other players', nor where ticks don't
    /// `share` motion, whose frames draw the world as they left it.
    fn look_ahead(&mut self, cx: &mut Context, shares: bool) {
        let looks = shares && self.net.is_none();
        let queues = self
            .tickers
            .iter_mut()
            .flatten()
            .filter_map(Ticks::commands);
        let motion = queues.fold(LookMotion::default(), |all, commands| {
            let motion = commands.motion();
            LookMotion {
                ticked: all.ticked + motion.ticked,
                waiting: all.waiting + motion.waiting,
            }
        });
        cx.look_ahead(looks.then_some(motion));
    }
}

// The tick thread takes the ticking half for a batch of ticks.
const _: () = {
    const fn send<T: Send>() {}
    send::<Ticking>();
};

/// Warns once each of bodies, agents and camera rigs that a world holds and no layer steps, so they
/// never move: `physics.unstepped`, `navigation.unstepped` and `camera.unstepped`.
///
/// It looks after every [`EVERY`](Self::EVERY)th tick. It warns at the second look in a row that
/// finds them, so a layer that starts stepping them a little late isn't warned of.
#[derive(Default)]
struct Unstepped {
    /// For each of [`UNSTEPPED`], whether the last look found what it doesn't step.
    seen: [bool; UNSTEPPED.len()],
    warned: [bool; UNSTEPPED.len()],
}

type Finds = fn(&World) -> Option<&'static str>;

/// Each kind of step [`Unstepped`] looks for: its code, the step, what isn't done without it, and
/// what in a world it finds that the step moves.
const UNSTEPPED: [(&str, &str, &str, Finds); 3] = [
    (
        codes::PHYSICS_UNSTEPPED.as_str(),
        "step_physics",
        "bodies and characters don't move, and casts and contacts find nothing",
        crate::physics::unstepped,
    ),
    (
        codes::NAVIGATION_UNSTEPPED.as_str(),
        "step_navigation",
        "agents don't move",
        crate::navigation::unstepped,
    ),
    (
        codes::CAMERA_UNSTEPPED.as_str(),
        "step_cameras",
        "cameras don't follow or shake",
        crate::camera_rig::unstepped,
    ),
];

impl Unstepped {
    /// Ticks between looks: a second.
    const EVERY: u64 = 64;

    fn look(&mut self, world: &World, tick: Tick) {
        if !tick.number.is_multiple_of(Self::EVERY) {
            return;
        }
        for (index, (code, step, undone, finds)) in UNSTEPPED.into_iter().enumerate() {
            if self.warned[index] {
                continue;
            }
            let found = finds(world);
            if let Some(component) = found
                && self.seen[index]
            {
                self.warned[index] = true;
                warn!(
                    code,
                    component,
                    "the world holds a {component}, but no layer runs `{step}` in its tick, so \
                     {undone}"
                );
            }
            self.seen[index] = found.is_some();
        }
    }
}

/// What became of an edit from outside the layers: see [`Stack::offer`].
#[cfg(feature = "dev")]
pub(crate) enum Offered {
    /// It applied, and did this.
    Now(Result<Done>),
    /// It applies before a tick to come, and [`Stack::offered`] gives what it did with this ticket.
    Later(Ticket),
}

impl Stack {
    /// Adds a layer on top of the other layers, under the overlays.
    pub(crate) fn push_layer<L: Layer + 'static>(&mut self, layer: L) {
        #[cfg(feature = "dev")]
        let layer = Hot(layer);
        self.layers.insert(self.overlays, Box::new(layer));
        self.ticking.tickers.insert(self.overlays, None);
        self.names.insert(self.overlays, short_name::<L>());
        self.ticking.names.insert(self.overlays, short_name::<L>());
        #[cfg(feature = "dev")]
        self.types.insert(self.overlays, type_name::<L>());
        self.overlays += 1;
    }

    /// Adds an overlay on top of everything.
    pub(crate) fn push_overlay<L: Layer + 'static>(&mut self, overlay: L) {
        #[cfg(feature = "dev")]
        let overlay = Hot(overlay);
        self.layers.push(Box::new(overlay));
        self.ticking.tickers.push(None);
        self.names.push(short_name::<L>());
        self.ticking.names.push(short_name::<L>());
        #[cfg(feature = "dev")]
        self.types.push(type_name::<L>());
    }

    /// Drops the detached layers, with the code that made them, for a restart in place.
    ///
    /// The recorder, session, SyncTest and tick thread stay, though only a lockstep peer's session
    /// restarts in place. Their world copies go now, with the old code ([`Lockstep::tear_down`],
    /// [`SyncTest::tear_down`], [`TickThread::tear_down`]).
    ///
    /// [`Lockstep::tear_down`]: crate::net::Lockstep::tear_down
    #[cfg(feature = "dev")]
    pub(crate) fn drop_layers(&mut self) {
        self.layers.clear();
        self.ticking.tickers.clear();
        self.ticking.names.clear();
        self.names.clear();
        self.types.clear();
        self.overlays = 0;
        if let Some(Session::Peer(peer)) = &mut self.ticking.net {
            peer.tear_down();
        }
        if let Some(sync_test) = &mut self.ticking.sync_test {
            sync_test.tear_down();
        }
        if let Some(thread) = &mut self.thread {
            thread.tear_down();
        }
    }

    /// Prepares a lockstep peer's session as a restart in place begins, before the layers end.
    ///
    /// The session passes on or keeps the asset names it would otherwise lose
    /// ([`Lockstep::tearing_down`]). The stack notes the restart, for [`restore`](Self::restore).
    ///
    /// [`Lockstep::tearing_down`]: crate::net::Lockstep::tearing_down
    #[cfg(feature = "dev")]
    pub(crate) fn tearing_down(&mut self, cx: &mut Context) {
        self.counts = Some(cx.dev.counts);
        if let Some(Session::Peer(peer)) = &mut self.ticking.net {
            let given = cx.dev.given.take().unwrap_or_default();
            let given = given.into_iter().map(|(path, name)| (name, path)).collect();
            peer.tearing_down(&cx.world, given);
            let prefabs = cx.world.assets().prefab_texts();
            let prefabs = prefabs.map(|(path, text)| (path.to_owned(), text.to_owned()));
            self.in_place = Some(prefabs.collect());
        }
    }

    /// Has a lockstep peer's session take the layers' names and the assets' counts.
    ///
    /// It runs once a restart in place has restored `cx`'s world ([`Lockstep::restarted`]).
    ///
    /// [`Lockstep::restarted`]: crate::net::Lockstep::restarted
    #[cfg(feature = "dev")]
    pub(crate) fn restarted(&mut self, cx: &Context) {
        if let Some(Session::Peer(peer)) = &mut self.ticking.net {
            peer.restarted(&self.names, cx.world.assets().counts());
        }
    }

    /// Takes `built`'s layers in place of the dropped ones ([`drop_layers`](Self::drop_layers)).
    ///
    /// `built` is the app's stack, built again with a patch's code.
    #[cfg(feature = "dev")]
    pub(crate) fn take_layers(&mut self, built: Stack) {
        debug_assert!(self.layers.is_empty(), "the layers dropped first");
        self.layers = built.layers;
        self.ticking.tickers = built.ticking.tickers;
        self.ticking.names = built.ticking.names;
        self.names = built.names;
        self.types = built.types;
        self.overlays = built.overlays;
    }

    /// The names of the layers' types, from the bottom up.
    pub(crate) fn names(&self) -> &[&'static str] {
        &self.names
    }

    /// Each layer's controls, from the top layer down, with its name.
    ///
    /// The controls are what [`Layer::actions`] gives: the game's own bindings, without the
    /// player's.
    pub(crate) fn actions(&self) -> Vec<(&'static str, Controls)> {
        let layers = (self.layers.iter().zip(&self.names)).rev();
        layers
            .map(|(layer, &name)| (name, layer.actions()))
            .collect()
    }

    /// Has `recorder` record the run, from the layers' attach.
    pub(crate) fn record(&mut self, recorder: Recorder) {
        self.ticking.recorder = Some(recorder);
    }

    /// Whether a recorder records the run.
    #[cfg(feature = "dev")]
    pub(crate) fn records(&self) -> bool {
        self.ticking.recorder.is_some()
    }

    /// The lockstep session the run is a peer of.
    #[cfg(test)]
    pub(crate) fn net_mut(&mut self) -> Option<&mut crate::net::Lockstep> {
        match &mut self.ticking.net {
            Some(Session::Peer(net)) => Some(net.as_mut()),
            _ => None,
        }
    }

    /// The session the run takes part in, if networked.
    #[cfg(test)]
    pub(crate) fn session_mut(&mut self) -> Option<&mut Session> {
        self.ticking.net.as_mut()
    }

    /// The queue of the layer at `index` from the bottom, if it queues commands.
    #[cfg(test)]
    pub(crate) fn commands_of(&mut self, index: usize) -> Option<&mut dyn Commands> {
        self.ticking.tickers.get_mut(index)?.as_mut()?.commands()
    }

    /// Each layer's queued commands as values, bottom up, those pushed since the last tick taken
    /// in.
    ///
    /// A layer that queues no commands has none. So does a layer whose commands are edits
    /// ([`Commands::edits`]), because `play` doesn't hold edits.
    #[cfg(feature = "dev")]
    pub(crate) fn queued(&mut self) -> Vec<Vec<Value>> {
        let values = |queue: &mut dyn Commands| (0..queue.len()).map(|i| queue.value(i)).collect();
        let queues = self.ticking.tickers.iter_mut().map(|ticker| {
            let ticker = ticker.as_mut()?;
            ticker.receive_whole();
            ticker.commands().filter(|queue| !queue.edits())
        });
        queues
            .map(|queue| queue.map(values).unwrap_or_default())
            .collect()
    }

    /// [`queued`](Self::queued), by each layer's name, the way a snapshot writes them.
    #[cfg(feature = "dev")]
    pub(crate) fn queued_by_name(&self, queued: &[Vec<Value>]) -> Vec<(&'static str, Vec<Value>)> {
        (self.names.iter().copied())
            .zip(queued.iter().cloned())
            .collect()
    }

    /// Fills each layer's queue, bottom up, from `queued`, like [`requeue`].
    #[cfg(feature = "dev")]
    fn requeue_all(&mut self, queued: &[Vec<Value>]) {
        let tickers = self.ticking.tickers.iter_mut().zip(&self.names);
        for ((ticker, name), queued) in tickers.zip(queued) {
            if let Some(queue) = ticker.as_mut().and_then(Ticks::commands) {
                requeue(queue, queued, name);
            }
        }
    }

    /// The commands `snapshot` holds queued for the world as edited's next tick, for each layer.
    ///
    /// Layers go bottom up, matched by name in order. Entities are those of `world`, the world as
    /// edited.
    #[cfg(feature = "dev")]
    fn queued_in(&self, snapshot: &Snapshot, world: &World) -> Vec<Vec<Value>> {
        let mut queued = vec![Vec::new(); self.layers.len()];
        let mut taken = vec![false; self.layers.len()];
        for (layer, commands) in snapshot.queued(world) {
            let at =
                (self.names.iter().zip(&taken)).position(|(name, taken)| *name == layer && !taken);
            match at {
                Some(at) => {
                    queued[at] = commands;
                    taken[at] = true;
                }
                None => warn!(
                    code = codes::SNAPSHOT_QUEUE_REFUSED.as_str(),
                    path = %snapshot.from,
                    layer,
                    "The snapshot holds commands layer {layer} queued for the world as edited's \
                     next tick, but the app has no such layer: they're dropped"
                ),
            }
        }
        queued
    }

    /// What runs each tick again, if sync-tested.
    #[cfg(test)]
    pub(crate) fn sync_test_mut(&mut self) -> Option<&mut SyncTest> {
        self.ticking.sync_test.as_mut()
    }

    /// Makes the run a peer of `net`'s lockstep session.
    #[cfg(test)]
    pub(crate) fn lockstep(&mut self, net: crate::net::Lockstep) {
        self.session(Session::Peer(Box::new(net)));
    }

    /// Has the run take part in `session`.
    pub(crate) fn session(&mut self, session: Session) {
        self.ticking.net = Some(session);
    }

    /// Applies the layers' [`Context::host`], [`Context::join`] and [`Context::leave`] requests
    /// since the last frame.
    ///
    /// Runs between ticks, as a frame starts, before the session's turn. Leaving logs what the
    /// session carried and its delay.
    pub(crate) fn take_asked(&mut self, cx: &mut Context) {
        let Some(asked) = cx.session.asked.take() else {
            return;
        };
        match asked {
            Asked::Start(session) => {
                if let Some(net) = self.ticking.net.take() {
                    if matches!(net, Session::Client(_)) {
                        cx.drop_asks(|_| true);
                    }
                    self.end(cx, net);
                }
                // A joiner's queued input still belongs to the solo player. Even the key
                // that confirmed Join would go to the host as a command for its player.
                if session.follows() {
                    self.discard_input(cx);
                }
                let player = session.player();
                info!(player, "Started the session the game asked for");
                self.ticking.net = Some(*session);
                #[cfg(feature = "dev")]
                {
                    self.world_came = false;
                }
            }
            Asked::Leave => {
                if let Some(net) = self.ticking.net.take() {
                    match &net {
                        Session::Client(_) => cx.drop_asks(|_| true),
                        Session::Peer(peer) => peer.carry_actions(cx, self.ticking.tickers.len()),
                        Session::Server(_) => {}
                    }
                    self.end(cx, net);
                    info!("Left the session, as the game asked");
                }
            }
        }
        let returning = cx.guest() && self.ticking.net.is_none();
        self.tell_session(cx);
        if returning {
            // Cancelling a join can return to a solo world whose key release we discarded.
            cx.let_go_of_actions();
        }
        #[cfg(feature = "dev")]
        cx.name_by_ids();
    }

    /// Ends `net`, the session the run left.
    ///
    /// The scripts and scene files saved in it that no tick had applied apply now, as those saved
    /// in a run alone do. The watches have read them, so they'd offer none of them again.
    fn end(&mut self, cx: &mut Context, net: Session) {
        net.ended();
        #[cfg(feature = "dev")]
        if let Session::Peer(mut peer) = net {
            for saved in peer.unapplied(cx.world()) {
                match saved {
                    Outside::Edit(edit) => {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "`Hosts::reload` warns of a script that fails"
                        )]
                        let _ = self.edit(cx, edit);
                    }
                    Outside::Scene {
                        author,
                        text,
                        wrote,
                    } => self.offer_save(cx, author, text, wrote.is_some()),
                }
            }
        }
        #[cfg(not(feature = "dev"))]
        let _ = cx;
    }

    /// The session's [`Session::status`] after this frame's turn.
    pub(crate) fn session_status(&self) -> Option<SessionStatus> {
        self.ticking.net.as_ref().and_then(Session::status)
    }

    #[cfg(feature = "dev")]
    pub(crate) fn peer_comparison(&self) -> Option<gg_api::PeerComparison> {
        match &self.ticking.net {
            Some(Session::Peer(peer)) => Some(peer.comparison()),
            _ => None,
        }
    }

    /// The session's numbers for the Network overlay, if networked.
    #[cfg(feature = "dev")]
    pub(crate) fn net_stats(&self) -> Option<crate::net::NetStats> {
        self.ticking.net.as_ref().map(Session::stats)
    }

    /// Runs each tick again as a SyncTest, a replay's ticks too (`--sync-test`; see
    /// [`tick`](Self::tick)).
    ///
    /// Call before the layers attach.
    pub(crate) fn sync_test(&mut self) {
        self.ticking.sync_test = Some(SyncTest::default());
    }

    /// Whether the run can start tick `next`, without counting a wait.
    pub(crate) fn net_ready(&self, next: u64) -> bool {
        self.ticking.net.as_ref().is_none_or(|net| net.ready(next))
    }

    /// Counts a stall if the run waits on its session before tick `next`.
    ///
    /// - A joiner waits without the host's world.
    /// - A tick waits without the other peer's inputs.
    /// - A client waits without the server's world, or when too far past its latest state.
    pub(crate) fn net_waits(&mut self, next: u64) -> bool {
        if let Some(net) = self.ticking.net.as_mut()
            && !net.ready(next)
        {
            net.waited(next);
            return true;
        }
        false
    }

    /// Waits until `until`.
    ///
    /// Meanwhile a server sends clients' states as its states thread writes them
    /// ([`Server::wait`](crate::net::Server::wait)). Other runs sleep.
    pub(crate) fn net_wait(&mut self, until: Instant) {
        match &mut self.ticking.net {
            Some(Session::Server(server)) => server.wait(until),
            _ => std::thread::sleep(until.saturating_duration_since(Instant::now())),
        }
    }

    /// The time that a frame `dt` after the last owes the simulation.
    ///
    /// It's [`Session::pace`] for a networked run, else `dt`.
    pub(crate) fn paced(&mut self, dt: Duration) -> Duration {
        self.ticking.net.as_mut().map_or(dt, |net| net.pace(dt))
    }

    /// Whether a server's client corrected to a state that left out its unapplied commands, so
    /// the frame should run tick `tick` now to reapply them before drawing.
    pub(crate) fn client_needs_tick(&self, tick: u64) -> bool {
        match &self.ticking.net {
            Some(Session::Client(client)) => client.ready(tick) && !client.holds_its_commands(),
            _ => false,
        }
    }

    /// Has a client's frame draw the other players' entities where the server's states put them.
    ///
    /// The frame is `dt` after the last. Entities aren't drawn where the client's ticks left them
    /// ([`Client::interpolate`](crate::net::Client::interpolate)). Call before the world is drawn.
    pub(crate) fn interpolate(&mut self, cx: &mut Context, dt: Duration) {
        let instead = match &mut self.ticking.net {
            Some(Session::Client(client)) => client.interpolate(dt),
            _ => &[],
        };
        cx.drawing.past.instead(&cx.world, instead);
    }

    /// Takes what the session sent since the last turn ([`Session::turn`]).
    ///
    /// It runs between ticks as a frame starts. `next` is the next tick. A host or server sends a
    /// joiner or client the world it owes. A joiner or client restores that world in place of its
    /// own. Its textures take the host's names, also for what it added since.
    ///
    /// Then, in a rollback session or a client, it settles the ticks that may run again
    /// ([`Session::settle`]). It rolls back to the first of them ([`roll_back`](Self::roll_back)),
    /// or takes a client's world to the server's at or past `next`.
    ///
    /// Returns the tick the world is at after a restore or after being taken past `next`. Ticks go
    /// on from there.
    pub(crate) fn net_turn(&mut self, cx: &mut Context, next: u64) -> Option<u64> {
        let mut net = self.ticking.net.take()?;
        net.name_data(&cx.script.hosts.data.borrow());
        let mut restored = None;
        match net.turn(next) {
            Turn::None => {}
            Turn::Send => {
                // A lockstep host drops its logs and the slots they kept vacant for undos, because
                // the joiner's load frees those slots. So peers give later spawns the same slots,
                // and no undo reaches past the joiner's start. The drop is recorded as an edit
                // between ticks, so a replay drops them there too. A server's clients take its
                // world again with each state.
                if matches!(net, Session::Peer(_)) {
                    if let Some(recorder) = &mut self.ticking.recorder {
                        recorder.edited(&Edit::Renew.to_value(), &cx.world);
                    }
                    cx.apply_edit(Edit::Renew)
                        .expect("a renewal is never refused");
                }
                let scripts = cx.script.hosts.applied();
                let mods = cx.script.mods.applied();
                let (app, names) = (net.app(), &self.names);
                // Writes the whole world for a joiner, and what each client sees for that client.
                let mut write = |seen: Option<&crate::cells::Seen>| {
                    // The joiner or client takes the world as another run's anyway, so the wire
                    // carries no `took` line.
                    let of = crate::snapshot::Of {
                        world: &cx.world,
                        scenes: &cx.scene.scenes.files,
                        cached: &cx.scene.scenes.cached,
                        open: &cx.scene.scenes.open,
                        scripts: &scripts,
                        mods: &mods,
                        seen,
                        took: false,
                        sent: true,
                        exposure: None,
                    };
                    let text = crate::snapshot::write(&of, &Run::Playing, app, names, next);
                    // Assets renamed since they loaded go by their files' paths now, which the
                    // other run's disk may name without ID files.
                    #[cfg(feature = "dev")]
                    let text = text.map(|file| crate::snapshot::follow_file(file, cx.catalog()));
                    let unsent = |error: Error| {
                        gg_core::log_error!(
                            error,
                            "Can't send the joiner or a client the world: {error:#}"
                        );
                    };
                    text.map_err(unsent).ok()
                };
                net.send_world(&cx.world, &mut write, next);
            }
            Turn::Restore((tick, text)) => {
                let _region = hang::world(text.len());
                let from = format!("the host's or the server's world at tick {tick}");
                let snapshot = Snapshot::sent(text, from, net.app());
                // The server chooses a client's player. Its layers pick it up as it restores.
                cx.session.player = net.player();
                let client = matches!(net, Session::Client(_));
                let ticks = snapshot.and_then(|snapshot| {
                    // Before anything of the host's world is taken, so a refused host leaves the
                    // joiner as it was.
                    if !client {
                        own_scripts(cx, &snapshot.scripts)?;
                    }
                    // The run writes no saves file from here on (ARCHITECTURE.md's Trust). A
                    // restore that fails below still leaves the other run's mods in place, and a
                    // joiner's host's scripts, which play on once the player leaves.
                    self.took_world = true;
                    cx.session.took_world = true;
                    #[cfg(feature = "dev")]
                    {
                        self.world_came = true;
                    }
                    // Its textures go by the host's names, even if this run's disk holds ID files.
                    #[cfg(feature = "dev")]
                    cx.name_as(
                        (snapshot.names.iter()).map(|(path, name)| (name.clone(), path.clone())),
                    );
                    let content = hang::region(Region::Content);
                    cx.load_restored(snapshot.added());
                    drop(content);
                    // A joiner's host's scripts replace its own files' scripts, and its world's
                    // components follow them. Without `dev` they're the joiner's own already
                    // ([`own_scripts`]). A client keeps its own: a server is a stranger, whose
                    // text runs as no client's game code (ARCHITECTURE.md's Trust). The other
                    // run's mods replace the run's own, held to its own grant.
                    if client {
                        scripts_differ(cx, &snapshot.scripts);
                        cx.script.take(&mut cx.world, None, &snapshot.mods, true);
                    } else {
                        let scripts = Some(&*snapshot.scripts);
                        (cx.script).take(&mut cx.world, scripts, &snapshot.mods, true);
                    }
                    self.restore_in_place(cx, &snapshot, client)
                });
                match ticks {
                    Ok(ticks) => {
                        cx.drop_asks(|_| true);
                        restored = Some(net.restored(ticks, &cx.world));
                    }
                    Err(error) if error.code() == codes::NET_SCRIPTS_DIFFER => {
                        gg_core::log_error!(error);
                        net.refuse(&error.to_string());
                    }
                    Err(error) => {
                        gg_core::log_error!(error);
                        net.lose("its world can't be restored");
                    }
                }
            }
        }
        #[cfg(feature = "dev")]
        {
            let names = match &mut net {
                Session::Peer(peer) => peer.take_names(),
                Session::Client(client) => client.take_names(),
                Session::Server(_) => Vec::new(),
            };
            if !names.is_empty() {
                cx.name_also(names);
            }
        }
        // Settle the ticks that run again. For a rollback peer, these ran on the other peer's
        // predicted inputs, and those inputs have come. For a client, these are past the server's
        // latest state.
        let next = restored.unwrap_or(next);
        let from = net.settle(next, &cx.world);
        self.ticking.net = Some(net);
        match from {
            Some(from) if from < next => {
                if matches!(self.ticking.net, Some(Session::Client(_))) {
                    cx.drop_asks(|tick| tick >= from);
                }
                self.roll_back(cx, from, next);
            }
            // Take a client's world to the server's state after the tick before `next`, or past it.
            Some(from) => {
                if matches!(self.ticking.net, Some(Session::Client(_))) {
                    cx.drop_asks(|tick| tick >= from);
                }
                let net = self.ticking.net.as_mut().expect("it's back");
                cx.world.rewind(net.start_of(from));
                cx.share_assets();
                cx.resync_cell_assets();
                net.rolled_back(from, from);
                if from > next {
                    restored = Some(from);
                }
            }
            None => {}
        }
        // Some of a rollback peer's ticks ran on the other peer's predicted inputs, and those
        // predictions held nothing. Such ticks are final once the real inputs have come, though
        // they don't run again. The final world is the world as the first tick not yet final
        // started. A client's predicted asks settle once an in-time server state passes their
        // tick (after any earlier state's correction re-ran them).
        match &self.ticking.net {
            Some(Session::Peer(peer)) => {
                let final_world = peer.final_world();
                let first = peer.first_predicted_tick();
                cx.confirm_scene_from(final_world);
                cx.reclaim_evicted_cells_before(first, final_world);
                // The inputs can be present while a patch still holds back the rerun.
                cx.settle_asks(|tick| first.is_none_or(|at| tick < at), final_world);
            }
            Some(Session::Client(client)) => {
                cx.settle_asks(|tick| client.settled(tick), None);
            }
            _ => {}
        }
        restored
    }

    /// Sets `cx`'s [`Context::player`], [`Context::networked`] and server or client state.
    ///
    /// It runs as the layers attach or pick up from a restore.
    fn tell_session(&self, cx: &mut Context) {
        cx.session.player = self.ticking.net.as_ref().and_then(Session::player);
        cx.session.networked = self.ticking.net.is_some();
        cx.session.served = self.served();
        cx.session.client = matches!(self.ticking.net, Some(Session::Client(_)));
        // Until a session's next tick begins.
        #[cfg(feature = "dev")]
        {
            cx.session.shared = false;
        }
        cx.session.follows |= self.joins();
        cx.session.took_world |= self.took_world;
    }

    /// Whether the run hosts, serves or plays alone, rather than joining or connecting.
    ///
    /// Only such a run watches the layers' scene and script files.
    #[cfg(feature = "dev")]
    pub(crate) fn watches_files(&self) -> bool {
        !self.joins()
    }

    /// Whether the world of the host or server that the run follows has come, so that run's files
    /// stand for its own.
    #[cfg(feature = "dev")]
    pub(crate) fn world_came(&self) -> bool {
        self.world_came
    }

    /// Whether the run joins a lockstep session or connects to a server.
    fn joins(&self) -> bool {
        self.ticking.net.as_ref().is_some_and(Session::follows)
    }

    /// Whether the run serves a server's session (`--serve`) or connects to one (`--connect`).
    fn served(&self) -> bool {
        matches!(
            self.ticking.net,
            Some(Session::Server(_) | Session::Client(_))
        )
    }

    /// Why the tool API's `scene save` can't save the open scene, if it can't.
    ///
    /// - A lockstep joiner's scene files are its host's, and only the host watches them.
    /// - A server's scene files and its clients' would part.
    ///
    /// A lockstep host's save goes to both peers. Their worlds hold it already, or take it then
    /// ([`scene_files::save`](crate::scene_files)).
    #[cfg(feature = "dev")]
    pub(crate) fn save_refusal(&self) -> Option<&'static str> {
        match &self.ticking.net {
            None => None,
            Some(Session::Peer(peer)) if peer.hosts() => None,
            Some(Session::Peer(_)) => Some(
                "it joins a lockstep session, whose host alone watches the scene files and sends \
                 each save to both peers: save through the host (`--pid` of the host's process)",
            ),
            Some(Session::Server(_) | Session::Client(_)) => Some(
                "it serves clients or connects to a server, and its scene files would part from \
                 the session's others'",
            ),
        }
    }

    /// Whether the run hosts, joins, serves or connects. Its scene files must match its peers'.
    #[cfg(feature = "dev")]
    pub(crate) fn is_peer(&self) -> bool {
        self.ticking.net.is_some()
    }

    /// A paused tool's sampler travels with the world so it sees every tick of a batch.
    #[cfg(feature = "dev")]
    pub(crate) fn trial(&mut self) -> &mut Option<Box<crate::api::Trial>> {
        &mut self.ticking.trial
    }

    /// Like [`edit`](Self::edit), but in a lockstep session it offers the edit and returns the
    /// ticket.
    ///
    /// Both peers apply an offered edit before the same tick. A server's client refuses the edit
    /// (`net.no_edit`), because the server's next state would undo it. An edit that `play` marks
    /// changes only a playing copy, as [`Through`] says. Where no copy plays, it's any edit.
    #[cfg(feature = "dev")]
    pub(crate) fn offer(&mut self, cx: &mut Context, edit: Edit, play: bool) -> Offered {
        self.passed = Passed::default();
        match &mut self.ticking.net {
            Some(Session::Peer(net)) => {
                let ticket = net.offer(edit);
                if play {
                    net.keep_to_copy(ticket);
                }
                Offered::Later(ticket)
            }
            Some(Session::Client(_)) => Offered::Now(Err(Error::new(
                codes::NET_NO_EDIT,
                "a client's world goes as its server's, whose next state would take an edit of \
                 it away: edit the server's world",
            ))),
            Some(Session::Server(_)) | None => {
                let mut edit = edit;
                Through::split(cx, &mut edit, play);
                let through = Through::before(cx, &mut edit, play);
                let apply = |cx: &mut Context, edit| self.edit(cx, edit);
                let done = scene_files::client_edit(cx, edit, apply);
                if done.is_ok() {
                    cx.dev.revisions += 1;
                }
                if let Some(through) = through {
                    self.passed = through.passed(cx, &done);
                }
                Offered::Now(done)
            }
        }
    }

    /// Takes the refusal of the last edit [`offer`](Self::offer) applied now, or
    /// [`offered`](Self::offered) answered, where the playing copy took it and its scene as edited
    /// refused it (`play.not_kept`).
    #[cfg(feature = "dev")]
    pub(crate) fn take_not_kept(&mut self) -> Option<Error> {
        self.passed.not_kept.take()
    }

    /// Whether that edit passed through a playing copy to its scene as edited, as no edit of only
    /// the copy does, nor an undo of one.
    #[cfg(feature = "dev")]
    pub(crate) fn passed(&self) -> bool {
        self.passed.kept
    }

    /// Applies the edits the game's own Inspectors made since ([`Authored`]), in order, between
    /// ticks.
    ///
    /// Each applies like [`offer`](Self::offer) applies a client's edit. So a recording keeps it,
    /// it joins the open scene, and it passes through a playing copy to the world as edited unless
    /// marked play-only. A lockstep session applies it at a tick to come. What each edit did waits
    /// in `cx` for the Inspectors' next update. So do the results of earlier frames' edits that a
    /// lockstep tick has applied since.
    ///
    /// [`Authored`]: crate::edits::Authored
    #[cfg(feature = "dev")]
    pub(crate) fn author(&mut self, cx: &mut Context) {
        cx.dev.authored.done.clear();
        if cx.dev.authored.edits.is_empty() && cx.dev.authored.offered.is_empty() {
            return;
        }
        let offered = mem::take(&mut cx.dev.authored.offered);
        for (ticket, tag) in offered {
            match self.offered(ticket) {
                Some((_, done)) => cx.dev.authored.done.push((tag, done)),
                None => cx.dev.authored.offered.push((ticket, tag)),
            }
        }
        for (tag, edit, play) in cx.dev.authored.take_edits() {
            match self.offer(cx, edit, play) {
                Offered::Now(done) => cx.dev.authored.done.push((tag, done)),
                Offered::Later(ticket) => cx.dev.authored.offered.push((ticket, tag)),
            }
        }
    }

    /// Applies the save of `author`'s scene file, now `text`, between ticks.
    ///
    /// See [`scene_files::apply_save`]. In a lockstep session it offers the save instead, like
    /// [`offer`](Self::offer). It logs what it did. `wrote` says that a session's host wrote the
    /// text itself, saving its scene as edited.
    #[cfg(feature = "dev")]
    pub(crate) fn offer_save(
        &mut self,
        cx: &mut Context,
        author: String,
        text: String,
        wrote: bool,
    ) {
        cx.dev.revisions += 1;
        let wrote = wrote.then(|| cx.held_edits_at());
        match &mut self.ticking.net {
            Some(Session::Peer(net)) => {
                // What the save names loads now, so the host's names for those go out first. A
                // save naming a texture that can't load isn't offered, because the joiner might
                // stand in for it. It warns like a save that doesn't load.
                if let Ok(missing) = cx.load_scene_assets(&text)
                    && !missing.is_empty()
                    && let Err(error) = cx.world().scene_loads(&text)
                {
                    cx.note_scene_reload(&author, Some(error.code()));
                    let path = scene_files::path_of(cx.project.root.as_deref(), &author);
                    gg_core::log_warn!(
                        error,
                        scene = author,
                        path = %path.display(),
                        "{author}: {error:#}; the world stays as it was, and the file's next save \
                         is compared with it as last applied"
                    );
                    return;
                }
                net.offer_save(author, text, wrote);
            }
            _ => {
                let holds = scene_files::Holds::here(wrote, cx.world(), true);
                let edit = &mut |cx: &mut Context, edit| self.edit(cx, edit);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "`apply_save` logs and records the refusal"
                )]
                let _ = scene_files::apply_save(cx, edit, &author, text, holds);
            }
        }
    }

    /// Reloads the script at `path` (from the project's root), now `text`, as its file is saved.
    ///
    /// The reload is an [`edit`](Self::edit). In a lockstep session it's offered instead, like
    /// [`offer`](Self::offer). It logs what it did ([`Hosts::reload`](crate::luau::Hosts::reload)).
    #[cfg(feature = "dev")]
    pub(crate) fn offer_script(&mut self, cx: &mut Context, path: String, text: String) {
        cx.dev.revisions += 1;
        let edit = Edit::Script { path, text };
        match &mut self.ticking.net {
            Some(Session::Peer(net)) => net.offer_unanswered(edit),
            _ => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "`Hosts::reload` warns of a script that fails"
                )]
                let _ = self.edit(cx, edit);
            }
        }
    }

    /// Offers the patch `table` names, like
    /// [`Lockstep::offer_patch`](crate::net::Lockstep::offer_patch).
    ///
    /// Outside a lockstep session it gives `table` back, because the patch applies now.
    #[cfg(feature = "dev")]
    pub(crate) fn offer_patch(
        &mut self,
        table: subsecond::JumpTable,
    ) -> std::result::Result<Ticket, subsecond::JumpTable> {
        match &mut self.ticking.net {
            Some(Session::Peer(net)) => Ok(net.offer_patch(table)),
            _ => Err(table),
        }
    }

    /// Offers the restart in place with the patch `table` in a lockstep session.
    ///
    /// The restart's snapshot is written at `snapshot`. It's offered like
    /// [`Lockstep::offer_restart`](crate::net::Lockstep::offer_restart). Outside a lockstep
    /// session it gives `table` back, because the run restarts at the next frame.
    #[cfg(feature = "dev")]
    pub(crate) fn offer_restart(
        &mut self,
        table: subsecond::JumpTable,
        snapshot: std::path::PathBuf,
    ) -> std::result::Result<Ticket, subsecond::JumpTable> {
        match &mut self.ticking.net {
            Some(Session::Peer(net)) => Ok(net.offer_restart(table, snapshot)),
            _ => Err(table),
        }
    }

    /// The restart in place due before the next tick, if a tick found one due.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn due_restart(&self) -> Option<&crate::net::DueRestart> {
        self.due_restart.as_ref()
    }

    /// The restart in place due before the next tick, once a tick found it due.
    ///
    /// The run takes its snapshot and restarts before that tick runs, with the world as the tick
    /// before left it.
    #[cfg(feature = "dev")]
    pub(crate) fn take_due_restart(&mut self) -> Option<crate::net::DueRestart> {
        self.due_restart.take()
    }

    /// Applies the patch `table` names after `ticks` ticks ([`patch::apply`](crate::patch::apply)).
    ///
    /// This is for outside a lockstep session ([`offer_patch`](Self::offer_patch)). A recording
    /// gets the patch once applied ([`Recorder::patched`]).
    #[cfg(feature = "dev")]
    pub(crate) fn patch(&mut self, table: subsecond::JumpTable, ticks: u64) -> Result<()> {
        patched(&mut self.ticking.recorder, table, ticks)
    }

    /// What the edit or patch offered with `ticket` did, and the tick it applied before.
    ///
    /// It's given once, after the edit or patch has applied. Once the run has left the session it
    /// was offered in, it's `net.ended`, as the session took what it did with it.
    #[cfg(feature = "dev")]
    pub(crate) fn offered(&mut self, ticket: Ticket) -> Option<(u64, Result<Done>)> {
        match &mut self.ticking.net {
            Some(Session::Peer(net)) => {
                let done = net.done(ticket)?;
                self.passed = net.passed(ticket);
                Some(done)
            }
            _ => {
                let why = "the run left its session before it said what the edit did: read the \
                           world to see whether it applied, and send it again if it didn't";
                Some((0, Err(Error::new(codes::NET_ENDED, why))))
            }
        }
    }

    /// Whether [`offered`](Self::offered) says what the edit or the patch offered with `ticket`
    /// did.
    #[cfg(feature = "dev")]
    pub(crate) fn offered_is_done(&self, ticket: Ticket) -> bool {
        match &self.ticking.net {
            Some(Session::Peer(net)) => net.is_done(ticket),
            _ => true,
        }
    }

    /// Fails once the run's recording has stopped ([`Recorder::check`]).
    pub(crate) fn recorded(&self) -> Result<()> {
        self.ticking
            .recorder
            .as_ref()
            .map_or(Ok(()), Recorder::check)
    }

    /// Loads the layers, then attaches them, each from the bottom up, in `cx`.
    ///
    /// Nothing has drawn an ID from `cx`'s world yet. Its seed is where a recording starts.
    ///
    /// Fails as a layer's [`Layer::load`] does, attaching none. A layer's
    /// [`try_attach`](Layer::try_attach) that fails fails the run like [`Context::fail`] instead.
    pub(crate) fn attach(&mut self, cx: &mut Context) -> Result<()> {
        let _zone = gg_core::zone!();
        if let Some(recorder) = &mut self.ticking.recorder {
            recorder.start(&self.names, cx.world.stream_state());
        }
        self.tell_session(cx);
        self.load(cx)?;
        #[cfg(feature = "dev")]
        cx.read_scenes();
        for layer in &mut self.layers {
            if let Err(error) = layer.try_attach(cx) {
                cx.fail(error);
            }
            cx.share_assets();
        }
        cx.run.attached = true;
        self.take_tickers();
        self.list_actions(cx);
        if let Some(recorder) = &mut self.ticking.recorder {
            recorder.attached(&cx.world, &cx.script.mods.applied(), &cx.project.refused);
        }
        Ok(())
    }

    /// Has each layer pick up from `cx`'s world, bottom up, then each ticker it handed over.
    fn restore_layers(&mut self, cx: &mut Context) {
        for layer in &mut self.layers {
            layer.restored(cx);
        }
        for ticker in self.ticking.tickers.iter_mut().flatten() {
            ticker.restored(&cx.world);
        }
    }

    /// Takes each layer's ticker that it hasn't handed over yet ([`Layer::ticks`]).
    fn take_tickers(&mut self) {
        for (layer, ticker) in self.layers.iter_mut().zip(&mut self.ticking.tickers) {
            if ticker.is_none() {
                *ticker = layer.ticks();
            }
        }
    }

    /// Lists the layers' actions for the player ([`Context::bound_actions`]) as a run starts, and
    /// warns of kept bindings the game no longer has.
    fn list_actions(&self, cx: &mut Context) {
        cx.player.bindings.list(self.actions());
        cx.player.bindings.warn_unknown();
    }

    /// Starts a restored run.
    ///
    /// It loads the layers, puts `snapshot`'s world in `cx`'s place, and has each layer pick up
    /// from it, bottom up. Returns the ticks run when the snapshot was taken, and whether the
    /// snapshot's run was stopped. The run goes on from those ticks.
    ///
    /// A run restored from a world that came from a lockstep host or a server writes no saves file
    /// ([`SessionPart::took_world`](super::SessionPart::took_world)). Such a run joins or
    /// connects, or its snapshot says so (`took`).
    ///
    /// A development build's run serving a tool API that can stop
    /// ([`refuses_stop`](Self::refuses_stop)) goes on as the snapshot's run was. A snapshot taken
    /// while a copy played also holds the world as edited. That world is held aside again like
    /// [`play`](Self::play)'s, with the authors' compatible history, and so are the kept scenes. A
    /// session's host does so too, as its saves write those worlds. So does a server, which saves
    /// none, to have them once its session ends or it starts again without one. Both play from start
    /// to end. Any other run plays on with the world that played alone. A run that can't go on so
    /// warns `snapshot.plays`, with why, if the snapshot's run was stopped or held a world as edited.
    ///
    /// Those runs also take what changed since the snapshot: the instances take their prefabs'
    /// files' changes, as a running game does, and the scripts' saves are the file's.
    ///
    /// A lockstep peer restarted in place takes neither, and a host's copy starts without its
    /// authors' logs, as its joiner's world does. The peers' worlds would part otherwise. So its
    /// prefabs hold what its run held ([`Context::keep_prefabs`]).
    ///
    /// Of the assets that stand in for deleted files, a run alone warns of those that what the
    /// snapshot holds still names.
    ///
    /// Fails as a layer's [`Layer::load`] does, and like [`Snapshot::restore`].
    pub(crate) fn restore(
        &mut self,
        cx: &mut Context,
        snapshot: &Snapshot,
        serves: bool,
    ) -> Result<(u64, bool)> {
        let mut stand_ins = Vec::new();
        let restored = self.restore_from(cx, snapshot, serves, &mut stand_ins);
        cx.settle_stand_ins(stand_ins);
        restored
    }

    /// Does what [`restore`](Self::restore) says, except for the warnings of `stand_ins`, which it
    /// gives.
    fn restore_from(
        &mut self,
        cx: &mut Context,
        snapshot: &Snapshot,
        serves: bool,
        stand_ins: &mut Vec<StandIn>,
    ) -> Result<(u64, bool)> {
        let _zone = gg_core::zone!();
        #[cfg(feature = "dev")]
        if let Some(counts) = self.counts.take() {
            cx.dev.counts = counts;
        }
        // A joiner's or a client's snapshot holds its host's or server's world, saves included.
        // So does a snapshot that says so, as of a run whose game's menu joined, restored alone.
        self.took_world |= self.joins() || snapshot.took;
        if self.took_world {
            hang::stranger();
        }
        self.tell_session(cx);
        // A script whose file fails loads as the snapshot held it, and so does a mod: the world's
        // components of its types would leave with it. Another run's mods aren't this game's to
        // fall back to.
        cx.script.hosts.keep(&snapshot.scripts);
        if !self.took_world {
            cx.script.mods.kept.clone_from(&snapshot.mods);
        }
        let loaded = self.load(cx);
        cx.script.hosts.keep(&[]);
        cx.script.mods.kept.clear();
        loaded?;
        cx.run.attached = true;
        // The view's first frames show at the exposure the snapshot's run last showed.
        cx.gpu.adapt_from = snapshot.exposure;
        self.list_actions(cx);
        // A joiner's textures go by its host's names, and its scripts and mods are its host's.
        // Its snapshot keeps them so, whatever its own files hold. So a restart in place, which
        // doesn't rejoin, goes on as its host does. Otherwise its host's world replaces them as
        // it rejoins. A client's mods are its server's too, but its scripts are its files', as
        // when it joins.
        #[cfg(feature = "dev")]
        if self.joins() {
            let names = snapshot.names.iter();
            cx.name_as(names.map(|(path, name)| (name.clone(), path.clone())));
        }
        // A session's other runs may name what no file has here, so that keeps its name.
        if self.ticking.net.is_some() || self.took_world {
            cx.load_restored(snapshot.added());
        } else {
            *stand_ins = cx.load_restored_alone(snapshot.added());
        }
        // A lockstep host restarted in place also takes scripts and mods from its snapshot, as
        // applied on both peers. Its files may hold a text both refused, or one saved since its
        // watch last looked. Its watch then offers each file that differs, as a save. A host
        // restarted as a process reads its files, as its joiner rejoins from its world.
        #[cfg(feature = "dev")]
        let kept_prefabs = mem::take(&mut self.in_place);
        #[cfg(feature = "dev")]
        let in_place = kept_prefabs.is_some();
        #[cfg(not(feature = "dev"))]
        let in_place = false;
        if self.joins() || in_place {
            let scripts = (!matches!(self.ticking.net, Some(Session::Client(_))))
                .then_some(snapshot.scripts.as_slice());
            let joins = self.joins();
            (cx.script).take(&mut cx.world, scripts, &snapshot.mods, joins);
        }
        #[cfg(feature = "dev")]
        if in_place && !self.joins() {
            (cx.dev.scripts).applied(&snapshot.scripts, &cx.script.hosts);
        }
        #[cfg(feature = "dev")]
        if let Some(prefabs) = &kept_prefabs {
            cx.keep_prefabs(prefabs);
        }
        #[cfg(feature = "dev")]
        let stops = self.refuses_stop().is_none();
        #[cfg(feature = "dev")]
        if serves && (stops || self.is_peer() && !self.joins()) {
            // As this run read the file. The snapshot may be older than its last save, and the
            // next save writes the file whole.
            let saves = cx.scripts_saves().filter(|_| !in_place).cloned();
            // The worlds and logs come back as their prefabs were. Their instances then take what
            // the prefabs' files hold now.
            let prefabs = match in_place {
                true => Vec::new(),
                false => cx.hold_prefabs(&snapshot.prefabs),
            };
            // The world as the layers loaded it, with their types, assets and resources. The
            // world as edited loads into it.
            let loaded = snapshot.held.as_ref().map(|held| (held, cx.world.clone()));
            let ticks = self.restore_in_place(cx, snapshot, false)?;
            if snapshot.stopped && stops {
                let queued = self.queued_in(snapshot, &cx.world);
                self.requeue_all(&queued);
            }
            if let Some((held, mut world)) = loaded {
                snapshot.restore_held(&mut world)?;
                cx.script.hosts.migrate(&mut world);
                world.share_assets(&cx.project.assets);
                cx.pin_non_streamed_in(&world);
                let start = cx.project.start.as_deref();
                // At their authors' paths for project scenes and snapshots from other runs; local
                // snapshots keep external scene file paths.
                let enforce_root = self.took_world || snapshot.took || snapshot.is_sent();
                let root = cx.project.root.as_deref();
                let scenes = scene_files::restored(&held.scenes, root, false, enforce_root);
                let mut cached = cx.scene.scenes.cached.clone();
                for file in scene_files::restored(&held.cached, root, false, enforce_root) {
                    scene_files::cache(&mut cached, file);
                }
                let open =
                    (held.open.clone()).unwrap_or_else(|| scene_files::opened(start, &scenes));
                let queued = self.queued_in(snapshot, &world);
                cx.dev.edited = Some(Edited {
                    world,
                    ticks: held.ticks,
                    scenes,
                    cached,
                    open,
                    authors: Authors::default(),
                    attached: false,
                    played: Vec::new(),
                    queued,
                });
            }
            if !self.took_world && !snapshot.is_sent() {
                if !in_place {
                    let open = &mut cx.scene.scenes.open;
                    let edited = cx.dev.edited.as_mut();
                    cx.scene.authors = snapshot.restore_history(&mut cx.world, open, edited);
                }
                cx.dev.kept = snapshot.restore_kept(cx);
            }
            cx.take_prefabs(prefabs);
            if let Some(saves) = saves {
                if let Some(edited) = &mut cx.dev.edited {
                    edited.world.insert_resource(saves.clone());
                }
                cx.world.insert_resource(saves);
            }
            if snapshot.stopped && !stops {
                self.warn_plays(snapshot);
            }
            return Ok((ticks, snapshot.stopped && stops));
        }
        let _ = serves;
        let ticks = self.restore_in_place(cx, snapshot, false)?;
        if snapshot.stopped || snapshot.held.is_some() {
            self.warn_plays(snapshot);
        }
        Ok((ticks, false))
    }

    /// Warns that this run plays on from `snapshot`, whose run was stopped or held a world as
    /// edited.
    #[cfg_attr(
        not(feature = "dev"),
        expect(clippy::unused_self, reason = "only development builds stop a run")
    )]
    fn warn_plays(&self, snapshot: &Snapshot) {
        #[cfg(feature = "dev")]
        let why = self
            .refuses_stop()
            .unwrap_or("the run serves no tool API, whose `play` alone plays a stopped run");
        #[cfg(not(feature = "dev"))]
        let why = "the build serves no tool API, whose `play` alone plays a stopped run";
        warn!(
            code = codes::SNAPSHOT_PLAYS.as_str(),
            path = %snapshot.from,
            why,
            "The snapshot's run was stopped, or held a world as edited, but this run plays from \
             start to end: it goes on with the world that played"
        );
    }

    /// Why the run can't restart in place, if it can't, as its session or recorder says.
    ///
    /// - A recorded run's replay couldn't follow the restart.
    /// - A rollback peer may have run ticks, on predictions, past the one the restart would apply
    ///   before.
    /// - A server's clients predict past its ticks, and a client's server owns its world.
    ///
    /// A lockstep peer restarts at a tick its host picks, with its joiner
    /// ([`Lockstep::take_restart`](crate::net::Lockstep::take_restart)).
    #[cfg(feature = "dev")]
    pub(crate) fn restart_refusal(&self) -> Option<&'static str> {
        match &self.ticking.net {
            _ if self.ticking.recorder.is_some() => {
                Some("the run is recorded, and its replay couldn't follow a restart in place")
            }
            Some(Session::Peer(peer)) if peer.predicts() => Some(ROLLBACK_RESTART),
            Some(Session::Peer(_)) | None => None,
            Some(Session::Server(_) | Session::Client(_)) => Some(
                "the run serves clients or connects to a server, which a restart in place \
                 would part from",
            ),
        }
    }

    /// Why the tool API's `stop` can't stop the run, if it can't.
    ///
    /// A recorded run's replay couldn't follow a world brought back between ticks. A lockstep
    /// peer's world would part from the other's. Such a run plays from start to end.
    #[cfg(feature = "dev")]
    pub(crate) fn refuses_stop(&self) -> Option<&'static str> {
        if self.ticking.recorder.is_some() {
            Some(
                "the run is recorded, and its replay couldn't follow a world brought back between \
                 ticks, its ticks taken back",
            )
        } else if self.ticking.net.is_some() {
            Some("the run is networked, and its world would part from the session's others")
        } else {
            None
        }
    }

    /// Plays a copy of `cx`'s world, the world as edited, at `ticks`, in its place.
    ///
    /// This is the tool API's `play` of a stopped run, and a project's game's start. Authors'
    /// edits pass through to the world as edited ([`Through`]). The world as edited is held aside
    /// until [`stop`](Self::stop), with its ticks, scene files, open scene and the authors' edits.
    /// The copy takes copies of the authors' logs, so an undo there steps on into edits made before.
    /// It also takes a copy of the open scene. The layers are told nothing. What they hold of the
    /// world holds of the copy, which goes on exactly as the world would.
    #[cfg(feature = "dev")]
    pub(crate) fn play(&mut self, cx: &mut Context, ticks: u64) {
        let _zone = gg_core::zone!();
        let copy = cx.world.clone();
        let mut world = mem::replace(&mut cx.world, copy);
        if crate::rewind::release(&mut world) {
            for rewind in world.query_mut::<&mut crate::Rewind>() {
                rewind.kept = 0.0;
                rewind.rewinding = false;
            }
        }
        let entities = world.entities(None).map_or(0, |entities| entities.len());
        let copied = cx.scene.authors.copied(world.serial(), cx.world.serial());
        cx.dev.edited = Some(Edited {
            world,
            ticks,
            scenes: cx.scene.scenes.files.clone(),
            cached: cx.scene.scenes.cached.clone(),
            open: cx.scene.scenes.open.clone(),
            authors: mem::replace(&mut cx.scene.authors, copied),
            attached: false,
            played: Vec::new(),
            queued: self.queued(),
        });
        cx.dev.advance_edit(false);
        info!(ticks, entities, "Playing a copy of the world as edited");
    }

    /// Brings back the world as edited that [`play`](Self::play) held aside, for the tool API's
    /// `stop`.
    ///
    /// It's the very world, with its scene files, open scene and authors' edits. The copy and all
    /// done to it go, except two things. Scripts reloaded since stay, and the world holds their
    /// components as they declare them now ([`Scripts`](crate::Scripts)). So do the scripts' saves
    /// in a run that keeps them, because the next save writes their file whole.
    ///
    /// Each layer's queue holds again what it held as `play` began, such as what it queued as it
    /// attached. So the next `play` starts over alike. Then each layer picks up from the world,
    /// bottom up ([`Layer::restored`]).
    ///
    /// If scenes edited in play are kept ([`KeptScene`](super::KeptScene)), it draws none of the IDs
    /// the copy drew. They have such IDs, or keep them for an undo.
    ///
    /// Returns the world's ticks. Returns `None`, changing nothing, for a run playing from its
    /// start.
    #[cfg(feature = "dev")]
    pub(crate) fn stop(&mut self, cx: &mut Context) -> Option<u64> {
        let mut edited = cx.dev.edited.take()?;
        let _zone = gg_core::zone!();
        if !cx.dev.kept.is_empty() {
            edited.world.draw_ids_after(&cx.world);
        }
        let saves = cx.scripts_saves().cloned();
        cx.world = edited.world;
        if let Some(saves) = saves {
            cx.world.insert_resource(saves);
        }
        cx.share_assets();
        cx.scene.authors = edited.authors;
        cx.scene.scenes.files = edited.scenes;
        cx.scene.scenes.cached = edited.cached;
        cx.scene.scenes.open = edited.open;
        cx.scene.scenes.changed();
        // The serial is the same as before play. A guard from then must still expire.
        cx.dev.advance_edit(false);
        cx.forget_closed_reload();
        // The seen scene is the world as edited's, like its scene files and open scene.
        cx.seen_scene();
        cx.resync_cell_assets();
        // Migrate its scripts' components to how their scripts declare them now, because the
        // scripts may have reloaded since.
        cx.script.hosts.migrate(&mut cx.world);
        self.requeue_all(&edited.queued);
        // What players did to the copy was for the copy. Actions the world as edited holds
        // aren't held now.
        cx.player.queued.clear();
        cx.let_go_of_actions();
        self.restore_layers(cx);
        info!(ticks = edited.ticks, "Stopped: the world as edited is back");
        Some(edited.ticks)
    }

    /// Has `apply` change `cx`'s world between ticks through a log no author undoes.
    ///
    /// This is for the tool API's `scene open` and `scene new`. Then every author's edits start
    /// afresh, because no author could undo past the change:
    ///
    /// - the world is [renewed](gg_world::WorldInternal::renew), refusing every log's earlier
    ///   entries;
    /// - the authors' logs go;
    /// - each layer's queue empties, because what it held was for the world before;
    /// - each layer picks up from the world, bottom up, like [`stop`](Self::stop), so the game's
    ///   own Inspector unpicks.
    ///
    /// If `apply` is refused, its changes are undone and nothing else changes.
    ///
    /// Fails if `apply` does.
    #[cfg(feature = "dev")]
    pub(crate) fn rewrite(
        &mut self,
        cx: &mut Context,
        apply: impl FnOnce(&mut World, &mut crate::ecs::Log) -> Result<()>,
    ) -> Result<()> {
        let mut log = crate::ecs::Log::default();
        if let Err(error) = apply(&mut cx.world, &mut log) {
            // Undo what applied before the refusal. A refusal of the log's own undoes it already.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a refused undo warns `ops.dropped` itself, and the caller gets the rewrite's refusal"
            )]
            let _ = log.undo(&mut cx.world);
            log.clear(&mut cx.world);
            return Err(error);
        }
        // Drop the log, because the renewed world lets go of what the log kept.
        drop(log);
        cx.world.renew();
        cx.scene.authors = Authors::default();
        cx.dev.advance_edit(true);
        cx.dev.reload = None;
        cx.scene.scenes.changed();
        cx.script.hosts.migrate(&mut cx.world);
        self.discard_input(cx);
        cx.let_go_of_actions();
        self.restore_layers(cx);
        Ok(())
    }

    /// Drop both ends of each queue, including motion that no tick has taken yet.
    fn discard_input(&mut self, cx: &mut Context) {
        for ticker in self.ticking.tickers.iter_mut().flatten() {
            if let Some(queue) = ticker.commands() {
                queue.receive();
                queue.share(1.0);
                queue.clear();
            }
        }
        cx.player.queued.clear();
    }

    /// Puts `snapshot`'s world in `cx`'s place once the layers loaded.
    ///
    /// The world comes with its scene files and open scene (the start scene's file if it holds
    /// none). Project scenes root under the run's own asset root, and host, server, or taken
    /// worlds clear external paths ([`scene_files::restored`]).
    /// Scripts' components take the shape the layers' scripts declare. Each layer picks up from
    /// the world, bottom up. Returns the ticks run when the snapshot was taken.
    ///
    /// Fails like [`Snapshot::restore`].
    fn restore_in_place(
        &mut self,
        cx: &mut Context,
        snapshot: &Snapshot,
        keep_vacant: bool,
    ) -> Result<u64> {
        let ticks = if keep_vacant {
            snapshot.restore_keeping_vacant(&mut cx.world, &self.names)?
        } else {
            snapshot.restore(&mut cx.world, &self.names)?
        };
        // The restore keeps the world's unsaved resources, which a rewind's copies are: they're
        // the world before's.
        crate::rewind::forget(&mut cx.world);
        let enforce_root = self.took_world || snapshot.took || snapshot.is_sent();
        cx.scene.scenes.files = scene_files::restored(
            &snapshot.scenes,
            cx.project.root.as_deref(),
            false,
            enforce_root,
        );
        cx.scene.scenes.cached = scene_files::restored(
            &snapshot.cached,
            cx.project.root.as_deref(),
            cx.session.follows,
            enforce_root,
        );
        cx.seen_scene();
        cx.pin_non_streamed_assets();
        cx.resync_cell_assets();
        cx.scene.scenes.open = (snapshot.open.clone()).unwrap_or_else(|| {
            scene_files::opened(cx.project.start.as_deref(), &cx.scene.scenes.files)
        });
        #[cfg(feature = "dev")]
        cx.scene.scenes.changed_under();
        cx.script.hosts.migrate(&mut cx.world);
        // The layers see none of the snapshot's actions held.
        cx.let_go_of_actions();
        self.restore_layers(cx);
        // A restored run's layers hand over their tickers now. Those of a run going on keep theirs.
        self.take_tickers();
        Ok(ticks)
    }

    /// Loads the layers, from the bottom up.
    ///
    /// Fails like the first layer whose [`Layer::load`] fails, loading none above it.
    ///
    /// # Panics
    ///
    /// If a layer spawned an entity, or changed the world's rows otherwise, as it loaded. A
    /// restored run, whose world comes from a snapshot, would spawn it again.
    fn load(&mut self, cx: &mut Context) -> Result<()> {
        cx.script.mods.sync_tested = self.ticking.sync_test.is_some();
        let before = cx.world.version();
        for (layer, name) in self.layers.iter_mut().zip(&self.names) {
            layer.load(cx)?;
            cx.share_assets();
            assert_eq!(
                cx.world.version(),
                before,
                "layer {name} changed the world's entities as it loaded, which its attach does, so \
                 that a run restored from a snapshot doesn't spawn them again"
            );
        }
        Ok(())
    }

    /// Detaches the layers top down, the reverse of attaching.
    ///
    /// Before that, a recording gets its end. A SyncTest with no diverging tick logs how many
    /// ticks it reran (`sync_test.matched`). A rollback peer logs how it rolled back
    /// (`net.rollback`). Takes from `cx` whether a layer failed the run as it detached
    /// ([`failed`](Self::failed)).
    pub(crate) fn detach(&mut self, cx: &mut Context) {
        self.detach_as(cx, true);
    }

    /// Like [`detach`](Self::detach), for a restart in place, whose session goes on.
    ///
    /// It logs nothing of the session, because the session doesn't end.
    #[cfg(feature = "dev")]
    pub(crate) fn detach_to_restart(&mut self, cx: &mut Context) {
        self.detach_as(cx, false);
    }

    fn detach_as(&mut self, cx: &mut Context, ending: bool) {
        let _zone = gg_core::zone!();
        if let Some(recorder) = &mut self.ticking.recorder {
            recorder.end();
        }
        if let Some(sync_test) = &self.ticking.sync_test {
            info!(
                code = codes::SYNC_TEST_MATCHED.as_str(),
                ticks = sync_test.matched(),
                "Each tick ran again on a copy of the world taken as it started, and left it as it \
                 left the world"
            );
        }
        if let Some(net) = &self.ticking.net
            && ending
        {
            net.ended();
        }
        cx.run.attached = false;
        cx.scene.authors.clear(&mut cx.world);
        for layer in self.layers.iter_mut().rev() {
            layer.detach(cx);
        }
        self.failed |= cx.run.failed;
    }

    /// Whether a layer ended the run with an error ([`Context::fail`]), once the layers have
    /// detached. The run's status is then 1.
    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    #[cfg(feature = "dev")]
    /// Applies an author's `edit` from outside the layers to `cx`'s world between ticks, saying
    /// what it did.
    ///
    /// A recording gets the edit first, before the next tick's commands. So a replay applies it
    /// there, and refuses it where the run refused it.
    ///
    /// Fails like [`Authors::edit`].
    pub(crate) fn edit(&mut self, cx: &mut Context, edit: Edit) -> Result<Done> {
        if let Some(recorder) = &mut self.ticking.recorder {
            recorder.edited(&edit.to_value(), &cx.world);
        }
        cx.apply_edit(edit)
    }

    /// Has the ticks run on a thread of their own from now on, where they can
    /// ([`run_ticks`](Self::run_ticks)).
    ///
    /// If `draws`, frames draw a copy of the world while ticks run, a frame behind them, and the
    /// frame takes the ticks back as it ends ([`collect`](Self::collect)). Else, and while ticks
    /// stay short, each frame waits for its ticks.
    ///
    /// Fails with `jobs.no_threads` if the thread can't start.
    pub(crate) fn tick_away(&mut self, draws: bool) -> Result<()> {
        if self.thread.is_none() {
            self.thread = Some(TickThread::start(draws)?);
        }
        Ok(())
    }

    /// Whether this frame's ticks would run away from the main thread while it draws, so the frame
    /// draws the world as the frame before would have.
    pub(crate) fn draws_behind(&self, cx: &Context) -> bool {
        self.thread.as_ref().is_some_and(TickThread::draws) && self.ticks_away(cx)
    }

    /// Serves the steps the ticks away hand the main thread, without waiting for more.
    pub(crate) fn serve_ticks(&mut self, cx: &mut Context) {
        if let Some(thread) = &mut self.thread {
            thread.serve(cx);
        }
    }

    /// Takes back the ticks that ran away from the main thread while the frame drew, if any, and
    /// has `stepper` count them.
    pub(crate) fn collect(&mut self, cx: &mut Context, stepper: &mut Stepper) {
        if let Some(thread) = &mut self.thread
            && thread.away()
        {
            let (ran, waiting) = thread.collect(&mut self.ticking, cx);
            cx.reclaim_evicted_cells();
            stepper.ran_away(ran, waiting);
        }
    }

    /// Runs up to `most` ticks numbered from `first`, each after copying where the world's
    /// entities are ([`Context::capture`]), if they draw `between` ticks.
    ///
    /// They stop once one waits ([`tick`](Self::tick)), or once they've taken longer than they
    /// simulate since `started`, at the world's time scale `scale`. Returns how many ran, and
    /// whether the tick after them waits.
    ///
    /// They run on the tick thread, if the run started it ([`tick_away`](Self::tick_away)), unless
    /// a session carries them, a session's asks are unsettled, a script may stop for the debugger,
    /// or a restart in place is due. Where frames draw while ticks run, this returns `None` for
    /// ticks still running, which the frame [collects](Self::collect) as it ends.
    ///
    /// The ticks share the motion the layers look by as `share` says, or the first takes it all.
    /// The frame draws its views turned by what the world it draws lacks of it.
    #[expect(
        clippy::too_many_arguments,
        reason = "a batch's ticks, each from its own owner"
    )]
    pub(crate) fn run_ticks(
        &mut self,
        cx: &mut Context,
        first: u64,
        most: u64,
        between: bool,
        share: Option<Share>,
        started: Instant,
        scale: f64,
    ) -> Option<(u64, bool)> {
        // Every frame, so that each one's motion is told from the frames' before.
        receive(&mut self.ticking.tickers);
        if most > 0
            && self.ticks_away(cx)
            && let Some(thread) = &mut self.thread
        {
            // Before the batch takes any: the frame draws the world before it.
            self.ticking.look_ahead(cx, share.is_some());
            let batch = (first, most, between, share);
            thread.launch(&mut self.ticking, cx, batch, started, scale);
            if thread.draws() {
                return None;
            }
            let done = thread.collect(&mut self.ticking, cx);
            cx.reclaim_evicted_cells();
            self.ticking.look_ahead(cx, share.is_some());
            return Some(done);
        }
        let done = self.run_here(cx, first, most, between, share, started, scale);
        self.ticking.look_ahead(cx, share.is_some());
        Some(done)
    }

    /// Has a frame of a held world, which runs no ticks, draw its views as the one before did.
    pub(crate) fn hold_looks(&mut self, cx: &mut Context) {
        self.ticking.look_ahead(cx, true);
    }

    /// Runs a frame's ticks on the main thread, as [`run_ticks`](Self::run_ticks) says.
    #[expect(
        clippy::too_many_arguments,
        reason = "a batch's ticks, each from its own owner"
    )]
    fn run_here(
        &mut self,
        cx: &mut Context,
        first: u64,
        most: u64,
        between: bool,
        share: Option<Share>,
        started: Instant,
        scale: f64,
    ) -> (u64, bool) {
        let mut ran = 0;
        while ran < most {
            let tick = Tick {
                number: first + ran,
            };
            if self.net_waits(tick.number) {
                return (ran, true);
            }
            cx.capture(between);
            let part = share.map_or(1.0, |share| share.part(most - ran - 1));
            if !self.tick_part(cx, tick, part) {
                return (ran, true);
            }
            ran += 1;
            #[cfg(feature = "dev")]
            if let Some(trial) = &mut self.ticking.trial
                && trial.sample(cx.world(), first + ran)
            {
                break;
            }
            // Slower than real time: the ticks left would only fall further behind.
            if started.elapsed().mul_f64(scale) > Tick::DT * ran as u32 {
                break;
            }
        }
        (ran, false)
    }

    /// Whether the next ticks can run on the tick thread, as [`run_ticks`](Self::run_ticks) says.
    fn ticks_away(&self, cx: &Context) -> bool {
        #[cfg(feature = "dev")]
        if self.due_restart.is_some() {
            return false;
        }
        self.thread.is_some()
            && self.ticking.net.is_none()
            && cx.run.unsure.is_empty()
            && !cx.script.hosts.armed()
    }

    /// Runs a tick ([`run`](Self::run)) on all the layers pushed since the last, or returns `false`
    /// until the tick can run, like [`tick_part`](Self::tick_part).
    pub(crate) fn tick(&mut self, cx: &mut Context, tick: Tick) -> bool {
        receive(&mut self.ticking.tickers);
        self.tick_part(cx, tick, 1.0)
    }

    /// Runs a tick ([`run`](Self::run)) on the commands taken in and `part` of the frame's motion
    /// ([`Commands::share`]), or returns `false` until the tick can run.
    ///
    /// The tick waits until the cells it brings in are prepared ([`Context::cells_ready`]) and
    /// the session is ready ([`Session::ready`]). A lockstep peer waits for the other's inputs (a
    /// rollback peer until near enough them). A client waits for the server's world, and while
    /// too far past its latest state. Then the queued commands go out as inputs
    /// ([`Session::start_tick`]).
    fn tick_part(&mut self, cx: &mut Context, tick: Tick, part: f32) -> bool {
        let _zone = gg_core::zone!();
        if !cx.cells_ready() {
            return false;
        }
        // A restart in place due before this tick comes first, like the frames after it.
        #[cfg(feature = "dev")]
        if self.due_restart.is_some() {
            return false;
        }
        let Self {
            ticking:
                Ticking {
                    tickers,
                    names,
                    recorder,
                    net,
                    sync_test,
                    ..
                },
            #[cfg(feature = "dev")]
            due_restart,
            ..
        } = self;
        let Some(net) = net.as_mut() else {
            share(tickers, part);
            let here = &mut Here::Main(cx);
            let off = Self::run(tickers, names, recorder, None, sync_test, here, tick);
            self.part(cx, &off);
            self.ticking.unstepped.look(&cx.world, tick);
            return true;
        };
        {
            // Before `ready`, which may say hello.
            net.name_data(&cx.script.hosts.data.borrow());
            if !net.ready(tick.number) {
                net.waited(tick.number);
                return false;
            }
            // Check before the tick's inputs go out, because the layers that queued them go with
            // the restart.
            #[cfg(feature = "dev")]
            if let Session::Peer(peer) = net
                && let Some(due) = peer.take_restart(tick.number)
            {
                info!(
                    tick = tick.number,
                    "A restart in place is due before this tick, on both peers"
                );
                *due_restart = Some(due);
                return false;
            }
            share(tickers, part);
            let mut player_input = mem::take(&mut cx.player.queued);
            let input_queue: (usize, &mut dyn Commands) = (tickers.len(), &mut player_input);
            let queues = tickers.iter_mut().enumerate();
            let queues =
                queues.filter_map(|(index, ticker)| Some((index, ticker.as_mut()?.commands()?)));
            net.start_tick(tick.number, queues.chain([input_queue]), &cx.world);
            cx.player.queued = player_input;
        }
        let here = &mut Here::Main(cx);
        let off = Self::run(tickers, names, recorder, Some(net), sync_test, here, tick);
        self.part(cx, &off);
        self.ticking.unstepped.look(&cx.world, tick);
        true
    }

    /// Leaves a lockstep or rollback session where the tick's run turned mods `off`, past their
    /// deadline by this run's clock ([`Mods`](crate::Mods)). Logs `net.mod_deadline`.
    ///
    /// The other peer's clock turned nothing off, so the worlds have parted, and would again after
    /// each world the host sends. The run plays on alone from its world, and its layers are told at
    /// the next frame, as after [`Context::leave`].
    fn part(&mut self, cx: &mut Context, off: &[String]) {
        if off.is_empty() || !matches!(self.ticking.net, Some(Session::Peer(_))) {
            return;
        }
        if let Some(net) = self.ticking.net.take() {
            if let Session::Peer(peer) = &net {
                peer.carry_actions(cx, self.ticking.tickers.len());
            }
            self.end(cx, net);
        }
        let mods = crate::reflect::list(off);
        error!(
            code = codes::NET_MOD_DEADLINE.as_str(),
            "mod" = mods,
            "Left the session and plays on alone: {mods}'s calls in a tick ran past their deadline \
             by this run's clock, so its world and the other peer's have parted"
        );
        cx.session.asked = Some(Asked::Leave);
    }

    /// Runs tick `tick`.
    ///
    /// In order:
    ///
    /// 1. What players did since the last tick goes in the world
    ///    ([`World::take_player_input`](WorldInputInternal::take_player_input)).
    /// 2. Each layer's tick, from the bottom up. After each, the world shares the context's assets
    ///    again ([`Context::share_assets`]).
    /// 3. What players did leaves the world, except actions' values. The world's cells come in and
    ///    go out ([`Context::stream_cells`]), wherever a tick runs.
    /// 4. The sounds the tick queued play ([`World::play_sound`](crate::WorldAudio::play_sound)),
    ///    and its rumbles start ([`World::rumble`](crate::WorldRumble::rumble)).
    ///
    /// What players did is a queue like a layer's, at the index past the layers. Sessions,
    /// recordings and SyncTest carry it like one.
    ///
    /// A recording gets each layer's commands just before its tick applies them. So a tick that
    /// panics leaves them in the recording. The recording also gets the world's hash after the
    /// last layer.
    ///
    /// In a networked session the tick runs on the session's inputs for it
    /// ([`Session::inputs`]):
    ///
    /// - lockstep: both peers' inputs, the edits among them applying first, as a recording keeps
    ///   them;
    /// - rollback, before the other peer's inputs have come: on those inputs predicted, with a
    ///   copy of the world kept as it starts, for a rollback to run the tick again from;
    /// - a server: its own inputs and its clients';
    /// - a client: its own inputs.
    ///
    /// Where the tick may run again (a rollback peer's or a client's), its sounds and rumbles are
    /// kept so a rerun doesn't replay them ([`Context::play_queued_again`],
    /// [`Context::rumble_queued_again`]). What it set of UIs applies each run
    /// ([`Context::set_queued_ui`]). The session is told once the tick has run ([`Session::ran`]).
    ///
    /// A SyncTest copies the world once the edits apply, keeps each layer's commands as its tick
    /// applies them, and reruns the tick ([`run_again`](Self::run_again)). A failure ends the run
    /// and the SyncTest with its error, like [`Context::fail`].
    ///
    /// Returns the names of the mods the tick turned off, past their deadline by this run's clock
    /// ([`Mods`](crate::Mods)). The recording notes them in the tick. A lockstep or rollback
    /// session isn't told of this tick or of a later one, whose world the clock chose, so no hash
    /// of it goes out. The caller leaves the session ([`part`](Self::part)).
    fn run(
        tickers: &mut [Option<Ticks>],
        names: &[&'static str],
        recorder: &mut Option<Recorder>,
        mut net: Option<&mut Session>,
        sync_test: &mut Option<SyncTest>,
        here: &mut Here,
        tick: Tick,
    ) -> Vec<String> {
        let _region = hang::region(Region::Tick);
        // A client's ticks may all run again, as may a rollback peer's ticks on predicted inputs.
        // The world before such a tick is no more final than after it.
        let final_tick = match net.as_deref() {
            None | Some(Session::Server(_)) => true,
            Some(Session::Peer(peer)) => peer.settled(tick.number),
            Some(Session::Client(_)) => false,
        };
        here.drop_untimely_scene();
        if final_tick {
            here.confirm_scene();
        }
        // The session that predicted has ended, and its ticks are as they ran.
        if net.is_none() {
            here.settle_asks();
        }
        let merged = net
            .as_deref_mut()
            .map(|net| Self::apply_session_inputs(net, recorder, here.cx(), tick));
        if let Some(sync_test) = sync_test.as_mut() {
            sync_test.take(here.world());
        }
        here.enter_coming(recorder);
        let at = tickers.len();
        Self::queue_player_input(at, merged.as_ref(), recorder, sync_test, here, tick);
        let rewound = crate::rewind::rewound_count(here.world());
        Self::tick_layers(
            tickers,
            names,
            merged.as_ref(),
            recorder,
            sync_test,
            here,
            tick,
        );
        here.world().clear_player_input();
        if crate::rewind::rewound_count(here.world()) != rewound {
            here.resync_cell_assets();
        }
        here.stream_cells();
        Self::play_queued(net.as_deref_mut(), final_tick, here, tick);
        here.set_queued_ui();
        Self::rerun_for_sync_test(tickers, sync_test, here, tick);
        if final_tick {
            here.confirm_scene();
        }
        Self::end_tick(recorder, net, here, tick)
    }

    /// Takes the session's inputs for the tick and applies the edits and patches among them, as
    /// the recording keeps them. Tells the session what each did.
    fn apply_session_inputs(
        net: &mut Session,
        recorder: &mut Option<Recorder>,
        cx: &mut Context,
        tick: Tick,
    ) -> Merged {
        let merged = net.inputs(tick.number, cx);
        #[cfg(feature = "dev")]
        {
            cx.session.shared = match net {
                Session::Peer(peer) => peer.shares_world(),
                Session::Server(_) => false,
                Session::Client(_) => true,
            };
        }
        for (ticket, input) in &merged.inputs {
            let done = match input {
                // A client's edit, on either peer. On the host, it passes through a playing copy
                // to the scene as edited, which the host's saves write.
                Outside::Edit(edit) => {
                    #[cfg_attr(
                        not(feature = "dev"),
                        allow(unused_mut, reason = "only development builds pass edits through")
                    )]
                    let mut edit = edit.clone();
                    #[cfg(feature = "dev")]
                    let through = match net {
                        Session::Peer(peer) if peer.hosts() => {
                            let play = ticket.is_some_and(|ticket| peer.keeps_to_copy(ticket));
                            Through::before(cx, &mut edit, play)
                        }
                        _ => None,
                    };
                    let apply = |cx: &mut Context, edit: Edit| {
                        if let Some(recorder) = recorder.as_mut() {
                            recorder.edited(&edit.to_value(), &cx.world);
                        }
                        cx.apply_edit(edit)
                    };
                    let done = scene_files::client_edit(cx, edit, apply);
                    #[cfg(feature = "dev")]
                    if let Some(through) = through {
                        let passed = through.passed(cx, &done);
                        if let (Session::Peer(peer), Some(ticket)) = (&mut *net, ticket) {
                            peer.did_pass(*ticket, passed);
                        }
                    }
                    done
                }
                #[cfg(feature = "dev")]
                Outside::Scene {
                    author,
                    text,
                    wrote,
                } => {
                    let hosts = matches!(net, Session::Peer(peer) if peer.hosts());
                    let holds = scene_files::Holds::here(*wrote, cx.world(), hosts);
                    let mut edit = |cx: &mut Context, edit: Edit| {
                        if let Some(recorder) = recorder.as_mut() {
                            recorder.edited(&edit.to_value(), &cx.world);
                        }
                        cx.apply_edit(edit)
                    };
                    scene_files::apply_save(cx, &mut edit, author, text.clone(), holds)
                }
                // Only a development build's host watches scene files.
                #[cfg(not(feature = "dev"))]
                Outside::Scene { author, text, .. } => Err(Error::new(
                    codes::NET_BAD_COMMAND,
                    format!(
                        "a peer sent {author}'s save, {} bytes, which only development builds \
                         apply",
                        text.len()
                    ),
                )),
            };
            if let Some(ticket) = ticket {
                net.did(*ticket, tick.number, done);
            }
        }
        #[cfg(feature = "dev")]
        for (ticket, table) in merged.patches.iter().cloned() {
            let patched = patched(recorder, table, tick.number);
            net.did(
                ticket,
                tick.number,
                patched.map(|()| Done::Applied(Vec::new())),
            );
        }
        merged
    }

    /// Puts what players did in the world, at queue index `at` past the layers, so every layer's
    /// tick reads it. Recordings and SyncTests keep it like a layer's commands.
    fn queue_player_input(
        at: usize,
        merged: Option<&Merged>,
        recorder: &mut Option<Recorder>,
        sync_test: &mut Option<SyncTest>,
        here: &mut Here,
        tick: Tick,
    ) {
        let mut player_input = here.take_input();
        if let Some(merged) = merged {
            merged.fill(at, PLAYER_INPUT, &mut player_input, here.cx());
        }
        if let Some(recorder) = recorder.as_mut() {
            recorder.queued(at, PLAYER_INPUT, &player_input, here.world());
        }
        if let Some(sync_test) = sync_test.as_mut() {
            sync_test.queued(at, PLAYER_INPUT, &player_input, here.world());
        }
        here.world().take_player_input(&mut player_input);
        here.world().set_now(tick.number);
        here.put_input(player_input);
    }

    /// Ticks each layer, bottom up, after filling its command queue from the session's inputs and
    /// giving the recording and SyncTest the queue.
    fn tick_layers(
        tickers: &mut [Option<Ticks>],
        names: &[&'static str],
        merged: Option<&Merged>,
        recorder: &mut Option<Recorder>,
        sync_test: &mut Option<SyncTest>,
        here: &mut Here,
        tick: Tick,
    ) {
        for (index, ticker) in tickers.iter_mut().enumerate() {
            let Some(ticker) = ticker else { continue };
            if let Some(merged) = merged
                && let Some(queue) = ticker.commands()
            {
                merged.fill(index, names[index], queue, here.cx());
            }
            if let Some(recorder) = recorder.as_mut()
                && let Some(commands) = ticker.commands()
            {
                recorder.queued(index, names[index], commands, here.world());
            }
            if let Some(sync_test) = sync_test.as_mut()
                && let Some(commands) = ticker.commands()
            {
                sync_test.queued(index, names[index], commands, here.world());
            }
            ticker.tick(here.world(), tick);
            here.change_asked_scene();
            here.share_assets();
        }
    }

    /// Plays the sounds and starts the rumbles the tick queued, or keeps them where the tick may
    /// run again.
    fn play_queued(net: Option<&mut Session>, final_tick: bool, here: &mut Here, tick: Tick) {
        match net.and_then(|net| net.played(tick.number)) {
            Some(played) => {
                let cx = here.cx();
                cx.follow_asks_of(tick.number, final_tick);
                cx.play_queued_again(&mut played.sounds);
                cx.rumble_queued_again(&mut played.rumbles);
            }
            None => here.play_queued(),
        }
    }

    /// Reruns the tick for a SyncTest. A failure ends the run and the SyncTest.
    fn rerun_for_sync_test(
        tickers: &mut [Option<Ticks>],
        sync_test: &mut Option<SyncTest>,
        here: &mut Here,
        tick: Tick,
    ) {
        if let Some(again) = sync_test.as_mut()
            && let Err(error) = Self::run_again(tickers, again, here, tick)
        {
            gg_core::log_error!(error, tick = tick.number, "{error:#}");
            here.fail_run();
            *sync_test = None;
        }
    }

    /// Records the tick and the mods it turned off, and tells the session it ran. Returns the mods.
    fn end_tick(
        recorder: &mut Option<Recorder>,
        net: Option<&mut Session>,
        here: &mut Here,
        tick: Tick,
    ) -> Vec<String> {
        // A rollback session's tick isn't recorded, because `--rollback` takes no `--record`.
        // Nor is a client's, because `--connect` takes none.
        let off = here.take_off();
        if let Some(recorder) = recorder {
            for name in &off {
                recorder.deadline(name);
            }
            recorder.ticked(tick, here.world());
        }
        match net {
            Some(Session::Peer(_)) if here.any_off() => {}
            Some(net) => net.ran(tick.number, here.world()),
            None => {}
        }
        off
    }

    /// Takes the world back to where tick `from` started ([`Session::start_of`]), and reruns from
    /// there.
    ///
    /// Tick `from` is a tick run on the other peer's predicted inputs, which held something. For a
    /// client, the start is the server's world after the tick before. It reruns `from` and the
    /// ticks after, up to `next`, like [`run`](Self::run). The world goes on from there.
    ///
    /// It's the very world ([`World::rewind`]), so what's kept of it holds, and the layers are told
    /// nothing. Each layer's queue holds what it queued since the last tick, and is restored after,
    /// except a command that its own type refuses. Its tick would refuse that one too, so it's
    /// dropped here, warning `net.bad_command`. Later frames draw on from where the last started.
    ///
    /// Where a rerun turns a mod off by its deadline, the ticks after it still run, up to `next`,
    /// because the run's ticks go on from there. Then the peer leaves its session
    /// ([`part`](Self::part)).
    fn roll_back(&mut self, cx: &mut Context, from: u64, next: u64) {
        let _zone = gg_core::zone!();
        let Ticking {
            tickers,
            names,
            recorder,
            net,
            sync_test,
            ..
        } = &mut self.ticking;
        let Some(net) = net.as_mut() else { return };
        // Earlier empty predictions settled in this turn. Apply them before the rerun can
        // supersede their music, volume or other requests.
        cx.settle_asks(|tick| tick < from, Some(net.start_of(from)));
        cx.world.rewind(net.start_of(from));
        cx.resync_cell_assets();
        let queued: Vec<(usize, Vec<Value>)> = (tickers.iter_mut().enumerate())
            .filter_map(|(index, ticker)| {
                let queue = ticker.as_mut()?.commands()?;
                Some((index, (0..queue.len()).map(|i| queue.value(i)).collect()))
            })
            .collect();
        let player_input = mem::take(&mut cx.player.queued);
        let mut off = Vec::new();
        for number in from..next {
            if number + 1 == next {
                cx.capture(true);
            }
            let tick = Tick { number };
            off.extend(Self::run(
                tickers,
                names,
                recorder,
                Some(&mut *net),
                sync_test,
                &mut Here::Main(cx),
                tick,
            ));
        }
        for (index, values) in queued {
            let queue = (tickers[index].as_mut())
                .and_then(Ticks::commands)
                .expect("it queued them");
            queue.clear();
            for value in &values {
                if let Err(error) = queue.push(value) {
                    let layer = names[index];
                    warn!(
                        code = codes::NET_BAD_COMMAND.as_str(),
                        layer,
                        refused = error.code().as_str(),
                        "Layer {layer} refuses a command it queued, which is dropped: {error:#}"
                    );
                }
            }
        }
        cx.player.queued = player_input;
        net.rolled_back(from, next);
        self.part(cx, &off);
    }

    /// Runs a replay's tick, like [`tick`](Self::tick) but never waiting.
    ///
    /// The cells the tick brings in are prepared then, unless the tick before prepared them.
    /// `fill` refills each layer's emptied queue. It's given the layer's index, its queue if any,
    /// and the world as its tick finds it. It fills the engine's input first, at the index past the
    /// layers. A SyncTest reruns the tick.
    ///
    /// Fails if `fill` does, or like [`run_again`](Self::run_again), which ends the SyncTest.
    pub(crate) fn replay_tick(
        &mut self,
        cx: &mut Context,
        tick: Tick,
        mut fill: impl FnMut(usize, Option<&mut dyn Commands>, &World) -> Result<()>,
    ) -> Result<()> {
        let _zone = gg_core::zone!();
        let Ticking {
            tickers,
            names,
            sync_test,
            ..
        } = &mut self.ticking;
        // The replay's commands take the place of what the layers pushed.
        receive(tickers);
        cx.drop_untimely_scene();
        cx.confirm_scene();
        // What the tick before prepared ahead, on the replay's own thread.
        cx.prepare_cells();
        if let Some(sync_test) = sync_test.as_mut() {
            sync_test.take(&cx.world);
        }
        cx.enter_coming();
        let mut player_input = mem::take(&mut cx.player.queued);
        let filled = fill(tickers.len(), Some(&mut player_input), &cx.world);
        if filled.is_ok() {
            if let Some(sync_test) = sync_test.as_mut() {
                sync_test.queued(tickers.len(), PLAYER_INPUT, &player_input, &cx.world);
            }
            cx.world.take_player_input(&mut player_input);
            cx.world.set_now(tick.number);
        }
        cx.player.queued = player_input;
        filled?;
        let rewound = crate::rewind::rewound_count(&cx.world);
        for (index, ticker) in tickers.iter_mut().enumerate() {
            fill(index, ticker.as_mut().and_then(Ticks::commands), &cx.world)?;
            let Some(ticker) = ticker else { continue };
            if let Some(sync_test) = sync_test.as_mut()
                && let Some(commands) = ticker.commands()
            {
                sync_test.queued(index, names[index], commands, &cx.world);
            }
            ticker.tick(&mut cx.world, tick);
            cx.change_asked_scene();
            cx.share_assets();
        }
        cx.world.clear_player_input();
        if crate::rewind::rewound_count(&cx.world) != rewound {
            cx.resync_cell_assets();
        }
        cx.stream_cells();
        cx.play_queued();
        cx.rumble_queued();
        cx.set_queued_ui();
        if let Some(again) = sync_test.as_mut()
            && let Err(error) = Self::run_again(tickers, again, &mut Here::Main(cx), tick)
        {
            *sync_test = None;
            return Err(error);
        }
        cx.confirm_scene();
        Ok(())
    }

    /// Reruns `tick` for a SyncTest, from the world copy and commands `sync_test` kept.
    ///
    /// The copy takes the world's place. Each ticker is told ([`Ticker::swapped`]) as the copy goes
    /// in and as the world comes back, and gets back its tick's commands. The copy's queued sounds
    /// aren't played, because they played on the world. Then it checks that the tick left the copy
    /// as it left the world.
    ///
    /// Fails like [`SyncTest::refused`], without running again, and like [`SyncTest::compare`].
    fn run_again(
        tickers: &mut [Option<Ticks>],
        sync_test: &mut SyncTest,
        here: &mut Here,
        tick: Tick,
    ) -> Result<()> {
        let _zone = gg_core::zone!();
        sync_test.refused()?;
        mem::swap(here.world(), sync_test.world_mut());
        for ticker in tickers.iter_mut().flatten() {
            ticker.swapped(here.world());
        }
        here.enter_coming(&mut None);
        // The tick's input goes in the copy again, ahead of the layers' ticks.
        let mut player_input = here.take_input();
        sync_test.give_back(tickers.len(), &mut player_input);
        here.world().take_player_input(&mut player_input);
        here.world().set_now(tick.number);
        here.put_input(player_input);
        for (index, ticker) in tickers.iter_mut().enumerate() {
            let Some(ticker) = ticker else { continue };
            if let Some(queue) = ticker.commands() {
                sync_test.give_back(index, queue);
            }
            ticker.tick(here.world(), tick);
            here.change_asked_scene();
            here.share_assets();
        }
        here.world().clear_player_input();
        here.stream_cells();
        mem::swap(here.world(), sync_test.world_mut());
        for ticker in tickers.iter_mut().flatten() {
            ticker.swapped(here.world());
        }
        sync_test.compare(tick, here.world())
    }

    pub(crate) fn update(&mut self, cx: &mut Context, dt: Duration) {
        let _zone = gg_core::zone!();
        // A layer bound or described actions since they were listed.
        if cx.player.bindings.stale() {
            cx.player.bindings.list(self.actions());
        }
        for layer in &mut self.layers {
            layer.update(cx, dt);
        }
        crate::front_end::update(cx, dt);
    }

    /// Draws UI bottom up, so upper layers draw over lower ones.
    ///
    /// Returns whether any layer draws UI: any layer whose `dev_ui` isn't its own type's default
    /// ([`Layer::dev_ui`]). A layer calling another layer's default counts, whatever it draws.
    #[cfg(feature = "dev")]
    pub(crate) fn dev_ui(&mut self, cx: &mut Context, ui: &mut DevUi<'_>) -> bool {
        let _zone = gg_core::zone!();
        let mut draws = false;
        for (layer, &own) in self.layers.iter_mut().zip(&self.types) {
            layer.dev_ui(cx, ui);
            draws |= ui.take_default_dev_ui() != Some(own);
        }
        draws
    }

    /// Sends down what a stick that stands in for the mouse does in a frame `dt` after the last
    /// ([`Context::set_stick_as_mouse`]).
    pub(crate) fn steer(&mut self, cx: &mut Context, dt: Duration) {
        if let Some(event) = cx.steer(dt) {
            cx.player.pointers.by_stick = true;
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = self.event(cx, &event);
            cx.player.pointers.by_stick = false;
        }
    }

    /// Sends down where the pointer points in the world, if that changed since the last
    /// ([`Event::Pointed`]).
    pub(crate) fn point(&mut self, cx: &mut Context) {
        if let Some(event) = cx.pointed() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = self.event(cx, &event);
        }
    }

    /// Starts a frame `dt` after the last for the UIs, and sends down the ways held on them that
    /// are due again ([`Event::UiRepeat`]).
    ///
    /// `dt` is real time. It's before the frame's ticks, which then read what the repeats changed.
    pub(crate) fn repeat_ui(&mut self, cx: &mut Context, dt: Duration) {
        for way in cx.ui.uis.start_frame(dt).into_iter().flatten() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = self.event(cx, &Event::UiRepeat { way });
        }
    }

    /// Records `event` in the polled input state and the device last used, then hands it down from
    /// the top until a layer handles it (`Break`).
    ///
    /// - Releases, sticks or triggers back at rest, and focus loss go on past a handling layer,
    ///   like releases pass the UI. So no layer is left holding a press. A release without its
    ///   press changes nothing.
    /// - A stick or trigger away from rest goes on past a handling layer as at rest. So the layers
    ///   below don't keep its last value as it rolls without resting.
    /// - A game UI taking the mouse's buttons or wheel ([`GameUi::event`]) handles them for the
    ///   layer that sent them.
    pub(crate) fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        cx.player.input.record(event);
        let scale = cx.scale();
        // A stick in the mouse's place isn't the mouse used.
        if !cx.player.pointers.by_stick {
            cx.player.devices.record(event, scale);
        }
        cx.player.pointers.tilt(event);
        cx.ui.uis.heed_key(event);
        let below = event.let_go();
        let mut handled = ControlFlow::Continue(());
        let mut sent = *event;
        // The menus are above every layer.
        if crate::front_end::event(cx, event).is_break() {
            handled = ControlFlow::Break(());
            match below {
                Some(below) => sent = below,
                None => return handled,
            }
        }
        for layer in self.layers.iter_mut().rev() {
            cx.ui.uis.forget_consumed();
            // A UI a layer sent the event to took it, if the layer let it go on.
            if layer.event(cx, &sent).is_break() || cx.ui.uis.consumed() {
                handled = ControlFlow::Break(());
                match below {
                    Some(below) => sent = below,
                    None => break,
                }
            }
        }
        // A game's own UI may take Escape or Start to close. What none takes is the front end's.
        if handled.is_continue() {
            handled = crate::front_end::left_over(cx, event);
        }
        if handled.is_continue()
            && let Event::OpenScene(scene) = *event
        {
            let (player, scene) = (cx.player().unwrap_or(0), scene.to_owned());
            cx.queue_input(PlayerInput::Scene { player, scene });
        }
        handled
    }
}

/// Fails with `net.scripts_differ` if `scripts` (path, text), a lockstep host's, differ from those
/// `cx`'s joiner runs, in a build without `dev`.
///
/// Such a build joins only a host of its own source and package, and loads its scripts only as it
/// starts. So a fair host's scripts are the joiner's own. Any other text would run as the joiner's
/// game code: with the game's grants, budgets and memory, and none of a mod's limits
/// (ARCHITECTURE.md's Trust). A development build runs its host's scripts, as it takes its host's
/// edits of them.
fn own_scripts(cx: &Context, scripts: &[(String, String)]) -> Result<()> {
    if cfg!(feature = "dev") {
        return Ok(());
    }
    let Some(script) = cx.script.hosts.differs(scripts) else {
        return Ok(());
    };
    let message = format!(
        "the host's scripts differ from this joiner's at {}: a build without `dev` runs only its \
         own scripts, so it leaves the host",
        crate::reflect::shown(&script)
    );
    Err(Error::new(codes::NET_SCRIPTS_DIFFER, message))
}

/// Warns `net.scripts_differ` if `scripts` (path, text), a server's, differ from those `cx`'s
/// client loaded from its files, which it runs instead.
///
/// A build without `dev` joins only a server of its own source and package, so a fair server's
/// scripts are its own. A development client's files may hold others. Its predictions then part
/// from the server's, and the server's states correct them.
fn scripts_differ(cx: &Context, scripts: &[(String, String)]) {
    if let Some(script) = cx.script.hosts.differs(scripts) {
        warn!(
            code = codes::NET_SCRIPTS_DIFFER.as_str(),
            script,
            "The server's scripts differ from this client's files at {script}: the client runs its \
             own, and the server's states correct what it predicts"
        );
    }
}

/// A layer in a development build's stack.
///
/// Each of its methods is called through subsecond's `HotFn` (see [`Layer`]). A vtable call never
/// sees a patch. `HotFn`, with debug assertions, looks each call up in the last patch's jump table.
///
/// Each call goes through the method as a function item, such as `L::tick`. `HotFn` finds a
/// zero-sized function in the table by its own `call_it`. The game's crate makes that `call_it`
/// (`L` is the game's), and so does the patch. `HotFn` treats anything pointer-sized as a function
/// pointer and calls it as one, including a closure holding one.
///
/// A method added to `Layer` needs its call here too, or the trait's default runs instead. The
/// stack names the layer by `L`, like `L`'s default `dev_ui` does. A call allocates nothing.
#[cfg(feature = "dev")]
pub(super) struct Hot<L>(pub(super) L);

#[cfg(feature = "dev")]
impl<L: Layer> Layer for Hot<L> {
    fn load(&mut self, cx: &mut Context) -> Result<()> {
        HotFn::current(L::load).call((&mut self.0, cx))
    }

    fn attach(&mut self, cx: &mut Context) {
        HotFn::current(L::attach).call((&mut self.0, cx));
    }

    fn try_attach(&mut self, cx: &mut Context) -> Result<()> {
        HotFn::current(L::try_attach).call((&mut self.0, cx))
    }

    fn restored(&mut self, cx: &mut Context) {
        HotFn::current(L::restored).call((&mut self.0, cx));
    }

    fn detach(&mut self, cx: &mut Context) {
        HotFn::current(L::detach).call((&mut self.0, cx));
    }

    fn ticks(&mut self) -> Option<Ticks> {
        HotFn::current(L::ticks).call((&mut self.0,))
    }

    fn actions(&self) -> Controls {
        HotFn::current(L::actions).call((&self.0,))
    }

    fn update(&mut self, cx: &mut Context, dt: Duration) {
        HotFn::current(L::update).call((&mut self.0, cx, dt));
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        HotFn::current(L::event).call((&mut self.0, cx, event))
    }

    fn dev_ui(&mut self, cx: &mut Context, ui: &mut DevUi<'_>) {
        HotFn::current(L::dev_ui).call((&mut self.0, cx, ui));
    }
}

/// Applies the patch `table` names after `ticks` ticks ([`patch::apply`](crate::patch::apply)).
///
/// `recorder`, if any, writes the patch once applied. A replay can't apply it, so the replay stops
/// where the code changed rather than diverging silently.
#[cfg(feature = "dev")]
fn patched(recorder: &mut Option<Recorder>, table: subsecond::JumpTable, ticks: u64) -> Result<()> {
    let library = table.lib.clone();
    crate::patch::apply(table, ticks, false)?;
    if let Some(recorder) = recorder {
        recorder.patched(&library);
    }
    Ok(())
}

/// Empties layer `layer`'s `queue`, and queues `commands` on it.
///
/// `commands` are what the queue held for the world as edited's next tick. A command the queue
/// refuses, such as one whose type changed since a snapshot, is dropped, warning
/// `engine.queue_refused`.
#[cfg(feature = "dev")]
fn requeue(queue: &mut dyn Commands, commands: &[Value], layer: &str) {
    queue.receive();
    queue.share(1.0);
    queue.clear();
    for command in commands {
        if let Err(error) = queue.push(command) {
            warn!(
                code = codes::ENGINE_QUEUE_REFUSED.as_str(),
                layer,
                refused = error.code().as_str(),
                "Layer {layer} refuses a command it queued for the world as edited's next tick, \
                 which is dropped: {error:#}"
            );
        }
    }
}

/// Takes in what each layer pushed since the last tick, as a tick starts ([`Commands::receive`]).
fn receive(tickers: &mut [Option<Ticks>]) {
    for ticker in tickers.iter_mut().flatten() {
        ticker.receive();
    }
}

/// Has each layer's queue give a tick `part` of the frame's motion ([`Commands::share`]).
fn share(tickers: &mut [Option<Ticks>], part: f32) {
    for commands in tickers.iter_mut().flatten().filter_map(Ticks::commands) {
        commands.share(part);
    }
}

/// The name of type `L`, without path or generics: `Inspector`.
pub(super) fn short_name<L>() -> &'static str {
    let name = type_name::<L>();
    let name = name.split('<').next().unwrap_or(name);
    name.rsplit("::").next().unwrap_or(name)
}

#[cfg(all(test, feature = "dev"))]
mod rewind_tests {
    use super::*;

    /// `Stack::play` releases the held edited world's rewind ring and clears stale `Rewind`
    /// counters so the playing copy reuses ring slots in place and `Stack::stop` reports empty.
    #[test]
    fn play_releases_edited_worlds_rewind_ring() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        cx.world.spawn((crate::Rewind {
            seconds: 4.0 * Tick::SECONDS,
            ..crate::Rewind::default()
        },));
        cx.world.spawn((crate::Transform::IDENTITY,));
        stack.attach(&mut cx).expect("attached");

        for _ in 0..4 {
            assert!(!crate::rewind::step_rewind(&mut cx.world));
        }
        let slots: Vec<*const World> = crate::rewind::copies(cx.world())
            .map(std::ptr::from_ref)
            .collect();
        assert_eq!(slots.len(), 4);

        // Rewind one tick so both `kept > 0.0` and `rewinding == true` before `Stack::play`.
        let mut hold = vec![PlayerInput::Action {
            player: 0,
            action: "Rewind".into(),
            value: gg_core::math::Vec2::X,
        }];
        cx.world.take_player_input(&mut hold);
        assert!(crate::rewind::step_rewind(&mut cx.world));
        cx.world.clear_player_input();
        let before = cx.world.query::<&crate::Rewind>().next().expect("rewind");
        assert!(before.rewinding);
        assert!(before.kept > 0.0);

        stack.play(&mut cx, 5);
        let edited = cx.dev.edited.as_ref().expect("edited world held");
        assert_eq!(
            crate::rewind::copies(&edited.world).count(),
            0,
            "held edited world must release its rewind ring"
        );
        let edited_rewind = edited
            .world
            .query::<&crate::Rewind>()
            .next()
            .expect("rewind");
        assert_eq!(edited_rewind.kept, 0.0);
        assert!(!edited_rewind.rewinding);
        assert_eq!(crate::rewind::shared(cx.world()), 0);

        // Let go of the rewind action on the playing copy and step forward across all 4 slots.
        let mut let_go = vec![PlayerInput::Action {
            player: 0,
            action: "Rewind".into(),
            value: gg_core::math::Vec2::ZERO,
        }];
        cx.world.take_player_input(&mut let_go);
        cx.world.clear_player_input();
        for _ in 0..4 {
            assert!(!crate::rewind::step_rewind(&mut cx.world));
            assert_eq!(crate::rewind::shared(cx.world()), 0);
        }
        let after: Vec<*const World> = crate::rewind::copies(cx.world())
            .map(std::ptr::from_ref)
            .collect();
        assert_eq!(
            after, slots,
            "playing world must reuse ring slots after `Stack::play`"
        );

        assert_eq!(stack.stop(&mut cx), Some(5));
        assert_eq!(crate::rewind::copies(cx.world()).count(), 0);
        let restored = cx.world.query::<&crate::Rewind>().next().expect("rewind");
        assert_eq!(restored.kept, 0.0);
        assert!(!restored.rewinding);
    }
}
