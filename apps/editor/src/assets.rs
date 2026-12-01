//! The Assets panel: the project's asset root, one folder at a time, like a content browser.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gg_api::ListedAsset;
use gg_api::asset::{AssetKind, Meta};
use gg_engine::egui::{
    self, Atom, Button, Color32, Id, Painter, Rect, ScrollArea, Sense, Shape, Stroke, TextStyle,
    TextWrapMode, Vec2, WidgetText, pos2, vec2,
};
use tracing::warn;

/// The width of an entry's cell, in points.
const CELL: f32 = 88.0;
/// The side of an entry's icon, in points.
const ICON: f32 = 48.0;
/// The space around an entry's icon and its name, inside its cell, in points.
const PAD: f32 = 4.0;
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

/// The Assets panel: it shows one folder under its root at a time.
///
/// Folders come first, then files, by name, in rows of as many as fit across.
///
/// - A double click on a folder shows it. Back shows the folder above, up to the root.
/// - A texture, model, font or prefab drags as a [`Dragged`], and egui draws its cell under the
///   cursor. Other files show dimmed, because nothing opens or drags them yet.
/// - An asset's ID file, `<file>.meta` beside it, doesn't show, unless the game lists a problem
///   with it, such as `asset.bad_meta` or `asset.duplicate_id`. That ID file shows in the warning
///   color, with the problem under the pointer.
pub struct Assets {
    root: PathBuf,
    /// The root or a folder under it.
    folder: PathBuf,
    /// `None` until listed. Listed again after [`RELIST`] or once another folder shows.
    listed: Option<Listed>,
    /// The ID files of the assets the game last listed with a problem, each with the problem.
    ///
    /// They're kept while no game serves, because `gg run` restarts the game.
    problems: HashMap<PathBuf, String>,
}

struct Listed {
    at: Instant,
    /// In [`entries`]' order, or why the folder couldn't be listed.
    entries: Result<Vec<Entry>, String>,
}

struct Entry {
    path: PathBuf,
    /// The name as shown, with its non-Unicode parts replaced.
    name: String,
    kind: Kind,
    /// What the game says is wrong with this ID file.
    problem: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Folder,
    /// A texture, model, font or prefab, known by extension. It drags.
    Asset(AssetKind),
    File,
}

impl Assets {
    /// Makes the panel at folder `root`.
    ///
    /// `root` needn't exist. If it doesn't, the panel says why it can't list it.
    pub fn new(root: PathBuf) -> Self {
        Self {
            folder: root.clone(),
            root,
            listed: None,
            problems: HashMap::new(),
        }
    }

    /// Takes the game's listing of its assets, `listed`, for the problems with their ID files.
    ///
    /// The folder is listed again at once if the problems changed.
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
            self.listed = None;
        }
    }

    /// The ID files with problems, by path, each with its problem.
    #[cfg(test)]
    pub(crate) fn problems(&self) -> &HashMap<PathBuf, String> {
        &self.problems
    }

    /// Draws the panel.
    ///
    /// First come Back, off at the root, and where the folder shown is. Then come the folder's
    /// entries, or why it couldn't be listed. The panel lists first if the listing is older than
    /// [`RELIST`]. A click's choice shows from the next frame.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let now = Instant::now();
        let fresh = |listed: &Listed| now.duration_since(listed.at) < RELIST;
        if !self.listed.as_ref().is_some_and(fresh) {
            self.list(now);
        }
        let mut chosen = None;
        ui.horizontal(|ui| {
            let above = self.folder.parent().filter(|_| self.folder != self.root);
            let back = ui.add_enabled(above.is_some(), Button::new(back()));
            if back.on_hover_text("Back to the folder above").clicked() {
                chosen = above.map(Path::to_path_buf);
            }
            ui.label(self.place());
        });
        ui.separator();
        if let Some(Listed { entries, .. }) = &self.listed {
            match entries {
                Err(why) => {
                    ui.colored_label(ui.visuals().error_fg_color, why.as_str());
                }
                Ok(entries) if entries.is_empty() => {
                    ui.weak("Empty");
                }
                Ok(entries) => {
                    // Drawn whether or not Back chose a folder.
                    let opened = cells(ui, &self.folder, entries);
                    chosen = chosen.or(opened);
                }
            }
        }
        if let Some(folder) = chosen {
            self.folder = folder;
            self.listed = None;
        }
    }

    /// Says where the folder shown is: the root's name, then the folders down to it, such as
    /// `assets/scenes`.
    fn place(&self) -> String {
        let name = |path: &Path| path.file_name().unwrap_or(path.as_os_str()).to_owned();
        let mut place = name(&self.root).to_string_lossy().into_owned();
        let under = self.folder.strip_prefix(&self.root);
        for part in under.unwrap_or(Path::new("")) {
            place.push('/');
            place.push_str(&part.to_string_lossy());
        }
        place
    }

    /// Lists the folder as of `now`. Warns if it can't, unless it couldn't last time for the same
    /// reason.
    fn list(&mut self, now: Instant) {
        let folder = &self.folder;
        let listed = entries(folder, &self.problems);
        let entries = listed.map_err(|error| format!("Can't list {}: {error}", folder.display()));
        if let Err(why) = &entries {
            let before = (self.listed.as_ref()).and_then(|listed| listed.entries.as_ref().err());
            if before != Some(why) {
                warn!(code = "editor.unlisted_folder", path = %folder.display(), "{why}");
            }
        }
        self.listed = Some(Listed { at: now, entries });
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

/// Draws `folder`'s `entries` in rows of as many as fit across, scrolling down.
///
/// Returns the folder a double click chose.
fn cells(ui: &mut egui::Ui, folder: &Path, entries: &[Entry]) -> Option<PathBuf> {
    let gap = ui.spacing().item_spacing.x;
    let across = (ui.available_width() + gap) / (CELL + gap);
    let across = across.floor().max(1.0) as usize;
    let rows = entries.len().div_ceil(across);
    let mut chosen = None;
    // Each folder has its own scroll, so a folder shows from its top.
    let scroll = ScrollArea::vertical().id_salt(folder).auto_shrink(false);
    scroll.show_rows(ui, cell_height(ui), rows, |ui, rows| {
        for row in rows {
            let start = row * across;
            let end = (start + across).min(entries.len());
            ui.horizontal(|ui| {
                for entry in &entries[start..end] {
                    if let Some(folder) = cell(ui, entry) {
                        chosen = Some(folder);
                    }
                }
            });
        }
    });
    chosen
}

/// Draws `entry`'s cell, and returns its folder if double-clicked.
///
/// An asset's cell is a drag source. A name cut short shows whole as the tooltip, and a problem
/// shows below it.
fn cell(ui: &mut egui::Ui, entry: &Entry) -> Option<PathBuf> {
    // The ID comes from the path, so no two cells share one, however alike they look.
    let id = Id::unique(("gg editor asset", &entry.path));
    let (response, cut) = match entry.kind {
        Kind::Asset(kind) => {
            let path = entry.path.clone();
            let source = ui.dnd_drag_source(id, Dragged { path, kind }, |ui| draw(ui, entry).1);
            (source.response, source.inner)
        }
        Kind::Folder | Kind::File => {
            let (rect, cut) = draw(ui, entry);
            (ui.interact(rect, id, Sense::CLICK), cut)
        }
    };
    let name = cut.then_some(entry.name.as_str());
    let tip = match (name, &entry.problem) {
        (Some(name), Some(problem)) => Some(format!("{name}\n{problem}")),
        (name, problem) => name.or(problem.as_deref()).map(str::to_owned),
    };
    let response = match tip {
        Some(tip) => response.on_hover_text(tip),
        None => response,
    };
    (entry.kind == Kind::Folder && response.double_clicked()).then(|| entry.path.clone())
}

/// A cell's height: its icon and a line of text.
fn cell_height(ui: &egui::Ui) -> f32 {
    3.0 * PAD + ICON + ui.text_style_height(&TextStyle::Body)
}

/// Places and paints `entry`'s cell.
///
/// The cell is lit under the pointer, then shows its icon and its name. A name wider than the cell
/// is cut short with an ellipsis. Returns the cell's rect and whether the name was cut.
fn draw(ui: &mut egui::Ui, entry: &Entry) -> (Rect, bool) {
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
            Kind::File => visuals.weak_text_color(),
        };
        let icon = Rect::from_min_size(
            pos2(rect.center().x - ICON / 2.0, rect.min.y + PAD),
            Vec2::splat(ICON),
        );
        paint(painter, icon, entry.kind, color);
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
            let tab = vec![at(1.5, 2.5), at(6.0, 2.5), at(7.5, 4.0), at(1.5, 4.0)];
            painter.add(Shape::convex_polygon(tab, color, Stroke::NONE));
            let body = Rect::from_min_max(at(1.5, 4.0), at(14.5, 13.0));
            painter.rect_filled(body, 0.75 * scale, color);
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
    use gg_engine::egui::{Event, Modifiers, PointerButton, Pos2, RawInput};

    use super::*;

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
        let mut output = ctx.run_ui(input, |ui| assets.show(ui));
        // Like the renderer would.
        output.textures_delta.clear();
        texts(&output.shapes)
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
        let shown = frame(&ctx, &mut assets, Vec::new());
        find(&shown, "level.ron");
        find(&shown, &format!("{root}/scenes"));
        for _ in 0..2 {
            click(&ctx, &mut assets, back, 1);
            assert_eq!(assets.folder, scratch.0);
        }
        find(&frame(&ctx, &mut assets, Vec::new()), "scenes");
    }

    /// An asset as the game lists it, at `path` from the asset root, with a problem of `code`.
    fn listed(path: &str, code: Option<&str>) -> ListedAsset {
        ListedAsset {
            id: code.is_none().then(|| "55bcfa88ac30e5a5".to_owned()),
            path: path.to_owned(),
            kind: AssetKind::Texture,
            loaded: false,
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
            listed("textures/rock.png", Some("asset.bad_meta")),
            listed("textures/moss.png", None),
        ];
        assets.take_listed(&problems);
        assert_eq!(names(&assets), ["textures", "sky.png", "sky.png.meta"]);
        let ctx = egui::Context::default();
        let shown = frame(&ctx, &mut assets, Vec::new());
        find(&shown, "sky.png.meta");
        assets.folder = textures;
        assert_eq!(names(&assets), ["moss.png", "rock.png", "rock.png.meta"]);
        assets.take_listed(&[listed("textures/rock.png", None)]);
        assert!(assets.listed.is_none(), "listed again at once");
        assert_eq!(names(&assets), ["moss.png", "rock.png"]);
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
        let ctx = egui::Context::default();
        let drew = |shown: &[(String, Rect)], text: &str| shown.iter().any(|(t, _)| t == text);
        assert!(drew(&frame(&ctx, &mut assets, Vec::new()), "Empty"));
        fs::write(scratch.0.join("level.ron"), "").expect("written");
        // Mark it listed just now, however long the first frame took.
        assets.listed.as_mut().expect("listed").at = Instant::now();
        let shown = frame(&ctx, &mut assets, Vec::new());
        assert!(!drew(&shown, "level.ron"), "not yet a second on");
        age(&mut assets);
        find(&frame(&ctx, &mut assets, Vec::new()), "level.ron");
        fs::remove_dir_all(&scratch.0).expect("removed");
        age(&mut assets);
        let shown = frame(&ctx, &mut assets, Vec::new());
        let why = |(text, _): &(String, Rect)| text.starts_with("Can't list");
        assert!(shown.iter().any(why), "{shown:?}");
    }
}
