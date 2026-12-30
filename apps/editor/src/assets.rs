//! The Assets panel: the project's asset root, one folder at a time, like a content browser, with a
//! search of the whole root.
//!
//! A texture's, a model's or a sound's cell shows its thumbnail in place of its icon once the
//! [`thumbnails`](crate::thumbnails) thread draws it.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use gg_api::ListedAsset;
use gg_api::asset::{AssetKind, Meta};
use gg_engine::egui::{
    self, Align, Atom, Button, Color32, CornerRadius, Id, Label, Layout, Painter, Rect, ScrollArea,
    Sense, Shape, Stroke, TextEdit, TextStyle, TextWrapMode, Vec2, WidgetText, pos2, vec2,
};
use tracing::warn;

use crate::codes;
use crate::sound::{Ears, Spectrograms, is_sound};
use crate::thumbnails::Thumbnails;

/// The width of an entry's cell, in points.
const CELL: f32 = 88.0;
/// The side of an entry's icon, in points.
const ICON: f32 = 48.0;
/// The space around an entry's icon and its name, inside its cell, in points.
const PAD: f32 = 4.0;
/// The search field's widest and narrowest, in points.
const SEARCH: [f32; 2] = [240.0, 96.0];
/// The side of Back's icon, in points, the same as the toolbar's icons.
const BACK: f32 = 16.0;
/// How long a listing lasts before the folder is listed again.
///
/// Listing again shows others' changes in the folder, such as an agent's scene.
const RELIST: Duration = Duration::from_secs(1);

/// A texture, model, font or prefab dragged from the panel, named by its file.
///
/// egui's drag and drop holds it. The view takes it as [`game`](crate::game) says.
#[derive(Clone, Debug, PartialEq)]
pub struct Dragged {
    pub path: PathBuf,
    pub kind: AssetKind,
}

/// What an entry's menu has the OS do with its file or folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    /// Shows it selected in the OS's file manager. On Linux, the file manager shows its folder.
    Reveal,
    /// Opens a file with the app the OS opens its kind with.
    Open,
}

/// Has the OS do what an entry's menu chose. Tests record it instead.
type Run = Box<dyn FnMut(Shell, &Path) + Send>;

/// The Assets panel: it shows one folder under its root at a time, or what a search finds.
///
/// Folders come first, then files, by name, in rows of as many as fit across.
///
/// - A double click on a folder shows it. Back shows the folder above, up to the root.
/// - The search field finds the files and folders anywhere under the root whose names hold its
///   text, in any case. A found entry's path from the root shows under the pointer. A double click
///   on a found folder shows it and clears the search.
/// - A texture, model, font or prefab drags as a [`Dragged`], and egui draws its cell under the
///   cursor. A double click on a sound shows its spectrogram ([`sound`](crate::sound)). Other
///   files show dimmed, because nothing in the editor opens or drags them.
/// - A right click opens an entry's menu. Reveal shows the entry in the OS's file manager. Open
///   opens a file with the OS's app for its kind ([`Shell`]). Spectrogram shows a sound's, and
///   Compare with shown compares the spectrogram shown with another sound's.
/// - Record records from the microphone into the folder shown ([`sound`](crate::sound)).
/// - An asset's ID file, `<file>.meta` beside it, doesn't show, unless the game lists a problem
///   with it, such as `asset.bad_meta` or `asset.duplicate_id`. That ID file shows in the warning
///   color, with the problem under the pointer.
pub struct Assets {
    root: PathBuf,
    /// The root or a folder under it.
    folder: PathBuf,
    /// What the search field holds. The search is this, trimmed and in lowercase.
    search: String,
    /// `None` until the first background scan finishes. Refreshed in the background after
    /// [`RELIST`], once another folder shows, once `problems` change, or once the search changes.
    listed: Option<Listed>,
    /// The ID files of the assets the game last listed with a problem, each with the problem.
    ///
    /// They're kept while no game serves, because `gg run` restarts the game.
    problems: HashMap<PathBuf, String>,
    /// Normalized search text last sent to the background scanner.
    last_search: String,
    /// Monotonic scan generation; results from older generations are dropped.
    generation: u64,
    /// Generation currently running on the background scanner, if any.
    in_flight: Option<u64>,
    /// Whether inputs changed since the last scan was dispatched.
    dirty: bool,
    /// Background `"editor-assets"` scanner worker, respawned cleanly if it ever disconnects.
    /// Dropping it lets the worker exit without blocking `Drop`.
    worker: Option<AssetsWorker>,
    run: Run,
    spectrograms: Spectrograms,
    thumbnails: Thumbnails,
}

struct AssetsWorker {
    req_tx: Sender<ScanReq>,
    res_rx: Receiver<ScanRes>,
}

struct ScanReq {
    generation: u64,
    root: PathBuf,
    folder: PathBuf,
    search: String,
    problems: HashMap<PathBuf, String>,
    ctx: Option<egui::Context>,
}

struct ScanRes {
    generation: u64,
    folder: PathBuf,
    search: String,
    at: Instant,
    entries: Result<Vec<Entry>, String>,
}

struct Listed {
    at: Instant,
    /// The search whose finds it lists, or empty for the folder's entries.
    search: String,
    /// In [`entries`]' or [`found`]'s order, or why the folder couldn't be listed.
    entries: Result<Vec<Entry>, String>,
}

struct Entry {
    path: PathBuf,
    /// The name as shown, with its non-Unicode parts replaced.
    name: String,
    kind: Kind,
    /// What the game says is wrong with this ID file.
    problem: Option<String>,
    /// For an entry a search found, its path from the root, with `/` between its parts.
    found: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Folder,
    /// A texture, model, font or prefab, known by extension. It drags.
    Asset(AssetKind),
    File,
}

/// What a click in the panel chose.
#[derive(Debug, PartialEq)]
enum Chosen {
    /// A folder to show.
    Folder(PathBuf),
    /// What the OS is to do with a file or folder.
    Shell(Shell, PathBuf),
    /// A sound whose spectrogram to show.
    Spectrogram(PathBuf),
    /// A sound to compare the spectrogram shown with.
    Compare(PathBuf),
    /// A folder to record into from the microphone.
    Record(PathBuf),
}

impl Assets {
    /// Makes the panel at folder `root`, spawning its background scanner thread and starting the
    /// initial scan immediately.
    ///
    /// `root` needn't exist. If it doesn't, the panel says why it can't list it.
    pub fn new(root: PathBuf) -> Self {
        let mut assets = Self {
            folder: root.clone(),
            root,
            search: String::new(),
            listed: None,
            problems: HashMap::new(),
            last_search: String::new(),
            generation: 0,
            in_flight: None,
            dirty: true,
            worker: None,
            run: Box::new(|shell, path| shell.run(path)),
            spectrograms: Spectrograms::default(),
            thumbnails: Thumbnails::default(),
        };
        assets.request_scan(None);
        assets
    }

    /// Spawns the `"editor-assets"` background scanner thread on first use or after recovery.
    fn ensure_worker(&mut self) -> &AssetsWorker {
        self.worker.get_or_insert_with(|| {
            let (req_tx, req_rx) = mpsc::channel::<ScanReq>();
            let (res_tx, res_rx) = mpsc::channel::<ScanRes>();
            crate::spawn_named("editor-assets", move || {
                while let Ok(mut req) = req_rx.recv() {
                    while let Ok(newer) = req_rx.try_recv() {
                        req = newer;
                    }
                    let entries = scan_assets(&req.root, &req.folder, &req.search, &req.problems);
                    let target = if req.search.is_empty() {
                        req.folder
                    } else {
                        req.root
                    };
                    let ctx = req.ctx;
                    let res = ScanRes {
                        generation: req.generation,
                        folder: target,
                        search: req.search,
                        at: Instant::now(),
                        entries,
                    };
                    if res_tx.send(res).is_err() {
                        break;
                    }
                    if let Some(ctx) = ctx {
                        ctx.request_repaint();
                    }
                }
            });
            AssetsWorker { req_tx, res_rx }
        })
    }

    /// Takes the game's listing of its assets, `listed`, for the problems with their ID files.
    ///
    /// Triggers a background rescan at once if the problems changed.
    pub fn take_listed(&mut self, listed: &[ListedAsset]) {
        let problems: HashMap<PathBuf, String> = (listed.iter())
            .filter_map(|asset| {
                let problem = asset.problem.as_ref()?;
                let file = id_file(&self.root, &asset.path);
                Some((file, format!("[{}] {}", problem.code, problem.message)))
            })
            .collect();
        if problems != self.problems {
            self.problems = problems;
            self.dirty = true;
            self.request_scan(None);
        }
    }

    /// The ID files with problems, by path, each with its problem.
    #[cfg(test)]
    pub(crate) fn problems(&self) -> &HashMap<PathBuf, String> {
        &self.problems
    }

    /// Dispatches a new background scan generation and records it in flight.
    fn request_scan(&mut self, ctx: Option<egui::Context>) {
        let search = self.search.trim().to_lowercase();
        self.generation = self.generation.wrapping_add(1);
        self.last_search = search.clone();
        self.dirty = false;
        self.in_flight = Some(self.generation);
        let req = ScanReq {
            generation: self.generation,
            root: self.root.clone(),
            folder: self.folder.clone(),
            search,
            problems: self.problems.clone(),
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
        let listed = res
            .entries
            .iter()
            .flatten()
            .map(|entry| entry.path.as_path());
        self.thumbnails.keep(listed);
        if let Err(why) = &res.entries {
            let before = (self.listed.as_ref()).and_then(|listed| listed.entries.as_ref().err());
            if before != Some(why) {
                warn!(
                    code = codes::EDITOR_UNLISTED_FOLDER.as_str(),
                    path = %res.folder.display(),
                    "{why}"
                );
            }
        }
        self.listed = Some(Listed {
            at: res.at,
            search: res.search,
            entries: res.entries,
        });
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
            self.request_scan(None);
        }
        let start = Instant::now();
        loop {
            self.poll_results();
            if self.in_flight.is_none() && self.listed.is_some() && !self.dirty {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "assets background scan timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Draws the panel.
    ///
    /// First come Back, off at the root and while searching, where the folder shown is, and
    /// Record. Then come the search field and the folder's entries or the search's finds, or why
    /// they couldn't be listed. Directory reads run on a background thread so `show` never blocks
    /// on filesystem I/O, keeping the previous listing visible while a refresh runs.
    pub fn show(&mut self, ui: &mut egui::Ui, ears: &mut dyn Ears) {
        self.poll_results();
        let now = Instant::now();
        let search = self.search.trim().to_lowercase();
        if search != self.last_search {
            self.dirty = true;
        }
        let fresh = self.listed.as_ref().is_some_and(|listed| {
            now.duration_since(listed.at) < RELIST && listed.search == search
        });
        if self.dirty || (!fresh && self.in_flight.is_none()) {
            self.request_scan(Some(ui.ctx().clone()));
        }
        let searching = (self.listed.as_ref()).is_some_and(|listed| !listed.search.is_empty());
        self.thumbnails.take(ui.ctx());
        let mut chosen = None;
        ui.horizontal(|ui| {
            let above = self.folder.parent();
            let above = above.filter(|_| self.folder != self.root && !searching);
            let back = ui.add_enabled(above.is_some(), Button::new(back()));
            if back.on_hover_text("Back to the folder above").clicked() {
                chosen = above.map(|above| Chosen::Folder(above.to_path_buf()));
            }
            // Search and Record keep to the right end, and a long place is cut short before them.
            let place = self.place(searching);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let tip = "Records from the microphone into this folder";
                if ui.button("Record").on_hover_text(tip).clicked() {
                    chosen = Some(Chosen::Record(self.folder.clone()));
                }
                let [widest, narrowest] = SEARCH;
                let field = TextEdit::singleline(&mut self.search)
                    .hint_text("Search assets")
                    .desired_width((ui.available_width() / 2.0).clamp(narrowest, widest));
                ui.add(field);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(Label::new(place).truncate());
                });
            });
        });
        ui.separator();
        if let Some(Listed { entries, .. }) = &self.listed {
            match entries {
                Err(why) => {
                    ui.colored_label(ui.visuals().error_fg_color, why.as_str());
                }
                Ok(entries) if entries.is_empty() => {
                    ui.weak(if searching { "Nothing found" } else { "Empty" });
                }
                Ok(entries) => {
                    // Drawn whether or not Back chose a folder.
                    let shown = self.spectrograms.shown();
                    let thumbnails = &mut self.thumbnails;
                    let clicked = cells(ui, &self.folder, searching, entries, shown, thumbnails);
                    chosen = chosen.or(clicked);
                }
            }
        }
        match chosen {
            Some(Chosen::Folder(folder)) => {
                self.folder = folder;
                self.search.clear();
                self.dirty = true;
                self.request_scan(Some(ui.ctx().clone()));
            }
            Some(Chosen::Shell(shell, path)) => (self.run)(shell, &path),
            Some(Chosen::Spectrogram(path)) => self.spectrograms.open(path),
            Some(Chosen::Compare(path)) => self.spectrograms.compare(path),
            Some(Chosen::Record(folder)) => self.spectrograms.record(folder, ears),
            None => {}
        }
        self.thumbnails.ask(ui.ctx());
        self.spectrograms.show(ui.ctx(), ears);
    }

    /// Says where the folder shown is: the root's name, then the folders down to it, such as
    /// `assets/scenes`. While `searching`, it says the search is of all the root.
    fn place(&self, searching: bool) -> String {
        let name = |path: &Path| path.file_name().unwrap_or(path.as_os_str()).to_owned();
        let mut place = name(&self.root).to_string_lossy().into_owned();
        if searching {
            return format!("Found in all of {place}");
        }
        let under = self.folder.strip_prefix(&self.root);
        for part in under.unwrap_or(Path::new("")) {
            place.push('/');
            place.push_str(&part.to_string_lossy());
        }
        place
    }
}

/// Pure directory/search scan run on the `"editor-assets"` worker thread.
fn scan_assets(
    root: &Path,
    folder: &Path,
    search: &str,
    problems: &HashMap<PathBuf, String>,
) -> Result<Vec<Entry>, String> {
    let listed = if search.is_empty() {
        entries(folder, problems)
    } else {
        found(root, search, problems)
    };
    let target = if search.is_empty() { folder } else { root };
    listed.map_err(|error| format!("Can't list {}: {error}", target.display()))
}

impl Shell {
    /// What an entry's menu calls it, naming the OS's file manager.
    fn label(self) -> &'static str {
        match self {
            Self::Reveal if cfg!(target_os = "macos") => "Reveal in Finder",
            Self::Reveal if cfg!(windows) => "Show in Explorer",
            Self::Reveal => "Show in Folder",
            Self::Open => "Open",
        }
    }

    /// The OS's command that does this with the file or folder at `path`.
    ///
    /// - macOS: `open -R` to reveal, and `open`.
    /// - Windows: Explorer, given `/select,` to reveal.
    /// - Elsewhere: `xdg-open`, of the folder `path` is in to reveal, because the file managers
    ///   share no way to select a file.
    fn command(self, path: &Path) -> Command {
        let (program, flag) = if cfg!(target_os = "macos") {
            ("open", "-R")
        } else if cfg!(windows) {
            ("explorer", "/select,")
        } else {
            ("xdg-open", "")
        };
        let mut command = Command::new(program);
        let mut path = path;
        if self == Self::Reveal {
            if flag.is_empty() {
                let parent = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty());
                path = parent.unwrap_or(Path::new("."));
            } else {
                command.arg(flag);
            }
        }
        command.arg(path);
        command
    }

    /// Has the OS do this with the file or folder at `path`, without waiting for it.
    ///
    /// The command runs with no input or output, and a thread of its own waits for it. Warns
    /// (`editor.shell_failed`) if it can't start, or if it fails with what it wrote to stderr.
    /// Explorer's status isn't read, because it ends in 1 even after it opens.
    fn run(self, path: &Path) {
        let mut command = self.command(path);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let program = command.get_program().to_string_lossy().into_owned();
        let verb = match self {
            Self::Reveal => "show",
            Self::Open => "open",
        };
        let shown = path.display().to_string();
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let why = format!("Can't run {program} to {verb} {shown}: {error}");
                warn!(
                    code = codes::EDITOR_SHELL_FAILED.as_str(),
                    path = shown,
                    "{why}"
                );
                return;
            }
        };
        crate::spawn_named("gg-ed-shell", move || {
            let output = child.wait_with_output();
            let why = match output {
                Ok(output) if output.status.success() || cfg!(windows) => return,
                Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                Err(error) => error.to_string(),
            };
            let why = format!("{program} couldn't {verb} {shown}: {why}");
            warn!(
                code = codes::EDITOR_SHELL_FAILED.as_str(),
                path = shown,
                "{why}"
            );
        });
    }
}

/// Lists `folder`'s entries, except assets' ID files beside them that have no `problems`.
///
/// Folders come first, then files. Each sorts by name regardless of case, then as spelled. A link
/// counts as what it leads to, and as a file if it leads nowhere. A link to an asset is a file too,
/// because the game's scan takes no asset through a link.
///
/// The listing runs on the main thread. A folder of many thousands of files would hold up the main
/// thread some milliseconds each second it shows. A watching thread wouldn't.
fn entries(folder: &Path, problems: &HashMap<PathBuf, String>) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    // The regular files, with links not followed, like the game's scan of its assets.
    let mut files = HashSet::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        // Listing gives each entry's type without following links. Only a link takes one more call.
        let file_type = entry.file_type()?;
        let is_folder = if file_type.is_symlink() {
            path.is_dir()
        } else {
            file_type.is_dir()
        };
        if file_type.is_file() {
            files.insert(path.clone());
        }
        // An asset is a regular file, like in the game's scan.
        let kind = match AssetKind::of(&path) {
            _ if is_folder => Kind::Folder,
            // A UI's file doesn't drag, because nothing in the view takes it.
            Some(asset) if file_type.is_file() && asset != AssetKind::Ui => Kind::Asset(asset),
            _ => Kind::File,
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let problem = problems.get(&path).cloned();
        entries.push(Entry {
            path,
            name,
            kind,
            problem,
            found: None,
        });
    }
    // An ID file beside its asset is dropped, because it would only double the asset, unless the
    // game lists a problem with it. Other ID files show, and the game warns of each: one without
    // its asset, one named for its asset except for case, and one beside a link. Names match
    // exactly, like in the game's scan, whatever the file system ignores.
    entries.retain(|entry| {
        let asset = entry.path.with_extension("");
        let id_file = entry.kind != Kind::Folder
            && entry.path.extension() == Some(OsStr::new(Meta::EXTENSION))
            && AssetKind::of(&asset).is_some();
        !(id_file && files.contains(&asset)) || entry.problem.is_some()
    });
    entries.sort_by_cached_key(|entry| {
        let file = entry.kind != Kind::Folder;
        (file, entry.name.to_lowercase(), entry.name.clone())
    });
    Ok(entries)
}

/// Lists the files and folders anywhere under `root` whose names hold `search`, which is lowercase,
/// in any case.
///
/// - Each folder lists as [`entries`] lists it, so the same ID files hide.
/// - Folders come first, then files, each by name as [`entries`] sorts them, then by path.
/// - A link to a folder isn't searched, so a link to a folder above can't loop.
/// - A folder under the root that can't be listed is passed over.
///
/// The search runs on the main thread each [`RELIST`]. A root of tens of thousands of files would
/// hold up the main thread each second it shows, like a large folder does.
fn found(root: &Path, search: &str, problems: &HashMap<PathBuf, String>) -> io::Result<Vec<Entry>> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let listed = match entries(&folder, problems) {
            Ok(listed) => listed,
            Err(error) if folder == root => return Err(error),
            Err(_) => continue,
        };
        for mut entry in listed {
            let linked = fs::symlink_metadata(&entry.path).is_ok_and(|meta| meta.is_symlink());
            if entry.kind == Kind::Folder && !linked {
                folders.push(entry.path.clone());
            }
            if entry.name.to_lowercase().contains(search) {
                let under = entry.path.strip_prefix(root).unwrap_or(&entry.path);
                let parts = under.iter().map(OsStr::to_string_lossy);
                entry.found = Some(parts.collect::<Vec<_>>().join("/"));
                found.push(entry);
            }
        }
    }
    found.sort_by_cached_key(|entry| {
        let file = entry.kind != Kind::Folder;
        let name = entry.name.clone();
        (file, entry.name.to_lowercase(), name, entry.found.clone())
    });
    Ok(found)
}

/// The ID file of the asset at `path`, as the game lists it, under asset root `root`.
///
/// The game's paths go from the root, their parts split by `/` on every OS.
fn id_file(root: &Path, path: &str) -> PathBuf {
    let mut file = root.to_path_buf();
    file.extend(path.split('/'));
    file.as_mut_os_string()
        .push(format!(".{}", Meta::EXTENSION));
    file
}

/// Draws `folder`'s `entries`, or a search's if `searching`, in rows of as many as fit across,
/// scrolling down. `shown` is the sound whose spectrogram is shown, if any. A cell shows its
/// file's thumbnail from `thumbnails` once it has one.
///
/// Returns the folder a double click chose, or what an entry's menu chose.
fn cells(
    ui: &mut egui::Ui,
    folder: &Path,
    searching: bool,
    entries: &[Entry],
    shown: Option<&Path>,
    thumbnails: &mut Thumbnails,
) -> Option<Chosen> {
    let gap = ui.spacing().item_spacing.x;
    let across = (ui.available_width() + gap) / (CELL + gap);
    let across = across.floor().max(1.0) as usize;
    let rows = entries.len().div_ceil(across);
    let mut chosen = None;
    // Each folder has its own scroll, and so do a search's finds, so each shows from its top.
    let scroll = if searching {
        ScrollArea::vertical().id_salt("gg editor assets found")
    } else {
        ScrollArea::vertical().id_salt(folder)
    };
    scroll
        .auto_shrink(false)
        .show_rows(ui, cell_height(ui), rows, |ui, rows| {
            for row in rows {
                let start = row * across;
                let end = (start + across).min(entries.len());
                ui.horizontal(|ui| {
                    for entry in &entries[start..end] {
                        if let Some(clicked) = cell(ui, entry, shown, thumbnails) {
                            chosen = Some(clicked);
                        }
                    }
                });
            }
        });
    chosen
}

/// Draws `entry`'s cell. Returns its folder or sound if double-clicked, or what its menu chose.
///
/// - An asset's cell is a drag source.
/// - The tooltip is a found entry's path, or else a name cut short, whole. A problem shows below
///   it.
/// - A right click opens the menu: Reveal for any entry, Open for a file, and Spectrogram for a
///   sound. Compare with shown is for a sound other than `shown`, the one whose spectrogram is
///   shown.
fn cell(
    ui: &mut egui::Ui,
    entry: &Entry,
    shown: Option<&Path>,
    thumbnails: &mut Thumbnails,
) -> Option<Chosen> {
    // The ID comes from the path, so no two cells share one, however alike they look.
    let id = Id::unique(("gg editor asset", &entry.path));
    let (response, cut) = match entry.kind {
        Kind::Asset(kind) => {
            let path = entry.path.clone();
            let dragged = ui.ctx().is_being_dragged(id);
            let source = ui.dnd_drag_source(id, Dragged { path, kind }, |ui| {
                draw(ui, entry, thumbnails).1
            });
            // The drag source senses only drags. The menu needs clicks, except while the cell is
            // dragged, when it's drawn on a layer of its own.
            let response = if dragged {
                source.response
            } else {
                let clicks = ui.interact(source.response.rect, id.with("menu"), Sense::CLICK);
                source.response | clicks
            };
            (response, source.inner)
        }
        Kind::Folder | Kind::File => {
            let (rect, cut) = draw(ui, entry, thumbnails);
            (ui.interact(rect, id, Sense::CLICK), cut)
        }
    };
    let name = (entry.found.as_deref()).or(cut.then_some(entry.name.as_str()));
    let tip = match (name, &entry.problem) {
        (Some(name), Some(problem)) => Some(format!("{name}\n{problem}")),
        (name, problem) => name.or(problem.as_deref()).map(str::to_owned),
    };
    let response = match tip {
        Some(tip) => response.on_hover_text(tip),
        None => response,
    };
    let mut chosen = None;
    response.context_menu(|ui| {
        let mut shells = vec![Shell::Reveal];
        if entry.kind != Kind::Folder {
            shells.push(Shell::Open);
        }
        for shell in shells {
            if ui.button(shell.label()).clicked() {
                chosen = Some(Chosen::Shell(shell, entry.path.clone()));
            }
        }
        if sound(entry) && ui.button("Spectrogram").clicked() {
            chosen = Some(Chosen::Spectrogram(entry.path.clone()));
        }
        let other = shown.is_some_and(|shown| shown != entry.path);
        if sound(entry) && other && ui.button("Compare with shown").clicked() {
            chosen = Some(Chosen::Compare(entry.path.clone()));
        }
    });
    let opened = response.double_clicked().then(|| match entry.kind {
        Kind::Folder => Some(Chosen::Folder(entry.path.clone())),
        _ if sound(entry) => Some(Chosen::Spectrogram(entry.path.clone())),
        _ => None,
    });
    chosen.or(opened.flatten())
}

/// Whether `entry` is a sound's file, which shows a spectrogram.
fn sound(entry: &Entry) -> bool {
    entry.kind == Kind::File && is_sound(&entry.path)
}

/// A cell's height: its icon and a line of text.
fn cell_height(ui: &egui::Ui) -> f32 {
    3.0 * PAD + ICON + ui.text_style_height(&TextStyle::Body)
}

/// Places and paints `entry`'s cell.
///
/// The cell is lit under the pointer, then shows its thumbnail from `thumbnails`, or else its icon,
/// and its name. A name wider than the cell is cut short with an ellipsis. Returns the cell's rect
/// and whether the name was cut.
fn draw(ui: &mut egui::Ui, entry: &Entry, thumbnails: &mut Thumbnails) -> (Rect, bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(CELL, cell_height(ui)), Sense::hover());
    let width = CELL - 2.0 * PAD;
    let name = WidgetText::from(entry.name.as_str());
    let galley = name.into_galley(ui, Some(TextWrapMode::Truncate), width, TextStyle::Body);
    let cut = galley.elided;
    if ui.is_rect_visible(rect) {
        let visuals = ui.visuals();
        let painter = ui.painter();
        if ui.rect_contains_pointer(rect) {
            let lit = &visuals.widgets.hovered;
            painter.rect_filled(rect, lit.corner_radius, lit.weak_bg_fill);
        }
        let color = match entry.kind {
            _ if entry.problem.is_some() => visuals.warn_fg_color,
            Kind::Folder | Kind::Asset(_) => visuals.text_color(),
            Kind::File if sound(entry) => visuals.text_color(),
            Kind::File => visuals.weak_text_color(),
        };
        let icon = Rect::from_min_size(
            pos2(rect.center().x - ICON / 2.0, rect.min.y + PAD),
            Vec2::splat(ICON),
        );
        match thumbnails.of(&entry.path) {
            Some((texture, [width, height])) => {
                // Fitted in the icon's square, centered.
                let scale = ICON / width.max(height) as f32;
                let size = vec2(width as f32, height as f32) * scale;
                let fitted = Rect::from_center_size(icon.center(), size);
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter.image(texture.id(), fitted, uv, Color32::WHITE);
            }
            // A folder's shape is solid, so in its name's color it would outshine the names.
            None if entry.kind == Kind::Folder && entry.problem.is_none() => {
                paint(painter, icon, entry.kind, visuals.weak_text_color());
            }
            None => paint(painter, icon, entry.kind, color),
        }
        let at = pos2(rect.center().x - galley.size().x / 2.0, icon.max.y + PAD);
        painter.galley(at, galley, color);
    }
    (rect, cut)
}

/// Paints a `kind` entry's icon in square `rect`, in `color`.
///
/// The icon is shapes like the toolbar's: a folder, or a page with a folded corner.
fn paint(painter: &Painter, rect: Rect, kind: Kind, color: Color32) {
    let scale = rect.width() / 16.0;
    // From the top left of a square 16 across.
    let at = |x: f32, y: f32| rect.min + vec2(x, y) * scale;
    match kind {
        Kind::Folder => {
            // The tab runs into the body, whose corner under it is square.
            let round = CornerRadius::from(scale);
            let tab = Rect::from_min_max(at(1.5, 2.75), at(7.0, 6.0));
            painter.rect_filled(tab, round, color);
            let body = Rect::from_min_max(at(1.5, 4.25), at(14.5, 13.25));
            painter.rect_filled(body, CornerRadius { nw: 0, ..round }, color);
        }
        Kind::Asset(_) | Kind::File => {
            let line = Stroke::new(0.75 * scale, color);
            let page = vec![
                at(3.5, 1.5),
                at(9.5, 1.5),
                at(12.5, 4.5),
                at(12.5, 14.5),
                at(3.5, 14.5),
            ];
            painter.add(Shape::closed_line(page, line));
            let fold = vec![at(9.5, 1.5), at(9.5, 4.5), at(12.5, 4.5)];
            painter.add(Shape::line(fold, line));
        }
    }
}

/// Back's icon: a left arrow, painted like the toolbar's icons.
fn back() -> Atom<'static> {
    Atom::paint(Vec2::splat(BACK), |ui, args| {
        let (rect, color) = (args.rect, args.fallback_text_color);
        let scale = rect.width() / 16.0;
        let at = |x: f32, y: f32| rect.min + vec2(x, y) * scale;
        let painter = ui.painter();
        painter.line_segment([at(5.0, 8.0), at(14.0, 8.0)], Stroke::new(1.5, color));
        let head = vec![at(1.5, 8.0), at(6.5, 3.5), at(6.5, 12.5)];
        painter.add(Shape::convex_polygon(head, color, Stroke::NONE));
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::thread;

    use gg_engine::egui::{Event, Modifiers, PointerButton, Pos2, RawInput};

    use super::*;
    use crate::sound::tests::Heard;

    /// A test's own empty directory in the OS's temp directory.
    ///
    /// It is removed as the test ends, whether the test failed or not.
    pub(crate) struct Scratch(pub(crate) PathBuf);

    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("gg-editor-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).expect("made");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The text in `shapes`, a frame's output, with where each was drawn.
    pub(crate) fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, Rect)> {
        fn find(shape: &egui::Shape, texts: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        find(shape, texts);
                    }
                }
                egui::Shape::Text(text) => {
                    texts.push((text.galley.text().to_owned(), text.visual_bounding_rect()));
                }
                _ => {}
            }
        }
        let mut texts = Vec::new();
        for clipped in shapes {
            find(&clipped.shape, &mut texts);
        }
        texts
    }

    /// Where `text` was drawn among `texts`.
    pub(crate) fn find(texts: &[(String, Rect)], text: &str) -> Rect {
        let found = texts.iter().find(|(drawn, _)| drawn == text);
        found.unwrap_or_else(|| panic!("no {text}: {texts:?}")).1
    }

    /// Folders come first, then files, by name regardless of case, then as spelled.
    ///
    /// Non-Latin names sort among them. A folder's name never makes it a file or an asset.
    /// Textures, models, fonts and prefabs are assets by extension, in any case. A UI's file is a
    /// file that doesn't drag.
    ///
    /// An asset's ID file beside it doesn't show, and neither does a UI's. These ID files do show:
    ///
    /// - one named for its asset except for case, which the game warns of;
    /// - one without its asset;
    /// - a folder at its name;
    /// - any other `.meta` file, even beside its namesake;
    /// - where links can be made, one beside a link to a file. Neither the game's scan nor the
    ///   panel takes the link as an asset.
    #[test]
    fn a_folder_lists_its_folders_then_its_files_by_name() {
        let scratch = Scratch::new("assets-listed");
        for folder in ["b", "A", "maps.ron", "old.png.meta", "shown.gltf"] {
            fs::create_dir(scratch.0.join(folder)).expect("made");
        }
        for file in [
            "уровень.ron",
            "c.png",
            "c.png.meta",
            "d.png",
            "d.png.META",
            "E.png",
            "e.png.meta",
            "gone.png.meta",
            "lamp.Prefab",
            "lamp.Prefab.meta",
            "menu.ui",
            "menu.ui.meta",
            "notes.meta",
            "old.png",
            "B.ron",
            "B.ron.meta",
            "a.RON",
            "rock.GLB",
            "title.TTF",
            "Z.txt",
        ] {
            fs::write(scratch.0.join(file), "").expect("written");
        }
        let listed = entries(&scratch.0, &HashMap::new()).expect("listed");
        let listed: Vec<(&str, Kind)> = (listed.iter())
            .map(|entry| (entry.name.as_str(), entry.kind))
            .collect();
        let texture = Kind::Asset(AssetKind::Texture);
        let expected = [
            ("A", Kind::Folder),
            ("b", Kind::Folder),
            ("maps.ron", Kind::Folder),
            ("old.png.meta", Kind::Folder),
            ("shown.gltf", Kind::Folder),
            ("a.RON", Kind::File),
            ("B.ron", Kind::File),
            ("B.ron.meta", Kind::File),
            ("c.png", texture),
            ("d.png", texture),
            ("d.png.META", Kind::File),
            ("E.png", texture),
            ("e.png.meta", Kind::File),
            ("gone.png.meta", Kind::File),
            ("lamp.Prefab", Kind::Asset(AssetKind::Prefab)),
            ("menu.ui", Kind::File),
            ("notes.meta", Kind::File),
            ("old.png", texture),
            ("rock.GLB", Kind::Asset(AssetKind::Model)),
            ("title.TTF", Kind::Asset(AssetKind::Font)),
            ("Z.txt", Kind::File),
            ("уровень.ron", Kind::File),
        ];
        assert_eq!(listed, expected);
        #[cfg(unix)]
        {
            let link = scratch.0.join("linked.png");
            std::os::unix::fs::symlink(scratch.0.join("c.png"), link).expect("linked");
            fs::write(scratch.0.join("linked.png.meta"), "").expect("written");
            let listed = entries(&scratch.0, &HashMap::new()).expect("listed");
            let kinds: Vec<(&str, Kind)> = (listed.iter())
                .map(|entry| (entry.name.as_str(), entry.kind))
                .collect();
            let both = kinds.contains(&("linked.png", Kind::File))
                && kinds.contains(&("linked.png.meta", Kind::File));
            assert!(both, "{kinds:?}");
        }
    }

    /// Runs a frame of `assets` 400 points wide, with `events`, and returns the text it drew.
    fn frame(ctx: &egui::Context, assets: &mut Assets, events: Vec<Event>) -> Vec<(String, Rect)> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
            events,
            ..RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| assets.show(ui, &mut Heard::default()));
        // Like the renderer would.
        output.textures_delta.clear();
        texts(&output.shapes)
    }

    /// Runs frames of `assets` until the thumbnails' thread is drawing nothing and nothing is
    /// asked for, for up to 10 s. Returns the last frame's shapes.
    fn drawn(ctx: &egui::Context, assets: &mut Assets) -> Vec<egui::epaint::ClippedShape> {
        let start = Instant::now();
        loop {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
                ..RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| assets.show(ui, &mut Heard::default()));
            output.textures_delta.clear();
            if !assets.thumbnails.busy() {
                return output.shapes;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "still drawing");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// How many images `shapes` draw, other than text.
    fn images(shapes: &[egui::epaint::ClippedShape]) -> usize {
        fn count(shape: &egui::Shape) -> usize {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().map(count).sum(),
                egui::Shape::Mesh(mesh) => {
                    usize::from(mesh.texture_id != egui::TextureId::default())
                }
                _ => 0,
            }
        }
        shapes.iter().map(|clipped| count(&clipped.shape)).sum()
    }

    /// A texture's cell shows its thumbnail once the thread draws it, and one whose file doesn't
    /// decode keeps its icon. A thumbnail is drawn again once its file changes.
    #[test]
    fn a_textures_cell_shows_its_thumbnail() {
        let scratch = Scratch::new("assets-thumbnails");
        let red = scratch.0.join("red.png");
        let png = gg_engine::cook::png;
        fs::write(&red, png(&[255, 0, 0, 255].repeat(4), [2, 2])).expect("written");
        let bad = scratch.0.join("bad.png");
        fs::write(&bad, "not a PNG").expect("written");
        let ctx = egui::Context::default();
        let mut assets = Assets::new(scratch.0.clone());
        assets.wait_for_scan();
        frame(&ctx, &mut assets, Vec::new());
        // One drawn a frame, the first asked for first.
        drawn(&ctx, &mut assets);
        let shapes = drawn(&ctx, &mut assets);
        assert!(assets.thumbnails.has(&red));
        assert!(!assets.thumbnails.has(&bad));
        assert_eq!(images(&shapes), 1);

        fs::write(&red, png(&[0, 0, 255, 255].repeat(16), [4, 4])).expect("written");
        assets.dirty = true;
        assets.wait_for_scan();
        frame(&ctx, &mut assets, Vec::new());
        assert!(!assets.thumbnails.has(&red), "forgotten as it changed");
        let shapes = drawn(&ctx, &mut assets);
        assert!(assets.thumbnails.has(&red));
        assert_eq!(images(&shapes), 1);
    }

    /// Clicks at `at`, `times` times, one event a frame.
    fn click(ctx: &egui::Context, assets: &mut Assets, at: Pos2, times: usize) {
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(ctx, assets, vec![Event::PointerMoved(at)]);
        for _ in 0..times {
            frame(ctx, assets, vec![button(true)]);
            frame(ctx, assets, vec![button(false)]);
        }
    }

    /// A double click on a folder shows it from the next frame, with where it is.
    ///
    /// Back shows the folder above, up to the root. At the root, Back is off.
    #[test]
    fn a_double_click_shows_a_folder_and_back_the_one_above() {
        let scratch = Scratch::new("assets-browsed");
        let scenes = scratch.0.join("scenes");
        fs::create_dir(&scenes).expect("made");
        fs::write(scenes.join("level.ron"), "").expect("written");
        let root = scratch.0.file_name().expect("named").to_string_lossy();
        let mut assets = Assets::new(scratch.0.clone());
        assets.wait_for_scan();
        let ctx = egui::Context::default();
        frame(&ctx, &mut assets, Vec::new());
        let shown = frame(&ctx, &mut assets, Vec::new());
        // Back's button: left of where the folder is.
        let place = find(&shown, &root);
        let back = Pos2::new(place.min.x - 16.0, place.center().y);
        click(&ctx, &mut assets, find(&shown, "scenes").center(), 1);
        assert_eq!(assets.folder, scratch.0, "a single click");
        click(&ctx, &mut assets, find(&shown, "scenes").center(), 2);
        assert_eq!(assets.folder, scenes);
        assets.wait_for_scan();
        let shown = frame(&ctx, &mut assets, Vec::new());
        find(&shown, "level.ron");
        find(&shown, &format!("{root}/scenes"));
        for _ in 0..2 {
            click(&ctx, &mut assets, back, 1);
            assert_eq!(assets.folder, scratch.0);
        }
        assets.wait_for_scan();
        find(&frame(&ctx, &mut assets, Vec::new()), "scenes");
    }

    /// An asset as the game lists it, at `path` from the asset root, with a problem of `code`.
    fn listed(path: &str, code: Option<&str>) -> ListedAsset {
        ListedAsset {
            id: code.is_none().then(|| "55bcfa88ac30e5a5".to_owned()),
            path: path.to_owned(),
            kind: AssetKind::Texture,
            loaded: false,
            loaded_sha256: None,
            problem: code.map(|code| gg_api::Failure::new(code, "its ID file is wrong")),
        }
    }

    /// An ID file shows once the game lists a problem with it, in a folder or at the root, and
    /// hides once the game lists none.
    ///
    /// An ID file of an asset listed without a problem stays hidden.
    #[test]
    fn an_id_file_with_a_problem_shows() {
        let scratch = Scratch::new("assets-problems");
        let textures = scratch.0.join("textures");
        fs::create_dir(&textures).expect("made");
        for file in ["rock.png", "rock.png.meta", "moss.png", "moss.png.meta"] {
            fs::write(textures.join(file), "").expect("written");
        }
        for file in ["sky.png", "sky.png.meta"] {
            fs::write(scratch.0.join(file), "").expect("written");
        }
        let names = |assets: &Assets| -> Vec<String> {
            let entries = entries(&assets.folder, &assets.problems).expect("listed");
            entries.into_iter().map(|entry| entry.name).collect()
        };
        let mut assets = Assets::new(scratch.0.clone());
        assert_eq!(names(&assets), ["textures", "sky.png"]);
        let problems = [
            listed("sky.png", Some("asset.duplicate_id")),
            listed(
                "textures/rock.png",
                Some(gg_api::codes::ASSET_BAD_META.as_str()),
            ),
            listed("textures/moss.png", None),
        ];
        assets.take_listed(&problems);
        assert_eq!(names(&assets), ["textures", "sky.png", "sky.png.meta"]);
        assets.wait_for_scan();
        let ctx = egui::Context::default();
        let shown = frame(&ctx, &mut assets, Vec::new());
        find(&shown, "sky.png.meta");
        assets.folder = textures;
        assert_eq!(names(&assets), ["moss.png", "rock.png", "rock.png.meta"]);
        let gen_before = assets.generation;
        assets.take_listed(&[listed("textures/rock.png", None)]);
        assert_ne!(assets.generation, gen_before, "rescan triggered at once");
        assert_eq!(names(&assets), ["moss.png", "rock.png"]);
    }

    /// Makes `files`, empty, and the folders they're in, under `root`.
    fn make(root: &Path, files: &[&str]) {
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().expect("in a folder")).expect("made");
            fs::write(path, "").expect("written");
        }
    }

    /// A search finds the files and folders anywhere under the root whose names hold it, in any
    /// case.
    ///
    /// Folders come first, then files, by name, then by path. Each has its path from the root. An
    /// asset's ID file stays hidden. Where links can be made, a link to a folder above is found
    /// by name but not searched, so the search ends.
    #[test]
    fn a_search_finds_names_anywhere_under_the_root() {
        let scratch = Scratch::new("assets-found");
        make(
            &scratch.0,
            &[
                "Stone.png",
                "Stone.png.meta",
                "textures/stone.png",
                "textures/stones/moss.png",
                "textures/grass.png",
                "scripts/stone_wall.luau",
            ],
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(&scratch.0, scratch.0.join("textures/stone_link"))
            .expect("linked");
        let found = found(&scratch.0, "stone", &HashMap::new()).expect("searched");
        let found: Vec<(&str, Kind)> = (found.iter())
            .map(|entry| (entry.found.as_deref().expect("a path"), entry.kind))
            .collect();
        let texture = Kind::Asset(AssetKind::Texture);
        let expected = vec![
            ("textures/stones", Kind::Folder),
            ("Stone.png", texture),
            ("textures/stone.png", texture),
            ("scripts/stone_wall.luau", Kind::File),
        ];
        #[cfg(unix)]
        let expected = [vec![("textures/stone_link", Kind::Folder)], expected].concat();
        assert_eq!(found, expected);
        let missing = scratch.0.join("missing");
        assert!(super::found(&missing, "stone", &HashMap::new()).is_err());
    }

    /// The text a cell's tooltip shows, under the pointer at `at` after a few frames.
    fn tip(ctx: &egui::Context, assets: &mut Assets, at: Pos2) -> Vec<(String, Rect)> {
        frame(ctx, assets, vec![Event::PointerMoved(at)]);
        let mut shown = Vec::new();
        // egui shows a tooltip once the pointer rests, a second of frames at 60 Hz.
        for _ in 0..60 {
            shown = frame(ctx, assets, Vec::new());
        }
        shown
    }

    /// Typed into the search field, a search shows what it finds from the next frame, in all of the
    /// root. Back is off while it shows.
    ///
    /// - A found entry's path from the root shows under the pointer.
    /// - A double click on a found folder shows that folder and clears the search.
    /// - A search that finds nothing says so.
    #[test]
    fn a_search_typed_shows_what_it_finds_and_a_found_folder_opens() {
        let scratch = Scratch::new("assets-searched");
        make(
            &scratch.0,
            &[
                "level.ron",
                "textures/stone.png",
                "textures/stones/moss.png",
            ],
        );
        let root = scratch.0.file_name().expect("named").to_string_lossy();
        let mut assets = Assets::new(scratch.0.clone());
        assets.wait_for_scan();
        let ctx = egui::Context::default();
        frame(&ctx, &mut assets, Vec::new());
        let shown = frame(&ctx, &mut assets, Vec::new());
        let field = find(&shown, "Search assets");
        click(&ctx, &mut assets, field.center(), 1);
        frame(&ctx, &mut assets, vec![Event::Text("STONE".to_owned())]);
        assert_eq!(assets.search, "STONE");
        frame(&ctx, &mut assets, Vec::new());
        assets.wait_for_scan();
        let shown = frame(&ctx, &mut assets, Vec::new());
        find(&shown, &format!("Found in all of {root}"));
        find(&shown, "stone.png");
        assert!(
            !shown.iter().any(|(text, _)| text == "level.ron"),
            "{shown:?}"
        );
        let stone = find(&shown, "stone.png");
        let shown = tip(&ctx, &mut assets, stone.center());
        find(&shown, "textures/stone.png");
        // Back, left of the place, does nothing while searching.
        let place = find(&shown, &format!("Found in all of {root}"));
        click(
            &ctx,
            &mut assets,
            pos2(place.min.x - 16.0, place.center().y),
            1,
        );
        assert_eq!(assets.folder, scratch.0);
        // Half a second of frames, so the next two clicks aren't taken with this one as three.
        for _ in 0..30 {
            frame(&ctx, &mut assets, Vec::new());
        }
        click(&ctx, &mut assets, find(&shown, "stones").center(), 2);
        assert_eq!(assets.folder, scratch.0.join("textures/stones"));
        assert_eq!(assets.search, "");
        assets.wait_for_scan();
        let shown = frame(&ctx, &mut assets, Vec::new());
        find(&shown, "moss.png");
        find(&shown, &format!("{root}/textures/stones"));
        assets.search = "rubble".to_owned();
        frame(&ctx, &mut assets, Vec::new());
        assets.wait_for_scan();
        find(&frame(&ctx, &mut assets, Vec::new()), "Nothing found");
    }

    /// Asks `assets` for its entries' menus' choices to be kept, not run.
    fn recorded(assets: &mut Assets) -> std::sync::mpsc::Receiver<(Shell, PathBuf)> {
        let (send, ran) = std::sync::mpsc::channel();
        assets.run = Box::new(move |shell, path| {
            send.send((shell, path.to_owned())).expect("sent");
        });
        ran
    }

    /// Right-clicks at `at`.
    fn right_click(ctx: &egui::Context, assets: &mut Assets, at: Pos2) {
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(
            ctx,
            assets,
            vec![Event::PointerMoved(at), button(true), button(false)],
        );
    }

    /// A right click on an entry opens its menu: Reveal for a folder, and Reveal and Open for a
    /// file or an asset, which drags too. A choice runs once, on the entry's path.
    #[test]
    fn an_entrys_menu_reveals_it_or_opens_a_file() {
        let scratch = Scratch::new("assets-menu");
        make(&scratch.0, &["stone.png", "notes.txt", "scenes/level.ron"]);
        let mut assets = Assets::new(scratch.0.clone());
        assets.wait_for_scan();
        let ran = recorded(&mut assets);
        let ctx = egui::Context::default();
        frame(&ctx, &mut assets, Vec::new());
        let shown = frame(&ctx, &mut assets, Vec::new());
        let reveal = Shell::Reveal.label();
        for (name, shell) in [
            ("stone.png", Shell::Open),
            ("notes.txt", Shell::Open),
            ("notes.txt", Shell::Reveal),
            ("scenes", Shell::Reveal),
        ] {
            right_click(&ctx, &mut assets, find(&shown, name).center());
            // The menu fades in over a few frames.
            let menu = (0..10).fold(Vec::new(), |_, _| frame(&ctx, &mut assets, Vec::new()));
            find(&menu, reveal);
            let opens = menu.iter().any(|(text, _)| text == "Open");
            assert_eq!(opens, name != "scenes", "{name}: {menu:?}");
            click(&ctx, &mut assets, find(&menu, shell.label()).center(), 1);
            let chose: Vec<_> = ran.try_iter().collect();
            assert_eq!(chose, [(shell, scratch.0.join(name))], "{name}");
            let after = (0..10).fold(Vec::new(), |_, _| frame(&ctx, &mut assets, Vec::new()));
            assert!(
                !after.iter().any(|(text, _)| text == reveal),
                "closed: {after:?}"
            );
        }
        assert_eq!(assets.folder, scratch.0, "no menu shows a folder");
    }

    /// A double click on a sound, or its menu's Spectrogram, shows its spectrogram. Other files'
    /// menus have no Spectrogram. Another sound's menu compares it with the one shown, and the
    /// shown sound's menu doesn't. Record records into the folder shown.
    #[test]
    fn a_sound_shows_its_spectrogram() {
        let scratch = Scratch::new("assets-sound");
        make(&scratch.0, &["hit.wav", "miss.wav", "notes.txt"]);
        let mut assets = Assets::new(scratch.0.clone());
        assets.wait_for_scan();
        let ctx = egui::Context::default();
        frame(&ctx, &mut assets, Vec::new());
        let shown = frame(&ctx, &mut assets, Vec::new());
        let hit = scratch.0.join("hit.wav");
        click(&ctx, &mut assets, find(&shown, "hit.wav").center(), 2);
        assert_eq!(assets.spectrograms.shown(), Some(hit.as_path()));
        assets.spectrograms = Spectrograms::default();
        right_click(&ctx, &mut assets, find(&shown, "notes.txt").center());
        let menu = (0..10).fold(Vec::new(), |_, _| frame(&ctx, &mut assets, Vec::new()));
        assert!(
            !menu.iter().any(|(text, _)| text == "Spectrogram"),
            "{menu:?}"
        );
        // Away from the menu, which closes.
        click(&ctx, &mut assets, Pos2::new(390.0, 290.0), 1);
        right_click(&ctx, &mut assets, find(&shown, "hit.wav").center());
        let menu = (0..10).fold(Vec::new(), |_, _| frame(&ctx, &mut assets, Vec::new()));
        assert!(
            !menu.iter().any(|(text, _)| text == "Compare with shown"),
            "{menu:?}"
        );
        click(&ctx, &mut assets, find(&menu, "Spectrogram").center(), 1);
        assert_eq!(assets.spectrograms.shown(), Some(hit.as_path()));
        // The window would cover the cell, and the menu goes over the window.
        assets.spectrograms = Spectrograms::default();
        frame(&ctx, &mut assets, Vec::new());
        right_click(&ctx, &mut assets, find(&shown, "miss.wav").center());
        assets.spectrograms.open(hit.clone());
        let menu = (0..10).fold(Vec::new(), |_, _| frame(&ctx, &mut assets, Vec::new()));
        click(
            &ctx,
            &mut assets,
            find(&menu, "Compare with shown").center(),
            1,
        );
        let miss = scratch.0.join("miss.wav");
        assert_eq!(assets.spectrograms.comparing(), Some(miss.as_path()));
        assert_eq!(assets.spectrograms.shown(), Some(hit.as_path()));
        // Record records into the folder shown, its button uncovered.
        assets.spectrograms = Spectrograms::default();
        let shown = frame(&ctx, &mut assets, Vec::new());
        click(&ctx, &mut assets, find(&shown, "Record").center(), 1);
        assert_eq!(assets.spectrograms.recording(), Some(scratch.0.as_path()));
    }

    /// Reveal and Open run the OS's own commands on the path.
    #[test]
    fn reveal_and_open_run_the_oss_commands() {
        let path = Path::new("/project/assets/stone.png");
        let command = |shell: Shell| {
            let command = shell.command(path);
            let args = command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned());
            (
                command.get_program().to_string_lossy().into_owned(),
                args.collect::<Vec<_>>(),
            )
        };
        let shown = path.to_string_lossy().into_owned();
        let folder = Path::new("/project/assets").to_string_lossy().into_owned();
        let (reveal, open) = if cfg!(target_os = "macos") {
            (("open", vec!["-R", &shown]), ("open", vec![&*shown]))
        } else if cfg!(windows) {
            (
                ("explorer", vec!["/select,", &shown]),
                ("explorer", vec![&*shown]),
            )
        } else {
            (("xdg-open", vec![&*folder]), ("xdg-open", vec![&*shown]))
        };
        let owned = |(program, args): (&str, Vec<&str>)| {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            (program.to_owned(), args)
        };
        assert_eq!(command(Shell::Reveal), owned(reveal));
        assert_eq!(command(Shell::Open), owned(open));
    }

    /// Ages `assets`' listing a second.
    fn age(assets: &mut Assets) {
        let listed = assets.listed.as_mut().expect("listed");
        listed.at = listed.at.checked_sub(RELIST).expect("a second earlier");
    }

    /// The folder shown is listed again once its listing is a second old, so a file added shows.
    ///
    /// A folder that can't be listed, such as one that is gone, says why.
    #[test]
    fn the_folder_shown_is_listed_again_a_second_on() {
        let scratch = Scratch::new("assets-relisted");
        let mut assets = Assets::new(scratch.0.clone());
        assets.wait_for_scan();
        let ctx = egui::Context::default();
        let drew = |shown: &[(String, Rect)], text: &str| shown.iter().any(|(t, _)| t == text);
        assert!(drew(&frame(&ctx, &mut assets, Vec::new()), "Empty"));
        fs::write(scratch.0.join("level.ron"), "").expect("written");
        // Mark it listed just now, however long the first frame took.
        assets.listed.as_mut().expect("listed").at = Instant::now();
        let shown = frame(&ctx, &mut assets, Vec::new());
        assert!(!drew(&shown, "level.ron"), "not yet a second on");
        age(&mut assets);
        frame(&ctx, &mut assets, Vec::new());
        assets.wait_for_scan();
        find(&frame(&ctx, &mut assets, Vec::new()), "level.ron");
        fs::remove_dir_all(&scratch.0).expect("removed");
        age(&mut assets);
        frame(&ctx, &mut assets, Vec::new());
        assets.wait_for_scan();
        let shown = frame(&ctx, &mut assets, Vec::new());
        let why = |(text, _): &(String, Rect)| text.starts_with("Can't list");
        assert!(shown.iter().any(why), "{shown:?}");
    }

    #[test]
    fn stale_generation_scan_result_is_discarded_and_drop_is_non_blocking() {
        let scratch = Scratch::new("assets-stale");
        make(&scratch.0, &["fresh.png"]);
        let mut assets = Assets::new(scratch.0.clone());
        assets.wait_for_scan();
        let stale_gen = assets.generation.wrapping_sub(1);
        assets.apply_result(ScanRes {
            generation: stale_gen,
            folder: scratch.0.clone(),
            search: String::new(),
            at: Instant::now(),
            entries: Ok(Vec::new()),
        });
        let names: Vec<&str> = assets
            .listed
            .as_ref()
            .expect("kept")
            .entries
            .as_ref()
            .expect("ok")
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, ["fresh.png"], "stale result must be ignored");
        crate::tests::drop_during_scan(assets, Assets::request_scan);
    }

    #[test]
    fn disconnected_worker_clears_in_flight_and_respawns_on_next_scan() {
        let scratch = Scratch::new("assets-worker-disconnect");
        make(&scratch.0, &["recovered.png"]);
        let mut assets = Assets::new(scratch.0.clone());
        assets.wait_for_scan();

        // Simulate a panicked/exited worker whose sender has been dropped while a scan is in flight.
        let (req_tx, req_rx) = mpsc::channel::<ScanReq>();
        let (res_tx, res_rx) = mpsc::channel::<ScanRes>();
        drop(req_rx);
        drop(res_tx);
        assets.worker = Some(AssetsWorker { req_tx, res_rx });
        assets.in_flight = Some(assets.generation);

        assets.poll_results();
        assert_eq!(
            assets.in_flight, None,
            "disconnected worker clears in_flight"
        );
        assert!(
            assets.worker.is_none(),
            "disconnected worker cleared for respawn"
        );

        // A subsequent scan respawns the worker cleanly and completes.
        assets.listed = None;
        assets.request_scan(None);
        assets.wait_for_scan();
        let entries = assets
            .listed
            .as_ref()
            .expect("listed after respawn")
            .entries
            .as_ref()
            .expect("ok");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "recovered.png");
    }
}
