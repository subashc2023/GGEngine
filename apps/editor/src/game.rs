//! The editor's game layer: the project's game, run like an agent runs it, and every panel, menu
//! and control. The keys are in [`SHORTCUTS`](crate::shortcuts::SHORTCUTS).
//!
//! # The run
//!
//! - The editor runs `gg run --embedded` in the project's directory, with the gg of the editor's
//!   engine ([`crate::gg`]). It builds the game, patches in code edits, and restarts after other
//!   changes. With `--release-game`, it runs `gg run --release --embedded`: optimized, without
//!   patches.
//! - The editor closes `gg run`'s stdin as it ends or switches projects, and that ends the run.
//!   Only Don't Save writes `discard` first. Otherwise `gg run`
//!   keeps a snapshot of unsaved edits for recovery (`kept`), and the next run says so
//!   (`recoverable`).
//! - The prompt lists each recovery. Recover starts the run from the selected snapshot and
//!   leaves current unsaved edits for recovery too. Discard removes only the selection. Later
//!   leaves them all for the next launch.
//! - The game starts stopped (`--stopped`). Until Play, only edits, scene saves and File > New and
//!   Open change its world, the world as edited.
//! - The game renders offscreen. The Viewport shows the game's view from memory they share, as the
//!   tool API's `view` asks.
//!
//! # Panels and the title bar
//!
//! - Entities and Inspector show and edit the game's world through the API, as a remote
//!   [`Inspector`]. The Inspector shows an asset by the path the API's `assets` lists for its ID,
//!   listed again as the game's asset database changes ([`listing`]).
//! - Logs shows `gg run`'s events, build errors among them; the game's events, as the API's `logs`
//!   follows them; and what the game and the build print.
//! - Assets shows the asset root's files, and the ID files that `assets` lists with a problem.
//!   Textures, models and sounds show thumbnails ([`thumbnails`](crate::thumbnails)). A sound's
//!   file shows its spectrogram, to zoom through, listen to and paint, and Record records from
//!   the microphone ([`sound`](crate::sound)). [Scenes](crate::scenes). [Debugger](crate::debugger) shows the scripts.
//! - The view's Paint tool draws the picked tile map's tiles through the Inspector's link, from a
//!   palette of its sheet's cells over the view ([`paint`](crate::paint)).
//! - The title bar shows how the run goes. While a game serves, it also shows whether the game is
//!   stopped, playing or simulating, and paused. It learns that from the game's answers and from
//!   each frame of the view, which catches other clients' changes. A `status` every quarter second
//!   catches the open scene's changes, and a wait at a script's stop.
//! - The title bar's middle holds Play, Simulate, Stop and Step, then Render. Render path traces
//!   the view ([`overlay::show_run`]). While the game plays, the Play-only edits switch follows.
//! - Ctrl+P (Cmd+P) is Play, Pause and Resume, and Shift+F5 is Stop, as in the
//!   [`SHORTCUTS`](crate::shortcuts::SHORTCUTS).
//!
//! # The hub
//!
//! - Started outside a project, the editor shows the [`hub`] over its panels, unless it opens the
//!   latest project at start. File > Open Project shows the hub over the open project. Back
//!   returns.
//! - A project picked replaces the open one like a close does, asking first to save unsaved edits.
//!   The old run goes on ending as the new one starts. In the same project, the new run waits for
//!   the old one. The view is empty until the new game's first frame.
//!
//! # Play, Simulate and Stop
//!
//! They're Unreal's Play and Simulate In Editor. Switching between them is Unreal's Possess and
//! Eject.
//!
//! - Play plays a copy of the world as edited in its place, like the API's `play`, through the
//!   game's camera. The game gets all the view's input. The view's tools get only what lets go of
//!   what they hold.
//! - Simulate plays the copy through the editor's camera. The game gets no input.
//! - While the game plays, Simulate and the toolbar's camera switch swap the two, carrying on. The
//!   camera and the input move over, and the game lets go of what's held.
//! - Play from stopped plays a game paused before its stop in real time. While playing, Play is
//!   Pause. While paused, it is Resume.
//! - Step runs a tick while paused. While stopped, Step first plays the game paused, through the
//!   camera the view shows.
//! - What's edited while the game plays changes the world as edited too, so Stop keeps it. With
//!   Play-only edits on, it changes only the copy, like `gg set --play`, and Stop drops it. The
//!   Inspector says which.
//! - Stop ends the input at once and brings back the world as edited with its edits' history, like
//!   `stop`. The view goes to the editor's camera. The same happens at any client's `stop` with no
//!   Play clicked since.
//! - A game's Quit ([`Context::exit`]) in Play or Simulate stops the game, like Stop.
//! - While stopped, the camera switch shows the game's camera, as at start and after a New or an
//!   Open. The input stays the editor's. The view turns to the editor's camera once the editor's
//!   camera takes some input.
//! - Through the game's camera, the view frames the play area at the game's window's shape and
//!   UI size, fitted and centered. Cmd+scroll (Ctrl+scroll off macOS) or a pinch zooms it about
//!   the cursor, and the readout at the view's bottom right fits it again ([`zoom`]).
//!
//! # The cursor and the keys
//!
//! - In Play, a game can ask for the cursor grabbed, as the view's memory says. The editor then
//!   grabs the cursor while the view has the keys. The mouse's raw motion goes to the game.
//! - Shift+F1 lets go, as in Unreal, because a game may not let go itself. The game never gets
//!   F1's press. Escape is the game's, for example for its menu. A press in the view grabs again.
//!   Simulate and Stop let go.
//! - In Play, while the view has the keys, the game gets every key but Shift+F1 and Shift+F5. The
//!   File menu's and the Inspector's shortcuts and Ctrl+P act again once a panel has the keys, as
//!   after Shift+F1 and a click on it.
//! - Play, and Resume in Play, give the view the keys their click took. They also grab again what
//!   Shift+F1 let go of. A game that doesn't ask keeps a free cursor, for example for a menu it
//!   clicks.
//! - In Play, an outline round the view says it has the keys.
//! - The editor's camera grabs the cursor while it looks about, orbits or dollies
//!   ([`camera`](crate::camera)).
//!
//! # Picking and handles
//!
//! - A click in the view picks what the game's view shows there, as the API's `pick` finds it,
//!   except in Play. With Ctrl (Cmd on macOS) or Shift, the click adds it to what's picked, or
//!   takes it out.
//! - A click on a model picks its root. While the root or one of its nodes was picked last, a click
//!   picks the node there. So a second click goes into a model.
//! - Through the editor's camera, the [handles](crate::handles) at the entity picked last act on
//!   all those picked. They move, turn and scale each about its own origin. An entity under another
//!   picked one is carried by that one's drag. Move's and Rotate's handles go along the toolbar's
//!   space. Scale's go along the entity's own axes. With the toolbar's pivot at Group, the others
//!   picked turn and scale about the active pick's origin as one.
//! - Outside Play, while the view has the keys, Delete or Backspace deletes what's picked.
//! - The Entities panel's creates put a new root at the editor's camera's pivot.
//! - A drag is one edit, through the Inspector's link, and the Inspector's Edit menu undoes it. No
//!   handles show while an entity they'd move is a model's node, because the game refuses to change
//!   one.
//! - The view's bottom left names what's under the cursor.
//! - Pixel reads what shading took and made at the pixel clicked, through [`pixel`](gg_api::pixel),
//!   like `gg pixel`. It pauses a playing game for its captures. The numbers show beside the pixel
//!   until Escape, another reading or another tool.
//!
//! # The viewport and frame rate limits
//!
//! - Some editor state goes to the game as parts of its [`viewport`](crate::viewport) as the user
//!   changes it: the editor's camera, the pick's outline, the grid, the colliders' switch, what the
//!   view shows in place of its light, and the passes left out. The editor takes the parts another
//!   client, such as an agent, sets.
//! - The view's list shows the images the game's frame makes, after shading's parts. They come
//!   from the API's `images`, asked as the list opens.
//! - The title bar's settings limit the editor's frame rate, at the display's by default. They also
//!   limit the game's frame rate, as the viewport's `max_fps`, and set its render scale, as the
//!   viewport's `render_scale`. The editor takes both from another client too.
//! - The Performance panel shows the game's frames first, as each frame's memory carries them.
//!
//! # Drag and drop
//!
//! A texture, model, font or prefab dragged from Assets outlines the view while it's over the view.
//! Let go there, it makes an edit through the Inspector's link, by asset ID. The panels then show
//! the result picked.
//!
//! - A texture sets the texture of the sprite there, as `pick` finds it. A font sets the font of
//!   the text there. The Inspector shows a refusal, for example for an entity without one.
//! - A model becomes a root named after its file, where the cursor shows the grid's plane
//!   ([`landing`](Game::landing)).
//! - A prefab becomes a linked instance's root there. The game spawns its entities under it.
//!
//! # The File menu
//!
//! - It acts on the game's open scene through the API's `scene`. It never touches a scene file
//!   itself. Each request, and a close's status, goes once the Inspector has nothing waiting, so
//!   the game has the edits first.
//! - New empties the scene. Open opens one the OS's dialog picks, like a click in Scenes. Save
//!   saves the world as edited to its file. Save As saves it to one the dialog picks, and that file
//!   becomes the scene's file.
//! - The title bar names the open scene's file, marked while the game says it has unsaved edits.
//!   New, Open, Quit and the window's close then ask whether to save, discard, or cancel. While a
//!   game serves, a close first asks it for a status. Otherwise a close goes by the last status.
//! - A refusal shows in a message and in the Logs.

mod controls;
mod frames;
mod input;
mod listing;
mod logs;
mod picks;
mod project;
mod run;
mod scene;
mod zoom;

use std::collections::VecDeque;
use std::mem;
use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::InputEvent;
use gg_api::view::Reader;
use gg_engine::dock::Docked;
use gg_engine::egui::{self, ViewportCommand, ViewportId};
use gg_engine::inspector::InspectorLink;
use gg_engine::math::DVec3;
use gg_engine::{
    App, Context, DevUi, EntityId, Event, Inspector, Layer, PerfPanel, Viewpoint, Viewport,
};
use serde_json::{Value, json};
use tracing::warn;

use crate::assets::{Assets, Dragged};
use crate::codes;
use crate::debugger::Debugger;
use crate::file::{self, Item, Kept, Message};
use crate::handles::Sight;
use crate::hub::{self, Hub};
use crate::overlay::{self, Toolbar};
use crate::scenes::{self, Scenes};
use crate::shortcuts;
use crate::view::{self, ViewTools};
use crate::viewport::{Part, ViewportSync};
use frames::{Measures, Wants, wants};
use listing::Listing;
use logs::{Level, Logged, show_logs};
use picks::{Dropping, Found, PixelReading, along, picked};
use project::{Folders, folders};
use run::{ENDING, Line, PLACES, RunState, STATUS_EVERY, Talker};
use scene::{Action, Closing, Request};
use zoom::{Placed, Zoom};

/// Makes the editor of project `dir`, or else of the project the hub picks.
///
/// The hub finds projects in `workspace`, the engine's, if the editor runs in one. The game is
/// optimized if `release`. The side panels' widths fit the Inspector's vectors and the Entities
/// header in a 1920 by 1080 point window.
pub(crate) fn app(dir: Option<PathBuf>, workspace: Option<PathBuf>, release: bool) -> App {
    let app = App::new("Editor")
        .embeds_game()
        .custom_title_bar()
        .view_panel("Viewport")
        .window_size(1920, 1080);
    let app = app
        .dock("Inspector", Docked::RightOf("Viewport", 0.22))
        .dock("Entities", Docked::LeftOf("Viewport", 0.2))
        .dock("Scenes", Docked::Below("Entities", 0.5))
        .dock("Performance", Docked::Below("Inspector", 0.5))
        .dock("Logs", Docked::Below("Viewport", 0.32))
        .dock("Assets", Docked::With("Logs"))
        .dock("Debugger", Docked::With("Logs"));
    let inspector = Inspector::remote(CLIENT);
    let mut game = Game::new(dir, inspector.link());
    game.hub = Hub::new(workspace);
    game.release = release;
    app.layer(game).overlay(PerfPanel).overlay(inspector)
}

/// The client name the editor uses with the game, and the author of its edits.
const CLIENT: &str = "editor";

/// The widest the title bar's word on how the run goes gets, in points.
const STATUS: f32 = 280.0;

/// What the Entities and Inspector panels say while no project is open.
///
/// It replaces the message about waiting for the project's game.
const NO_PROJECT: &str = "No project is open: the hub opens one";

/// The editor's layer: the project's `gg run`, its connection to the game, and everything the
/// panels, title bar and File menu show of both.
struct Game {
    dir: Option<PathBuf>,
    release: bool,
    /// `gg run`, until it ends, with its stdin. The editor closes the stdin as the editor ends.
    run: Option<(Child, ChildStdin)>,
    /// The `gg run`s of earlier projects, each with its directory, until they've ended.
    ending: Vec<(PathBuf, Child)>,
    /// Whether this project's run waits to start until the run in its directory has ended.
    ///
    /// See [`start`](Self::start).
    waiting: bool,
    hub: Hub,
    /// The project a close under way opens instead of closing the editor.
    ///
    /// See [`switch_to`](Self::switch_to).
    switching: Option<PathBuf>,
    /// Each unanswered recovery, newest first. The prompt acts on only the selected one.
    recoverable: Vec<Kept>,
    selected_recovery: usize,
    /// The snapshot the run starts from: the edits a recovery restores.
    restore: Option<PathBuf>,
    lines: Receiver<Line>,
    /// The sender the threads reading `gg run`'s output share, until the run starts.
    send: Option<Sender<Line>>,
    talker: Option<Talker>,
    /// The view's tools. Their link is the Inspector's. Each pick's ticket is the next of
    /// `tickets`.
    view: ViewTools<u64, Found>,
    tickets: u64,
    /// The ticket of the pick at the cursor that waits for its answer. Only one waits at a time.
    hovering: Option<u64>,
    /// The latest texture or font let go over the view whose pick waits for its answer.
    dropping: Option<Dropping>,
    /// The Pixel tool's last reading, shown until Escape, another reading or another tool.
    pixel_reading: Option<PixelReading>,
    /// The answers to picks that came back since the last update, each with its ticket.
    answered: Vec<(u64, Option<Found>)>,
    viewport_sync: ViewportSync,
    /// What the editor's wanted parts of the viewport depended on as the last update left them, and
    /// the picks that update asked the Inspector for as the viewport's outline. A pick of none
    /// unpicks.
    wants: Wants,
    took_pick: Option<Vec<EntityId>>,
    /// The entity the Entities panel asked to frame, while the link doesn't place it yet.
    ///
    /// The link doesn't place a pick just made until a read of it comes.
    framing: Option<EntityId>,
    /// Whether the view's input went to the game, as the game was last told.
    ///
    /// See [`through`](Self::through). As the input stops going, the game lets go of what's held.
    /// As it starts, the game gets the cursor.
    told: bool,
    /// The last frame of the game's view the editor showed: its size, and what it was drawn from,
    /// if that projects.
    size: Option<[u32; 2]>,
    seen: Option<Viewpoint>,
    /// How the view frames the play area while it sees through the game's camera
    /// ([`zoom`]).
    zoom: Zoom,
    /// The size the game's window opens at, in points, as the last status said.
    window: Option<[u32; 2]>,
    /// Where this update placed the frame in the view, while it frames the play area.
    placed: Option<Placed>,
    /// The memory the game's view is shared through. Also, memory a `view` asked the game to share
    /// the view through instead, until the game answers.
    reader: Option<Reader>,
    asked: Option<Reader>,
    /// Whether the game refused a `view`. The editor asks for none until another game serves.
    refused: bool,
    /// The input the view got for the game since the last `input` sent, and whether that `input`
    /// is still to be answered.
    ///
    /// Only one `input` waits at a time, because the game answers one a frame.
    input: Vec<InputEvent>,
    inputting: bool,
    grab: Grab,
    run_state: RunState,
    /// The game's state as it last answered.
    ///
    /// The game counts as stopped until a game that serves answers, so nothing goes to it before.
    paused: bool,
    stopped: bool,
    /// Whether the editor's Stop waits for the game's answer, whatever it is.
    ///
    /// Until the answer comes, the view's input doesn't go to the game.
    stopping: bool,
    /// The `play`s the editor asked that the game hasn't answered yet.
    ///
    /// A stop answered meanwhile, to a request before them, leaves the view where the last click
    /// turned it.
    playing: u32,
    /// Where in the game's frames `paused` and `stopped` were last taken from: twice the frame
    /// for an answer given in it, plus 1 for the frame's own run, which comes after its answers.
    ///
    /// See [`take_run`](Self::take_run). 0 before any.
    run_at: u64,
    /// Whether a `status` waits for its answer, and when the last was asked.
    ///
    /// Only one waits at a time. The next waits until [`STATUS_EVERY`] after the last.
    statusing: bool,
    polled: Option<Instant>,
    logs: VecDeque<Logged>,
    /// None outside a project.
    assets: Option<Assets>,
    /// The game's assets, for the Inspector's names and the Assets panel's problems.
    listing: Listing,
    scenes: Option<Scenes>,
    folders: Option<Folders>,
    debugger: Debugger,
    /// Whether a game has served since the editor started.
    ///
    /// From then on, a close asks whether to save.
    served: bool,
    /// The open scene's file, as the asset root names it, and whether it has unsaved edits.
    ///
    /// The file is `None` while untitled. Both are as the game last answered. They are kept while
    /// no game serves, because `gg run` restarts the game.
    scene: Option<String>,
    unsaved: bool,
    /// The other scenes with unsaved edits, made as the game played them.
    ///
    /// A save writes them and a close loses them. New and Open leave them.
    also_unsaved: Vec<String>,
    scene_generation: Option<u64>,
    /// The last reload's diagnostic if it left this scene's prior values in use.
    reload_error: Option<String>,
    /// Whether the game's world has cells, as its last status said, and its cells.
    ///
    /// When the world has cells, a `cells` asked with each status reads them. The cells are as the
    /// last `cells` answered, for the Scenes panel.
    streams: bool,
    cells: Option<gg_api::WorldCells>,
    /// The File menu's `scene` request, until the game answers it.
    request: Option<Request>,
    /// Three steps of the save-first prompt.
    ///
    /// - `prompt`: while the prompt shows, what it asks whether to save unsaved edits before.
    /// - `then`: what the save its Save chose goes on to, once the game has saved the edits.
    /// - `due`: the File menu's item that the next UI chooses. An example is Save As for a Save the
    ///   game refused for an untitled scene, because Save As's dialog shows from the UI.
    prompt: Option<Action>,
    then: Option<Action>,
    due: Option<Item>,
    closing: Closing,
    /// Why the game, or the editor, refused the File menu's last request, until it's dismissed.
    message: Option<Message>,
    measures: Measures,
    /// The cap on the game's frames.
    ///
    /// It is what the settings' game frame rate limit last said, or what another client set.
    max_fps: Option<NonZeroU32>,
    /// The game's render scale, or `None` for the game's own.
    ///
    /// It is what the settings' game render scale last said, or what another client set.
    render_scale: Option<f32>,
    /// Whether edits made while the game plays change only the copy that plays (Play-only
    /// edits). It lasts across plays.
    play_only: bool,
}

/// The cursor's grab for the game, in Play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grab {
    /// Grabbed as the game asks, as the view's memory says.
    Asks,
    /// Shift+F1 let go of the cursor.
    ///
    /// This lasts until a press in the view, a click of Play or of Resume in Play, or until the
    /// input stops going to the game.
    Released,
}

impl Game {
    /// Makes the layer of the project in directory `dir`, or of no project.
    ///
    /// The view sees through the game's camera until the editor's camera adopts where it sees from.
    /// The tools pick and edit through `inspector`.
    fn new(dir: Option<PathBuf>, inspector: InspectorLink) -> Self {
        let (send, lines) = mpsc::channel();
        let mut toolbar = Toolbar::default();
        toolbar.adopt_world_camera();
        let mut view = ViewTools::new(inspector, toolbar);
        let wants = wants(&view);
        let folders = dir.as_deref().map(folders);
        view.paint.sheets.root = folders.as_ref().map(|folders| folders.root.clone());
        let assets = (folders.as_ref()).map(|folders| Assets::new(folders.root.clone()));
        let scenes = (folders.as_ref()).map(|folders| {
            let (root, scenes) = (folders.root.clone(), folders.scenes.clone());
            Scenes::new(root, scenes, folders.start.as_deref())
        });
        let debugger = Debugger::new(folders.as_ref().map(|folders| folders.root.clone()), CLIENT);
        Self {
            dir,
            release: false,
            run: None,
            ending: Vec::new(),
            waiting: false,
            hub: Hub::default(),
            switching: None,
            recoverable: Vec::new(),
            selected_recovery: 0,
            restore: None,
            lines,
            send: Some(send),
            talker: None,
            view,
            tickets: 0,
            hovering: None,
            dropping: None,
            pixel_reading: None,
            answered: Vec::new(),
            viewport_sync: ViewportSync::new(CLIENT),
            wants,
            took_pick: None,
            framing: None,
            told: false,
            size: None,
            seen: None,
            zoom: Zoom::default(),
            window: None,
            placed: None,
            reader: None,
            asked: None,
            refused: false,
            input: Vec::new(),
            inputting: false,
            grab: Grab::Asks,
            run_state: RunState::Building(None),
            paused: false,
            stopped: true,
            stopping: false,
            playing: 0,
            run_at: 0,
            statusing: false,
            polled: None,
            logs: VecDeque::new(),
            assets,
            listing: Listing::default(),
            scenes,
            folders,
            debugger,
            served: false,
            scene: None,
            unsaved: false,
            also_unsaved: Vec::new(),
            scene_generation: None,
            reload_error: None,
            streams: false,
            cells: None,
            request: None,
            prompt: None,
            then: None,
            due: None,
            closing: Closing::No,
            message: None,
            measures: Measures::default(),
            max_fps: None,
            render_scale: None,
            play_only: false,
        }
    }
}

impl Layer for Game {
    /// Reads the hub's projects and the toolbar's state, then opens a project.
    ///
    /// The project is the one the editor was started in, or else the latest if the hub skips to
    /// it. Otherwise no project opens, and the hub shows.
    fn attach(&mut self, cx: &mut Context) {
        self.hub.read(cx);
        self.view.toolbar.read(cx);
        match self.dir.clone() {
            Some(dir) => {
                self.hub.opened(&dir);
                self.hub.save(cx);
                self.start();
            }
            None => match self.hub.skip_to() {
                Some(latest) => self.switch(cx, latest, None),
                None => self.view.link.unreachable(NO_PROJECT),
            },
        }
    }

    fn update(&mut self, cx: &mut Context, dt: Duration) {
        // Earlier projects' runs may hold up this one's.
        (self.ending).retain_mut(|(_, child)| matches!(child.try_wait(), Ok(None)));
        if self.waiting {
            self.start();
        }
        // The game's logs come before `gg run`'s lines. A line may say the game has gone, which
        // lets go of what it logged.
        self.take_logged();
        self.take_lines();
        // The user's changes come before the game's answers change them, and before the camera
        // settles. Settling changes nothing the view shows.
        self.view.camera.update(dt);
        self.frame_asked();
        self.changes(wants(&self.view));
        // The settings' game frame rate limit caps the game, and their game render scale scales
        // it. Values another client set show in the settings.
        let max_fps = cx.game_max_fps();
        if max_fps != self.max_fps {
            self.max_fps = max_fps;
            self.viewport_sync.change(Part::MaxFps);
        }
        let render_scale = cx.game_render_scale();
        if render_scale != self.render_scale {
            self.render_scale = render_scale;
            self.viewport_sync.change(Part::RenderScale);
        }
        self.view.settle();
        self.take_answers();
        cx.set_game_max_fps(self.max_fps);
        cx.set_game_render_scale(self.render_scale);
        self.debugger.update();
        self.take_picks();
        self.take_readings();
        let scale = cx.scale() as f32;
        self.placed = (cx.view()).and_then(|view| self.framed(view.size, scale));
        match (self.placed, cx.view()) {
            (Some(placed), _) => self.fit(placed.size, placed.scale),
            (None, Some(view)) => self.fit(view.size, scale),
            (None, None) => {}
        }
        // The game's grab, only in Play: Stop or Simulate end what Shift+F1 did. Also the editor's
        // camera's grab.
        let through = self.through();
        if !through {
            self.grab = Grab::Asks;
        }
        let asked = self.reader.as_ref().is_some_and(Reader::cursor_grabbed);
        let games = through && self.grab == Grab::Asks && asked;
        cx.set_cursor_grabbed(games || self.view.camera.grabs());
        let picked = picked(&self.view.link);
        self.view.hold(picked.as_ref());
        self.view.link.playing(self.play_edits());
        self.view.link.create_at(Some(self.view.camera.pivot()));
        self.tell(cx.input().cursor(), cx.view());
        self.wants = wants(&self.view);
        if let Some(talker) = &self.talker {
            let wanted = self.wanted(cx.scale() as f32);
            if let Some(settings) = self.viewport_sync.ask(&wanted) {
                talker.ask("viewport", json!(settings));
            }
        }
        // Ask for the images the game's frame makes as the list of what the view shows opens.
        if mem::take(&mut self.view.toolbar.ask_images)
            && let Some(talker) = &self.talker
        {
            talker.ask("images", Value::Null);
        }
        if let Some(talker) = &self.talker
            && !self.input.is_empty()
            && !self.inputting
        {
            let events = mem::take(&mut self.input);
            talker.ask("input", json!({ "events": events }));
            self.inputting = true;
        }
        // Take the frame after sending the viewport and the input. The game starts its next frame
        // as the editor takes this one, and draws it with what came before. When they were sent
        // after the take, a steadily moving camera showed the previous frame's viewpoint in a third
        // of the game's frames, and twice the step in the next.
        self.take_frame(cx);
        cx.place_pixels(self.placed.map(|placed| (placed.at, placed.shown)));
        let driving = !self.view.toolbar.world_camera();
        self.view.shown = self.seen.filter(|_| driving);
        // A script stopped at a breakpoint can't answer `status` or save, so a close waiting on
        // either settles from the last status.
        let waiting_close = matches!(self.closing, Closing::Checking(_))
            || (self.closing == Closing::Prompting && self.prompt.is_none());
        if waiting_close && self.debugger.stopped() {
            self.request = None;
            self.then = None;
            self.due = None;
            self.settle_close();
        }
        // The File menu's request and a close's status wait for the game to answer the Inspector's
        // edits, so the game has the edits first. The edits go on a connection of their own.
        let idle = self.view.link.idle();
        if let Some(talker) = &self.talker
            && let Some(request) = &mut self.request
            && !request.sent
            && idle
        {
            talker.ask("scene", json!(request.scene));
            request.sent = true;
        }
        let checking = self.closing == Closing::Checking(false) && idle;
        if let Some(talker) = &self.talker
            && !self.statusing
            && (checking
                || self
                    .polled
                    .is_none_or(|asked| asked.elapsed() >= STATUS_EVERY))
        {
            talker.ask("status", Value::Null);
            // The world's cells, for the Scenes panel.
            if self.streams {
                talker.ask("cells", Value::Null);
            }
            self.statusing = true;
            self.polled = Some(Instant::now());
            if checking {
                self.closing = Closing::Checking(true);
            }
        }
        self.ask_assets();
    }

    /// Routes events as [`route`](Game::route) says.
    ///
    /// It vetoes a close of the editor until the close is granted, as [`close`](Game::close) says.
    /// A switch under way becomes the close.
    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        if *event == Event::CloseRequested {
            self.switching = None;
            return self.close();
        }
        let reading = view::reading(cx, self.screen(cx.view()));
        self.route(event, &reading, cx.view())
    }

    fn dev_ui(&mut self, cx: &mut Context, ui: &mut DevUi<'_>) {
        let files = self.files();
        let projects = self.closing == Closing::No && self.prompt.is_none() && !self.hub_shows();
        let (mut clicked, mut to_hub) = (None, false);
        ui.menu("File", |ui| {
            ui.add_enabled_ui(files, |ui| {
                for item in Item::MENU {
                    let shortcut = ui.ctx().format_shortcut(&item.shortcut());
                    let button = egui::Button::new(item.label()).shortcut_text(shortcut);
                    if ui.add(button).clicked() {
                        clicked = Some(item);
                    }
                }
            });
            ui.separator();
            let open = ui.add_enabled(projects, egui::Button::new("Open Project..."));
            let tip = "Show the projects, to open another in this one's place";
            to_hub = open.on_hover_text(tip).clicked();
            ui.separator();
            if ui.button("Quit").clicked() {
                ui.ctx()
                    .send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
            }
        });
        if to_hub {
            self.hub.asked = true;
        }
        // The hub shows over the panels. They go on showing the open project behind it.
        if self.hub_shows() {
            let current = self.dir.clone();
            let hub = &mut self.hub;
            match ui.cover(|ui| hub.show(ui, current.as_deref())) {
                Some(hub::Chosen::Open(dir)) => self.switch_to(dir),
                Some(hub::Chosen::Browse) => self.browse(cx),
                Some(hub::Chosen::Folder(start)) => self.pick_folder(cx, start.as_deref()),
                Some(hub::Chosen::Back) => self.hub.asked = false,
                None => {}
            }
            self.hub.save(cx);
        }
        // The shortcuts work whichever panel has the keys, except while the game has them in Play.
        // The Inspector, an overlay, draws after this and leaves them too. What's chosen is done
        // once the menu is drawn, because Open and Save As show a dialog. The dialog takes the
        // context and blocks the frame.
        self.view.keys = ui.view_focused();
        let keys = self.editor_keys(self.view.keys);
        self.view.link.leave_keys(!keys);
        let pressed = keys
            .then(|| (ui.egui()).input_mut(|input| file::shortcut(&mut input.events)))
            .flatten();
        let run_key = (ui.egui()).input_mut(|input| shortcuts::run_key(&mut input.events, keys));
        let chosen = clicked.or(pressed.filter(|_| files));
        if let Some(item) = self.due.take().or(chosen) {
            self.choose(cx, item);
        }
        let (label, mode) = (self.label(), self.mode());
        let unsaved = if self.unsaved {
            ", with unsaved edits"
        } else {
            ""
        };
        let scene = self.scene_label().map(|scene| {
            let tip = match &self.scene {
                Some(file) => format!("The open scene, {file}{unsaved}"),
                None => format!("The open scene, which has no file yet{unsaved}"),
            };
            let tip = match &self.reload_error {
                Some(code) => format!(
                    "{tip}\n[{code}] Reload failed. The last applied scene is still in use."
                ),
                None => tip,
            };
            let tip = match self.also_unsaved.is_empty() {
                true => tip,
                false => format!("{tip}\nAlso unsaved: {}", self.also_unsaved.join(", ")),
            };
            (scene, tip)
        });
        let (paused, serves, play_only) = (self.paused, self.talker.is_some(), self.play_only);
        let traced = self.view.toolbar.view_mode == Some(gg_api::ViewMode::PathTraced);
        // None of this shows over the hub, where the bar shows the title.
        let bar = !self.hub_shows();
        let title_bar = |ui: &mut egui::Ui| {
            if let Some((scene, tip)) = scene {
                ui.label(scene).on_hover_text(tip);
            }
            // Cut short, whole under the pointer: why a run ended can be longer than the bar, and
            // would push the controls out of it.
            let status = egui::WidgetText::from(egui::RichText::new(&label).weak());
            let cut = Some(egui::TextWrapMode::Truncate);
            let status = status.into_galley(ui, cut, STATUS, egui::TextStyle::Body);
            let elided = status.elided;
            let status = ui.label(status);
            if elided {
                status.on_hover_text(label);
            }
            ui.add_space(8.0);
            let run = |ui: &mut egui::Ui| overlay::show_run(ui, mode, paused, traced, play_only);
            let clicked = ui.add_enabled_ui(serves, run);
            clicked.inner
        };
        let clicked = bar.then(|| ui.title_bar(title_bar)).flatten().flatten();
        let keyed = || run_key.and_then(|does| self.run_clicked(does));
        // The click's press, off the view, took the keys Play gives the view.
        if let Some(clicked) = clicked.or_else(keyed)
            && self.click(clicked)
        {
            ui.focus_view();
        }
        // A click on a scene is handled after the menus' choices, like a File menu New.
        let (open, unsaved, enabled) = (self.scene.clone(), self.unsaved, self.files());
        let (scenes, cells) = (&mut self.scenes, self.cells.as_ref());
        let mut chosen = None;
        ui.panel("Scenes", |ui| match scenes {
            Some(scenes) => chosen = scenes.show(ui, open.as_deref(), unsaved, enabled, cells),
            None => {
                ui.weak("Not in a game's project");
            }
        });
        match chosen {
            Some(scenes::Chosen::Open(path)) => self.open(path),
            Some(scenes::Chosen::New) => self.act(Action::New),
            Some(scenes::Chosen::Frame(center, radius)) => {
                (self.view.camera).frame_sphere(DVec3::from_array(center), radius);
            }
            None => {}
        }
        let assets = &mut self.assets;
        ui.panel("Assets", |ui| match assets {
            Some(assets) => assets.show(ui, cx),
            None => {
                ui.weak("Not in a game's project");
            }
        });
        let debugger = &mut self.debugger;
        ui.panel("Debugger", |ui| debugger.show(ui));
        // What's held over the view counts as over it, unlike egui's hover while another widget
        // drags. So the corner names what would take the drop.
        let view = ui.view();
        let held = self.talker.is_some()
            && (view.as_ref()).is_some_and(|view| view.dnd_hover_payload::<Dragged>().is_some());
        if let Some(response) = &view {
            self.take_drop(ui.egui(), response, cx.view(), cx.scale() as f32);
        }
        let logs = &self.logs;
        ui.panel("Logs", |ui| show_logs(ui, logs));
        // What the game's view shows under the cursor. A pick is asked as each comes back, and the
        // latest answer's find is painted over the handles.
        let placing = self.placing(cx.view());
        let over = view.filter(|view| view.hovered() || held);
        let at = over.and(cx.input().cursor());
        self.view.hover.see(at.is_some(), &self.answered);
        if let Some(at) = at
            && self.hovering.is_none()
        {
            // Pick like a click there would.
            self.hovering = self.ask_pick(placing.at(at), self.view.link.picked());
            self.view.hover.ask(self.hovering);
        }
        let name = self.view.hover.under().map(|found| found.name);
        // Where the frame shows in this frame's render of the view.
        let pixels = (ui.viewport().zip(self.size)).map(|(view, size)| Viewport {
            origin: view.origin,
            size,
        });
        let scale = cx.scale() as f32;
        let sight = (self.view.shown.zip(pixels))
            .and_then(|(viewpoint, pixels)| Sight::new(viewpoint, pixels, scale));
        let picked = picked(&self.view.link);
        let alt = view::alt_down(cx.input());
        self.view.paint(ui, sight, alt, picked.as_ref(), name);
        if let Some(view) = ui.view() {
            if let Some(pixel_reading) = &self.pixel_reading {
                let points = ui.egui().pixels_per_point();
                let [x, y] = pixel_reading.at.map(|axis| axis as f32 / points);
                let at = egui::Pos2::new(x, y);
                let text = overlay::pixel_text(pixel_reading.answer.as_ref());
                overlay::pixel_readout(ui.egui(), &view, at, text);
            }
            // In Play the keys are the game's.
            if self.through() && ui.view_focused() {
                overlay::outline_view(ui.egui(), &view);
            }
        }
        // The palette loads the picked map's sheet from the project's asset root.
        let root = self.folders.as_ref().map(|folders| &folders.root);
        if self.view.paint.sheets.root.as_ref() != root {
            self.view.paint.sheets.root = root.cloned();
        }
        self.view
            .overlay(ui, self.screen(cx.view()), picked.as_ref());
        self.show_zoom(ui, cx.view(), cx.scale() as f32);
        self.view.toolbar.save(cx);
        // Tell the game how Play, Simulate, Stop and the toolbar's switch went.
        self.tell(cx.input().cursor(), cx.view());
        if let Some(action) = &self.prompt {
            let (title, text) = self.asks(action);
            let save_mode = self.prompt_save_mode(action);
            if let Some(choice) = file::prompt(ui.egui(), &title, &text, save_mode) {
                self.answer(choice);
            }
        }
        if let Some(message) = &self.message
            && message.show(ui.egui())
        {
            self.message = None;
        }
        // Edits an earlier run kept, offered once nothing else asks.
        let asking = self.prompt.is_some() || self.message.is_some();
        if !asking
            && self.closing == Closing::No
            && !self.hub_shows()
            && !self.recoverable.is_empty()
        {
            match file::recovery(ui.egui(), &self.recoverable, &mut self.selected_recovery) {
                Some(file::Recovery::Recover) => self.recover(cx),
                Some(file::Recovery::Discard) => self.discard_kept(),
                Some(file::Recovery::Later) => {
                    self.recoverable.clear();
                    self.selected_recovery = 0;
                }
                None => {}
            }
        }
        // A close granted (or kept for recovery): a switch to another project goes now. Otherwise
        // the editor's close is made again to go ahead.
        if self.closing.closes() {
            match self.switching.take() {
                Some(dir) => self.switch(cx, dir, None),
                None => ui
                    .egui()
                    .send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close),
            }
        }
    }

    /// Closes `gg run`'s stdin, and that ends the game and the run.
    ///
    /// Only Don't Save writes `discard`. Otherwise `gg run` checks for unsaved edits as it stops
    /// the game, including edits made after the editor's last status or save.
    ///
    /// While a game serves, waits for the end (and any earlier projects' runs still ending) for at
    /// most [`ENDING`], killing and reaping any that outlast it. It doesn't wait for a build under
    /// way, because `gg run` finishes the build first. Then logs what it measured of the view's
    /// frames.
    fn detach(&mut self, _: &mut Context) {
        let serves = self.talker.is_some();
        let discard = self.discards();
        self.disconnect();
        let mut waiting: Vec<Child> = self.ending.drain(..).map(|(_, child)| child).collect();
        let current = self.end_run(discard);
        if serves && let Some(child) = current {
            waiting.push(child);
        }
        wait_or_kill(waiting, ENDING);
        self.measures.report();
    }
}

impl Game {
    /// How the unsaved-edits prompt offers its first action for `action`.
    ///
    /// On close while no game serves, offers "Keep for recovery" instead of a disabled Save. While
    /// stopped at a breakpoint, keeps Save disabled so the user knows to resume before saving.
    pub(super) fn prompt_save_mode(&self, action: &Action) -> file::SaveMode<'static> {
        if self.talker.is_none() {
            if *action != Action::Close {
                return file::SaveMode::Waiting;
            }
            file::SaveMode::KeepForRecovery(
                "Close without discarding the snapshot so the next launch can recover these edits",
            )
        } else if let Some(why) = self.save_disabled() {
            file::SaveMode::Disabled(why)
        } else {
            file::SaveMode::Enabled
        }
    }

    /// Why the unsaved-edits prompt can't offer Save, or `None` when it can.
    pub(super) fn save_disabled(&self) -> Option<&'static str> {
        if self.talker.is_none() {
            Some("The game is restarting: none serves to save it")
        } else if self.debugger.stopped() {
            Some("A script is stopped at a breakpoint: resume it to save")
        } else {
            None
        }
    }

    /// Whether the unsaved-edits prompt offers Save: a game serves and isn't stopped in a script.
    pub(super) fn prompt_saves(&self) -> bool {
        self.save_disabled().is_none()
    }
}

/// Waits up to `within` for `waiting` to exit, killing and reaping any child still running past
/// that deadline.
fn wait_or_kill(mut waiting: Vec<Child>, within: Duration) {
    let start = Instant::now();
    while !waiting.is_empty() {
        waiting.retain_mut(|child| match child.try_wait() {
            Ok(Some(_)) => false,
            Ok(None) => true,
            Err(error) => {
                warn!(
                    code = codes::EDITOR_RUN.as_str(),
                    "can't wait for `gg run`: {error}"
                );
                false
            }
        });
        if waiting.is_empty() {
            break;
        }
        if start.elapsed() >= within {
            warn!(
                code = codes::EDITOR_RUN.as_str(),
                "`gg run` didn't end within {} s of the editor's",
                within.as_secs()
            );
            for mut child in waiting {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the child may have exited just before kill"
                )]
                let _ = child.kill();
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "best-effort reap as the editor exits"
                )]
                let _ = child.wait();
            }
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod detach_tests {
    use super::*;

    /// A clean last status can miss an edit made just before a rebuild.
    #[test]
    fn pending_close_preserves_recovery_across_disconnect() {
        for closing in [
            Closing::Checking(false),
            Closing::Checking(true),
            Closing::Prompting,
        ] {
            let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
            game.served = true;
            game.unsaved = false;
            game.closing = closing;
            assert!(!game.discards(), "before disconnect with {closing:?}");
            game.disconnect();
            assert_eq!(game.closing, Closing::Kept);
            assert!(!game.discards(), "after disconnect with {closing:?}");
        }
    }

    /// Only an explicit Don't Save sends `discard` on either shutdown path.
    #[cfg(unix)]
    #[test]
    fn detach_and_switch_discard_only_on_request() {
        use std::io::Read;
        use std::process::{Command, Stdio};

        let make_game = |closing: Closing| {
            let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
            let (asks, _asked) = mpsc::channel();
            let (_answer, answers) = mpsc::channel();
            let (_, logged) = mpsc::channel();
            let (picks, _picking) = mpsc::channel();
            let (_found, picked) = mpsc::channel();
            let (pixel_asks, _pixel_reading) = mpsc::channel();
            let (_read, pixels_read) = mpsc::channel();
            game.talker = Some(Talker {
                asks,
                answers,
                logged,
                picks,
                picked,
                pixel_asks,
                pixels_read,
            });
            game.served = true;
            game.unsaved = false;
            game.closing = closing;
            let mut child = Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("cat runs");
            let stdin = child.stdin.take().expect("piped");
            let stdout = child.stdout.take().expect("piped");
            game.run = Some((child, stdin));
            (game, stdout)
        };

        let mut cx = Context::seeded(1);
        for (closing, expected) in [
            (Closing::Checking(false), ""),
            (Closing::Checking(true), ""),
            (Closing::Prompting, ""),
            (Closing::Kept, ""),
            (Closing::Discard, "discard\n"),
        ] {
            // Game::detach
            let (mut game, mut stdout) = make_game(closing);
            let prior = Command::new("true").spawn().expect("true runs");
            game.ending.push((PathBuf::from("prior"), prior));
            game.detach(&mut cx);
            assert!(game.ending.is_empty(), "ending drained on detach");
            let mut read = String::new();
            stdout.read_to_string(&mut read).expect("read");
            assert_eq!(read, expected, "detach with {closing:?}");

            // Game::switch
            let (mut game, mut stdout) = make_game(closing);
            let other = std::env::temp_dir().join("gg-editor-no-such-project-audit");
            game.switch(&mut cx, other, None);
            let mut read = String::new();
            stdout.read_to_string(&mut read).expect("read");
            assert_eq!(read, expected, "switch with {closing:?}");
            let (_, mut ending) = game.ending.pop().expect("ending");
            assert!(ending.wait().expect("reaped").success());
        }
    }

    /// `wait_or_kill` kills and reaps hung children once the deadline passes instead of leaking
    /// them.
    #[cfg(unix)]
    #[test]
    fn wait_or_kill_kills_and_reaps_children_past_deadline() {
        use std::process::Command;

        let children: Vec<Child> = (0..2)
            .map(|_| Command::new("sleep").arg("60").spawn().expect("sleep runs"))
            .collect();
        let start = Instant::now();
        wait_or_kill(children, Duration::from_millis(50));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out waiting: {:?}",
            start.elapsed()
        );
    }
}

#[cfg(test)]
mod tests;
