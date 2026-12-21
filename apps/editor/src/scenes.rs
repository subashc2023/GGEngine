//! The Scenes panel: a row per scene file in the project's scenes folders.
//!
//! - A click opens the scene in place of the open one, like File > Open does.
//! - The open scene's row is lit, and marked while it has unsaved edits. The start scene's is
//!   tagged.
//! - New works like the File menu's New.
//! - A world's cells' files aren't listed as scenes. The world's file names their folder, or the
//!   tool API's `cells` does while the world is open.
//! - An open world of cells is tagged, as `cells` reads it. Its cells are listed under it, folded.
//!   Each cell is marked while it's in, and while a save would write its file. A click on a cell
//!   frames it in the editor's camera.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

use gg_api::WorldCells;
use gg_engine::ecs::{cells_folders, read_scene};
use gg_engine::egui::{
    self, Align, Atom, Button, CollapsingHeader, Layout, ScrollArea, Shape, Stroke, Vec2, vec2,
};
use tracing::warn;

use crate::codes;

/// How long a listing lasts before the scenes are listed again.
/// Listing again shows others' changes there, such as an agent's new scene.
const RELIST: Duration = Duration::from_secs(1);
/// The side of a row's icon, and the height of a row, in points.
const ICON: f32 = 14.0;
const ROW: f32 = 24.0;

/// What a click in the panel chose.
#[derive(Debug, PartialEq)]
pub enum Chosen {
    /// Open this scene in place of the open one.
    Open(PathBuf),
    /// Empty the open scene, like File > New.
    New,
    /// Frame a cell's bounding sphere, center and radius, in the editor's camera.
    Frame([f64; 3], f32),
}

/// The Scenes panel. It names scenes under its asset root, like the game does.
pub struct Scenes {
    root: PathBuf,
    folders: Vec<PathBuf>,
    /// The start scene, as the asset root names it.
    start: Option<String>,
    /// `None` until the first background scan finishes. Refreshed in the background after
    /// [`RELIST`].
    listed: Option<Listed>,
    /// Monotonic scan generation; results from older generations are dropped.
    generation: u64,
    /// Generation currently running on the background scanner, if any.
    in_flight: Option<u64>,
    /// Whether a scan should be dispatched on the next frame.
    dirty: bool,
    /// Background `"editor-scenes"` scanner worker, respawned cleanly if it ever disconnects.
    /// Dropping it lets the worker exit without blocking `Drop`.
    worker: Option<ScenesWorker>,
}

struct ScenesWorker {
    req_tx: Sender<ScanReq>,
    res_rx: Receiver<ScanRes>,
}

struct ScanReq {
    generation: u64,
    root: PathBuf,
    folders: Vec<PathBuf>,
    ctx: Option<egui::Context>,
}

struct ScanRes {
    generation: u64,
    at: Instant,
    scenes: Vec<Scene>,
    cells: Vec<String>,
    unlisted: Vec<String>,
}

/// The scenes as last listed: each folder's scenes in the manifest's order, the folders of their
/// worlds' cells, and the reason each unlisted folder couldn't be listed.
struct Listed {
    at: Instant,
    scenes: Vec<Scene>,
    /// As the asset root names them, each with a `/` after.
    cells: Vec<String>,
    unlisted: Vec<String>,
}

struct Scene {
    path: PathBuf,
    /// The scene's name under the asset root, `/`-separated, like the game names the open scene:
    /// `scenes/arena.ron`.
    name: String,
    /// Its row's text: the file's name without `.ron`, after its folders inside its scenes folder,
    /// such as `levels/one`.
    label: String,
}

impl Scenes {
    /// The scenes in `folders`, inside asset root `root`. The game starts in `start`.
    ///
    /// Spawns the `"editor-scenes"` background scanner thread and starts the initial scan
    /// immediately.
    pub fn new(root: PathBuf, folders: Vec<PathBuf>, start: Option<&Path>) -> Self {
        let start = start.map(|start| name_under(&root, start));
        let mut panel = Self {
            root,
            folders,
            start,
            listed: None,
            generation: 0,
            in_flight: None,
            dirty: true,
            worker: None,
        };
        panel.request_scan(None);
        panel
    }

    /// Spawns the `"editor-scenes"` background scanner thread on first use or after recovery.
    fn ensure_worker(&mut self) -> &ScenesWorker {
        self.worker.get_or_insert_with(|| {
            let (req_tx, req_rx) = mpsc::channel::<ScanReq>();
            let (res_tx, res_rx) = mpsc::channel::<ScanRes>();
            crate::spawn_named("editor-scenes", move || {
                let mut worlds = HashMap::new();
                while let Ok(mut req) = req_rx.recv() {
                    while let Ok(newer) = req_rx.try_recv() {
                        req = newer;
                    }
                    let (scenes, cells, unlisted) =
                        scan_scenes(&req.root, &req.folders, &mut worlds);
                    let ctx = req.ctx;
                    let res = ScanRes {
                        generation: req.generation,
                        at: Instant::now(),
                        scenes,
                        cells,
                        unlisted,
                    };
                    if res_tx.send(res).is_err() {
                        break;
                    }
                    if let Some(ctx) = ctx {
                        ctx.request_repaint();
                    }
                }
            });
            ScenesWorker { req_tx, res_rx }
        })
    }

    /// Dispatches a new background scan generation and records it in flight.
    fn request_scan(&mut self, ctx: Option<egui::Context>) {
        self.generation = self.generation.wrapping_add(1);
        self.dirty = false;
        self.in_flight = Some(self.generation);
        let req = ScanReq {
            generation: self.generation,
            root: self.root.clone(),
            folders: self.folders.clone(),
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
        let before = self.listed.as_ref().map(|listed| &listed.unlisted);
        for why in &res.unlisted {
            if !before.is_some_and(|before| before.contains(why)) {
                warn!(code = codes::EDITOR_UNLISTED_FOLDER.as_str(), "{why}");
            }
        }
        self.listed = Some(Listed {
            at: res.at,
            scenes: res.scenes,
            cells: res.cells,
            unlisted: res.unlisted,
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
        while self.in_flight.is_some() {
            self.poll_results();
            if self.in_flight.is_none() {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out waiting for scenes scan"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Draws the panel: the scene count and New, then a row per scene. Refreshes the listing in
    /// the background once it is older than [`RELIST`], keeping the previous listing visible while
    /// scanning.
    ///
    /// - `open`: the open scene, as the asset root names it. `unsaved` marks it.
    /// - `cells`: the open world's cells, as the game last read them. The scenes in its folder go
    ///   under the world's row ([`show_cells`]).
    ///
    /// Returns what a click chose. The open scene's row chooses nothing. While the panel isn't
    /// `enabled`, only a cell's row chooses.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        open: Option<&str>,
        unsaved: bool,
        enabled: bool,
        cells: Option<&WorldCells>,
    ) -> Option<Chosen> {
        self.poll_results();
        let now = Instant::now();
        let fresh = self
            .listed
            .as_ref()
            .is_some_and(|listed| now.duration_since(listed.at) < RELIST);
        if self.dirty || (!fresh && self.in_flight.is_none()) {
            self.request_scan(Some(ui.ctx().clone()));
        }
        let Some(listed) = self.listed.as_ref() else {
            ui.weak("Scanning scenes...");
            return None;
        };
        let mut chosen = None;
        // A world's cells' files are its cells, listed under it while it's open.
        let world = cells.map(|cells| format!("{}/", cells.folder));
        let in_folder = |scene: &Scene| {
            let mut folders = listed.cells.iter().chain(&world);
            folders.any(|folder| scene.name.starts_with(folder.as_str()))
        };
        let scenes = || listed.scenes.iter().filter(|scene| !in_folder(scene));
        ui.horizontal(|ui| {
            match scenes().count() {
                1 => ui.weak("1 scene"),
                n => ui.weak(format!("{n} scenes")),
            };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let tip = "Empty the open scene, which is untitled until it's saved";
                let new = ui
                    .add_enabled(enabled, Button::new("New"))
                    .on_hover_text(tip);
                if new.clicked() {
                    chosen = Some(Chosen::New);
                }
            });
        });
        ui.separator();
        for why in &listed.unlisted {
            ui.colored_label(ui.visuals().error_fg_color, why.as_str());
        }
        if listed.scenes.is_empty() && listed.unlisted.is_empty() {
            ui.weak("No scenes yet: Save As saves one here");
        }
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for scene in scenes() {
                let is_open = open == Some(scene.name.as_str());
                let label = if is_open && unsaved {
                    format!("{} *", scene.label)
                } else {
                    scene.label.clone()
                };
                let width = ui.available_width();
                let mut row =
                    Button::selectable(is_open, (icon(), label)).min_size(vec2(width, ROW));
                let start = self.start.as_deref() == Some(scene.name.as_str());
                let world = is_open && cells.is_some();
                match (start, world) {
                    (true, true) => row = row.shortcut_text("Start, world"),
                    (true, false) => row = row.shortcut_text("Start"),
                    (false, true) => row = row.shortcut_text("World"),
                    (false, false) => {}
                }
                let tip = if is_open {
                    format!("{}, the open scene", scene.name)
                } else {
                    format!("Open {} in place of the open scene", scene.name)
                };
                let row = ui.add_enabled(enabled || is_open, row);
                let row = (row.on_hover_text(tip))
                    .on_disabled_hover_text("No game serves to open it in, or the last ask waits");
                if row.clicked() && !is_open {
                    chosen = Some(Chosen::Open(scene.path.clone()));
                }
                if let Some(cells) = cells.filter(|_| is_open)
                    && let Some(framed) = show_cells(ui, cells)
                {
                    chosen = Some(framed);
                }
            }
        });
        chosen
    }
}

/// Lists the scenes in `folders`, named under `root`, each once, as [`scene_files`] finds them,
/// along with their worlds' cells folders and any unreadable folders' errors.
///
/// Reuses the worker-owned `worlds` mtime cache so unchanged scene files are not re-read.
fn scan_scenes(
    root: &Path,
    folders: &[PathBuf],
    worlds: &mut HashMap<PathBuf, (SystemTime, Vec<String>)>,
) -> (Vec<Scene>, Vec<String>, Vec<String>) {
    let mut scenes: Vec<Scene> = Vec::new();
    let mut unlisted = Vec::new();
    for folder in folders {
        let files = match scene_files(folder) {
            Ok(files) => files,
            Err(error) => {
                unlisted.push(format!("Can't list {}: {error}", folder.display()));
                continue;
            }
        };
        let mut found: Vec<Scene> = (files.into_iter())
            .filter(|path| !scenes.iter().any(|scene| scene.path == *path))
            .map(|path| Scene {
                name: name_under(root, &path),
                label: label(folder, &path),
                path,
            })
            .collect();
        found.sort_by_cached_key(|scene| (scene.label.to_lowercase(), scene.label.clone()));
        scenes.extend(found);
    }
    let cells = cells_for_scenes(&scenes, worlds);
    (scenes, cells, unlisted)
}

/// The folders where `scenes`' worlds keep their cells' files, each with a `/` after.
///
/// The worlds' files name these folders ([`cells_folders`]). A file is read only if it changed
/// since it was last read, and only if it isn't a cell. A file that doesn't read as a scene has
/// no cells. Opening it says why.
fn cells_for_scenes(
    scenes: &[Scene],
    worlds: &mut HashMap<PathBuf, (SystemTime, Vec<String>)>,
) -> Vec<String> {
    let mut by_depth: Vec<&Scene> = scenes.iter().collect();
    // A world's cells are in a folder under it, so they're known as cells before they're read.
    by_depth.sort_by_key(|scene| scene.name.matches('/').count());
    let mut folders: Vec<String> = Vec::new();
    let mut next_worlds = HashMap::new();
    for scene in by_depth {
        if folders
            .iter()
            .any(|folder| scene.name.starts_with(folder.as_str()))
        {
            continue;
        }
        let Ok(modified) = fs::metadata(&scene.path).and_then(|file| file.modified()) else {
            continue;
        };
        let known = worlds.remove(&scene.path);
        let found = match known.filter(|(read, _)| *read == modified) {
            Some((_, found)) => found,
            // Only a text that says `Cells` is parsed: a debug build parsed the showcase's 44
            // scenes in 219 ms, its 2 worlds in 21.
            None => read_scene(&scene.path)
                .and_then(|text| {
                    if text.contains("Cells") {
                        cells_folders(&text)
                    } else {
                        Ok(Vec::new())
                    }
                })
                .unwrap_or_default(),
        };
        folders.extend(found.iter().map(|folder| format!("{folder}/")));
        next_worlds.insert(scene.path.clone(), (modified, found));
    }
    *worlds = next_worlds;
    folders
}

/// Draws a world's `cells`, folded under a header that counts the cells in, out of all of them.
///
/// Each cell gets a row, named like its file. The row is marked `in` while the cell is in, and `*`
/// while a save would write its file. Returns a click on a cell, which frames it.
fn show_cells(ui: &mut egui::Ui, cells: &WorldCells) -> Option<Chosen> {
    let cells_in = cells.cells.iter().filter(|cell| cell.is_in).count();
    let header = format!("{cells_in} of {} cells in", cells.cells.len());
    let shown = CollapsingHeader::new(header)
        .id_salt("cells")
        .show(ui, |ui| {
            let mut chosen = None;
            for cell in &cells.cells {
                let [x, y, z] = cell.cell;
                let unsaved = if cell.unsaved { " *" } else { "" };
                let width = ui.available_width();
                let mut row =
                    Button::new(format!("{x}_{y}_{z}{unsaved}")).min_size(vec2(width, ROW));
                if cell.is_in {
                    row = row.shortcut_text("in");
                }
                let tip = format!("Frame cell {x}_{y}_{z} of {} in the camera", cells.folder);
                if ui.add(row).on_hover_text(tip).clicked() {
                    let size = cells.size;
                    let center = cell.cell.map(|n| (f64::from(n) + 0.5) * f64::from(size));
                    chosen = Some(Chosen::Frame(center, size * 3f32.sqrt() / 2.0));
                }
            }
            chosen
        });
    shown.body_returned.flatten()
}

/// The scene files in `folder` and its folders: regular files ending in `.ron`, in any case.
/// Links aren't followed, because the game's scan takes no asset through a link.
fn scene_files(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let (path, kind) = (entry.path(), entry.file_type()?);
            let scene = path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ron"));
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file() && scene {
                found.push(path);
            }
        }
    }
    Ok(found)
}

/// `path` as named under directory `root`: its parts after `root`, `/`-separated, or the whole
/// `path` if it's outside `root`.
fn name_under(root: &Path, path: &Path) -> String {
    let under = path.strip_prefix(root).unwrap_or(path);
    let parts = under.iter().map(|part| part.to_string_lossy());
    parts.collect::<Vec<_>>().join("/")
}

/// The [`Scene::label`] of `path` in scenes folder `folder`.
fn label(folder: &Path, path: &Path) -> String {
    name_under(folder, &path.with_extension(""))
}

/// A scene's icon: a hill and a sun in a frame, painted like the toolbar's icons.
fn icon() -> Atom<'static> {
    Atom::paint(Vec2::splat(ICON), |ui, args| {
        let (rect, color) = (args.rect, args.fallback_text_color);
        let scale = rect.width() / 16.0;
        let at = |x: f32, y: f32| rect.min + vec2(x, y) * scale;
        let painter = ui.painter();
        let line = Stroke::new(1.25 * scale, color);
        let frame = egui::Rect::from_min_max(at(1.5, 2.5), at(14.5, 13.5));
        painter.rect_stroke(frame, 1.5 * scale, line, egui::StrokeKind::Inside);
        let hill = vec![
            at(2.5, 12.5),
            at(6.5, 7.5),
            at(9.5, 10.5),
            at(11.0, 9.0),
            at(13.5, 12.5),
        ];
        painter.add(Shape::convex_polygon(hill, color, Stroke::NONE));
        painter.circle_filled(at(11.0, 5.5), 1.5 * scale, color);
    })
}

#[cfg(test)]
mod tests {
    use gg_engine::egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect};

    use super::*;
    use crate::assets::tests::{Scratch, find, texts};

    /// A project root with scenes folders `scenes` (holding `b.ron`, `A.RON`, a note and
    /// `levels/one.ron`) and `menus` (`title.ron`), and a scene in another folder.
    fn root(scratch: &Scratch) -> Vec<PathBuf> {
        let root = &scratch.0;
        for folder in ["scenes/levels", "menus", "other"] {
            fs::create_dir_all(root.join(folder)).expect("made");
        }
        for file in [
            "scenes/b.ron",
            "scenes/A.RON",
            "scenes/notes.txt",
            "scenes/levels/one.ron",
            "menus/title.ron",
            "other/x.ron",
        ] {
            fs::write(root.join(file), "(\n    entities: {},\n)\n").expect("written");
        }
        vec![root.join("scenes"), root.join("menus")]
    }

    /// Each scenes folder lists its scenes by name, regardless of case, its folders' scenes among
    /// them. Each scene is named under the asset root. A missing folder says why.
    #[test]
    fn the_scenes_folders_list_their_scenes() {
        let scratch = Scratch::new("scenes-listed");
        let mut folders = root(&scratch);
        folders.push(scratch.0.join("gone"));
        let mut panel = Scenes::new(scratch.0.clone(), folders, None);
        panel.wait_for_scan();
        let listed = panel.listed.as_ref().expect("listed");
        let shown: Vec<(&str, &str)> = (listed.scenes.iter())
            .map(|scene| (scene.label.as_str(), scene.name.as_str()))
            .collect();
        let expected = [
            ("A", "scenes/A.RON"),
            ("b", "scenes/b.ron"),
            ("levels/one", "scenes/levels/one.ron"),
            ("title", "menus/title.ron"),
        ];
        assert_eq!(shown, expected);
        assert_eq!(listed.unlisted.len(), 1);
        assert!(
            listed.unlisted[0].starts_with("Can't list"),
            "{:?}",
            listed.unlisted
        );
    }

    /// Runs a frame of `panel` and returns what it chose and the text it drew.
    ///
    /// The panel is 300 points wide, with `b.ron` open, `cells` if given, `enabled` or not, and
    /// `events` as input.
    fn frame(
        ctx: &egui::Context,
        panel: &mut Scenes,
        (enabled, cells): (bool, Option<&WorldCells>),
        events: Vec<Event>,
    ) -> (Option<Chosen>, Vec<(String, Rect)>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))),
            events,
            ..RawInput::default()
        };
        let mut chosen = None;
        let mut output = ctx.run_ui(input, |ui| {
            chosen = panel.show(ui, Some("scenes/b.ron"), true, enabled, cells);
        });
        output.textures_delta.clear();
        (chosen, texts(&output.shapes))
    }

    /// What a click at `at` chooses, in [`frame`]s with `given`.
    fn click(
        ctx: &egui::Context,
        panel: &mut Scenes,
        given: (bool, Option<&WorldCells>),
        at: Pos2,
    ) -> Option<Chosen> {
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(ctx, panel, given, vec![Event::PointerMoved(at)]);
        frame(ctx, panel, given, vec![button(true)]);
        frame(ctx, panel, given, vec![button(false)]).0
    }

    /// A click on a row opens its scene, except on the open scene's row, which is marked unsaved.
    /// No click opens a scene while the panel is disabled. New chooses New. The start scene's row
    /// is tagged.
    #[test]
    fn a_click_on_a_scene_opens_it() {
        let scratch = Scratch::new("scenes-clicked");
        let folders = root(&scratch);
        let start = scratch.0.join("scenes/levels/one.ron");
        let mut panel = Scenes::new(scratch.0.clone(), folders, Some(&start));
        panel.wait_for_scan();
        let ctx = egui::Context::default();
        let click = |panel: &mut Scenes, enabled, at: Pos2| click(&ctx, panel, (enabled, None), at);
        let (_, shown) = frame(&ctx, &mut panel, (true, None), Vec::new());
        find(&shown, "Start");
        let title = find(&shown, "title").center();
        assert_eq!(click(&mut panel, false, title), None, "not enabled");
        let opened = click(&mut panel, true, title);
        assert_eq!(
            opened,
            Some(Chosen::Open(scratch.0.join("menus/title.ron")))
        );
        assert_eq!(click(&mut panel, true, find(&shown, "b *").center()), None);
        assert_eq!(
            click(&mut panel, true, find(&shown, "New").center()),
            Some(Chosen::New)
        );
    }

    /// A world's cells' files aren't listed as scenes while the world's file names their folder,
    /// even with no world open. Once the file no longer names it, they are listed.
    #[test]
    fn a_worlds_cells_files_are_not_scenes() {
        let scratch = Scratch::new("scenes-world");
        let folders = root(&scratch);
        fs::create_dir_all(scratch.0.join("scenes/world")).expect("made");
        for cell in ["0_0_0", "1_0_0"] {
            let path = scratch.0.join(format!("scenes/world/{cell}.ron"));
            fs::write(path, "(\n    entities: {},\n)\n").expect("written");
        }
        let world = scratch.0.join("scenes/world.ron");
        let cells = r#"(
    entities: {
        "00000000000000a0": (
            Cells: (
                folder: "scenes/world",
                size: 10.0,
            ),
        ),
    },
)
"#;
        fs::write(&world, cells).expect("written");
        let mut panel = Scenes::new(scratch.0.clone(), folders, None);
        let ctx = egui::Context::default();
        let shown = |panel: &mut Scenes| {
            panel.request_scan(None);
            panel.wait_for_scan();
            frame(&ctx, panel, (true, None), Vec::new()).1
        };
        let listed = shown(&mut panel);
        find(&listed, "5 scenes");
        find(&listed, "world");
        assert!(
            !listed.iter().any(|(text, _)| text.contains("world/")),
            "{listed:?}"
        );
        // Its modified time is moved on, because a rewrite within a tick of the file system's clock
        // wouldn't move it.
        let modified = fs::metadata(&world).and_then(|file| file.modified());
        fs::write(&world, "(\n    entities: {},\n)\n").expect("written");
        let file = fs::File::options()
            .write(true)
            .open(&world)
            .expect("opened");
        let later = modified.expect("modified") + Duration::from_secs(2);
        file.set_modified(later).expect("set");
        let listed = shown(&mut panel);
        find(&listed, "7 scenes");
        find(&listed, "world/1_0_0");
    }

    /// The open world's row is tagged, and its cells' files are listed only under it.
    ///
    /// The cells are folded until their header is clicked. Each is marked while in and while
    /// unsaved. A click on a cell frames it, even while the panel is disabled.
    #[test]
    fn a_worlds_cells_are_listed_under_it() {
        let scratch = Scratch::new("scenes-cells");
        let folders = root(&scratch);
        fs::create_dir_all(scratch.0.join("scenes/cells")).expect("made");
        for cell in ["0_0_0", "1_0_0"] {
            let path = scratch.0.join(format!("scenes/cells/{cell}.ron"));
            fs::write(path, "(\n    entities: {},\n)\n").expect("written");
        }
        let mut panel = Scenes::new(scratch.0.clone(), folders, None);
        panel.wait_for_scan();
        let cell = |x: i32, is_in: bool| gg_api::CellAt {
            cell: [x, 0, 0],
            file: true,
            made: false,
            is_in,
            coming: false,
            refused: false,
            kept: 0,
            roots: 1,
            unsaved: is_in,
        };
        let cells = WorldCells {
            entity: "00000000000000a0".to_owned(),
            folder: "scenes/cells".to_owned(),
            size: 10.0,
            sources: Vec::new(),
            cells: vec![cell(0, true), cell(1, false)],
        };
        let ctx = egui::Context::default();
        let given = (false, Some(&cells));
        let (_, shown) = frame(&ctx, &mut panel, given, Vec::new());
        find(&shown, "World");
        let header = find(&shown, "1 of 2 cells in").center();
        assert!(
            !shown.iter().any(|(text, _)| text.contains("0_0_0")),
            "folded, and not at the top: {shown:?}"
        );
        assert_eq!(click(&ctx, &mut panel, given, header), None);
        // As it unfolds, over frames.
        let unfolded = (0..60).map(|_| frame(&ctx, &mut panel, given, Vec::new()).1);
        let mut unfolded =
            unfolded.skip_while(|shown| !shown.iter().any(|(text, _)| text == "1_0_0"));
        let shown = unfolded.next().expect("unfolded");
        find(&shown, "4 scenes");
        find(&shown, "0_0_0 *");
        find(&shown, "in");
        let one = find(&shown, "1_0_0").center();
        let framed = click(&ctx, &mut panel, given, one);
        assert_eq!(
            framed,
            Some(Chosen::Frame([15.0, 5.0, 5.0], 5.0 * 3f32.sqrt()))
        );
    }

    /// A scan result from an older generation is ignored, and dropping the panel does not block on
    /// its background worker.
    #[test]
    fn stale_generation_scan_result_is_discarded_and_drop_is_non_blocking() {
        let scratch = Scratch::new("scenes-stale-gen");
        let folders = root(&scratch);
        let mut panel = Scenes::new(scratch.0.clone(), folders.clone(), None);
        panel.wait_for_scan();
        let before = panel.listed.as_ref().expect("listed").scenes.len();
        assert_eq!(before, 4);
        panel.apply_result(ScanRes {
            generation: panel.generation.wrapping_sub(1),
            at: Instant::now(),
            scenes: Vec::new(),
            cells: Vec::new(),
            unlisted: vec!["stale".to_owned()],
        });
        let listed = panel.listed.as_ref().expect("still listed");
        assert_eq!(listed.scenes.len(), before);
        assert!(listed.unlisted.is_empty());

        let mut worlds = HashMap::new();
        let (scenes, _, unlisted) = scan_scenes(&scratch.0, &folders, &mut worlds);
        assert_eq!(scenes.len(), 4);
        assert!(unlisted.is_empty());
        assert_eq!(worlds.len(), 4);

        let drop_start = Instant::now();
        drop(panel);
        assert!(
            drop_start.elapsed() < Duration::from_millis(500),
            "dropping Scenes must not block"
        );
    }

    #[test]
    fn disconnected_worker_clears_in_flight_and_respawns_on_next_scan() {
        let scratch = Scratch::new("scenes-worker-disconnect");
        let folders = root(&scratch);
        let mut panel = Scenes::new(scratch.0.clone(), folders, None);
        panel.wait_for_scan();

        // Simulate a panicked/exited worker whose sender has been dropped while a scan is in flight.
        let (req_tx, req_rx) = mpsc::channel::<ScanReq>();
        let (res_tx, res_rx) = mpsc::channel::<ScanRes>();
        drop(req_rx);
        drop(res_tx);
        panel.worker = Some(ScenesWorker { req_tx, res_rx });
        panel.in_flight = Some(panel.generation);

        panel.poll_results();
        assert_eq!(
            panel.in_flight, None,
            "disconnected worker clears in_flight"
        );
        assert!(
            panel.worker.is_none(),
            "disconnected worker cleared for respawn"
        );

        // A subsequent scan respawns the worker cleanly and completes.
        panel.listed = None;
        panel.request_scan(None);
        panel.wait_for_scan();
        assert_eq!(
            panel
                .listed
                .as_ref()
                .expect("listed after respawn")
                .scenes
                .len(),
            4
        );
    }
}
