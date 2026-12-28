//! The project's `gg run`: its process and output, the connection to its game, and the answers.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use gg_api::pixel::Pixel;
use gg_api::{Client, Failure, ImageList, LogEvents, Session, Status, ViewportState};
use gg_engine::EntityId;
use serde_json::{Value, json};

use crate::codes;
use crate::hub::{self};
use crate::viewport::Part;

use super::{Action, CLIENT, Closing, Game, Kept, Level, Listing};

/// How long the connection to the game waits to connect.
///
/// It waits for each answer as long as the answer takes. A script stopped in the game holds
/// answers while it's debugged. `gg run` ends a game that hangs, and that closes the connection.
const CONNECT: Duration = Duration::from_secs(10);

/// How long each `logs` that follows the game's events waits for them to come, in milliseconds.
const FOLLOWING_MS: u64 = 1_000;

/// How long the connection that follows the game's events waits for each answer, well past
/// [`FOLLOWING_MS`].
const FOLLOWING: Duration = Duration::from_secs(30);

/// How long the editor, as it ends, waits for `gg run` to end the game and itself.
pub(super) const ENDING: Duration = Duration::from_secs(15);

/// How often the editor asks the game how it runs (`status`).
///
/// Another client may change the open scene, and the title bar lags such a change by up to this
/// long. The view's frames carry whether the game plays, so that lags only by a frame.
pub(super) const STATUS_EVERY: Duration = Duration::from_millis(250);

/// A line `gg run` printed.
///
/// Stdout carries its events. Stderr carries its errors and what the game and the build print.
pub(super) enum Line {
    Out(String),
    Err(String),
}

/// How the run goes, as the title bar says it.
///
/// For `Running`, the title bar says how the game runs instead, in the words of [`Game::label`].
/// A build says where it has come to once `gg run` says so, in the words of [`progress`].
#[derive(Clone, Debug, PartialEq)]
pub(super) enum RunState {
    Building(Option<String>),
    Starting,
    Running,
    Rebuilding(Option<String>),
    Restarting,
    Waiting,
    Ended(String),
}

impl Game {
    /// Starts gg once in the project's directory, with [`gg_run`]'s arguments.
    ///
    /// Threads read what gg prints. If gg can't start, it says why. Does nothing outside a
    /// project. While the earlier run in the same directory is still ending, it waits, and each
    /// update tries to start it again.
    pub(super) fn start(&mut self) {
        let Some(dir) = &self.dir else {
            return;
        };
        self.waiting = self.ending.iter().any(|(ending, _)| hub::same(ending, dir));
        if self.waiting {
            return;
        }
        let Some(send) = self.send.take() else {
            return;
        };
        let args = gg_run(self.release, self.restore.as_deref());
        let started = (crate::gg(dir).args(&args))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match started {
            Ok(child) => child,
            Err(error) => {
                let why = format!("can't run `gg run` in {}: {error}", dir.display());
                self.log(Level::Error, why.clone());
                self.run_state = RunState::Ended(why);
                return;
            }
        };
        let started = format!("gg {}, in {}", args.join(" "), dir.display());
        self.log(Level::Info, started);
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            unreachable!("each was piped");
        };
        read_lines("gg-ed-stdout", stdout, send.clone(), Line::Out);
        read_lines("gg-ed-stderr", stderr, send, Line::Err);
        self.run = Some((child, stdin));
    }

    /// Takes what `gg run` printed since the last call: its events, its errors, the rest, and its
    /// end.
    ///
    /// The events say how the run goes and connect the editor to each game that serves.
    pub(super) fn take_lines(&mut self) {
        while let Ok(line) = self.lines.try_recv() {
            match line {
                Line::Out(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(event) if event["event"].is_string() => self.take_event(&event),
                    _ => self.log(Level::Info, text),
                },
                Line::Err(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(error) if error["error"].is_object() => {
                        let message = error["error"]["message"].as_str().unwrap_or_default();
                        let code = error["error"]["code"].as_str().unwrap_or_default();
                        self.log(Level::Error, format!("[{code}] {message}"));
                        self.run_state = RunState::Ended(format!("[{code}] {message}"));
                    }
                    _ => {
                        let level = if text.contains(" ERROR ") {
                            Level::Error
                        } else if text.contains(" WARN ") {
                            Level::Warn
                        } else {
                            Level::Info
                        };
                        self.log(level, text);
                    }
                },
            }
        }
        let ended = (self.run.as_mut()).and_then(|(child, _)| child.try_wait().transpose());
        if let Some(ended) = ended {
            let how = match ended {
                Ok(status) => format!("`gg run` ended, {status}"),
                Err(error) => format!("can't tell how `gg run` went: {error}"),
            };
            self.log(Level::Info, how.clone());
            if !matches!(self.run_state, RunState::Ended(_)) {
                self.run_state = RunState::Ended(how);
            }
            self.run = None;
            self.disconnect();
        }
    }

    /// Takes and logs `gg run`'s event `event`.
    fn take_event(&mut self, event: &Value) {
        let name = event["event"].as_str().unwrap_or_default();
        let level = match name {
            "crashed" | "hung" | "rebuild_failed" | "patch_failed" | "refused" => Level::Error,
            "snapshot_failed" | "waiting" | "patches_off" | "recoverable" | "kept" => Level::Warn,
            _ => Level::Info,
        };
        let mut rest = event.clone();
        if let Some(fields) = rest.as_object_mut() {
            fields.remove("event");
            fields.remove("errors");
        }
        let error = rest
            .as_object_mut()
            .and_then(|fields| fields.remove("error"));
        let mut text = format!("{name} {rest}");
        // rustc's errors, as it renders them.
        if let Some(message) = error.as_ref().and_then(|error| error["message"].as_str()) {
            text = format!("{text}\n{message}");
        }
        for logged in event["errors"].as_array().into_iter().flatten() {
            let message = logged["message"].as_str().unwrap_or_default();
            text = format!("{text}\n{message}");
        }
        self.log(level, text);
        match name {
            "building" => {
                if let RunState::Building(at) | RunState::Rebuilding(at) = &mut self.run_state {
                    *at = Some(progress(event));
                }
            }
            "started" => self.run_state = RunState::Starting,
            "serving" => self.serve(event),
            "rebuilding" => self.run_state = RunState::Rebuilding(None),
            // The previous game goes on, if one runs.
            "rebuild_failed" if self.talker.is_some() => self.run_state = RunState::Running,
            "rebuild_failed" => self.run_state = RunState::Waiting,
            "rebuilt" => self.run_state = RunState::Starting,
            "crashed" | "hung" | "refused" => self.run_state = RunState::Restarting,
            "waiting" => self.run_state = RunState::Waiting,
            "exited" => self.run_state = RunState::Ended("the game exited".to_owned()),
            "recoverable" => {
                if let Some(kept) = Kept::of(event) {
                    self.recoverable.push(kept);
                }
            }
            _ => {}
        }
        // The game that served has gone, or is going.
        if matches!(
            name,
            "rebuilt" | "crashed" | "hung" | "refused" | "waiting" | "exited" | "closed"
        ) {
            self.disconnect();
        }
    }

    /// Lets go of the connection to the game, which has gone.
    ///
    /// It also lets go of what the next game to serve answers anew: the input the game didn't get,
    /// the picks it didn't answer (a drop's among them), its viewport, how it ran, and the
    /// Inspector's world. Leave a New or Open prompt for the next game. If a save was in
    /// flight, ask again before doing what was to follow it. A close goes by the last status.
    pub(super) fn disconnect(&mut self) {
        self.request = None;
        if let Some(action @ (Action::New | Action::Open(_))) = self.then.take() {
            self.prompt = Some(action);
        }
        self.due = None;
        if matches!(self.closing, Closing::Checking(_) | Closing::Prompting) {
            self.settle_close();
        }
        self.talker = None;
        self.debugger.disconnect();
        self.view.link.reach(None);
        self.input.clear();
        self.inputting = false;
        self.told = false;
        self.view.asked = None;
        self.hovering = None;
        self.dropping = None;
        self.answered.clear();
        self.viewport_sync.reset();
        self.stopped = true;
        self.stopping = false;
        self.playing = 0;
        self.statusing = false;
        self.polled = None;
        self.run_at = 0;
        self.scene_generation = None;
        self.reload_error = None;
        self.listing = Listing::default();
    }

    /// Connects to the game that `gg run`'s event `serving` says serves, replacing the game before.
    fn serve(&mut self, serving: &Value) {
        let session = serving["session"].as_str().map(Path::new).and_then(|file| {
            let text = std::fs::read(file).ok()?;
            serde_json::from_slice::<Session>(&text).ok()
        });
        let Some(session) = session else {
            self.log(
                Level::Error,
                "a game served, but its session file can't be read".to_owned(),
            );
            return;
        };
        self.disconnect();
        self.view.link.reach(Some(session.clone()));
        self.debugger.serve(session.clone());
        self.talker = Some(Talker::connect(session));
        self.served = true;
        // The last game's memory goes, because this game makes its own. The view shows the last
        // frame until this game's first.
        self.reader = None;
        self.asked = None;
        self.refused = false;
        self.paused = false;
        self.run_state = RunState::Running;
    }

    /// Takes the game's answers since the last call.
    ///
    /// - `view` puts the memory it asked for in place of the last memory.
    /// - `status`, `play`, `stop`, `pause`, `resume`, `step` and `scene` say how the game runs.
    ///   [`take_status`](Self::take_status) takes them. A `scene` then goes on as
    ///   [`scene_done`](Self::scene_done) says. A status asked after a close settles the close.
    /// - The editor takes what it uses of `viewport`.
    /// - Errors are logged. A `scene`'s error goes as [`scene_refused`](Self::scene_refused) says.
    pub(super) fn take_answers(&mut self) {
        let Some(talker) = &self.talker else {
            return;
        };
        let answers: Vec<_> = talker.answers.try_iter().collect();
        for (method, answer) in answers {
            let mut scene = None;
            match method.as_str() {
                "input" => self.inputting = false,
                "status" => self.statusing = false,
                // Whether it stopped or refused to.
                "stop" => self.stopping = false,
                "play" => self.playing = self.playing.saturating_sub(1),
                "scene" => scene = self.request.take().map(|request| request.scene),
                _ => {}
            }
            match (method.as_str(), answer) {
                ("view", Ok(_)) => {
                    if let Some(mut asked) = self.asked.take() {
                        asked.unlink();
                        self.reader = Some(asked);
                    }
                }
                (
                    "status" | "play" | "stop" | "pause" | "resume" | "step" | "scene",
                    Ok(status),
                ) => {
                    if let Ok(status) = serde_json::from_value::<Status>(status) {
                        self.take_status(&status);
                        if let Some(scene) = &scene {
                            self.scene_done(scene);
                        }
                    }
                }
                ("cells", Ok(listed)) => match serde_json::from_value::<gg_api::CellList>(listed) {
                    Ok(listed) => self.cells = listed.world,
                    Err(error) => {
                        let message = format!("`cells`: an answer that isn't one: {error}");
                        self.log(Level::Error, message);
                    }
                },
                ("assets", Ok(listed)) => self.take_assets(listed),
                ("images", Ok(listed)) => match serde_json::from_value::<ImageList>(listed) {
                    Ok(listed) => {
                        self.view.toolbar.images = listed.images;
                        self.view.toolbar.images_refused = None;
                    }
                    Err(error) => {
                        let message = format!("`images`: an answer that isn't one: {error}");
                        self.log(Level::Error, message);
                    }
                },
                ("viewport", Ok(state)) => match serde_json::from_value::<ViewportState>(state) {
                    Ok(state) => {
                        let taken = self.viewport_sync.read(state);
                        self.take_viewport(taken);
                    }
                    Err(error) => {
                        self.viewport_sync.failed();
                        self.log(
                            Level::Error,
                            format!("`viewport`: an answer that isn't one: {error}"),
                        );
                    }
                },
                (_, Ok(_)) => {}
                (method, Err(failure)) => {
                    if method == "view" {
                        self.asked = None;
                        self.refused = true;
                    }
                    if method == "viewport" {
                        self.viewport_sync.failed();
                    }
                    if method == "assets" {
                        self.assets_refused();
                    }
                    // An older game doesn't know `images` and refuses it.
                    if method == "images" {
                        let Failure { code, message, .. } = &failure;
                        self.view.toolbar.images_refused = Some(format!("[{code}] {message}"));
                    }
                    // The File menu goes on from these codes, so they aren't refusals to show.
                    let goes_on = failure.code == gg_api::codes::SCENE_UNSAVED
                        || failure.code == gg_engine::codes::SCENE_UNTITLED;
                    let level = if scene.is_some() && goes_on {
                        Level::Info
                    } else {
                        Level::Error
                    };
                    let Failure { code, message, .. } = &failure;
                    self.log(level, format!("`{method}`: [{code}] {message}"));
                    // A connection that didn't open, broke or gave up on an answer takes no more
                    // requests.
                    if method == "hello"
                        || *code == gg_api::codes::API_CLOSED
                        || *code == gg_api::codes::API_TIMEOUT
                    {
                        self.disconnect();
                        return;
                    }
                    if let Some(scene) = scene {
                        self.scene_refused(scene, failure);
                    }
                }
            }
            // The answer to the status asked after a close settles the close. Such statuses are
            // asked one at a time. The close goes by what the answer says or, if it failed, by
            // what the last status said.
            if method == "status" && self.closing == Closing::Checking(true) {
                self.settle_close();
            }
        }
    }

    /// Takes `status`, the game's answer on how it runs.
    ///
    /// The status says its open scene's file, whether it has unsaved edits, and whether the game is
    /// paused or stopped. The last two are taken as [`take_run`](Self::take_run) says, unless a
    /// frame of the view said how the game runs as of later.
    fn take_status(&mut self, status: &Status) {
        if let Some(seen) = &status.observation {
            self.view.link.observe(seen);
            self.viewport_sync.observed(seen.viewport);
            if self
                .scene_generation
                .is_some_and(|old| old != seen.scene_generation)
            {
                // Picks on another connection can still answer after even a same-file open.
                self.view.asked = None;
                self.view.hover = Default::default();
                self.hovering = None;
                self.dropping = None;
                self.pixel_reading = None;
                self.framing = None;
                self.took_pick = None;
            }
            self.scene_generation = Some(seen.scene_generation);
            self.reload_error = seen
                .reload
                .as_ref()
                .filter(|reload| status.scene.as_ref() == Some(&reload.path))
                .and_then(|reload| reload.error.clone());
        }
        self.scene.clone_from(&status.scene);
        self.unsaved = status.unsaved;
        self.also_unsaved.clone_from(&status.also_unsaved);
        self.window = status.window;
        self.streams = status.cells.is_some();
        if !self.streams {
            self.cells = None;
        }
        let run = gg_api::view::Run {
            frame: status.frames,
            paused: status.paused,
            stopped: status.stopped,
        };
        self.take_run(run, false);
    }

    /// Takes how the game runs, as of `run.frame`'s requests, or as of the frame's end if
    /// `frame_end`.
    ///
    /// A status answered in a frame says how the game runs as of the request. The view's frame says
    /// how the game runs as of the end of that frame's requests. So the editor keeps
    /// [`run_at`](Game::run_at), and takes only what comes no earlier than what it took last. A
    /// frame published after a status, but handed off before it, says what's past.
    ///
    /// As the game stops (at the editor's Stop, another client's `stop`, or a File menu New or
    /// Open that stopped a copy playing):
    ///
    /// - The unsent input meant for the game goes, except its letting go.
    /// - If the view was through the game's camera, it turns to the editor's camera. The editor
    ///   camera's viewpoint goes to the game with the grid, like the user's turn would. A New or
    ///   Open turns the view back to the game's camera, as [`scene_done`](Self::scene_done) says.
    /// - Neither happens while a Play or Simulate clicked since waits for its answer. The input
    ///   then goes to the copy that Play or Simulate plays.
    pub(super) fn take_run(&mut self, run: gg_api::view::Run, frame_end: bool) {
        let at = run
            .frame
            .saturating_mul(2)
            .saturating_add(u64::from(frame_end));
        if at < self.run_at {
            return;
        }
        self.run_at = at;
        let gg_api::view::Run {
            paused, stopped, ..
        } = run;
        self.paused = paused;
        if stopped && !self.stopped && self.playing == 0 {
            self.drop_unsent();
            self.grab = super::Grab::Asks;
            let toolbar = &mut self.view.toolbar;
            if toolbar.world_camera() {
                toolbar.set_world_camera(false);
                // `changes`, which runs before the answers are taken, doesn't see this turn.
                self.viewport_sync.change(Part::Viewpoint);
                self.viewport_sync.follow(Part::Grid);
            }
        }
        self.stopped = stopped;
    }
}

/// The arguments the editor gives gg to run its game.
///
/// They say `run`, optimized if `release`, embedded, and starting stopped, from snapshot `restore`
/// if given.
pub(super) fn gg_run(release: bool, restore: Option<&Path>) -> Vec<String> {
    let optimized: &[&str] = if release { &["--release"] } else { &[] };
    let args = [&["run"], optimized, &["--embedded", "--", "--stopped"]].concat();
    let mut args: Vec<String> = args.into_iter().map(str::to_owned).collect();
    if let Some(restore) = restore {
        // gg named it in JSON, so it's UTF-8.
        args.extend([
            "--restore".to_owned(),
            restore.to_string_lossy().into_owned(),
        ]);
    }
    args
}

/// Reads `from` a line at a time on a thread named `name`, until `from` ends.
///
/// Each line goes to `send`, wrapped by `line`.
fn read_lines(
    name: &str,
    from: impl Read + Send + 'static,
    send: Sender<Line>,
    line: fn(String) -> Line,
) {
    crate::spawn_named(name, move || {
        for text in BufReader::new(from).lines() {
            let Ok(text) = text else {
                return;
            };
            if send.send(line(text)).is_err() {
                return;
            }
        }
    });
}

/// The fields of an event of the game's JSON log that aren't shown among its other fields.
///
/// They are where and when the event was logged, and the fields shown before the other fields.
pub(super) const PLACES: [&str; 9] = [
    "timestamp",
    "level",
    "code",
    "message",
    "target",
    "filename",
    "line_number",
    "spans",
    "threadName",
];

/// What `gg run`'s `building` event says the build has come to, for the title bar.
///
/// While compiling, it is the crates dx counts compiled, such as `212 of 530 crates`. Otherwise it
/// is the build's stage, such as `linking`.
fn progress(event: &Value) -> String {
    match (event["compiled"].as_u64(), event["crates"].as_u64()) {
        (Some(compiled), Some(crates)) => format!("{compiled} of {crates} crates"),
        _ => event["stage"]
            .as_str()
            .unwrap_or_default()
            .replace('_', " "),
    }
}

/// Follows the log of the game `session` names, on a connection of its own, as the editor.
///
/// It sends `send` each `logs`'s events as they come, from the oldest event the game keeps. Each
/// `logs` sends, with events or none. It goes on until the game ends or the editor lets go
/// (`send`'s receiver dropping).
fn follow(session: &Session, send: &Sender<Vec<Value>>) {
    let connected = Client::connect(session, CLIENT, CONNECT)
        .and_then(|mut client| client.set_timeout(Some(FOLLOWING)).map(|()| client));
    let Ok(mut client) = connected else {
        return;
    };
    let mut params = json!({"wait_ms": FOLLOWING_MS});
    while let Ok(read) = client.call_as::<LogEvents>("logs", &params) {
        if send.send(read_events(&read)).is_err() {
            return;
        }
        params = json!({"from": read.next, "run": read.run, "wait_ms": FOLLOWING_MS});
    }
}

/// Parses a `logs` response into JSON events for the Logs panel, prepending a warning if the game
/// dropped events before this read.
pub(super) fn read_events(read: &LogEvents) -> Vec<Value> {
    let mut events = Vec::with_capacity(read.events.len() + usize::from(read.missed > 0));
    if read.missed > 0 {
        let plural = if read.missed == 1 { "event" } else { "events" };
        events.push(json!({
            "level": "WARN",
            "code": codes::EDITOR_LOGS_MISSED.as_str(),
            "missed": read.missed,
            "message": format!(
                "Missed {} log {plural} (dropped or too long to keep)",
                read.missed
            ),
        }));
    }
    events.extend(
        read.events
            .iter()
            .filter_map(|event| serde_json::from_str(event.get()).ok()),
    );
    events
}

/// Asks the game `session` names for the entity its view shows at each pixel `asks` gives, in turn.
///
/// It asks on a connection of its own, as the editor. If an entity is given, the pick looks within
/// that entity's model, as [`gg_api::Pick::within`] says. It sends `send` each answer with its
/// ticket, or why there's none. It goes on until the editor lets go (`asks`' sender dropping).
fn pick(
    session: &Session,
    asks: Receiver<(u64, [f64; 2], Option<EntityId>)>,
    send: &Sender<(u64, Result<gg_api::Picked, Failure>)>,
) {
    let mut connected = Client::connect(session, CLIENT, CONNECT)
        .and_then(|mut client| client.set_timeout(None).map(|()| client));
    for (ticket, at, within) in asks {
        let within = within.map(|id| id.to_string());
        let answer = match &mut connected {
            Ok(client) => client.call_as("pick", gg_api::Pick { at, within }),
            Err(failure) => Err(failure.clone()),
        };
        if send.send((ticket, answer)).is_err() {
            return;
        }
    }
}

/// Asks the game `session` names what shading took and made at each pixel of its view `asks`
/// gives, in turn, like `gg pixel` does.
///
/// It asks on a connection of its own, as the editor. The view is the one
/// the viewport shows. It sends `send` each answer with its ticket, or why there's none. It goes on
/// until the editor lets go (`asks`' sender dropping).
fn read_pixels(
    session: &Session,
    asks: Receiver<(u64, [f64; 2])>,
    send: &Sender<(u64, Result<Pixel, Failure>)>,
) {
    let mut connected = Client::connect(session, CLIENT, CONNECT)
        .and_then(|mut client| client.set_timeout(None).map(|()| client));
    for (ticket, at) in asks {
        let answer = match &mut connected {
            Ok(client) => {
                gg_api::pixel::read(|method, params| client.call(method, params), at, false)
            }
            Err(failure) => Err(failure.clone()),
        };
        if send.send((ticket, answer)).is_err() {
            return;
        }
    }
}

/// Connections to the game, each on its own thread so no frame waits for an answer.
///
/// - Requests go in order, and answers come back in order.
/// - One connection follows the game's log, like [`follow`]. Events come back as they're read,
///   each read's events together.
/// - Picks go to one connection, like [`pick`]. Each pick waits for a frame to read it. Answers
///   come back in order with their tickets.
/// - Readings go to one connection, like [`read_pixels`], in the same way. Each reading waits for
///   a frame for each capture.
pub(super) struct Talker {
    pub(super) asks: Sender<(String, Value)>,
    pub(super) answers: Receiver<(String, Result<Value, Failure>)>,
    pub(super) logged: Receiver<Vec<Value>>,
    pub(super) picks: Sender<(u64, [f64; 2], Option<EntityId>)>,
    pub(super) picked: Receiver<(u64, Result<gg_api::Picked, Failure>)>,
    pub(super) pixel_asks: Sender<(u64, [f64; 2])>,
    pub(super) pixels_read: Receiver<(u64, Result<Pixel, Failure>)>,
}

impl Talker {
    /// Connects to the game `session` names, as the editor.
    ///
    /// The editor is the author of the edits the game applies.
    fn connect(session: Session) -> Self {
        let (asks, asked) = mpsc::channel::<(String, Value)>();
        let (answer, answers) = mpsc::channel();
        let (log, logged) = mpsc::channel();
        let (picks, picking) = mpsc::channel();
        let (found, picked) = mpsc::channel();
        let (pixel_asks, pixel_reading) = mpsc::channel();
        let (read, pixels_read) = mpsc::channel();
        let followed = session.clone();
        crate::spawn_named("gg-ed-logs", move || follow(&followed, &log));
        let picker = session.clone();
        crate::spawn_named("gg-ed-pick", move || pick(&picker, picking, &found));
        let pixel_session = session.clone();
        crate::spawn_named("gg-ed-pixel", move || {
            read_pixels(&pixel_session, pixel_reading, &read);
        });
        crate::spawn_named("gg-ed-api", move || {
            let connected = Client::connect(&session, CLIENT, CONNECT)
                .and_then(|mut client| client.set_timeout(None).map(|()| client));
            let mut client = match connected {
                Ok(client) => client,
                Err(failure) => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the editor may have closed the run, and then nothing waits for the answer"
                    )]
                    let _ = answer.send(("hello".to_owned(), Err(failure)));
                    return;
                }
            };
            for (method, params) in asked {
                let result = client
                    .call(&method, params)
                    .map(|result| serde_json::from_str(result.get()).unwrap_or(Value::Null));
                if answer.send((method, result)).is_err() {
                    return;
                }
            }
        });
        Self {
            asks,
            answers,
            logged,
            picks,
            picked,
            pixel_asks,
            pixels_read,
        }
    }

    /// Sends request `method` with `params`. The answer comes back in `answers`.
    pub(super) fn ask(&self, method: &str, params: Value) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the game may have gone, and then nothing waits for the answer"
        )]
        let _ = self.asks.send((method.to_owned(), params));
    }

    /// Asks for the entity the game's view shows at `at`, within the model of `within`.
    ///
    /// `at` is in the view's pixels from its top left. The answer comes back in `picked` with
    /// `ticket`.
    pub(super) fn pick(&self, ticket: u64, at: [f64; 2], within: Option<EntityId>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the game may have gone, and then nothing waits for the answer"
        )]
        let _ = self.picks.send((ticket, at, within));
    }

    /// Asks what shading took and made at `at`, in the view's pixels from its top left.
    ///
    /// The answer comes back in `pixels_read` with `ticket`.
    pub(super) fn read_pixel(&self, ticket: u64, at: [f64; 2]) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the game may have gone, and then nothing waits for the answer"
        )]
        let _ = self.pixel_asks.send((ticket, at));
    }
}
