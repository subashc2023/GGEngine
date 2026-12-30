//! The hub: the editor's start screen.
//!
//! It shows over the panels while no project is open, or when File > Open Project asks for it. Its
//! Back returns to the open project. It's Unity Hub as a screen over the editor, instead of a
//! launcher.
//!
//! - Cards of the projects it knows. A click opens one. The cards show the projects opened lately,
//!   latest first, then the rest of the engine's workspace's projects.
//! - A search through them.
//! - Open: the OS's dialog picks a project elsewhere by its manifest.
//! - New Project: `gg new` makes a game in a folder the OS's dialog picks, starting at the
//!   workspace's games. Inside the engine's workspace, the game is a member in its games folder.
//!   Elsewhere it's a game of its own, built against the engine typed. The engine typed starts as
//!   the editor's.
//! - Whether the editor opens the latest project as it starts, skipping the hub.
//!
//! The editor keeps the projects opened, and that choice, per user across runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gg_api::{Failure, Project};
use gg_engine::egui::{
    self, Align, Align2, Button, Color32, CornerRadius, CursorIcon, FontFamily, Key, Label, Layout,
    Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextStyle, TextWrapMode,
    UiBuilder, WidgetText, pos2, vec2,
};
use gg_engine::{BOLD, Context};
use serde_json::{Value, json};
use tracing::warn;

use crate::codes;

/// Where [`Context::read_state`] keeps the projects.
const FILE: &str = "projects.json";
/// The most projects it keeps. Past this, the one opened longest ago goes.
const KEPT: usize = 16;
/// How long a listing lasts before the projects are listed again.
/// Listing again shows a project made or removed elsewhere.
const RELIST: Duration = Duration::from_secs(1);
/// The widest the hub's column gets, and the least room around it, in points.
const WIDTH: f32 = 760.0;
const MARGIN: f32 = 32.0;
/// A project's card: how tall it is, how far its avatar and text are from its edges, and the side
/// of its avatar, in points.
const CARD: f32 = 64.0;
const INSET: f32 = 12.0;
const AVATAR: f32 = 40.0;
/// The width of a card's right side: when its project was opened, and where it starts.
const ASIDE: f32 = 200.0;
/// The height of the header's buttons and of the form's fields and buttons, and the padding at
/// their text's sides, in points. They're the screen's main controls, so they're larger than a
/// panel's.
const BUTTON: f32 = 32.0;
const FIELD: f32 = 28.0;
const PADDING: f32 = 14.0;
/// The form's margin and the gap between its rows, in points.
const FORM: f32 = 16.0;
const FORM_APART: f32 = 12.0;
/// The width of the form's labels, so its fields line up.
const LABELS: f32 = 64.0;
/// The avatars' colors. A project's color is chosen by its name.
const AVATARS: [Color32; 8] = [
    Color32::from_rgb(0x4c, 0x8d, 0xf6),
    Color32::from_rgb(0x8b, 0x5c, 0xf6),
    Color32::from_rgb(0xec, 0x48, 0x99),
    Color32::from_rgb(0xf5, 0x9e, 0x0b),
    Color32::from_rgb(0x10, 0xb9, 0x81),
    Color32::from_rgb(0x06, 0xb6, 0xd4),
    Color32::from_rgb(0xef, 0x44, 0x44),
    Color32::from_rgb(0x84, 0xcc, 0x16),
];

#[derive(Debug, PartialEq)]
pub enum Chosen {
    /// Open the project in this folder.
    Open(PathBuf),
    /// Pick a project's manifest with the OS's dialog, and open its folder.
    Browse,
    /// Pick New Project's folder with the OS's dialog, starting here, for [`Hub::make_in`].
    Folder(Option<PathBuf>),
    /// Hide the hub and go back to the open project.
    Back,
}

#[derive(Default)]
pub struct Hub {
    kept: Kept,
    /// Whether `kept` changed since it was last saved.
    changed: bool,
    /// The engine's workspace, if the editor runs in one. Its `games` folder holds projects and
    /// gets those `gg new` makes.
    workspace: Option<PathBuf>,
    /// `None` until the first background scan finishes. Refreshed in the background after
    /// [`RELIST`], or when `kept` or `current` changes.
    listed: Option<Listed>,
    /// Cached `(raw, canonical)` pair for `current`, computed by the background scanner so
    /// [`show`](Self::show) never calls `fs::canonicalize` on the UI thread.
    current_canonical: Option<(PathBuf, PathBuf)>,
    /// Last `current` path sent to the background scanner.
    last_current: Option<PathBuf>,
    /// Monotonic scan generation; results from older generations are dropped.
    generation: u64,
    /// Generation currently running on the background scanner, if any.
    in_flight: Option<u64>,
    /// Whether inputs changed since the last scan was dispatched.
    dirty: bool,
    /// Channels to the `"editor-hub"` background scanner thread, spawned lazily on first scan.
    /// Dropping it lets the worker exit without blocking `Drop`.
    worker: Option<HubWorker>,
    search: String,
    /// The New Project form, while it shows.
    making: Option<Making>,
    /// Why the last project picked couldn't open, until another opens or the message is dismissed.
    refused: Option<String>,
    /// Whether File > Open Project shows the hub over the open project.
    pub asked: bool,
}

struct HubWorker {
    req_tx: Sender<ScanReq>,
    res_rx: Receiver<ScanRes>,
}

struct ScanReq {
    generation: u64,
    kept: Kept,
    workspace: Option<PathBuf>,
    current: Option<PathBuf>,
    ctx: Option<egui::Context>,
}

struct ScanRes {
    generation: u64,
    listed: Listed,
    current_canonical: Option<(PathBuf, PathBuf)>,
}

/// What the editor keeps of the projects per user: those opened, latest first, and whether it opens
/// the latest as it starts.
#[derive(Clone, Debug, Default, PartialEq)]
struct Kept {
    opened: Vec<Opened>,
    skip: bool,
}

/// A project opened, by folder, and when, in seconds since the Unix epoch.
#[derive(Clone, Debug, PartialEq)]
struct Opened {
    dir: PathBuf,
    at: u64,
}

/// The projects as last listed: those opened, latest first, then the workspace's others, by game
/// name.
struct Listed {
    at: Instant,
    recent: Vec<Shown>,
    workspace: Vec<Shown>,
}

struct Shown {
    /// Its folder, and the folder as the file system finds it ([`found`]).
    /// The found folder picks out the open project's card without asking the file system each
    /// frame.
    dir: PathBuf,
    found: PathBuf,
    /// Its game's name from its manifest, or its folder's name if the manifest doesn't read.
    name: String,
    /// Its manifest, or why it doesn't read.
    project: Result<Project, Failure>,
    /// When last opened, if kept.
    opened: Option<u64>,
}

/// The New Project form. While `gg new` runs, it holds what the run will send: the folder made, or
/// why none was.
struct Making {
    name: String,
    place: Option<Place>,
    /// The engine, as `gg new --engine` takes it: an engine checkout's folder, or a git URL at a
    /// revision.
    engine: String,
    run: Option<Receiver<Result<PathBuf, String>>>,
    failed: Option<String>,
}

/// Where New Project makes its game: the folder picked, and the engine's workspace it's in, if any.
///
/// The workspace is found once, when the folder is picked ([`workspace`]). In a workspace, `gg new`
/// makes a member in the workspace's games folder, whichever of its folders was picked. Elsewhere
/// it makes a game of its own in the folder.
struct Place {
    folder: PathBuf,
    workspace: Option<PathBuf>,
}

impl Making {
    /// The form as it opens: no name, the game made in `workspace`'s games folder if any, and the
    /// editor's engine.
    fn new(workspace: Option<&Path>) -> Self {
        let games = workspace.map(|workspace| workspace.join("games"));
        Self {
            name: String::new(),
            place: games.map(Place::new),
            engine: crate::engine().display().to_string(),
            run: None,
            failed: None,
        }
    }

    /// Whether the form has what `gg new` needs, except the name: a folder, and for a game of its
    /// own, an engine.
    fn ready(&self) -> bool {
        let place = self.place.as_ref();
        place.is_some_and(|place| place.workspace.is_some() || !self.engine.trim().is_empty())
    }

    /// `gg new` for the form, run in the folder picked, like [`crate::gg`] runs gg. `None` while no
    /// folder is picked.
    fn command(&self) -> Option<Command> {
        let place = self.place.as_ref()?;
        let mut command = crate::gg(&place.folder);
        command.args(["new", &self.name]).stdin(Stdio::null());
        if place.workspace.is_none() {
            command.args(["--engine", self.engine.trim()]);
        }
        Some(command)
    }
}

impl Place {
    fn new(folder: PathBuf) -> Self {
        let workspace = workspace(Some(&folder), None);
        Self { folder, workspace }
    }

    /// Where the game's folder goes: its workspace's games, or the folder picked.
    fn dir(&self) -> PathBuf {
        match &self.workspace {
            Some(workspace) => workspace.join("games"),
            None => self.folder.clone(),
        }
    }
}

impl Kept {
    /// What file `text` holds, as far as it reads. It leaves out a project without a folder or a
    /// time.
    fn parse(text: &str) -> serde_json::Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        let opened = value["opened"].as_array().into_iter().flatten();
        let opened = opened.filter_map(|opened| {
            let dir = PathBuf::from(opened["dir"].as_str()?);
            Some(Opened {
                dir,
                at: opened["at"].as_u64()?,
            })
        });
        Ok(Self {
            opened: opened.collect(),
            skip: value["skip"].as_bool().unwrap_or(false),
        })
    }

    /// Its file's text, for [`parse`](Self::parse). Folders whose paths aren't Unicode are left
    /// out: JSON can't hold them.
    fn text(&self) -> String {
        let opened = self
            .opened
            .iter()
            .filter_map(|opened| Some(json!({"dir": opened.dir.to_str()?, "at": opened.at})));
        let value = json!({"opened": opened.collect::<Vec<_>>(), "skip": self.skip});
        format!("{value:#}\n")
    }

    /// Notes `dir` opened `at`. It goes first, and the oldest goes past [`KEPT`].
    fn open(&mut self, dir: &Path, at: u64) {
        self.opened.retain(|opened| !same(&opened.dir, dir));
        self.opened.insert(
            0,
            Opened {
                dir: dir.to_owned(),
                at,
            },
        );
        self.opened.truncate(KEPT);
    }
}

impl Hub {
    /// The hub for `workspace`, keeping no projects until it [`read`](Self::read)s them.
    ///
    /// Spawns the `"editor-hub"` background scanner thread and starts the initial scan immediately.
    pub fn new(workspace: Option<PathBuf>) -> Self {
        let mut hub = Self {
            workspace,
            dirty: true,
            ..Self::default()
        };
        hub.request_scan(None, None);
        hub
    }

    /// Spawns the `"editor-hub"` background scanner thread on first use.
    fn ensure_worker(&mut self) -> &HubWorker {
        self.worker.get_or_insert_with(|| {
            let (req_tx, req_rx) = mpsc::channel::<ScanReq>();
            let (res_tx, res_rx) = mpsc::channel::<ScanRes>();
            crate::spawn_named("editor-hub", move || {
                while let Ok(mut req) = req_rx.recv() {
                    while let Ok(newer) = req_rx.try_recv() {
                        req = newer;
                    }
                    let listed = list(&req.kept, req.workspace.as_deref(), Instant::now());
                    let current_canonical = req.current.map(|dir| {
                        let canonical = found(&dir);
                        (dir, canonical)
                    });
                    let ctx = req.ctx;
                    let res = ScanRes {
                        generation: req.generation,
                        listed,
                        current_canonical,
                    };
                    if res_tx.send(res).is_err() {
                        break;
                    }
                    if let Some(ctx) = ctx {
                        ctx.request_repaint();
                    }
                }
            });
            HubWorker { req_tx, res_rx }
        })
    }

    /// Dispatches a new background scan generation and records it in flight.
    fn request_scan(&mut self, current: Option<&Path>, ctx: Option<egui::Context>) {
        self.generation = self.generation.wrapping_add(1);
        self.dirty = false;
        self.last_current = current.map(Path::to_owned);
        self.in_flight = Some(self.generation);
        let req = ScanReq {
            generation: self.generation,
            kept: self.kept.clone(),
            workspace: self.workspace.clone(),
            current: self.last_current.clone(),
            ctx,
        };
        if self.ensure_worker().req_tx.send(req).is_err() {
            self.worker = None;
            self.in_flight = None;
        }
    }

    /// Applies one scan result if its generation matches the latest dispatched request.
    fn apply_result(&mut self, res: ScanRes) {
        if res.generation != self.generation {
            return;
        }
        self.in_flight = None;
        self.listed = Some(res.listed);
        self.current_canonical = res.current_canonical;
    }

    /// Drains ready results from the background scanner without blocking.
    fn poll_results(&mut self) {
        while let Some(worker) = self.worker.as_ref() {
            match worker.res_rx.try_recv() {
                Ok(res) => self.apply_result(res),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.in_flight = None;
                    break;
                }
            }
        }
    }

    /// Waits with a bounded poll until the latest background scan has landed. For tests.
    #[cfg(test)]
    pub(crate) fn wait_for_scan(&mut self) {
        if self.dirty && self.in_flight.is_none() {
            let current = self.last_current.clone();
            self.request_scan(current.as_deref(), None);
        }
        let start = Instant::now();
        while self.in_flight.is_some() {
            self.poll_results();
            if self.in_flight.is_none() {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out waiting for hub scan"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Reads the kept projects, per user. Warns `editor.projects` and keeps none if it can't.
    pub fn read(&mut self, cx: &Context) {
        let read = match cx.read_state(FILE) {
            Ok(None) => return,
            Ok(Some(bytes)) => String::from_utf8(bytes).map_err(|error| error.to_string()),
            Err(error) => Err(format!("{error:#}")),
        };
        let kept = read.and_then(|text| Kept::parse(&text).map_err(|error| error.to_string()));
        match kept {
            Ok(kept) => self.kept = kept,
            Err(why) => warn!(
                code = codes::EDITOR_PROJECTS.as_str(),
                file = FILE,
                "can't read the projects the editor kept: {why}; it keeps them afresh"
            ),
        }
        self.dirty = true;
        if self.worker.is_some() {
            let current = self.last_current.clone();
            self.request_scan(current.as_deref(), None);
        }
    }

    /// Saves the kept projects per user, if changed. Warns `editor.projects` if it can't.
    pub fn save(&mut self, cx: &Context) {
        if !self.changed {
            return;
        }
        self.changed = false;
        if let Err(error) = cx.save_state(FILE, self.kept.text().as_bytes()) {
            warn!(
                code = codes::EDITOR_PROJECTS.as_str(),
                file = FILE,
                "{error:#}"
            );
        }
    }

    /// Notes `dir` opened now, as the latest project. The hub goes back to it.
    pub fn opened(&mut self, dir: &Path) {
        self.kept.open(dir, now());
        self.changed = true;
        self.dirty = true;
        if self.worker.is_some() {
            let current = self.last_current.clone();
            self.request_scan(current.as_deref(), None);
        }
        self.refused = None;
        self.asked = false;
    }

    /// The project to open at start, skipping the hub: the latest, if so chosen and its manifest
    /// still reads.
    pub fn skip_to(&self) -> Option<PathBuf> {
        let latest = self.kept.opened.first().filter(|_| self.kept.skip)?;
        let found = Project::find(&latest.dir).is_some_and(|dir| dir == latest.dir);
        (found && Project::read(&latest.dir).is_ok()).then(|| latest.dir.clone())
    }

    /// Shows why the picked project can't open, until another opens.
    pub fn refuse(&mut self, why: String) {
        self.refused = Some(why);
    }

    /// Has New Project make its game in `folder`, from the OS's dialog, while its form shows.
    pub fn make_in(&mut self, folder: PathBuf) {
        if let Some(making) = &mut self.making {
            making.place = Some(Place::new(folder));
            making.failed = None;
        }
    }

    /// The workspace's `games` folder, if any.
    pub fn games(&self) -> Option<PathBuf> {
        self.workspace
            .as_ref()
            .map(|workspace| workspace.join("games"))
    }

    /// Draws the hub, the editor's cover, over the project in `current` if one's open.
    ///
    /// Back and Escape go back to that project. Returns this frame's choice. Refreshes the listing
    /// in the background once it is older than [`RELIST`], keeping the previous listing visible
    /// while scanning.
    pub fn show(&mut self, ui: &mut egui::Ui, current: Option<&Path>) -> Option<Chosen> {
        self.poll_results();
        if current != self.last_current.as_deref() {
            self.dirty = true;
        }
        let now = Instant::now();
        let fresh = self
            .listed
            .as_ref()
            .is_some_and(|listed| now.duration_since(listed.at) < RELIST);
        if self.dirty || (!fresh && self.in_flight.is_none()) {
            self.request_scan(current, Some(ui.ctx().clone()));
        }
        let mut chosen = self.made();
        let full = ui.max_rect();
        let width = (full.width() - 2.0 * MARGIN).clamp(0.0, WIDTH);
        let column = Rect::from_min_max(
            pos2(full.center().x - width / 2.0, full.min.y + MARGIN),
            pos2(full.center().x + width / 2.0, full.max.y - MARGIN / 2.0),
        );
        // Resolve `current` using the worker's canonical cache or already-listed cards, never
        // calling `fs::canonicalize` on the UI thread.
        let current_found = current.map(|dir| self.cached_found(dir));
        ui.scope_builder(UiBuilder::new().max_rect(column), |ui| {
            if let Some(dir) = current {
                let found_dir = current_found.as_deref().unwrap_or(dir);
                let name = self.name_of(dir, found_dir);
                let back = ui.add(Button::new(format!("← Back to {name}")).frame(false));
                let escaped =
                    !ui.ctx().any_popup_open() && ui.input(|i| i.key_pressed(Key::Escape));
                if back.on_hover_text("Close the hub").clicked() || escaped {
                    chosen = Some(Chosen::Back);
                }
                ui.add_space(8.0);
            }
            chosen = self.header(ui).or(chosen.take());
            ui.add_space(16.0);
            chosen = self.forms(ui).or(chosen.take());
            let field = TextEdit::singleline(&mut self.search)
                .hint_text("Search projects")
                .desired_width(f32::INFINITY)
                .margin(vec2(10.0, 8.0));
            ui.add(field);
            ui.add_space(12.0);
            let footer = ui.spacing().interact_size.y + 2.0 * ui.spacing().item_spacing.y + 8.0;
            let lists = ui.available_height() - footer;
            ScrollArea::vertical()
                .max_height(lists.max(0.0))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    chosen = self.lists(ui, current_found.as_deref()).or(chosen.take());
                });
            ui.separator();
            let skip = ui.checkbox(
                &mut self.kept.skip,
                "Open the latest project as the editor starts, skipping this screen",
            );
            if skip.changed() {
                self.changed = true;
            }
        });
        chosen
    }

    /// Canonical path for `dir` from the background cache or listed cards, without filesystem I/O.
    fn cached_found(&self, dir: &Path) -> PathBuf {
        if let Some((raw, canonical)) = &self.current_canonical
            && raw == dir
        {
            return canonical.clone();
        }
        if let Some(listed) = &self.listed {
            let mut all = listed.recent.iter().chain(&listed.workspace);
            if let Some(shown) = all.find(|shown| shown.dir == dir || shown.found == dir) {
                return shown.found.clone();
            }
        }
        dir.to_owned()
    }

    /// What `gg new` made, once done: the project's folder, to open. If it made none, the form
    /// shows why.
    fn made(&mut self) -> Option<Chosen> {
        let making = self.making.as_mut()?;
        let made = match making.run.as_ref()?.try_recv() {
            Ok(made) => made,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("`gg new` ended unheard".to_owned()),
        };
        making.run = None;
        match made {
            Ok(dir) => {
                self.making = None;
                Some(Chosen::Open(dir))
            }
            Err(why) => {
                making.failed = Some(why);
                None
            }
        }
    }

    /// The name shown for project `dir`, which the file system finds at `found`.
    /// It's the game's name, as listed, or the folder's name.
    fn name_of(&self, dir: &Path, found: &Path) -> String {
        let listed = self.listed.iter().flat_map(|listed| {
            let all = listed.recent.iter().chain(&listed.workspace);
            all.filter(|shown| shown.found == found)
        });
        match listed.map(|shown| shown.name.clone()).next() {
            Some(name) => name,
            None => folder_name(dir),
        }
    }

    /// The header: the engine's mark and name, Open, which gives Browse, and New Project, which
    /// shows the form.
    fn header(&mut self, ui: &mut egui::Ui) -> Option<Chosen> {
        let mut chosen = None;
        ui.horizontal(|ui| {
            let (mark, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
            let accent = ui.visuals().selection.bg_fill;
            ui.painter()
                .rect_filled(mark, CornerRadius::same(10), accent);
            let gg = RichText::new("GG")
                .size(18.0)
                .family(bold())
                .color(Color32::WHITE);
            paint_centered(ui, mark, gg);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.label(RichText::new("GGEngine").size(24.0).family(bold()).strong());
                ui.weak("Pick a project to edit, or make one");
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().button_padding.x = PADDING;
                let new = Button::new(RichText::new("New Project").color(Color32::WHITE))
                    .fill(accent)
                    .min_size(vec2(0.0, BUTTON));
                let new = ui.add_enabled(self.making.is_none(), new);
                let tip = "Make a game with `gg new`: in the workspace's games folder, or a game \
                           of its own in a folder you choose";
                if new.on_hover_text(tip).clicked() {
                    self.making = Some(Making::new(self.workspace.as_deref()));
                }
                let open = ui.add(Button::new("Open...").min_size(vec2(0.0, BUTTON)));
                if open
                    .on_hover_text("Open a project by its manifest, project.ron")
                    .clicked()
                {
                    chosen = Some(Chosen::Browse);
                }
            });
        });
        chosen
    }

    /// Draws why the last project picked couldn't open, and the New Project form while it shows.
    ///
    /// The form has:
    ///
    /// - The name.
    /// - The folder and Choose.
    /// - For a game of its own, the engine.
    /// - Where the game is made, or why it can't be.
    /// - Create and Cancel, at the right end.
    /// - While `gg new` runs, a spinner.
    ///
    /// Returns Folder for Choose's click.
    fn forms(&mut self, ui: &mut egui::Ui) -> Option<Chosen> {
        let error = ui.visuals().error_fg_color;
        if let Some(why) = &self.refused {
            let mut dismissed = false;
            card_frame(ui).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(error, why.as_str());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        dismissed = ui.button("Dismiss").clicked();
                    });
                });
            });
            if dismissed {
                self.refused = None;
            }
            ui.add_space(12.0);
        }
        let making = self.making.as_mut()?;
        let mut cancelled = false;
        let mut chosen = None;
        card_frame(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = FORM_APART;
            ui.spacing_mut().interact_size.y = FIELD;
            ui.label(
                RichText::new("New Project")
                    .size(16.0)
                    .family(bold())
                    .strong(),
            );
            if making.run.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Making {}...", making.name));
                });
                return;
            }
            let fine = new_project(&making.name);
            let ready = fine.is_ok() && making.ready();
            let mut entered = false;
            form_row(ui, "Name", |ui| {
                let field = field(&mut making.name).hint_text("Such as my_game");
                let typed = ui.add(field);
                entered = typed.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            });
            form_row(ui, "Folder", |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let choose = ui.button("Choose...");
                    let tip = "Choose the folder to make the game in, with the OS's dialog";
                    if choose.on_hover_text(tip).clicked() {
                        let start = making.place.as_ref().map(|place| place.folder.clone());
                        chosen = Some(Chosen::Folder(start));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        // Cut short, with the whole folder showing under the pointer, instead of
                        // widening the hub's column.
                        match &making.place {
                            Some(place) => {
                                ui.add(Label::new(place.folder.display().to_string()).truncate())
                            }
                            None => ui.weak("No folder chosen"),
                        };
                    });
                });
            });
            let outside = (making.place.as_ref()).is_some_and(|place| place.workspace.is_none());
            if outside {
                form_row(ui, "Engine", |ui| {
                    let field = field(&mut making.engine)
                        .hint_text("An engine checkout's folder, or <git URL>#<revision>");
                    let tip = "The engine the game builds against, as `gg new --engine` takes it";
                    ui.add(field).on_hover_text(tip);
                });
            }
            match (&fine, &making.failed, &making.place) {
                (_, Some(failed), _) => {
                    ui.colored_label(error, failed.as_str());
                }
                (Err(why), None, _) if !making.name.is_empty() => {
                    ui.colored_label(error, why.as_str());
                }
                (_, None, None) => {
                    ui.weak("Choose the folder to make the game in");
                }
                (_, None, Some(place)) if outside => {
                    ui.weak(format!(
                        "Made in {} by `gg new`, a game of its own, a workspace that builds \
                         against the engine",
                        place.dir().display()
                    ));
                }
                (_, None, Some(place)) => {
                    ui.weak(format!("Made in {} by `gg new`", place.dir().display()));
                }
            }
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), FIELD),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.spacing_mut().button_padding.x = PADDING;
                    let accent = ui.visuals().selection.bg_fill;
                    let create = Button::new(RichText::new("Create").color(Color32::WHITE));
                    let create = ui.add_enabled(ready, create.fill(accent));
                    if (create.clicked() || entered)
                        && ready
                        && let Some(command) = making.command()
                    {
                        making.failed = None;
                        making.run = Some(make(command));
                    }
                    cancelled = ui.button("Cancel").clicked();
                },
            );
        });
        if cancelled {
            self.making = None;
        }
        ui.add_space(12.0);
        chosen
    }

    /// Draws the cards ([`card`]) whose names or folders hold the search, in any case.
    ///
    /// The cards of projects opened come first, then the workspace's. The open project's card, at
    /// `current` as the file system finds it, is outlined. Returns a click's project, or Back for a
    /// click on the open project's card. A card's menu has Open, and for a project opened, Remove
    /// From List.
    fn lists(&mut self, ui: &mut egui::Ui, current: Option<&Path>) -> Option<Chosen> {
        let Some(listed) = self.listed.as_ref() else {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| ui.weak("Scanning projects..."));
            return None;
        };
        let search = self.search.trim().to_lowercase();
        let matches = |shown: &&Shown| {
            search.is_empty()
                || shown.name.to_lowercase().contains(&search)
                || folder_name(&shown.dir).to_lowercase().contains(&search)
        };
        let now = now();
        let mut chosen = None;
        let mut removed = None;
        let sections = [
            ("RECENT", &listed.recent),
            ("IN THIS WORKSPACE", &listed.workspace),
        ];
        let mut any = false;
        for (title, projects) in sections {
            let shown: Vec<&Shown> = projects.iter().filter(matches).collect();
            if shown.is_empty() {
                continue;
            }
            any = true;
            ui.label(RichText::new(title).size(11.0).family(bold()).weak());
            ui.add_space(2.0);
            for shown in shown {
                let open = current == Some(shown.found.as_path());
                let response = card(ui, shown, open, now);
                if response.clicked() {
                    chosen = Some(if open {
                        Chosen::Back
                    } else {
                        Chosen::Open(shown.dir.clone())
                    });
                }
                response.context_menu(|ui| {
                    if ui.button("Open").clicked() {
                        chosen = Some(Chosen::Open(shown.dir.clone()));
                    }
                    let kept = shown.opened.is_some();
                    let remove = ui.add_enabled(kept, Button::new("Remove From List"));
                    if remove.clicked() {
                        removed = Some(shown.dir.clone());
                    }
                });
                ui.add_space(4.0);
            }
            ui.add_space(12.0);
        }
        if !any {
            let none = if search.is_empty() {
                "No projects yet: open one, or make one"
            } else {
                "No project matches the search"
            };
            ui.add_space(24.0);
            ui.vertical_centered(|ui| ui.weak(none));
        }
        if let Some(dir) = removed {
            self.kept.opened.retain(|opened| !same(&opened.dir, &dir));
            self.changed = true;
            self.dirty = true;
            let raw = self.last_current.clone();
            self.request_scan(raw.as_deref(), Some(ui.ctx().clone()));
        }
        chosen
    }
}

/// The engine's workspace that `from`, the working directory, or else `exe`, the editor's
/// executable, is in. It's their nearest ancestor with a `games` folder and a workspace's
/// `Cargo.toml`.
pub fn workspace(from: Option<&Path>, exe: Option<&Path>) -> Option<PathBuf> {
    let mut ancestors = from.into_iter().chain(exe).flat_map(Path::ancestors);
    let found = ancestors.find(|dir| {
        let manifest = fs::read_to_string(dir.join("Cargo.toml"));
        dir.join("games").is_dir() && manifest.is_ok_and(|text| text.contains("[workspace]"))
    });
    found.map(Path::to_owned)
}

/// The projects to show as of `now`, in [`Listed`]'s order.
///
/// The projects `kept` has opened come first, whether their manifests read or not, then the others
/// in `workspace`'s `games`. A project is a folder with its manifest beside a `Cargo.toml`.
fn list(kept: &Kept, workspace: Option<&Path>, now: Instant) -> Listed {
    let recent: Vec<Shown> = (kept.opened.iter())
        .map(|opened| shown(&opened.dir, Some(opened.at)))
        .collect();
    let games = workspace.map(|workspace| workspace.join("games"));
    let entries = games.and_then(|games| fs::read_dir(games).ok());
    let dirs = entries.into_iter().flatten().filter_map(|entry| {
        let dir = entry.ok()?.path();
        (Project::find(&dir).as_deref() == Some(dir.as_path())).then_some(dir)
    });
    let all = dirs.map(|dir| shown(&dir, None));
    let fresh = all.filter(|shown| !recent.iter().any(|opened| opened.found == shown.found));
    let mut workspace: Vec<Shown> = fresh.collect();
    workspace.sort_by_cached_key(|shown| (shown.name.to_lowercase(), shown.dir.clone()));
    Listed {
        at: now,
        recent,
        workspace,
    }
}

fn shown(dir: &Path, opened: Option<u64>) -> Shown {
    let project = Project::read(dir);
    let name = match &project {
        Ok(project) => project.game.clone(),
        Err(_) => folder_name(dir),
    };
    Shown {
        dir: dir.to_owned(),
        found: found(dir),
        name,
        project,
        opened,
    }
}

/// Folder `dir` as the file system finds it, with links and `..` resolved.
/// On a file system that ignores case, it's in the folder's own case. It's `dir` as written if the
/// folder isn't there.
fn found(dir: &Path) -> PathBuf {
    fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned())
}

/// Draws `shown`'s card, as wide as `ui`.
///
/// The card is lit under the pointer, and outlined in the accent if `open`. It shows the project's
/// avatar, name, and folder, or why its manifest doesn't read. At its right, it shows when the
/// project was opened, with `now` as the time, and its start scene.
fn card(ui: &mut egui::Ui, shown: &Shown, open: bool, now: u64) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, CARD), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let visuals = ui.visuals();
    let (fill, stroke) = if response.hovered() {
        let lit = &visuals.widgets.hovered;
        (lit.weak_bg_fill, lit.bg_stroke)
    } else {
        (
            visuals.faint_bg_color,
            visuals.widgets.noninteractive.bg_stroke,
        )
    };
    let stroke = if open {
        Stroke::new(1.5, visuals.selection.bg_fill)
    } else {
        stroke
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(10),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let avatar = Rect::from_min_size(
        pos2(rect.min.x + INSET, rect.center().y - AVATAR / 2.0),
        vec2(AVATAR, AVATAR),
    );
    painter.rect_filled(avatar, CornerRadius::same(8), avatar_color(&shown.name));
    let initial: String = shown
        .name
        .chars()
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .collect();
    let initial = RichText::new(initial)
        .size(18.0)
        .family(bold())
        .color(Color32::WHITE);
    paint_centered(ui, avatar, initial);
    let text_left = avatar.max.x + INSET;
    let text_width = (rect.max.x - 2.0 * INSET - ASIDE - text_left).max(0.0);
    let name = RichText::new(shown.name.as_str()).size(15.0).family(bold());
    let name_at = pos2(text_left, rect.min.y + 13.0);
    paint_left(ui, name_at, name, text_width, visuals.strong_text_color());
    let (detail, color) = match &shown.project {
        Ok(_) => (shown.dir.display().to_string(), visuals.weak_text_color()),
        Err(failure) => (failure.message.clone(), visuals.error_fg_color),
    };
    let detail = RichText::new(detail).size(12.0);
    paint_left(
        ui,
        pos2(text_left, rect.min.y + 36.0),
        detail,
        text_width,
        color,
    );
    let weak = visuals.weak_text_color();
    let ago = shown.opened.map(|at| ago(at, now));
    let start = (shown.project.as_ref().ok()).map(|project| format!("Starts in {}", project.start));
    let aside = |text: String, y: f32| {
        let text = galley(ui, RichText::new(text).size(12.0), ASIDE);
        let at = pos2(rect.max.x - INSET - text.size().x, y - text.size().y / 2.0);
        ui.painter().galley(at, text, weak);
    };
    match (ago, start) {
        // In line with the name and the folder.
        (Some(ago), Some(start)) => {
            aside(ago, rect.min.y + 22.0);
            aside(start, rect.min.y + 43.5);
        }
        (Some(text), None) | (None, Some(text)) => aside(text, rect.center().y),
        (None, None) => {}
    }
    if open {
        let tip = "The project open: a click goes back to it";
        return response.on_hover_text(tip);
    }
    response
}

/// Paints `text` in `ui` from `at`, its top left, cut short with an ellipsis past `width`.
fn paint_left(ui: &egui::Ui, at: egui::Pos2, text: RichText, width: f32, color: Color32) {
    let galley = galley(ui, text, width);
    ui.painter().galley(at, galley, color);
}

/// Paints `text` in `ui` in the middle of `rect`, in its own color.
fn paint_centered(ui: &egui::Ui, rect: Rect, text: RichText) {
    let galley = galley(ui, text, rect.width());
    let at = rect.center() - galley.size() / 2.0;
    ui.painter().galley(at, galley, Color32::WHITE);
}

/// `text` laid out on a line in `ui`, cut short with an ellipsis past `width`.
fn galley(ui: &egui::Ui, text: RichText, width: f32) -> std::sync::Arc<egui::Galley> {
    let text = WidgetText::from(text);
    text.into_galley(ui, Some(TextWrapMode::Truncate), width, TextStyle::Body)
}

/// Draws a row of the form: `label`, then `add_contents` in line with the other rows' fields.
fn form_row(ui: &mut egui::Ui, label: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(LABELS, FIELD), Sense::hover());
        let text = galley(ui, RichText::new(label), LABELS);
        let at = pos2(rect.min.x, rect.center().y - text.size().y / 2.0);
        ui.painter().galley(at, text, ui.visuals().text_color());
        add_contents(ui);
    });
}

/// The form's field for `text`, as wide as its row and as tall as its buttons.
fn field(text: &mut String) -> TextEdit<'_> {
    TextEdit::singleline(text)
        .desired_width(f32::INFINITY)
        .min_size(vec2(0.0, FIELD))
        .align(Align2::LEFT_CENTER)
}

/// The frame of a card that holds a form or a message, in `ui`.
fn card_frame(ui: &egui::Ui) -> egui::Frame {
    let visuals = ui.visuals();
    egui::Frame::new()
        .fill(visuals.faint_bg_color)
        .stroke(visuals.widgets.noninteractive.bg_stroke)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(FORM)
}

fn bold() -> FontFamily {
    FontFamily::Name(BOLD.into())
}

/// A project's avatar color: one of [`AVATARS`], by the top three bits of its name's FNV-1a hash.
/// The top bits tell short names apart better than the low bits. A project keeps its color.
fn avatar_color(name: &str) -> Color32 {
    let hash = (name.bytes()).fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    AVATARS[(hash >> 61) as usize % AVATARS.len()]
}

/// When `at` was, as a card says it, with `now` as the time. Both are in seconds since the Unix
/// epoch.
fn ago(at: u64, now: u64) -> String {
    let seconds = now.saturating_sub(at);
    match seconds {
        0..60 => "Opened just now".to_owned(),
        60..3_600 => format!("Opened {} min ago", seconds / 60),
        3_600..86_400 => format!("Opened {} h ago", seconds / 3_600),
        86_400..172_800 => "Opened yesterday".to_owned(),
        _ => format!("Opened {} days ago", seconds / 86_400),
    }
}

/// Why `name` can't be a new game's name, checked like `gg new` checks it. A name that isn't a
/// package's name fails.
fn new_project(name: &str) -> Result<(), String> {
    let project = Project {
        game: name.to_owned(),
        identifier: None,
        assets: ".".to_owned(),
        scenes: vec!["scenes".to_owned()],
        start: "scenes/main.ron".to_owned(),
        theme: None,
        fallback_fonts: Vec::new(),
        relay: None,
        icon: None,
        textures: Vec::new(),
    };
    project.check().map_err(|failure| failure.message)
}

/// Runs `command`, `gg new` from [`Making::command`], on its own thread. [`made`] reads its result.
fn make(mut command: Command) -> Receiver<Result<PathBuf, String>> {
    let (send, made_it) = mpsc::channel();
    crate::spawn_named("gg-ed-hub-new", move || {
        let output = command.output();
        let result = output
            .map_err(|error| format!("can't run `gg new`: {error}"))
            .and_then(|output| made(&output));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the hub may have closed, and then nothing waits for the result"
        )]
        let _ = send.send(result);
    });
    made_it
}

/// What `gg new`'s `output` says: the folder made, named by the line of JSON it prints.
/// If it made none, it says why: its error, else what it printed.
fn made(output: &Output) -> Result<PathBuf, String> {
    let lines = |bytes: &[u8]| -> Vec<Value> {
        let text = String::from_utf8_lossy(bytes);
        let lines = text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok());
        lines.collect()
    };
    let dir =
        (lines(&output.stdout).iter()).find_map(|line| line["dir"].as_str().map(PathBuf::from));
    if let Some(dir) = dir.filter(|_| output.status.success()) {
        return Ok(dir);
    }
    let error = lines(&output.stderr).into_iter().find_map(|line| {
        let error = &line["error"];
        Some(format!(
            "[{}] {}",
            error["code"].as_str()?,
            error["message"].as_str()?
        ))
    });
    let printed = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(error.unwrap_or(if printed.is_empty() {
        format!("`gg new` ended, {}", output.status)
    } else {
        printed
    }))
}

/// Whether `a` and `b` are the same folder: as they're written, or as the file system finds them.
pub fn same(a: &Path, b: &Path) -> bool {
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Folder `dir`'s name, as shown.
fn folder_name(dir: &Path) -> String {
    let name = dir.file_name().unwrap_or(dir.as_os_str());
    name.to_string_lossy().into_owned()
}

/// The time, in seconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use gg_engine::egui::{Event, Modifiers, PointerButton, Pos2, RawInput};

    use super::*;
    use crate::assets::tests::{Scratch, find, texts};

    /// A project `game` in folder `dir`: its manifest beside a `Cargo.toml`.
    fn project(dir: &Path, game: &str) {
        fs::create_dir_all(dir).expect("made");
        let manifest = Project {
            game: game.to_owned(),
            identifier: None,
            assets: ".".to_owned(),
            scenes: vec!["scenes".to_owned()],
            start: "scenes/main.ron".to_owned(),
            theme: None,
            fallback_fonts: Vec::new(),
            relay: None,
            icon: None,
            textures: Vec::new(),
        };
        fs::write(dir.join(Project::FILE), manifest.text()).expect("written");
        fs::write(dir.join("Cargo.toml"), "").expect("written");
    }

    /// A workspace in `dir`. Its `games` holds projects `a` and `b`, and a folder `c` that isn't a
    /// project, because it has no `Cargo.toml` beside its manifest.
    fn workspace_in(dir: &Path) {
        fs::write(dir.join("Cargo.toml"), "[workspace]\n").expect("written");
        project(&dir.join("games/b"), "b");
        project(&dir.join("games/a"), "a");
        project(&dir.join("games/c"), "c");
        fs::remove_file(dir.join("games/c/Cargo.toml")).expect("removed");
    }

    /// Each project opened goes first, once, and the oldest goes past sixteen. What's kept reads
    /// back, except the parts of a file that don't read.
    #[test]
    fn the_projects_opened_read_back_the_latest_first() {
        let mut kept = Kept::default();
        for (n, at) in [(1, 10), (2, 20), (1, 30)] {
            kept.open(Path::new(&format!("/games/{n}")), at);
        }
        let dirs: Vec<_> = kept
            .opened
            .iter()
            .map(|opened| opened.dir.clone())
            .collect();
        assert_eq!(dirs, [PathBuf::from("/games/1"), PathBuf::from("/games/2")]);
        assert_eq!(kept.opened[0].at, 30);
        kept.skip = true;
        assert_eq!(Kept::parse(&kept.text()).expect("read"), kept);
        for n in 0..20 {
            kept.open(Path::new(&format!("/more/{n}")), 40 + n);
        }
        assert_eq!(kept.opened.len(), KEPT);
        assert_eq!(kept.opened[0].dir, Path::new("/more/19"));
        let partly = r#"{"opened": [{"dir": "/a", "at": 1}, {"dir": 7}, {"at": 2}], "skip": "no"}"#;
        let read = Kept::parse(partly).expect("read");
        let only = Opened {
            dir: PathBuf::from("/a"),
            at: 1,
        };
        assert_eq!(
            read,
            Kept {
                opened: vec![only],
                skip: false
            }
        );
        assert!(Kept::parse("not json").is_err());
    }

    /// The workspace is the nearest ancestor of where the editor runs, else of its executable, with
    /// a `games` folder and a workspace's `Cargo.toml`.
    ///
    /// Its projects show after those opened, by name, once each. A folder that isn't a project is
    /// left out. A project opened that's gone says why. The hub skips to the latest project only
    /// while that's chosen and it's a project.
    #[test]
    fn the_hub_lists_those_opened_then_the_workspaces_projects() {
        let scratch = Scratch::new("hub-listed");
        workspace_in(&scratch.0);
        let inside = scratch.0.join("games/a/src");
        fs::create_dir_all(&inside).expect("made");
        assert_eq!(workspace(Some(&inside), None), Some(scratch.0.clone()));
        let exe = scratch.0.join("target/debug/gg-editor.exe");
        assert_eq!(
            workspace(Some(Path::new("/")), Some(&exe)),
            Some(scratch.0.clone())
        );
        let mut kept = Kept::default();
        kept.open(&scratch.0.join("gone"), 1);
        kept.open(&scratch.0.join("games/b"), 2);
        let listed = list(&kept, Some(&scratch.0), Instant::now());
        let names = |shown: &[Shown]| -> Vec<String> {
            shown.iter().map(|shown| shown.name.clone()).collect()
        };
        assert_eq!(names(&listed.recent), ["b", "gone"]);
        assert_eq!(names(&listed.workspace), ["a"]);
        let gone = &listed.recent[1].project;
        assert_eq!(
            gone.as_ref().err().map(|f| f.code.as_str()),
            Some(gg_api::codes::PROJECT_READ.as_str())
        );
        let mut hub = Hub::new(Some(scratch.0.clone()));
        hub.kept = kept;
        assert_eq!(hub.skip_to(), None, "not chosen");
        hub.kept.skip = true;
        assert_eq!(hub.skip_to(), Some(scratch.0.join("games/b")));
        hub.kept.open(&scratch.0.join("gone"), 3);
        assert_eq!(hub.skip_to(), None, "gone");
    }

    /// Runs a frame of `hub` over `current`, 800 points wide, with `events`. Returns what it chose
    /// and the text drawn.
    fn frame(
        ctx: &egui::Context,
        hub: &mut Hub,
        current: Option<&Path>,
        events: Vec<Event>,
    ) -> (Option<Chosen>, Vec<(String, Rect)>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
            events,
            ..RawInput::default()
        };
        let mut chosen = None;
        let mut output = ctx.run_ui(input, |ui| chosen = hub.show(ui, current));
        output.textures_delta.clear();
        (chosen, texts(&output.shapes))
    }

    /// A click at `at` over three frames (move, press, let go): what the last chose.
    fn click(
        ctx: &egui::Context,
        hub: &mut Hub,
        current: Option<&Path>,
        at: Pos2,
    ) -> Option<Chosen> {
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(ctx, hub, current, vec![Event::PointerMoved(at)]);
        frame(ctx, hub, current, vec![button(true)]);
        frame(ctx, hub, current, vec![button(false)]).0
    }

    /// A click on a card opens its project. A click on the open project's card goes back, like Back
    /// and Escape do. Open asks for the dialog. The search shows only the projects that match it.
    #[test]
    fn a_click_on_a_card_opens_its_project() {
        let scratch = Scratch::new("hub-clicked");
        workspace_in(&scratch.0);
        let mut hub = Hub::new(Some(scratch.0.clone()));
        hub.wait_for_scan();
        let ctx = egui::Context::default();
        let a = scratch.0.join("games/a");
        let b = scratch.0.join("games/b");
        let click = |hub: &mut Hub, current: Option<&Path>, at: Pos2| click(&ctx, hub, current, at);
        let (_, shown) = frame(&ctx, &mut hub, None, Vec::new());
        assert_eq!(
            click(&mut hub, None, find(&shown, "b").center()),
            Some(Chosen::Open(b))
        );
        assert_eq!(
            click(&mut hub, None, find(&shown, "Open...").center()),
            Some(Chosen::Browse)
        );
        let (_, shown) = frame(&ctx, &mut hub, Some(&a), Vec::new());
        let open = click(&mut hub, Some(&a), find(&shown, "a").center());
        assert_eq!(open, Some(Chosen::Back));
        let back = click(&mut hub, Some(&a), find(&shown, "← Back to a").center());
        assert_eq!(back, Some(Chosen::Back));
        let escape = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        assert_eq!(
            frame(&ctx, &mut hub, Some(&a), vec![escape]).0,
            Some(Chosen::Back)
        );
        hub.search = "B".to_owned();
        let (_, shown) = frame(&ctx, &mut hub, None, Vec::new());
        assert!(shown.iter().any(|(text, _)| text == "b"));
        assert!(!shown.iter().any(|(text, _)| text == "a"), "{shown:?}");
    }

    /// A new game's name is checked as `gg new` checks it. What `gg new` printed gives the folder
    /// made, or why none was.
    #[test]
    fn gg_news_output_says_what_it_made() {
        assert_eq!(new_project("my_game"), Ok(()));
        for refused in ["2fast", "a b", "-fast", "nul"] {
            assert!(new_project(refused).is_err(), "{refused}");
        }
        let output = |code: i32, stdout: &str, stderr: &str| Output {
            status: exit_status(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        };
        let printed = r#"{"new":"probe","dir":"/w/games/probe","files":[]}"#;
        assert_eq!(
            made(&output(0, printed, "")),
            Ok(PathBuf::from("/w/games/probe"))
        );
        let refused = r#"{"error":{"code":"gg.new","message":"/w/games/probe is there already"}}"#;
        let refused = made(&output(1, "", refused));
        assert_eq!(
            refused,
            Err("[gg.new] /w/games/probe is there already".to_owned())
        );
        assert_eq!(
            made(&output(101, "", "error: no such command")),
            Err("error: no such command".to_owned())
        );
    }

    /// New Project makes its game in the folder chosen.
    ///
    /// - Outside a workspace, the form starts with no folder, and Create is off until Choose picks
    ///   one. It then makes a game of its own with `gg new <NAME> --engine <ENGINE>`. The engine is
    ///   the editor's as the form opens, and no engine typed leaves Create off. A long folder name
    ///   keeps to the hub's column.
    /// - In a workspace, it starts at the games folder and makes a member with `gg new <NAME>`,
    ///   whichever of the workspace's folders is chosen.
    #[test]
    fn new_project_makes_its_game_in_the_folder_chosen() {
        let elsewhere = Scratch::new("hub-new-outside");
        let outside = elsewhere.0.join("a".repeat(120));
        fs::create_dir(&outside).expect("made");
        let ctx = egui::Context::default();
        let args = |command: &Command| -> Vec<String> {
            let args = command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned());
            args.skip_while(|arg| arg != "--").skip(1).collect()
        };
        let says = |shown: &[(String, Rect)], start: &str| {
            assert!(
                shown.iter().any(|(text, _)| text.starts_with(start)),
                "{start}: {shown:?}"
            );
        };
        let mut hub = Hub::new(None);
        hub.wait_for_scan();
        let (_, shown) = frame(&ctx, &mut hub, None, Vec::new());
        assert_eq!(
            click(&ctx, &mut hub, None, find(&shown, "New Project").center()),
            None
        );
        let making = hub.making.as_mut().expect("the form shows");
        making.name = "probe".to_owned();
        assert!(!making.ready() && making.command().is_none(), "no folder");
        let (_, shown) = frame(&ctx, &mut hub, None, Vec::new());
        find(&shown, "No folder chosen");
        let choose = click(&ctx, &mut hub, None, find(&shown, "Choose...").center());
        assert_eq!(choose, Some(Chosen::Folder(None)));
        hub.make_in(outside.clone());
        let (_, shown) = frame(&ctx, &mut hub, None, Vec::new());
        let engine = crate::engine().display().to_string();
        find(&shown, &engine);
        says(
            &shown,
            &format!(
                "Made in {} by `gg new`, a game of its own",
                outside.display()
            ),
        );
        let column = 800.0 - MARGIN;
        let wide = shown.iter().find(|(_, rect)| rect.max.x > column);
        assert!(wide.is_none(), "past the column: {wide:?}");
        let making = hub.making.as_mut().expect("the form shows");
        let command = making.command().expect("a folder");
        assert_eq!(
            args(&command),
            ["new", "probe", "--engine", engine.as_str()]
        );
        assert_eq!(command.get_current_dir(), Some(outside.as_path()));
        making.engine = " ".to_owned();
        assert!(!making.ready(), "no engine");

        let scratch = Scratch::new("hub-new");
        workspace_in(&scratch.0);
        let games = scratch.0.join("games");
        let mut hub = Hub::new(Some(scratch.0.clone()));
        hub.wait_for_scan();
        let (_, shown) = frame(&ctx, &mut hub, None, Vec::new());
        click(&ctx, &mut hub, None, find(&shown, "New Project").center());
        hub.making.as_mut().expect("the form shows").name = "probe".to_owned();
        let (_, shown) = frame(&ctx, &mut hub, None, Vec::new());
        says(&shown, &format!("Made in {} by `gg new`", games.display()));
        assert!(!shown.iter().any(|(text, _)| text == "Engine"), "{shown:?}");
        let inside = games.join("a").join("src");
        fs::create_dir_all(&inside).expect("made");
        for folder in [&games, &inside] {
            hub.make_in(folder.clone());
            let making = hub.making.as_ref().expect("the form shows");
            assert!(making.ready());
            let command = making.command().expect("a folder");
            assert_eq!(args(&command), ["new", "probe"]);
            assert_eq!(command.get_current_dir(), Some(folder.as_path()));
            let place = making.place.as_ref().expect("a folder");
            assert_eq!(place.dir(), games);
        }
    }

    /// A scan result from an older generation is ignored, `current` is canonicalized on the worker
    /// thread, `Hub::default` spawns no thread, and dropping `Hub` does not block.
    #[test]
    fn stale_generation_scan_result_is_discarded_and_drop_is_non_blocking() {
        let default_hub = Hub::default();
        assert!(default_hub.worker.is_none());

        let scratch = Scratch::new("hub-stale-gen");
        workspace_in(&scratch.0);
        let mut hub = Hub::new(Some(scratch.0.clone()));
        hub.wait_for_scan();
        let listed = hub.listed.as_ref().expect("listed");
        assert_eq!(listed.workspace.len(), 2);

        hub.apply_result(ScanRes {
            generation: hub.generation.wrapping_sub(1),
            listed: Listed {
                at: Instant::now(),
                recent: Vec::new(),
                workspace: Vec::new(),
            },
            current_canonical: None,
        });
        assert_eq!(
            hub.listed.as_ref().expect("still listed").workspace.len(),
            2
        );

        let a = scratch.0.join("games/a");
        let ctx = egui::Context::default();
        frame(&ctx, &mut hub, Some(&a), Vec::new());
        hub.wait_for_scan();
        assert_eq!(hub.current_canonical, Some((a.clone(), found(&a))));

        crate::tests::drop_during_scan(hub, |hub, ctx| hub.request_scan(Some(&a), ctx));
    }

    #[test]
    fn disconnected_worker_clears_in_flight_and_respawns_on_next_scan() {
        let scratch = Scratch::new("hub-worker-disconnect");
        workspace_in(&scratch.0);
        let mut hub = Hub::new(Some(scratch.0.clone()));
        hub.wait_for_scan();

        // Simulate a panicked/exited worker whose sender has been dropped while a scan is in flight.
        let (req_tx, req_rx) = mpsc::channel::<ScanReq>();
        let (res_tx, res_rx) = mpsc::channel::<ScanRes>();
        drop(req_rx);
        drop(res_tx);
        hub.worker = Some(HubWorker { req_tx, res_rx });
        hub.in_flight = Some(hub.generation);

        hub.poll_results();
        assert_eq!(hub.in_flight, None, "disconnected worker clears in_flight");
        assert!(
            hub.worker.is_none(),
            "disconnected worker cleared for respawn"
        );

        // A subsequent scan respawns the worker cleanly and completes.
        hub.listed = None;
        hub.request_scan(None, None);
        hub.wait_for_scan();
        assert_eq!(
            hub.listed
                .as_ref()
                .expect("listed after respawn")
                .workspace
                .len(),
            2
        );
    }

    /// A process's exit status of `code`.
    fn exit_status(code: i32) -> std::process::ExitStatus {
        #[cfg(unix)]
        let status = std::os::unix::process::ExitStatusExt::from_raw(code << 8);
        #[cfg(windows)]
        let status = std::os::windows::process::ExitStatusExt::from_raw(code as u32);
        status
    }
}
