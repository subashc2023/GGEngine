//! The API's server.
//!
//! The server listens on the loopback at a port the OS picks. The session file in the `sessions`
//! directory beside the executable gives the port and a token.
//!
//! A thread accepts connections. Each connection has a thread that reads its requests, at most
//! [`gg_api::MOST_IN_FLIGHT`] ahead of the answers written. That thread answers `hello`, `ping`,
//! `logs` and `note` itself. Once the connection's client has proved it holds the token (gg-api's
//! Hello), a second thread writes its answers. The other requests go to the main loop.
//!
//! As a frame starts, before its ticks, the main loop answers the requests that came before the
//! frame started. So a `patch` applies between ticks, a `play`, `stop` or `scene` holds from the
//! frame's ticks, and a `viewport` reaches the frame. Some requests are answered later:
//!
//! - `step`: once its ticks have run.
//! - `capture`: once a frame brings its view back and its PNG is written or its pick answered.
//! - `pick`: once the frame that read it brings its answer back.
//! - `snapshot`: once a thread has written the copy of the world the main thread took.
//!
//! A capture of the game's own view rides with a bare frame, drawn without the viewport.
//! Only its capture can pick from it. Ordinary picks wait for a frame that isn't bare.
//! A windowed game still shows bare frames in its window for a frame or two.

mod actions;
mod change;
mod connection;
mod edits;
mod explain;
mod files;
mod observation;
mod observe;
mod parse;
mod trial;
mod view;
mod world;

pub(crate) use trial::Trial;
pub use view::{api_viewpoint, engine_viewpoint};
pub(crate) use world::instanced;

use std::collections::VecDeque;
use std::fs;
use std::mem;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gg_api::view::{Pacer, Writer};
use gg_api::{
    Aimed, Authored, By, CellCounts, Failure, Hash, History, InputEvent, Scene, SceneAction,
    Session, Status, ViewportState, Welcome,
};
use gg_core::log::Events;
use gg_core::{Error, Result};
use gg_renderer::MAX_PICKS;
use tracing::{info, warn};

use super::ViewMode;
use super::json::{self, failure};
use crate::cells::WorldCellsInternal;
use crate::codes;
use crate::ecs::Operation;
use crate::edits::{Done, Edit};
use crate::grant::{Capability, Grant};
use crate::layer::Stack;
use crate::luau::Debugger;
use crate::main_loop::Stepper;
use crate::net::Ticket;
use crate::render_thread::LampsWait;
use crate::restart::Restart;
use crate::scene_files;
use crate::snapshot::Run;
use crate::{Context, patch};
use connection::{Reply, accept};
use edits::{Offer, assets_named, operations, save_prefab, words};
use files::{Fitting, Hearing, Refining, Taken, Writing, write_pngs, write_snapshots};
use observation::Stamp;
use parse::{Call, Hold, WorldToScreenTarget, bad_params};
use view::{Capturing, Filming, Picking, input_event, is_light};
#[cfg(test)]
use world::list;
use world::{EntitiesCache, Listing, Subject, Which, assets, entity, field};

/// When a [`Holding`] wait expires: either once the simulation has run up to `Ticks(until_ran)`
/// ticks ([`Stepper::ran`]), or at wall-clock `Time(at)` while the world is frozen.
#[derive(Clone, Copy)]
enum HoldUntil {
    Ticks(u64),
    Time(Instant),
}

/// An `input` with waits or a hold, or a `press` given ticks, waiting for [`Self::until`].
///
/// Once `until` is reached, it hands its next run's events. Once no run is left, it lets go of
/// what `handed` left down if `lets_go`, and answers: the status, or the press's answer with the
/// ticks run.
struct Holding {
    until: HoldUntil,
    /// Each run still to hand, with the ticks it waits. A hold's run has no events.
    runs: VecDeque<(u64, Vec<InputEvent>)>,
    handed: Vec<InputEvent>,
    lets_go: bool,
    pressed: Option<gg_api::Pressed>,
    grant: Arc<Grant>,
    reply: Reply,
}

impl Holding {
    /// Lets go of what `handed` left down, if it lets go, noting it in `down` (the API's
    /// [`down`](Api::down)).
    fn let_go(&self, cx: &mut Context, stack: &mut Stack, down: &mut Vec<InputEvent>) {
        if self.lets_go {
            let releases = parse::releases(&self.handed);
            hand(cx, stack, &releases, &mut Vec::new(), None).expect("a release aims at nothing");
            parse::hold(down, &releases);
        }
    }
}

/// Hands `events` to egui's next pass and the layers, like their window would.
///
/// Each event is added to `handed`. The layers get what egui doesn't keep
/// ([`Handed::hand`](crate::api::Handed::hand)).
///
/// - An aim is a move of the cursor to where the view shows its entity or point, like
///   `world_to_screen` answers it.
/// - An action is the events of the binding that gives its value ([`actions::events`]), read as
///   the action is handed.
///
/// At a failure, no event after the failing one is handed. Fails:
///
/// - at an aim, with `api.ungranted` when `grant` lacks `view` (or `read` for an entity aim), like
///   `world_to_screen` does, or with `api.unseen` where the view doesn't show its entity's point;
/// - at an action, like `actions::events` does.
fn hand(
    cx: &mut Context,
    stack: &mut Stack,
    events: &[InputEvent],
    handed: &mut Vec<InputEvent>,
    grant: Option<&Grant>,
) -> Result<(), Failure> {
    let origin = cx.view().map_or([0, 0], |view| view.origin);
    for given in events {
        let made;
        let given = match given {
            InputEvent::Aim(aimed) => {
                if let Some(grant) = grant {
                    connection::granted(grant, "input", &[Capability::View])?;
                    if matches!(aimed, Aimed::Entity(_)) {
                        connection::granted(grant, "input", &[Capability::Read(None)])?;
                    }
                }
                let (target, what) = match aimed {
                    Aimed::Entity(name) => (
                        WorldToScreenTarget::Entity(Subject::of(name)),
                        name.as_str(),
                    ),
                    Aimed::Point(point) => (WorldToScreenTarget::Point(*point), "the point"),
                };
                let projected = view::world_to_screen(cx, target)?;
                let at = projected.at.ok_or_else(|| {
                    let message = format!(
                        "the view doesn't show {what} at {:?}: it's outside the view or behind \
                         the camera, as `world_to_screen` says",
                        projected.point
                    );
                    Failure::new(codes::API_UNSEEN, message)
                })?;
                made = vec![InputEvent::Cursor(at)];
                &made[..]
            }
            // A point's events are an aim, which goes through here as any other.
            InputEvent::Action { name, value } => {
                let made = actions::events(cx, stack, name, *value)?;
                hand(cx, stack, &made, handed, grant)?;
                continue;
            }
            given => std::slice::from_ref(given),
        };
        for given in given {
            handed.push(given.clone());
            if matches!(given, InputEvent::Cursor(_)) && cx.raw_input().cursor().is_none() {
                cx.player.devices.comes_in();
            }
            if cx.dev.handed.hand(given, origin) {
                continue;
            }
            let event = input_event(given, origin);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = stack.event(cx, &event.expect("checked as it was read"));
        }
    }
    Ok(())
}

/// The most of the clients' picks a frame asks.
///
/// It is half what a frame reads back. The game's layers get the rest.
const MOST_PICKS: usize = MAX_PICKS / 2;

/// The longest a run that ends after answering a `snapshot` with `quit` waits for the answer to be
/// written to its connection. A client that doesn't read holds it that long.
const ANSWERING: Duration = Duration::from_secs(5);

/// The tool API, from its start until the run ends. Dropping it removes the session file.
pub(crate) struct Api {
    session: PathBuf,
    /// Where captures without a path go, and how their names start.
    captures: PathBuf,
    stem: String,
    /// The requests and disconnects the connections' threads pass on, and how many the main loop
    /// has received.
    incoming: Receiver<Message>,
    received: u64,
    /// A message taken while waiting, handled first at the next turn.
    held: Option<Message>,
    shared: Arc<Shared>,
    /// `step`s waiting for the simulation to have run up to their [`Stepper::ran`] target.
    steps: Vec<(Reply, u64)>,
    /// Held `input`s waiting to let go as the simulation reaches their ticks. Frames run no tick
    /// past the soonest.
    holds: Vec<Holding>,
    /// What the API's `input`s hold down, in the form [`parse::releases`] gives.
    ///
    /// It lists each key, button, stick or trigger that their events pressed or moved and left so,
    /// in the order pressed. A press of a key already down changes nothing. `input` says so,
    /// because a client may take such a press for one that changed something.
    down: Vec<InputEvent>,
    /// `assets` waiting for the asset root's watcher thread to have looked since each came.
    listing: Vec<Listing>,
    /// Dirty-tracked revision and cached JSON for unfiltered `entities` requests.
    entities: EntitiesCache,
    /// `capture`s waiting for a frame handed off of their kind, bare or not, in order of arrival.
    asked: Vec<Capturing>,
    /// `capture`s riding with the frame handed off last, until a frame that rendered brings its
    /// view back.
    ///
    /// All are of that frame's kind. The frame shows the world after `riding_ticks` ticks.
    riding: Vec<Capturing>,
    riding_ticks: u64,
    samples: view::Samples,
    /// Whether `api.capture_waiting` warned of the captures waiting now.
    capture_warned: bool,
    /// `frames` in order of arrival. The first captures, and the rest wait.
    ///
    /// - `film_frame`: the frame being made is the first's, drawn from its viewpoint if it gives
    ///   them.
    /// - `film_viewpoint`: the last frame drew from a film's viewpoint, not the viewport's.
    films: Vec<Filming>,
    film_frame: bool,
    film_viewpoint: bool,
    /// Whether the frame being made is bare, what it shows in place of the view's light, and
    /// whether it reads the light back rather than the view.
    ///
    /// They're decided as the frame started, from the film capturing, else from the oldest
    /// capture waiting. A bare frame is apart, not published.
    bare: bool,
    view_mode: Option<ViewMode>,
    light: bool,
    /// The viewport as clients set it. Each part is `None` where it's the game's own. `seen` is
    /// filled in as the viewport is answered.
    viewport: ViewportState,
    picks: Vec<Picking>,
    /// `images` waiting for a frame handed off, and `images` riding with frames handed off since.
    /// They wait until a frame that rendered brings its images back.
    images_asked: Vec<Reply>,
    images_riding: Vec<Reply>,
    /// The count of captures written without a path. The count numbers their files.
    numbered: u64,
    /// The memory a `view` asked to publish to, or `None` to stop.
    ///
    /// It is kept until the next frame back takes it to the render thread.
    viewing: Option<Option<Writer>>,
    /// Which connection owns the published view, so its disconnect stops publishing.
    viewer: Option<u64>,
    /// The memory published to or asked for. A `view` naming it again changes nothing.
    memory: Option<String>,
    /// Paces frames by the client's taking them, while the view is published.
    pacer: Option<Pacer>,
    /// Whether an unpublished frame has been warned of since the view was asked for.
    view_warned: bool,
    lamps_wait: LampsWait,
    pngs: Sender<Writing>,
    /// Where snapshots without a path go, and how many have gone there. The count numbers their
    /// files.
    snapshots: PathBuf,
    snapshotted: u64,
    /// Successful, nonempty `apply` calls across connections and restarts in place.
    edits: u64,
    patches: u64,
    taken: Sender<Taken>,
    /// Edits and patches offered to a lockstep session, waiting for the tick they apply before.
    offered: Vec<(Reply, Ticket, Offer)>,
    /// The session file as written. It is rewritten as the run's player changes.
    written: Session,
    /// The restart in place asked for, its snapshot written, until the main loop takes it.
    restarting: Option<Restart>,
    /// The `patch` of that restart, answered once it's done.
    restart_reply: Option<Reply>,
}

/// What the main loop shares with the connections' threads.
struct Shared {
    /// The frames that have started, which `ping` answers.
    frames: AtomicU64,
    /// Numbers each connection that proves itself, from 1.
    connections: AtomicU64,
    /// The messages passed on to the main loop, each counted once sent. A frame handles those that
    /// came before it started.
    passed: AtomicU64,
    /// Wakes the main loop as a request comes, so it answers while frames pause.
    waker: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// The log's events that `logs` reads, and a random number that tells this run's cursors from
    /// another run's.
    events: &'static Events,
    run: u64,
    debugger: Arc<Debugger>,
    /// The answers to requests given a key ([`connection::Keyed`]).
    keyed: Arc<Mutex<connection::Keyed>>,
    /// The machine's readings, which `system` answers. `None` for a run that reads none.
    system: Option<Arc<crate::system::Shared>>,
}

/// What a connection's thread sends the main loop.
enum Message {
    Request(Box<Incoming>),
    /// Connection `u64`, which asked to publish the view or for a `capture`'s `paths`, closed.
    Closed(u64),
}

/// A request for the main loop.
///
/// It holds the connection's number, its client, whether that client may `read` `Name`, and where
/// the answer goes. A `pick` answers `Name`.
struct Incoming {
    /// Receives the preparing connection's next `quit`, without serving another frame.
    decision: Option<Receiver<Reply>>,
    connection: u64,
    call: Call,
    client: Arc<str>,
    names: bool,
    grant: Arc<Grant>,
    reply: Reply,
}

impl Api {
    /// Starts serving `app`'s run: listens on the loopback, starts its threads and writes the
    /// session file.
    ///
    /// - `hot`: the run can restart in place ([`gg_api::Session::hot`]). Otherwise `cold` says
    ///   why, if its app names its function ([`gg_api::Session::cold`]).
    /// - `log`: the JSON log, if any.
    /// - `player`: the run's player in a lockstep session, if a peer.
    /// - `project`: the project's manifest, if a project's game.
    /// - `system`: the machine's readings, which `system` answers, if the run reads them.
    ///
    /// The file is readable only by the game's user, from before it holds the token (see
    /// `dirs::write_private`). Only the token keeps another process from `patch` and from the
    /// writes of `capture` and `snapshot`. `patch` loads a library into the game.
    ///
    /// Fails with `api.start` if it can't.
    pub(crate) fn start(
        app: &str,
        (hot, cold): (bool, Option<&str>),
        log: Option<&Path>,
        events: &'static Events,
        player: Option<u8>,
        project: Option<&Path>,
        system: Option<Arc<crate::system::Shared>>,
    ) -> Result<Self> {
        let failed =
            |what: String| move |error| Error::new(codes::API_START, what).with_source(error);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(failed("can't listen on the loopback".to_owned()))?;
        let address = listener
            .local_addr()
            .map_err(failed("can't tell where it listens".to_owned()))?;
        let pid = std::process::id();
        // The token lets a client act on the game, so it comes from the OS's secure source.
        let mut random = [0; 24];
        crate::net::random(&mut random).map_err(failed("can't draw a token".to_owned()))?;
        let token = random[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        // Under 2^53, so JSON readers that treat every number as a double read it whole. MCP
        // clients may use such a reader: JavaScript's.
        let run = u64::from_le_bytes(random[16..].try_into().expect("8 bytes")) & ((1 << 53) - 1);
        let session = Session {
            app: app.to_owned(),
            pid,
            address,
            token,
            log: log.map(Path::to_owned),
            engine: crate::recording::engine(),
            aslr_reference: patch::aslr_reference(),
            player,
            project: project.map(Path::to_owned),
            protocol: Some(gg_api::PROTOCOL),
            hot,
            cold: cold.map(no_restart),
        };
        let welcome = Welcome {
            app: session.app.clone(),
            pid,
            engine: session.engine.clone(),
            log: session.log.clone(),
            keys: true,
            protocol: session.protocol,
        };
        let welcome = serde_json::to_string(&welcome).expect("a welcome serializes");
        let (to_main, incoming) = mpsc::channel();
        let shared = Arc::new(Shared {
            frames: AtomicU64::new(0),
            connections: AtomicU64::new(0),
            passed: AtomicU64::new(0),
            waker: Mutex::new(None),
            events,
            run,
            debugger: Arc::default(),
            keyed: Arc::default(),
            system,
        });
        let (pngs, to_write) = mpsc::channel();
        thread::Builder::new()
            .name("gg-api-png".to_owned())
            .spawn(move || write_pngs(&to_write))
            .map_err(failed(
                "can't start the thread that writes captures".to_owned(),
            ))?;
        let (taken, to_save) = mpsc::channel();
        let named = app.to_owned();
        thread::Builder::new()
            .name("gg-api-snapshot".to_owned())
            .spawn(move || write_snapshots(&to_save, &named))
            .map_err(failed(
                "can't start the thread that writes snapshots".to_owned(),
            ))?;
        let token = session.token.clone();
        let accepting = shared.clone();
        thread::Builder::new()
            .name("gg-api".to_owned())
            .spawn(move || accept(&listener, &token, &welcome, &to_main, &accepting))
            .map_err(failed(
                "can't start the thread that accepts connections".to_owned(),
            ))?;
        let beside = crate::beside_exe("sessions");
        let path = beside.join(Session::file_name(app, pid));
        let text = serde_json::to_string_pretty(&session).expect("a session serializes");
        crate::dirs::write_private(&path, text.as_bytes()).map_err(failed(format!(
            "can't write the session file {}",
            path.display()
        )))?;
        info!(
            address = %address,
            session = %path.display(),
            "Serving the tool API"
        );
        let stem = Session::file_name(app, pid);
        let stem = stem.strip_suffix(".json").unwrap_or(&stem).to_owned();
        Ok(Self {
            session: path,
            captures: crate::beside_exe("captures"),
            stem,
            incoming,
            received: 0,
            held: None,
            shared,
            steps: Vec::new(),
            holds: Vec::new(),
            down: Vec::new(),
            listing: Vec::new(),
            entities: EntitiesCache::default(),
            asked: Vec::new(),
            riding: Vec::new(),
            riding_ticks: 0,
            samples: view::Samples::default(),
            capture_warned: false,
            films: Vec::new(),
            film_frame: false,
            film_viewpoint: false,
            bare: false,
            view_mode: None,
            light: false,
            viewport: ViewportState {
                viewpoint: None,
                outline: None,
                grid: None,
                colliders: None,
                view_mode: None,
                skip: None,
                max_fps: None,
                render_scale: None,
                by: By::default(),
                revision: 0,
                run,
                seen: None,
            },
            picks: Vec::new(),
            images_asked: Vec::new(),
            images_riding: Vec::new(),
            numbered: 0,
            viewing: None,
            viewer: None,
            memory: None,
            pacer: None,
            view_warned: false,
            lamps_wait: LampsWait::default(),
            pngs,
            snapshots: crate::beside_exe("snapshots"),
            snapshotted: 0,
            edits: 0,
            patches: 0,
            taken,
            offered: Vec::new(),
            written: session,
            restarting: None,
            restart_reply: None,
        })
    }

    /// Writes the session file again if `player` differs from the one the file names.
    ///
    /// The player changes as a session the game hosts or joins starts or ends. Rewriting the file
    /// lets tools reach the session's peers like they reach flag-started ones. Warns where it
    /// can't (`api.session`).
    fn follow_player(&mut self, player: Option<u8>) {
        if self.written.player == player {
            return;
        }
        self.written.player = player;
        let text = serde_json::to_string_pretty(&self.written).expect("a session serializes");
        if let Err(error) = crate::dirs::write_private(&self.session, text.as_bytes()) {
            warn!(
                code = codes::API_SESSION.as_str(),
                session = %self.session.display(),
                "Can't write the session file again with the run's player: {error}"
            );
        }
    }

    pub(crate) fn set_waker(&mut self, wake: Box<dyn Fn() + Send>) {
        *self
            .shared
            .waker
            .lock()
            .expect("no thread panics holding it") = Some(wake);
    }

    pub(crate) fn debugger(&self) -> Arc<Debugger> {
        self.shared.debugger.clone()
    }

    /// Answers the requests that had come by the time a frame starts, before its ticks.
    ///
    /// Only those requests are answered, so clients that keep sending can't hold the frame back.
    /// The `step`s whose ticks have run go first, then the rest in order of arrival.
    ///
    /// - `viewport`s set the viewport the frame draws with.
    /// - `capture`s and `pick`s wait for a frame that rendered the view
    ///   ([`frame_back`](Self::frame_back)).
    /// - `snapshot`s wait for their files. They are refused before the first tick of a run playing
    ///   from its start.
    ///
    /// Then it makes the frame of the kind of the oldest capture riding, because that capture's
    /// frame may not render. Else the frame is of the film with frames to capture, else of the
    /// oldest capture asked. A frame of the game's own view is bare. A film's frame draws from the
    /// film's viewpoint, if it gives them ([`Filming::viewpoint`]). The next frame that isn't a
    /// film's gets the viewport back. A bare frame reads only its capture's pick. Other frames
    /// ask at most [`MOST_PICKS`] waiting picks, and the rest wait.
    ///
    /// Returns whether a request asked the run to end.
    pub(crate) fn serve(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &mut Stepper,
    ) -> bool {
        self.shared.frames.fetch_add(1, Ordering::Relaxed);
        self.follow_player(cx.player());
        let quit = self.answer(cx, stack, stepper, false);
        let film = (self.films.first()).filter(|film| film.handed.len() < film.count as usize);
        let kind = match (self.riding.first(), film, self.asked.first()) {
            (Some(capturing), ..) | (None, None, Some(capturing)) => {
                Some((capturing.own, capturing.view_mode.clone(), capturing.light))
            }
            (None, Some(film), _) => Some((false, film.view_mode.clone(), false)),
            (None, None, None) => None,
        };
        (self.bare, self.view_mode, self.light) = kind.unwrap_or_default();
        cx.dev.viewport.bare = self.bare;
        cx.dev.viewport.captured = self.view_mode.clone();
        // So that a capture shows the paths it asked for and no more. One that waits behind captures of
        // another kind asks nothing of theirs.
        let of_kind = (self.riding.iter().chain(&self.asked)).filter(|capturing| {
            capturing.own == self.bare
                && capturing.view_mode == self.view_mode
                && capturing.light == self.light
        });
        cx.dev.viewport.paths = of_kind.filter_map(|capturing| capturing.paths).min();
        let filming = film.filter(|film| {
            !self.bare
                && !self.light
                && self.view_mode == film.view_mode
                && (film.viewpoints.is_empty() || !self.riding.iter().any(|c| c.probe.is_some()))
        });
        let filmed = filming.and_then(Filming::viewpoint);
        if let Some(viewpoint) = filmed {
            cx.dev.viewport.viewpoint = Some(viewpoint);
        } else if self.film_viewpoint {
            cx.dev.viewport.viewpoint = self.viewport.viewpoint.as_ref().map(engine_viewpoint);
        }
        self.film_frame = filming.is_some();
        self.film_viewpoint = filmed.is_some();
        if self.bare {
            return quit;
        }
        let origin = cx.view().map_or([0, 0], |view| view.origin).map(f64::from);
        let unasked = (self.picks.iter_mut()).filter(|picking| picking.ticket.is_none());
        for Picking { at, ticket, .. } in unasked.take(MOST_PICKS) {
            *ticket = cx.pick([origin[0] + at[0], origin[1] + at[1]]);
            if ticket.is_none() {
                break;
            }
        }
        quit
    }

    /// Whether a frame has started since the run did.
    pub(crate) fn framed(&self) -> bool {
        self.shared.frames.load(Ordering::Relaxed) > 0
    }

    /// Counts the run's first frame as it starts, before any layer's update or UI, and answers
    /// nothing.
    ///
    /// A read then would show the run before the layers' update and UI. A restored world's HUD
    /// would show its file's texts, and `status` would show no view. Requests wait for the next
    /// frame's [`serve`](Self::serve).
    pub(crate) fn serve_first(&mut self, cx: &Context) {
        self.shared.frames.fetch_add(1, Ordering::Relaxed);
        self.follow_player(cx.player());
    }

    /// Like [`serve`](Self::serve), but between frames while a minimized window pauses them.
    ///
    /// It counts no frame. `capture`, `frames`, `pick`, `images`, `step` and a held `input` need
    /// frames, so they fail with `api.paused`.
    pub(crate) fn serve_paused(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &mut Stepper,
    ) -> bool {
        // A session's frames go on unseen, and it can start or end in them.
        self.follow_player(cx.player());
        self.answer(cx, stack, stepper, true)
    }

    /// Answers each `assets` waiting for a look from `cx`'s database as it is, as frames pause.
    pub(crate) fn frames_paused(&mut self, cx: &Context) {
        for listing in self.listing.drain(..) {
            let Listing {
                reply,
                kind,
                skip,
                take,
                ..
            } = listing;
            reply.send(assets(cx, kind, skip, take));
        }
    }

    fn answer(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &mut Stepper,
        paused: bool,
    ) -> bool {
        self.restart_due(cx, stack, stepper);
        self.finish_trial(cx, stack, stepper, paused.then_some("frames paused"));
        // A restart in place due answers the holds instead, with `api.restarted`
        // ([`take_restart`](Self::take_restart)). What the holds would hand would go to a world
        // the restart tears down.
        let restarting = self.restarting.is_some();
        let ran = self
            .steps
            .extract_if(.., |&mut (_, until)| until <= stepper.ran());
        for (reply, _) in ran.collect::<Vec<_>>() {
            reply.result(&self.status(cx, stack, stepper, false));
        }
        let now = Instant::now();
        self.freeze_holds(cx, stepper, now);
        let due = self.holds.extract_if(.., |holding| {
            !restarting
                && match holding.until {
                    HoldUntil::Ticks(until) => until <= stepper.ran(),
                    HoldUntil::Time(at) => now >= at,
                }
        });
        for mut holding in due.collect::<Vec<_>>() {
            let (_, run) = holding.runs.pop_front().expect("a holding waits for a run");
            let before = holding.handed.len();
            let handed = hand(cx, stack, &run, &mut holding.handed, Some(&holding.grant));
            parse::hold(&mut self.down, &holding.handed[before..]);
            if let Err(failure) = handed {
                holding.let_go(cx, stack, &mut self.down);
                holding.reply.send(Err(failure));
                continue;
            }
            if let Some(&(ticks, _)) = holding.runs.front() {
                self.hold_for(cx, stepper, holding, ticks);
                continue;
            }
            holding.let_go(cx, stack, &mut self.down);
            match holding.pressed {
                Some(pressed) => holding.reply.result(&gg_api::Pressed {
                    ticks: stepper.ticks,
                    ..pressed
                }),
                None => holding
                    .reply
                    .result(&self.status(cx, stack, stepper, false)),
            }
        }
        let answered = cx.assets_answered();
        let looked = self
            .listing
            .extract_if(.., |listing| listing.look <= answered);
        for listing in looked {
            let Listing {
                reply,
                kind,
                skip,
                take,
                ..
            } = listing;
            reply.send(assets(cx, kind, skip, take));
        }
        let applied = self
            .offered
            .extract_if(.., |(_, ticket, _)| stack.offered_is_done(*ticket));
        for (reply, ticket, offer) in applied.collect::<Vec<_>>() {
            if let Some((ticks, done)) = stack.offered(ticket) {
                let offer = offer.passed(kept(cx, stack));
                self.answer_done(reply, offer, ticks, done);
            }
        }
        let mut quit = false;
        let came = self.shared.passed.load(Ordering::Acquire);
        // Requests after a restart in place wait for the restarted run, whether or not a request
        // waits for the restart's answer.
        while self.restart_reply.is_none()
            && self.restarting.is_none()
            && let Some(message) = self.next(came)
        {
            let Incoming {
                decision,
                connection,
                call,
                client,
                names,
                grant,
                reply,
            } = match message {
                Message::Request(incoming) => *incoming,
                Message::Closed(closed) => {
                    self.viewer_closed(closed);
                    self.capturer_closed(closed);
                    continue;
                }
            };
            if stack.trial().is_some() && trial::interrupts(&call) {
                self.finish_trial(
                    cx,
                    stack,
                    stepper,
                    Some("another command interrupted sampling"),
                );
            }
            match call {
                // Nothing past a quit or a snapshot that quits applies. What a quit leaves would go
                // with the run, and a restarted run continues from a snapshot that quits.
                _ if quit => {
                    let message = "the game is quitting, as a request before this one asked, and \
                                   took nothing of it; a run `gg run` starts again takes requests \
                                   once it serves";
                    reply.send(Err(Failure::new(codes::API_QUITTING, message)));
                }
                Call::Step(_)
                | Call::Observe { .. }
                | Call::Input(_, Some(_))
                | Call::Press { ticks: Some(_), .. }
                | Call::Capture { .. }
                | Call::Frames { .. }
                | Call::Pick(..)
                | Call::Images
                    if paused =>
                {
                    let message = "frames have paused while the window is minimized, and steps, \
                                   holds, captures, picks and images run in frames; restore the \
                                   window first";
                    reply.send(Err(Failure::new(codes::API_PAUSED, message)));
                }
                Call::Status
                | Call::Pause
                | Call::Resume
                | Call::Play
                | Call::Stop
                | Call::Scene(_)
                | Call::Step(_)
                | Call::Observe { .. }
                | Call::Input(_, Some(_))
                | Call::Press { .. }
                | Call::Quit => quit = self.answer_control(cx, stack, stepper, call, grant, reply),
                Call::Capture { .. }
                | Call::Frames { .. }
                | Call::View(_)
                | Call::Input(_, None)
                | Call::Actions
                | Call::Viewport(_)
                | Call::Overlays(_)
                | Call::Pick(..)
                | Call::Cast(..)
                | Call::WorldToScreen(_)
                | Call::Images => {
                    self.answer_view(
                        cx,
                        stack,
                        stepper,
                        call,
                        (connection, &client, names, &grant),
                        reply,
                    );
                }
                Call::Entities { .. }
                | Call::Entity(..)
                | Call::Get { .. }
                | Call::Explain { .. }
                | Call::Types(_)
                | Call::Hash
                | Call::Assets { .. }
                | Call::Ui
                | Call::Spectrogram { .. }
                | Call::FitSound { .. }
                | Call::RefineSound { .. }
                | Call::Cells
                | Call::Edits(..) => self.answer_read(
                    cx,
                    stack,
                    stepper,
                    call,
                    (paused, grant.has(&Capability::View)),
                    reply,
                ),
                Call::Snapshot { .. } => {
                    quit = self.answer_snapshot(cx, stack, stepper, call, reply, decision);
                }
                Call::Patch(..) | Call::Apply(..) | Call::SavePrefab { .. } | Call::Undo { .. } => {
                    self.answer_edit(cx, stack, stepper, call, &client, reply);
                    self.finish_trial(cx, stack, stepper, None);
                }
            }
        }
        self.freeze_holds(cx, stepper, Instant::now());
        let barrier = self
            .holds
            .iter()
            .filter_map(|holding| match holding.until {
                HoldUntil::Ticks(until_ran) => Some(until_ran),
                HoldUntil::Time(_) => None,
            })
            .min();
        stepper.stop_before(barrier);
        quit
    }

    /// Answers `call`, a control of the run. Returns whether it asked the run to end.
    fn answer_control(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &mut Stepper,
        call: Call,
        grant: Arc<Grant>,
        reply: Reply,
    ) -> bool {
        let mut quit = false;
        match call {
            Call::Step(_)
            | Call::Observe { .. }
            | Call::Input(_, Some(_))
            | Call::Press { ticks: Some(_), .. }
                if stepper.stopped() =>
            {
                let message = "the game is stopped, and runs no ticks until `play`";
                reply.send(Err(Failure::new(codes::API_STOPPED, message)));
            }
            Call::Status => {
                let mut status = self.status(cx, stack, stepper, grant.has(&Capability::View));
                if grant.has(&Capability::Read(None)) {
                    status.peers = stack.peer_comparison();
                }
                status.frame_times = cx.frame.perf.last_second();
                reply.result(&status);
            }
            Call::Pause => {
                stepper.pause();
                reply.result(&self.status(cx, stack, stepper, false));
            }
            Call::Resume => {
                stepper.resume();
                let status = self.status(cx, stack, stepper, false);
                for (waiting, _) in self.steps.drain(..) {
                    waiting.result(&status);
                }
                reply.result(&status);
            }
            Call::Play => {
                if stepper.stopped() {
                    stack.play(cx, stepper.ticks);
                    stepper.play();
                }
                reply.result(&self.status(cx, stack, stepper, false));
            }
            Call::Stop => match stack.refuses_stop() {
                Some(why) => {
                    let message = format!("the game can't stop: {why}");
                    reply.send(Err(Failure::new(codes::API_NO_STOP, message)));
                }
                None => {
                    if !stepper.stopped() {
                        self.stop(cx, stack, stepper);
                    }
                    reply.result(&self.status(cx, stack, stepper, false));
                }
            },
            Call::Scene(scene) => match self.scene(cx, stack, stepper, scene) {
                Ok(()) => reply.result(&self.status(cx, stack, stepper, false)),
                Err(error) => reply.send(Err(failure(&error))),
            },
            Call::Step(ticks) => {
                stepper.step_by(ticks);
                let until = stepper.ran().saturating_add(stepper.steps());
                self.steps.push((reply, until));
            }
            Call::Observe {
                events,
                ticks,
                observe,
            } => match self.start_trial(cx, stack, stepper, events, observe) {
                Err(error) => reply.send(Err(error)),
                Ok(trial) => {
                    *stack.trial() = Some(Box::new(trial(reply)));
                    stepper.step_by(ticks);
                }
            },
            Call::Input(events, Some(Hold { runs, lets_go })) => {
                // A misnamed or ungranted action hands nothing, even though its bindings are read
                // again as handed.
                let after = runs.iter().flat_map(|(_, run)| run);
                let checked = actions::check(cx, stack, events.iter().chain(after), &grant);
                if let Err(failure) = checked {
                    reply.send(Err(failure));
                    return quit;
                }
                let mut holding = Holding {
                    until: HoldUntil::Ticks(0),
                    runs: runs.into(),
                    handed: Vec::new(),
                    lets_go,
                    pressed: None,
                    grant,
                    reply,
                };
                self.down.retain(|release| still_down(cx, release));
                let handed = hand(
                    cx,
                    stack,
                    &events,
                    &mut holding.handed,
                    Some(&holding.grant),
                );
                parse::hold(&mut self.down, &holding.handed);
                match handed {
                    Ok(()) => {
                        let ticks = holding.runs.front().expect("a hold has runs").0;
                        self.hold_for(cx, stepper, holding, ticks);
                    }
                    Err(failure) => {
                        holding.let_go(cx, stack, &mut self.down);
                        holding.reply.send(Err(failure));
                    }
                }
            }
            Call::Press { node, ui, ticks } => match cx.ui_aim(ui.as_deref(), &node) {
                Ok((ui, at)) => {
                    let click = [
                        InputEvent::Cursor(at),
                        InputEvent::Button {
                            button: gg_api::Button::Left,
                            pressed: true,
                        },
                        InputEvent::Button {
                            button: gg_api::Button::Left,
                            pressed: false,
                        },
                    ];
                    let mut hand = |cx: &mut Context, events: &[InputEvent]| {
                        cx.ui_heard(|cx| {
                            hand(cx, stack, events, &mut Vec::new(), None)
                                .expect("it aims at nothing");
                        })
                    };
                    let mut events = hand(cx, &click);
                    // A stepper's middle may be its label's, where a click only gives it the focus.
                    let steps = |event: &gg_api::UiEvent| {
                        matches!(
                            event.kind,
                            gg_api::UiEventKind::Changed | gg_api::UiEventKind::Stepped
                        )
                    };
                    if !events.iter().any(steps) && cx.ui_steps(&ui, &node) {
                        let enter = [true, false].map(|pressed| InputEvent::Key {
                            key: "Enter".to_owned(),
                            pressed,
                            repeat: false,
                        });
                        events.extend(hand(cx, &enter));
                    }
                    let pressed = gg_api::Pressed {
                        ui,
                        node,
                        at,
                        events,
                        ticks: stepper.ticks,
                    };
                    match ticks {
                        Some(ticks) => {
                            let holding = Holding {
                                until: HoldUntil::Ticks(0),
                                runs: VecDeque::from([(ticks, Vec::new())]),
                                handed: Vec::new(),
                                lets_go: false,
                                pressed: Some(pressed),
                                grant,
                                reply,
                            };
                            self.hold_for(cx, stepper, holding, ticks);
                        }
                        None => reply.result(&pressed),
                    }
                }
                Err(error) => reply.send(Err(failure(&error))),
            },
            Call::Quit => {
                reply.send(Ok("{}".to_owned()));
                quit = true;
            }
            _ => unreachable!("`answer` passes the run's controls alone"),
        }
        quit
    }

    /// Has `holding` wait `ticks` for its next run, stepping them while paused unless the world is
    /// frozen, in which case it waits the equivalent wall-clock time instead.
    fn hold_for(&mut self, cx: &Context, stepper: &mut Stepper, mut holding: Holding, ticks: u64) {
        if world_frozen(cx, stepper) {
            holding.until = HoldUntil::Time(Instant::now() + hold_duration(ticks));
        } else {
            if stepper.paused() {
                // Overlapping holds count the same ticks. Only add the part still missing.
                stepper.step_by(ticks.saturating_sub(stepper.steps()));
            }
            holding.until = HoldUntil::Ticks(stepper.ran().saturating_add(ticks));
        }
        self.holds.push(holding);
    }

    /// Converts pending tick-counted holds to wall-clock holds if the world freezes mid-hold.
    fn freeze_holds(&mut self, cx: &Context, stepper: &Stepper, now: Instant) {
        if !world_frozen(cx, stepper) {
            return;
        }
        let ran = stepper.ran();
        for holding in &mut self.holds {
            if let HoldUntil::Ticks(until) = holding.until
                && until > ran
            {
                holding.until = HoldUntil::Time(now + hold_duration(until - ran));
            }
        }
    }

    /// Stops publishing the view when the connection that owns it disconnects.
    fn viewer_closed(&mut self, closed: u64) {
        if self.viewer == Some(closed) {
            info!("No longer publishing the view");
            self.pacer = None;
            self.viewing = Some(None);
            self.viewer = None;
            self.memory = None;
            self.view_warned = false;
        }
    }

    /// Fails the captures that the connection `closed` waited for with `paths`, because they could
    /// go on for minutes, holding up every capture of another kind for nobody.
    ///
    /// Whoever asks again with such a capture's key gets that failure. The other captures end soon
    /// by themselves, and their answers are kept by their keys.
    fn capturer_closed(&mut self, closed: u64) {
        let left = |of: &mut Capturing| of.connection == closed && of.paths.is_some();
        let asked = self.asked.extract_if(.., left);
        for capturing in asked.chain(self.riding.extract_if(.., left)) {
            let paths = capturing.paths.expect("only those given `paths` are left");
            let message = format!(
                "the connection that asked for {paths} paths a pixel closed after {} of them, which \
                 ended the capture: capture again, waiting longer (`gg`'s `--timeout`)",
                capturing.most_taken
            );
            let failure = Failure::new(codes::API_PATH_TRACED, message);
            capturing.reply.send(Err(failure));
        }
    }

    /// A pick answers names if `names`.
    fn answer_view(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &Stepper,
        call: Call,
        (connection, client, names, grant): (u64, &str, bool, &Grant),
        reply: Reply,
    ) {
        match call {
            Call::Capture {
                path,
                at,
                probe,
                own,
                view_mode,
                rect,
                most_side,
                paths,
                bounces,
            } => self.asked.push(Capturing {
                connection,
                reply,
                probe: probe.map(|probe| (probe, names)),
                light: path.as_deref().is_some_and(is_light),
                path,
                at,
                own,
                view_mode: match bounces {
                    Some(bounces) => Some(ViewMode::PathTraced {
                        samples: None,
                        bounces,
                    }),
                    None => view_mode.as_ref().map(ViewMode::of),
                },
                rect,
                most_side,
                paths,
                since: Instant::now(),
                most_taken: 0,
            }),
            Call::Frames {
                dir,
                count,
                viewpoints,
                rect,
                view_mode,
            } => {
                // A view of no area, or none, fails when the frames come back.
                let size = (rect.map(|[_, _, width, height]| [width, height]))
                    .or(cx.view().map(|view| view.size));
                let held = size.map_or(0, |[width, height]| {
                    u64::from(count) * u64::from(width) * u64::from(height) * 4
                });
                if held > gg_api::MOST_FRAMES_BYTES {
                    let [width, height] = size.unwrap_or_default();
                    let what = format!(
                        "holds at most {} bytes of pixels, and {count} frames of \
                         {width}x{height} would hold {held}: ask for fewer frames, or a \
                         smaller `rect`",
                        gg_api::MOST_FRAMES_BYTES
                    );
                    reply.send(Err(bad_params("frames", what)));
                } else {
                    self.films.push(Filming {
                        reply,
                        dir,
                        count,
                        viewpoints: viewpoints.iter().map(engine_viewpoint).collect(),
                        rect,
                        view_mode: view_mode.as_ref().map(ViewMode::of),
                        since: Instant::now(),
                        started: false,
                        handed: Vec::new(),
                        back: Vec::new(),
                    });
                }
            }
            // A second writer of the memory would write the slot the first holds.
            Call::View(memory) if memory.is_some() && memory == self.memory => {
                self.viewer = Some(connection);
                reply.send(Ok("{}".to_owned()));
            }
            Call::View(memory) => match memory.as_deref().map(Writer::open).transpose() {
                Ok(writer) => {
                    match &memory {
                        Some(memory) => info!(memory, "Publishing the view"),
                        None => info!("No longer publishing the view"),
                    }
                    self.pacer = writer.as_ref().map(Writer::pacer);
                    self.viewing = Some(writer);
                    self.viewer = memory.as_ref().map(|_| connection);
                    self.memory = memory;
                    self.view_warned = false;
                    reply.send(Ok("{}".to_owned()));
                }
                Err(error) => {
                    let name = memory.unwrap_or_default();
                    let message = format!("can't open the view's memory {name:?}: {error}");
                    reply.send(Err(Failure::new(codes::API_VIEW, message)));
                }
            },
            Call::Input(mut events, None) => {
                // Drop viewport presses the editor sent in flight while another client stopped the
                // game, keeping focus loss and releases so held controls don't stay stuck down
                // across Stop -> Play. Other clients keep driving stopped games.
                if stepper.stopped() && client == "editor" {
                    events.retain(is_release_or_unfocus);
                    if events.is_empty() {
                        reply.result(&gg_api::Handed {
                            held: self.held(cx),
                            already_down: Vec::new(),
                        });
                        return;
                    }
                }
                if let Err(failure) = actions::check(cx, stack, &events, grant) {
                    reply.send(Err(failure));
                    return;
                }
                let mut handed = Vec::new();
                self.down.retain(|release| still_down(cx, release));
                let given = hand(cx, stack, &events, &mut handed, Some(grant));
                let already = parse::hold(&mut self.down, &handed);
                match given {
                    Ok(()) => reply.result(&gg_api::Handed {
                        held: self.held(cx),
                        already_down: already.iter().map(parse::held_name).collect(),
                    }),
                    Err(failure) => reply.send(Err(failure)),
                }
            }
            Call::Actions => reply.result(&actions::list(cx, stack)),
            Call::Overlays(asked) => {
                cx.dev.overlays.apply(&asked);
                reply.result(&cx.dev.overlays.report());
            }
            Call::Viewport(given) => {
                self.set_viewport(cx, given, client);
                let seen = cx.dev.viewport.seen.as_ref().map(api_viewpoint);
                // The game's own camera may use non-finite numbers, which JSON can't carry.
                self.viewport.seen = seen.filter(gg_api::Viewpoint::is_finite);
                reply.result(&self.viewport);
            }
            Call::Pick(at, within) => {
                let within = within.map(|within| within.resolve(cx.world()));
                match within.transpose() {
                    Ok(within) => self.picks.push(Picking {
                        sample: None,
                        at,
                        within,
                        ticket: None,
                        named: names,
                        reply,
                    }),
                    Err(error) => reply.send(Err(failure(&error))),
                }
            }
            Call::Cast(along, exclude) => match view::cast(cx, along, exclude, names) {
                Ok(hit) => reply.result(&hit),
                Err(error) => reply.send(Err(error)),
            },
            Call::WorldToScreen(target) => match view::world_to_screen(cx, target) {
                Ok(projected) => reply.result(&projected),
                Err(error) => reply.send(Err(error)),
            },
            Call::Images => self.images_asked.push(reply),
            _ => unreachable!("`answer` passes the view's calls alone"),
        }
    }

    fn answer_read(
        &mut self,
        cx: &mut Context,
        stack: &Stack,
        stepper: &Stepper,
        call: Call,
        (paused, view): (bool, bool),
        reply: Reply,
    ) {
        let world = cx.world();
        match call {
            Call::Entities {
                with,
                skip,
                take,
                fields,
                from,
                name,
                since,
                children,
            } => {
                let which = Which {
                    with: with.as_deref(),
                    from: &from,
                    name: name.as_deref(),
                };
                reply.send(
                    self.entities
                        .list(world, &which, skip, take, &fields, since, children),
                );
            }
            Call::Entity(id, children) => reply.send(match id.resolve(world) {
                Ok(id) => entity(
                    world,
                    cx.meshes(),
                    id,
                    children,
                    Some(&self.observation(cx, stack, stepper, view)),
                ),
                Err(error) => Err(failure(&error)),
            }),
            Call::Get {
                id,
                component,
                path,
                context,
            } => reply.send(match id.resolve(world) {
                Ok(id) if context => field(world, id, &component, &path).map(|value| {
                    let observation = self.observation(cx, stack, stepper, view);
                    let context =
                        serde_json::to_string(&observation).expect("an observation serializes");
                    format!(r#"{{"id":"{id}","value":{value},"observation":{context}}}"#)
                }),
                Ok(id) => field(world, id, &component, &path),
                Err(error) => Err(failure(&error)),
            }),
            Call::Explain {
                id,
                component,
                path,
            } => {
                // Read even before the first edit of a scene the copy changed to.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "without one, `authored` is left out"
                )]
                let _ = cx.keeper();
                match explain::field(cx, stepper.ticks, &id, component, path) {
                    Ok(mut answer) => {
                        answer.observation = Some(self.observation(cx, stack, stepper, view));
                        reply.result(&answer);
                    }
                    Err(error) => reply.send(Err(error)),
                }
            }
            Call::Types(asked) => match json::describe(world, &asked) {
                Ok(types) => reply.result(&types),
                Err(error) => reply.send(Err(failure(&error))),
            },
            Call::Hash => {
                let hash = world.hash();
                reply.result(&Hash {
                    content: format!("{:016x}", hash.content),
                    layout: format!("{:016x}", hash.layout),
                });
            }
            Call::Assets { kind, skip, take } => {
                // While frames pause, the database as the thread last sent it answers, because a
                // look the thread takes would wait for the next request. A run with no thread
                // watching the root scans here.
                let look = if paused { None } else { cx.ask_assets() };
                match look {
                    Some(look) => self.listing.push(Listing {
                        reply,
                        look,
                        kind,
                        skip,
                        take,
                    }),
                    None => {
                        if !cx.watches_assets() {
                            cx.scan_assets(stack.watches_files());
                        }
                        reply.send(assets(cx, kind, skip, take));
                    }
                }
            }
            Call::Ui => reply.result(&cx.ui_list()),
            Call::Spectrogram {
                sound,
                against,
                seconds,
                hz,
                path,
                size,
            } => {
                let (root, sound) = match resolve_asset(cx, &sound, false) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        reply.send(Err(failure(&error)));
                        return;
                    }
                };
                let against = match against
                    .as_deref()
                    .map(|against| resolve_asset(cx, against, false).map(|(_, path)| path))
                    .transpose()
                {
                    Ok(against) => against,
                    Err(error) => {
                        reply.send(Err(failure(&error)));
                        return;
                    }
                };
                let named = path.is_none();
                let path = path.unwrap_or_else(|| {
                    self.numbered += 1;
                    let name = format!("{}-{}.png", self.stem, self.numbered);
                    self.captures.join(name)
                });
                let hearing = Hearing {
                    root,
                    sound,
                    against,
                    seconds,
                    hz,
                    files: cx.project.files.clone(),
                    path,
                    size,
                    named,
                    reply,
                };
                // The thread runs until the API drops.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the writing thread runs until the API drops"
                )]
                let _ = self.pngs.send(Writing::Spectrogram(hearing));
            }
            Call::FitSound {
                sound,
                path,
                tones,
                bands,
            } => {
                let source = sound.display().to_string();
                let (root, sound) = match resolve_asset(cx, &sound, false) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        reply.send(Err(failure(&error)));
                        return;
                    }
                };
                let (_, path) = match resolve_asset(cx, &path, true) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        reply.send(Err(failure(&error)));
                        return;
                    }
                };
                let fitting = Fitting {
                    root,
                    source,
                    sound,
                    path,
                    tones,
                    bands,
                    files: cx.project.files.clone(),
                    reply,
                };
                // The thread runs until the API drops.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the writing thread runs until the API drops"
                )]
                let _ = self.pngs.send(Writing::Fit(fitting));
            }
            Call::RefineSound {
                sound,
                against,
                path,
                tries,
            } => {
                let (root, sound) = match resolve_asset(cx, &sound, false) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        reply.send(Err(failure(&error)));
                        return;
                    }
                };
                let (_, against) = match resolve_asset(cx, &against, false) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        reply.send(Err(failure(&error)));
                        return;
                    }
                };
                let (_, path) = match resolve_asset(cx, &path, true) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        reply.send(Err(failure(&error)));
                        return;
                    }
                };
                let refining = Refining {
                    root,
                    sound,
                    against,
                    path,
                    tries,
                    files: cx.project.files.clone(),
                    reply,
                };
                // The thread runs until the API drops.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the writing thread runs until the API drops"
                )]
                let _ = self.pngs.send(Writing::Refine(refining));
            }
            Call::Cells => reply.result(&cx.cells_read(stepper.stopped(), stepper.ticks)),
            Call::Edits(author, last) => {
                let logs = cx.scene.authors.logs(world);
                let logs = logs.filter(|(name, _)| author.as_deref().is_none_or(|a| a == *name));
                // `undo` steps the last of `done` first, and `redo` the last of `undone`.
                let tail = |len: usize| len.saturating_sub(last.unwrap_or(len));
                let authors = logs.map(|(name, log)| {
                    let (done_more, undone_more) =
                        (tail(log.edits().len()), tail(log.undone().len()));
                    Authored {
                        author: name.to_owned(),
                        done: log.edits().skip(done_more).map(words).collect(),
                        undone: log.undone().skip(undone_more).map(words).collect(),
                        done_more,
                        undone_more,
                    }
                });
                reply.result(&History {
                    authors: authors.collect(),
                });
            }
            _ => unreachable!("`answer` passes the reads alone"),
        }
    }

    /// Answers `call`, a `snapshot`. Returns whether the run ends, which it does once a snapshot
    /// that quits is written.
    fn answer_snapshot(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &Stepper,
        call: Call,
        reply: Reply,
        decision: Option<Receiver<Reply>>,
    ) -> bool {
        let Call::Snapshot {
            path, quit: quits, ..
        } = call
        else {
            unreachable!("`answer` passes a `snapshot` alone");
        };
        if let Some(failure) = unticked(cx, stepper) {
            reply.send(Err(failure));
            return false;
        }
        let named = path.is_none();
        let path = path.unwrap_or_else(|| {
            self.snapshotted += 1;
            let name = format!("{}-{}.snapshot", self.stem, self.snapshotted);
            self.snapshots.join(name)
        });
        let mut reply = reply;
        let landing = quits.then(|| reply.landing());
        let mut taken = taken(cx, stack, stepper, path, named, Some(reply), self.edits);
        if !quits && decision.is_none() {
            // The thread runs until the API drops.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the writing thread runs until the API drops"
            )]
            let _ = self.taken.send(taken);
            return false;
        }
        // The snapshot is written before the run ends, because the run's end ends the thread too.
        // The main thread waits, and the snapshots asked earlier are written first. A failed
        // snapshot leaves the run going, like an untaken one does.
        // The editor may have gone while another client was editing. A separate status request
        // would miss an edit between it and the snapshot that ends the game.
        // Where ticks run in the open scene itself, as in a networked game, only what
        // `unsaved_edits` says counts: authors' edits, and files that no longer load. Elsewhere,
        // whatever a save would write does.
        let ticked = cx.dev.edited.is_none() && !stepper.stopped();
        let unsaved = !ticked && scene_files::unsaved(cx, stepper.ticks);
        taken.unsaved = Some(unsaved || taken.unsaved_edits);
        if self.write_now(taken).is_some() {
            return false;
        }
        // The supervisor gives the peers 60 seconds together. Wait a little longer for its
        // decision. Closing the preparing connection aborts without applying a quit.
        let landing = if let Some(decision) = decision {
            let Ok(mut commit) = decision.recv_timeout(Duration::from_secs(75)) else {
                return false;
            };
            let landing = commit.landing();
            commit.send(Ok("{}".to_owned()));
            Some(landing)
        } else {
            landing
        };
        // The answer goes out before the run ends the thread that writes it. Otherwise a client
        // would treat the snapshot as a failure.
        if let Some(landing) = landing {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a late landing only means the answer may not be out before quitting"
            )]
            let _ = landing.recv_timeout(ANSWERING);
        }
        true
    }

    /// Has the thread write `taken`, after those asked earlier, and waits for it. Returns why it
    /// wasn't written, if it wasn't.
    fn write_now(&self, taken: Taken) -> Option<Failure> {
        let (written, done) = mpsc::channel();
        let taken = Taken {
            written: Some(written),
            ..taken
        };
        let gone = || {
            Failure::new(
                codes::SNAPSHOT_FILE,
                "the thread writing snapshots has ended",
            )
        };
        if self.taken.send(taken).is_err() {
            return Some(gone());
        }
        done.recv().unwrap_or_else(|_| Some(gone()))
    }

    /// Answers a `patch` with `restart`.
    ///
    /// - It is refused with `api.restart` if the run can't restart in place, as
    ///   [`restart_refusal`](Self::restart_refusal) says.
    /// - It is refused like a patch ([`patch::refusal`]) if the process refuses the table.
    /// - Otherwise it writes the snapshot at `path` with the code the run runs, and answers the
    ///   write's failure if it fails. Then it holds the restart for the main loop. The main loop
    ///   answers once done ([`take_restart`](Self::take_restart)).
    ///
    /// Requests after it wait for the restarted run.
    ///
    /// A lockstep peer offers the restart instead, like a patch ([`Stack::offer_restart`]). The
    /// restart falls due before the tick the host picks, on both peers, and the snapshot is
    /// written then ([`restart_due`](Self::restart_due)).
    fn restart(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &Stepper,
        table: subsecond::JumpTable,
        path: PathBuf,
        reply: Reply,
    ) {
        if let Some(refused) = self.restart_refusal(stack) {
            reply.send(Err(refused));
            return;
        }
        if let Some(failure) = unticked(cx, stepper) {
            reply.send(Err(failure));
            return;
        }
        // Refused before the layers end. A refusal after they end would end the game.
        if let Some(refused) = patch::refusal(patch::aslr_reference(), &table) {
            reply.send(Err(failure(&refused)));
            return;
        }
        let table = match stack.offer_restart(table, path.clone()) {
            Ok(ticket) => {
                self.offered.push((reply, ticket, Offer::Patch));
                return;
            }
            Err(table) => table,
        };
        let started = Instant::now();
        if let Some(failure) = self.write_now(taken(
            cx,
            stack,
            stepper,
            path.clone(),
            false,
            None,
            self.edits,
        )) {
            reply.send(Err(failure));
            return;
        }
        self.restarting = Some(Restart {
            table,
            snapshot: path,
            started,
            snapshot_ms: started.elapsed().as_millis() as u64,
        });
        self.restart_reply = Some(reply);
    }

    /// The refusal of a restart in place, `api.restart`, if the run can't restart in place.
    ///
    /// - It doesn't name its app's function.
    /// - Its flags have it recorded, sync-tested, embedded, a rollback peer, a server or a client,
    ///   as the session file says ([`gg_api::Session::cold`]).
    /// - It's recorded or networked so otherwise, like a session a layer started
    ///   ([`Stack::restart_refusal`]).
    fn restart_refusal(&self, stack: &Stack) -> Option<Failure> {
        if !self.written.hot {
            Some(self.written.cold.clone().unwrap_or_else(|| {
                no_restart("it doesn't name the function that builds its app (`App::hot`)")
            }))
        } else {
            stack.restart_refusal().map(no_restart)
        }
    }

    /// Takes the restart in place a lockstep peer found due before its next tick, if one is
    /// ([`Stack::take_due_restart`]).
    ///
    /// It writes the restart's snapshot, of the world as the tick before left it. Then it holds
    /// the restart for the main loop. The main loop answers the `patch` that offered it once done.
    /// The other peer restarts before the same tick.
    ///
    /// A snapshot that can't be written ends the run. It fails the run with `api.restart_failed`,
    /// with the write's failure in its message, because this peer's code would part from the
    /// other's. `gg run` rebuilds both. Requests after a due restart wait for the restarted run.
    /// Holds are answered `api.restarted`, like a lone game's are.
    fn restart_due(&mut self, cx: &mut Context, stack: &mut Stack, stepper: &Stepper) {
        let Some(due) = stack.take_due_restart() else {
            return;
        };
        let offered = self
            .offered
            .iter()
            .position(|(_, ticket, _)| *ticket == due.ticket);
        let reply = offered.map(|at| self.offered.swap_remove(at).0);
        let started = Instant::now();
        let path = due.snapshot.clone();
        if let Some(failure) =
            self.write_now(taken(cx, stack, stepper, path, false, None, self.edits))
        {
            let error = Error::new(
                gg_api::codes::API_RESTART_FAILED,
                format!(
                    "the restart in place due before tick {} can't write its snapshot, so the \
                     game ends, as the other peer restarts: {}",
                    stepper.ticks, failure.message
                ),
            );
            if let Some(reply) = reply {
                reply.send(Err(self::failure(&error)));
            }
            cx.fail(error);
            return;
        }
        self.restarting = Some(Restart {
            table: due.table,
            snapshot: due.snapshot,
            started,
            snapshot_ms: started.elapsed().as_millis() as u64,
        });
        self.restart_reply = reply;
    }

    /// The restart in place a `patch` asked for, its snapshot written, for the main loop to do.
    ///
    /// Requests waiting on frames or input are answered `api.restarted`, because what they wait
    /// for goes with the run's state. They are captures, films, picks, images, held inputs and
    /// listings.
    pub(crate) fn take_restart(&mut self) -> Option<Restart> {
        let restart = self.restarting.take()?;
        let message = "the game restarted in place, with a patch whose types are laid out anew, \
                       and dropped what waited on its frames and input; ask again";
        let failed = || Err(Failure::new(codes::API_RESTARTED, message));
        for holding in self.holds.drain(..) {
            holding.reply.send(failed());
        }
        self.down.clear();
        for listing in self.listing.drain(..) {
            listing.reply.send(failed());
        }
        for capturing in self.asked.drain(..).chain(self.riding.drain(..)) {
            capturing.reply.send(failed());
        }
        for film in self.films.drain(..) {
            film.reply.send(failed());
        }
        for picking in self.picks.drain(..) {
            picking.reply.send(failed());
        }
        for reply in self
            .images_asked
            .drain(..)
            .chain(self.images_riding.drain(..))
        {
            reply.send(failed());
        }
        Some(restart)
    }

    /// Answers the `patch` of the restart in place [`take_restart`](Self::take_restart) gave.
    ///
    /// The answer is how the restart went and the ticks the restored run goes on from, or why it
    /// failed. A failure waits for the answer to be written, because the run ends after it.
    pub(crate) fn restarted(&mut self, done: Result<gg_api::Restarted>, ticks: u64) {
        if done.is_ok() {
            self.patches += 1;
        }
        let Some(mut reply) = self.restart_reply.take() else {
            return;
        };
        match done {
            Ok(restarted) => reply.result(&gg_api::Patched {
                ticks,
                restarted: Some(restarted),
            }),
            Err(error) => {
                let landing = reply.landing();
                reply.send(Err(failure(&error)));
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a late landing only means the answer may not be out before quitting"
                )]
                let _ = landing.recv_timeout(ANSWERING);
            }
        }
    }

    fn answer_edit(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &Stepper,
        call: Call,
        client: &str,
        reply: Reply,
    ) {
        match call {
            Call::Patch(table, Some(path)) => self.restart(cx, stack, stepper, table, path, reply),
            Call::Patch(table, None) => match stack.offer_patch(table) {
                Ok(ticket) => self.offered.push((reply, ticket, Offer::Patch)),
                Err(table) => {
                    let patched = stack.patch(table, stepper.ticks);
                    let done = patched.map(|()| Done::Applied(Vec::new()));
                    self.answer_done(reply, Offer::Patch, stepper.ticks, done);
                }
            },
            Call::Apply(asked) if asked.play && stepper.stopped() => {
                let message = "the game is stopped, and its world is the world as edited: no copy \
                               plays for an edit to change alone until the `play` method";
                reply.send(Err(Failure::new(codes::API_STOPPED, message)));
            }
            Call::Apply(mut asked) => {
                if let Err(error) = self
                    .guard(cx, stack, &asked)
                    .and_then(|()| edits::check_expected(cx, stack, &mut asked))
                {
                    reply.send(Err(error));
                    return;
                }
                let gg_api::Apply {
                    operations: given,
                    gesture,
                    play,
                    preview,
                    if_revision,
                    ..
                } = asked;
                if preview {
                    let result = operations(cx.world(), given)
                        .and_then(|ops| self.preview(cx, stepper.ticks, client, ops, play));
                    match result {
                        Ok(preview) => reply.result(&preview),
                        Err(error) => reply.send(Err(error)),
                    }
                    return;
                }
                let before = self.stamp(cx);
                // Assets the edit's values name are loaded first, like a scene's are.
                let named = assets_named(cx.world(), &given);
                cx.load_named(named, false);
                let count = given.len();
                match operations(cx.world(), given) {
                    Ok(operations) => {
                        // Keep only a short description, never a client's value, while an edit
                        // waits for its tick or in the log a crash leaves behind.
                        let operation = operations.first().map(|op| {
                            let mut text = op.to_string();
                            text.truncate(text.floor_char_boundary(192));
                            text
                        });
                        let author = client.to_string();
                        let edit = match gesture {
                            Some(gesture) => Edit::Amend {
                                author,
                                gesture,
                                operations,
                            },
                            None => Edit::Apply { author, operations },
                        };
                        let offered = stack.offer(cx, edit, play);
                        let (kept_in, not_kept) = kept(cx, stack);
                        let change = (if_revision.is_some()
                            && matches!(offered, crate::layer::Offered::Now(Ok(_))))
                        .then(|| {
                            Box::new(self.committed(
                                cx,
                                stepper.ticks,
                                client,
                                before,
                                play || not_kept.is_some(),
                            ))
                        });
                        let offer = Offer::Apply {
                            change,
                            author: client[..client.floor_char_boundary(64)].to_owned(),
                            operation,
                            count,
                            play,
                            kept_in,
                            not_kept,
                        };
                        self.answer_offered(reply, offered, offer, stepper.ticks);
                    }
                    Err(failure) => reply.send(Err(failure)),
                }
            }
            Call::SavePrefab { id, path } => match id
                .resolve(cx.world())
                .and_then(|id| Ok((id, save_prefab(cx, stack, id, path)?)))
            {
                Ok((id, saved)) => {
                    let name = cx.world().assets().prefab_name(saved.prefab).to_owned();
                    // The link applies: the save checked it against this world, and the scene as
                    // edited, before it wrote the file.
                    let link = Operation::Link {
                        entity: id,
                        prefab: saved.prefab,
                    };
                    let edit = Edit::Apply {
                        author: client.to_string(),
                        operations: vec![link],
                    };
                    let offered = stack.offer(cx, edit, false);
                    let path = saved.path;
                    let offer = Offer::Prefab { path, name };
                    self.answer_offered(reply, offered, offer, stepper.ticks);
                }
                Err(error) => reply.send(Err(failure(&error))),
            },
            Call::Undo {
                author,
                redo,
                force,
            } => {
                let author = author.unwrap_or_else(|| client.to_string());
                let edit = if redo {
                    Edit::Redo {
                        author: author.clone(),
                        force,
                    }
                } else {
                    Edit::Undo {
                        author: author.clone(),
                        force,
                    }
                };
                let offered = stack.offer(cx, edit, false);
                let (kept_in, not_kept) = kept(cx, stack);
                let offer = Offer::Step {
                    author,
                    kept_in,
                    not_kept,
                };
                self.answer_offered(reply, offered, offer, stepper.ticks);
            }
            _ => unreachable!("`answer` passes the edits alone"),
        }
    }

    /// Stops the playing game, as `stop` asks of a run that can stop.
    ///
    /// - Brings back the world as edited, if a copy plays, at its ticks ([`Stack::stop`]).
    /// - Runs no ticks from then on.
    /// - Fails the waiting `step`s with `api.stopped`.
    pub(super) fn stop(&mut self, cx: &mut Context, stack: &mut Stack, stepper: &mut Stepper) {
        self.finish_trial(cx, stack, stepper, Some("the game stopped"));
        if let Some(ticks) = stack.stop(cx) {
            stepper.jump_to(ticks);
        } else {
            cx.dev.advance_edit(false);
        }
        stepper.stop();
        let message = "the game stopped before the ticks ran: its world is the world as edited";
        for (waiting, _) in self.steps.drain(..) {
            waiting.send(Err(Failure::new(codes::API_STOPPED, message)));
        }
        for holding in mem::take(&mut self.holds) {
            holding.let_go(cx, stack, &mut self.down);
            holding
                .reply
                .send(Err(Failure::new(codes::API_STOPPED, message)));
        }
        stepper.stop_before(None);
    }

    /// Does to the open scene what `scene` asks, as gg-api's docs say, in a project's game.
    ///
    /// The path is resolved first ([`scene_files::resolve`]). Then it either:
    ///
    /// - saves the world as edited ([`scene_files::save`]); or
    /// - once [`scene_files::check_open`] or [`scene_files::check_unsaved`] passes, stops a copy
    ///   that plays, like `stop` does. Then it opens a scene file ([`scene_files::open`]) or
    ///   empties the scene ([`scene_files::new`]), and plays a copy of what that leaves.
    ///
    /// # Errors
    ///
    /// - `engine.no_project`: the game isn't a project's.
    /// - `api.no_scene`: the game runs from its package, which has no scene files.
    /// - `api.no_scene`: a save in a lockstep joiner, a server or a client, whose scene files must
    ///   match the others' ([`Stack::save_refusal`]).
    /// - `api.no_scene`: an open or new in a run that can't stop ([`Stack::refuses_stop`]).
    ///   Neither the history they restart nor a copy's stopping is recorded or sent to a peer.
    /// - Those of the calls above.
    fn scene(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &mut Stepper,
        scene: Scene,
    ) -> Result<()> {
        if cx.project.start.is_none() {
            return Err(scene_files::no_project());
        }
        if cx.reads_package() {
            let message = "the game can't open, save or empty the open scene: it runs from its \
                           package, which holds no scene files to open or save";
            return Err(Error::new(codes::API_NO_SCENE, message));
        }
        let existing = scene.action == SceneAction::Open;
        let resolve = |path: &Path| scene_files::resolve(cx, path, existing);
        let file = scene.path.as_deref().map(resolve).transpose()?;
        if scene.action == SceneAction::Save {
            if let Some(why) = stack.save_refusal() {
                let message = format!("the game can't save the open scene: {why}");
                return Err(Error::new(codes::API_NO_SCENE, message));
            }
            let replace = scene.replace;
            let to = file.map(|file| scene_files::SaveTo { file, replace });
            return scene_files::save(cx, to, stack.is_peer());
        }
        if let Some(why) = stack.refuses_stop() {
            let what = match scene.action {
                SceneAction::Open => "open a scene file in place of",
                SceneAction::New | SceneAction::Save => "empty",
            };
            let message = format!(
                "the game can't {what} the open scene, which starts every author's edits afresh \
                 and stops a copy that plays, as this run can't: {why}"
            );
            return Err(Error::new(codes::API_NO_SCENE, message));
        }
        let (ticks, discard) = (stepper.ticks, scene.discard);
        let opening = match file {
            Some(file) => Some(scene_files::check_open(cx, file, ticks, discard)?),
            None => {
                scene_files::check_unsaved(cx, ticks, discard)?;
                None
            }
        };
        let playing = cx.dev.edited.is_some();
        if playing {
            self.stop(cx, stack, stepper);
        }
        let done = match opening {
            Some(opening) => scene_files::open(cx, stack, opening),
            None => scene_files::new(cx, stack),
        };
        if playing {
            // The run's ticks go on, as with no copy playing.
            stepper.jump_to(ticks);
            stack.play(cx, ticks);
            stepper.play();
        }
        done
    }

    /// The game as the answering frame starts, with the open scene of the world as edited, and
    /// whether it and the kept scenes are unsaved ([`scene_files::unsaved`],
    /// [`scene_files::kept_unsaved`]).
    fn status(&self, cx: &mut Context, stack: &Stack, stepper: &Stepper, view: bool) -> Status {
        let unsaved = scene_files::unsaved(cx, stepper.ticks);
        let also_unsaved = scene_files::kept_unsaved(cx);
        let entities = cx.world().entities(None);
        Status {
            observation: Some(self.observation(cx, stack, stepper, view)),
            peers: None,
            ticks: stepper.ticks,
            paused: stepper.paused(),
            stopped: stepper.stopped(),
            frames: self.shared.frames.load(Ordering::Relaxed),
            entities: entities.map_or(0, |entities| entities.len()),
            view: cx.view().map(|view| view.size),
            window: Some(cx.dev.window_size),
            scene: scene_files::title(cx).map(str::to_owned),
            unsaved,
            also_unsaved,
            playing_scene: cx.playing_scene().map(str::to_owned),
            // The world as edited's, like `unsaved`.
            edited: cx
                .dev
                .edited
                .as_ref()
                .map_or(cx.scene.scenes.open.edited, |edited| edited.open.edited),
            cells: (cx.world().cell_counts()).map(|(cells_in, kept)| CellCounts { cells_in, kept }),
            cursor_grabbed: cx.cursor_grabbed(),
            files_looked: files_looked(cx, stack),
            held: self.held(cx),
            frame_times: None,
        }
    }

    /// What the API's `input`s hold down, named like `held` answers it ([`parse::held_name`]).
    ///
    /// It leaves out what the layers' input no longer holds ([`still_down`]).
    fn held(&self, cx: &Context) -> Vec<String> {
        let held = self.down.iter().filter(|release| still_down(cx, release));
        held.map(parse::held_name).collect()
    }

    /// Whether the simulation is paused or stopped and nothing asks for frames.
    ///
    /// Nothing asks for frames when there are no ticks to step, no held inputs waiting, no
    /// capture, `frames`, pick or `images` waiting, and no request held.
    pub(crate) fn is_idle(&self, stepper: &Stepper) -> bool {
        (stepper.paused() || stepper.stopped())
            && stepper.steps() == 0
            && self.holds.is_empty()
            && self.asked.is_empty()
            && self.riding.is_empty()
            && self.films.is_empty()
            && self.picks.is_empty()
            && self.images_asked.is_empty()
            && self.images_riding.is_empty()
            && self.held.is_none()
    }

    /// Waits for a request for at most `timeout`, holding it for the next turn to answer first.
    pub(crate) fn wait(&mut self, timeout: Duration) {
        if self.held.is_none() {
            self.held = self.incoming.recv_timeout(timeout).ok();
            self.received += u64::from(self.held.is_some());
        }
    }

    /// The next message to handle, or `None` once all are received.
    ///
    /// The held message comes first. Then come those of the first `came` passed on that aren't
    /// yet received.
    fn next(&mut self, came: u64) -> Option<Message> {
        if let Some(held) = self.held.take() {
            return Some(held);
        }
        // Each message is sent before it's counted, so it's there to receive.
        if self.received >= came {
            return None;
        }
        let incoming = self.incoming.try_recv().ok()?;
        self.received += 1;
        Some(incoming)
    }
}

impl Drop for Api {
    /// Removes the session file, so tools don't find an ended run. A crash or kill leaves the
    /// file, naming an address that refuses connections.
    fn drop(&mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort: a session file left behind names a dead address"
        )]
        let _ = fs::remove_file(&self.session);
    }
}

/// What became of the edit `stack` just applied or answered, for its answer: the scene that keeps
/// it where that isn't the open scene, or why nothing keeps what the playing copy took. Neither for
/// an edit of only the copy.
fn kept(cx: &Context, stack: &mut Stack) -> (Option<String>, Option<Failure>) {
    let kept_in = cx.kept_in().filter(|_| stack.passed()).map(str::to_owned);
    (kept_in, stack.take_not_kept().map(|error| failure(&error)))
}

/// Whether the simulation cannot advance ticks on its own while frames keep running:
/// either a layer holds the world (such as behind a pause menu), or the world runs in real time
/// with `time_scale == 0.0`.
fn world_frozen(cx: &Context, stepper: &Stepper) -> bool {
    cx.world_held() || (!stepper.paused() && cx.world().time_scale() == 0.0)
}

/// The wall-clock equivalent of `ticks` simulation ticks.
fn hold_duration(ticks: u64) -> Duration {
    crate::Tick::DT.saturating_mul(u32::try_from(ticks).unwrap_or(u32::MAX))
}

/// When the game last looked at every scene, script and asset file it watches, as [`Status`] gives
/// it.
///
/// It is the oldest look among the watchers, the epoch while the thread that rereads files has yet
/// to look. The asset scan is one of them while a saved file needs it ([`Context::needs_scan`]).
/// It's then asked for, so a `wait` doesn't last until the next regular scan, up to a second later.
fn files_looked(cx: &Context, stack: &Stack) -> Option<u64> {
    // A joiner runs the host's scripts and stops polling its own files.
    let scripts = cx.dev.scripts.looked_at().filter(|_| stack.watches_files());
    let scans = cx.assets_scanned().filter(|_| cx.needs_scan());
    if scans.is_some() {
        cx.ask_assets();
    }
    let rereads = cx.dev.hot_reload.is_some();
    let assets = rereads.then(|| cx.assets_looked().unwrap_or(SystemTime::UNIX_EPOCH));
    let looks = scripts.into_iter().chain(assets);
    let looks = looks.chain(cx.folders_looked()).chain(scans);
    let since = |at: SystemTime| at.duration_since(SystemTime::UNIX_EPOCH).ok();
    let ms = |since: Duration| u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
    looks.min().and_then(since).map(ms)
}

/// Whether `event` only releases a held control or drops focus, safe to deliver while stopped.
fn is_release_or_unfocus(event: &InputEvent) -> bool {
    match *event {
        InputEvent::Focused(false)
        | InputEvent::Key { pressed: false, .. }
        | InputEvent::Button { pressed: false, .. }
        | InputEvent::PadButton { pressed: false, .. } => true,
        InputEvent::PadStick { value, .. } => value == [0.0, 0.0],
        InputEvent::PadTrigger { value, .. } => value == 0.0,
        _ => false,
    }
}

/// Whether the layers' input holds down the key or button `release` lets go of.
///
/// A focus loss lets go of them all, and a window's own release may too. Sticks and triggers are
/// always held down, because the layers' input doesn't keep them.
fn still_down(cx: &Context, release: &InputEvent) -> bool {
    let input = cx.raw_input();
    match view::input_event(release, [0, 0]) {
        Some(crate::Event::Key { key, .. }) => input.key_down(key),
        Some(crate::Event::MouseButton { button, .. }) => input.button_down(button),
        _ => true,
    }
}

/// Why a snapshot can't be taken yet, if it can't.
///
/// It fails with `api.not_ticked` before the first tick of a run playing the world its layers
/// attached, or a copy of it, because that tick applies what they queued. A stopped run is
/// snapshotted before its first tick too. Its snapshot holds the world as edited and what the
/// layers queued for its next tick, and a restart keeps that for the next `play`. A run restored
/// from a snapshot is snapshotted before its first tick too, because its layers attached nothing.
/// Such a run may not tick for a while if restored paused.
fn unticked(cx: &Context, stepper: &Stepper) -> Option<Failure> {
    let unticked = stepper.fresh()
        && !stepper.stopped()
        && (cx.dev.edited.as_ref()).is_none_or(|edited| edited.attached);
    let message = "the simulation hasn't ticked since the run started, and a snapshot before then \
                   would miss what the layers queued for its first tick; ask once it has";
    unticked.then(|| Failure::new(gg_api::codes::API_NOT_TICKED, message))
}

/// A snapshot of `cx`'s run, with `stack`'s layers' names, for the writing thread.
///
/// It goes to `path`, which the engine `named` if no path was given, and answers `reply` if any.
fn taken(
    cx: &mut Context,
    stack: &mut Stack,
    stepper: &Stepper,
    path: PathBuf,
    named: bool,
    reply: Option<Reply>,
    through: u64,
) -> Taken {
    let unsaved_edits = scene_files::unsaved_edits(cx, stepper.ticks);
    // What the layers queued for the world as edited's next tick. For a stopped run, that is the
    // layers' own queue.
    let (run, queued) = match &cx.dev.edited {
        Some(edited) => {
            let mut held = edited.world.clone();
            crate::rewind::release(&mut held);
            let run = Run::Held {
                world: Box::new(held),
                scenes: edited.scenes.clone(),
                open: edited.open.clone(),
                ticks: edited.ticks,
            };
            (run, stack.queued_by_name(&edited.queued))
        }
        None if stepper.stopped() => {
            let queued = stack.queued();
            (Run::Stopped, stack.queued_by_name(&queued))
        }
        None => (Run::Playing, Vec::new()),
    };
    let mut world = cx.world().clone();
    crate::rewind::release(&mut world);
    let history = if stack.refuses_stop().is_none() && !cx.session.took_world {
        crate::snapshot::History::take(cx, &world, &run)
    } else {
        None
    };
    let logs = !matches!(history, Some(crate::snapshot::History::TooLarge));
    Taken {
        history,
        kept: (cx.dev.kept.iter()).map(|kept| kept.copied(logs)).collect(),
        edited_cached: (cx.dev.edited.as_ref())
            .map_or_else(Vec::new, |edited| edited.cached.clone()),
        refused: (cx.dev.refused_prefabs.iter())
            .map(|refused| refused.prefab)
            .collect(),
        world,
        scenes: cx.scene.scenes.files.clone(),
        cached: cx.scene.scenes.cached.clone(),
        open: cx.scene.scenes.open.clone(),
        scripts: cx.script.hosts.applied(),
        mods: cx.script.mods.applied(),
        took: cx.session.took_world,
        exposure: cx.gpu.adapted,
        run,
        queued,
        paused: stepper.paused(),
        ticks: stepper.ticks,
        through,
        path,
        unsaved: None,
        unsaved_edits,
        named,
        layers: stack.names().to_vec(),
        reply,
        written: None,
    }
}

/// The refusal of a restart in place, `api.restart`, saying `why` the run can't.
fn no_restart(why: &str) -> Failure {
    let message = format!("the game can't restart in place: {why}");
    Failure::new(gg_api::codes::API_RESTART, message)
}

/// Resolves `path` inside the project's asset root, returning `(root, resolved)`.
///
/// Fails with `engine.no_root` if the run has no asset root, and `asset.outside_root` if `path`
/// escapes the asset root.
fn resolve_asset(cx: &Context, path: &Path, writable: bool) -> Result<(PathBuf, PathBuf)> {
    let Some(root) = cx.project.root.as_deref() else {
        let message = "the run has no asset root: sounds can only be accessed under a project's \
                       asset root";
        return Err(Error::new(codes::ENGINE_NO_ROOT, message));
    };
    let given = if path.is_relative() {
        root.join(path)
    } else {
        path.to_path_buf()
    };
    if !writable && cx.project.files.packaged().is_some() {
        if cx.project.files.within(&given).is_none() {
            let message = format!(
                "{} is outside the asset root {}",
                path.display(),
                root.display()
            );
            return Err(Error::new(codes::ASSET_OUTSIDE_ROOT, message));
        }
        return Ok((root.to_path_buf(), given));
    }
    let confined = crate::DecodedSound::confine_to_root(root, &given)?;
    Ok((root.to_path_buf(), confined))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod rewind_snapshot_tests {
    use super::*;

    /// Snapshot copies produced by `taken` release rewind ring clones on both the playing world
    /// and any held edited world so active ticks keep reusing ring slots in place.
    #[test]
    fn taken_snapshot_releases_rewind_rings() {
        struct Rewinder;

        impl crate::Layer for Rewinder {
            fn ticks(&mut self) -> Option<crate::Ticks> {
                Some(crate::Ticks::each(|world, _| {
                    if !crate::rewind::step_rewind(world) {
                        for transform in world.query_mut::<&mut crate::Transform>() {
                            transform.translation.x += 1.0;
                        }
                    }
                }))
            }
        }

        let mut stack = Stack::default();
        stack.push_layer(Rewinder);
        let mut cx = Context::seeded(1);
        cx.world_mut().spawn((crate::Rewind {
            seconds: 4.0 * crate::Tick::SECONDS,
            ..crate::Rewind::default()
        },));
        cx.world_mut().spawn((crate::Transform::IDENTITY,));
        stack.attach(&mut cx).expect("attached");

        for number in 0..4 {
            assert!(stack.tick(&mut cx, crate::Tick { number }));
        }
        let slots: Vec<*const crate::World> = crate::rewind::copies(cx.world())
            .map(std::ptr::from_ref)
            .collect();
        assert_eq!(slots.len(), 4);

        // Hold a snapshot copy alive while stepping the next 4 ticks.
        let stepper = Stepper::default();
        let snapshot = taken(
            &mut cx,
            &mut stack,
            &stepper,
            PathBuf::from("test.snapshot"),
            false,
            None,
            0,
        );
        assert_eq!(crate::rewind::copies(&snapshot.world).count(), 0);
        assert_eq!(crate::rewind::shared(cx.world()), 0);

        for number in 4..8 {
            assert!(stack.tick(&mut cx, crate::Tick { number }));
            assert_eq!(crate::rewind::shared(cx.world()), 0);
        }
        let after: Vec<*const crate::World> = crate::rewind::copies(cx.world())
            .map(std::ptr::from_ref)
            .collect();
        assert_eq!(
            after, slots,
            "held snapshot copy must not block rewind ring slot reuse"
        );
        drop(snapshot);

        // Also cover `Run::Held` when `edited.world` itself holds a rewind ring.
        stack.play(&mut cx, 8);
        let edited = cx.dev.edited.as_mut().expect("edited world held");
        assert!(!crate::rewind::step_rewind(&mut edited.world));
        let snapshot = taken(
            &mut cx,
            &mut stack,
            &stepper,
            PathBuf::from("held.snapshot"),
            false,
            None,
            0,
        );
        assert_eq!(crate::rewind::copies(&snapshot.world).count(), 0);
        assert_eq!(crate::rewind::shared(cx.world()), 0);
        let Run::Held { world: held, .. } = &snapshot.run else {
            panic!("expected Run::Held");
        };
        assert_eq!(crate::rewind::copies(held).count(), 0);
        let edited_world = &cx.dev.edited.as_ref().expect("edited").world;
        assert_eq!(crate::rewind::copies(edited_world).count(), 1);
        assert_eq!(crate::rewind::shared(edited_world), 0);
    }
}
