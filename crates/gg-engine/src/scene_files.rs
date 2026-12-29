//! The scene files a game loaded through [`Context::load_scene_file`].
//!
//! A development build watches them. A saved file applies as the operations [`World::scene_edit`]
//! finds between its text as last applied and its text now. The operations are an edit by the
//! file's path from the app's root, and the tool API undoes it. Snapshots keep the text as last
//! applied, so a restored run applies what changed.
//!
//! One of them is the open scene, a project's start scene. The tool API's `scene` saves, empties or
//! replaces it. The open scene owns:
//!
//! - its file's entities as last applied;
//! - the entities clients' edits make into it;
//! - the entities its file's saves delete (an undo may restore them).
//!
//! It never owns the game code's entities, so a save writes only the scene. Snapshots keep it.
//!
//! [`Context::load_scene_file`]: crate::Context::load_scene_file
//! [`World::scene_edit`]: crate::World

#[cfg(feature = "dev")]
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "dev")]
use std::time::SystemTime;

use gg_core::{Error, Result};

#[cfg(feature = "dev")]
use crate::Entity;
#[cfg(feature = "dev")]
use crate::cells::Cell;
use crate::ecs::Saved;
use crate::edits::{Done, Edit};
use crate::package::Files;
use crate::{Context, EntityId, World};

/// The text of the scene file at `path` from `files`, the disk or the game's package, whole.
///
/// Refuses files larger than `MOST_SCENE` bytes, and otherwise fails like
/// [`read_scene`](crate::ecs::read_scene).
pub(crate) fn read_scene_from(path: &Path, files: &Files) -> Result<String> {
    let _zone = gg_core::zone!();
    read_scene_within(path, files, crate::ecs::MOST_SCENE as u64)
}

fn read_scene_within(path: &Path, files: &Files, most: u64) -> Result<String> {
    let cap = if files.packaged().is_some() {
        most
    } else {
        crate::ecs::check_scene_save(path)?;
        most.saturating_add(1)
    };
    let bytes = files.read(path, cap).and_then(|bytes| {
        if bytes.len() as u64 > most {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("it's past the most a scene file may have, {most} bytes"),
            ))
        } else {
            Ok(bytes)
        }
    });
    crate::ecs::scene_text(path, bytes)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SceneFile {
    /// As the game named it, or from its author for a file restored with a world ([`restored`]).
    ///
    /// The empty path is a sentinel: it names no file, so nothing reads or writes it.
    pub(crate) path: PathBuf,
    /// Its path from the app's root, as assets are named. It is the author of the file's edits.
    pub(crate) author: String,
    /// Its text as loaded, or as last applied since, shared across copies and caches.
    pub(crate) text: Arc<str>,
    /// Kept across cell eviction, such as a scene text received from a lockstep host or replay.
    pub(crate) pinned: bool,
    /// What a development build's watch keeps of the file.
    #[cfg(feature = "dev")]
    dev: FileDev,
}

/// What a development build's watch keeps of a scene file.
#[cfg(feature = "dev")]
#[derive(Clone, Debug)]
struct FileDev {
    /// When this file's text was loaded or written by the run, or the epoch for a text from a
    /// snapshot, which the file may have changed since ([`restored`]).
    read_at: SystemTime,
    /// Pending text read from disk while a lockstep save waits for its tick or a save was refused;
    /// `None` while equal to `text`.
    read: Option<Arc<str>>,
}

#[cfg(feature = "dev")]
impl PartialEq for FileDev {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl SceneFile {
    pub(crate) fn new(path: PathBuf, author: String, text: impl Into<Arc<str>>) -> Self {
        Self {
            path,
            author,
            text: text.into(),
            pinned: false,
            #[cfg(feature = "dev")]
            dev: FileDev {
                read_at: SystemTime::now(),
                read: None,
            },
        }
    }

    #[cfg(feature = "dev")]
    fn last_read(&self) -> &Arc<str> {
        self.dev.read.as_ref().unwrap_or(&self.text)
    }

    #[cfg(feature = "dev")]
    fn set_read(&mut self, text: Arc<str>) {
        self.dev.read = Some(text);
    }

    /// Notes that the run wrote the file by now, so a read begun before may be of what it replaced.
    #[cfg(feature = "dev")]
    fn written(&mut self) {
        self.dev.read_at = SystemTime::now();
    }

    #[cfg(feature = "dev")]
    fn set_applied(&mut self, text: Arc<str>) {
        self.text = text;
        if self
            .dev
            .read
            .as_ref()
            .is_some_and(|read| **read == *self.text)
        {
            self.dev.read = None;
        }
    }
}

/// The scene files a game loaded, the open scene among them, and when a development build last
/// looked at them.
#[derive(Default)]
pub(crate) struct SceneFiles {
    pub(crate) files: Vec<SceneFile>,
    /// Texts kept for scene changes, each its author's, as [`Context::scene_text`] reads them.
    ///
    /// They are files read at start or first named by a change, and files the layers loaded, as
    /// last saved. They're watched like `files`, and snapshots keep them.
    pub(crate) cached: Vec<SceneFile>,
    /// The open scene of the world in the context's place: the copy's, while one plays.
    pub(crate) open: Open,
    /// What a development build keeps to watch the files and to tell whether the open scene is
    /// saved.
    #[cfg(feature = "dev")]
    pub(crate) dev: ScenesDev,
}

/// What a development build keeps to watch the scene files and to tell whether the open scene is
/// saved.
#[cfg(feature = "dev")]
#[derive(Default)]
pub(crate) struct ScenesDev {
    /// Whether the edited world's open scene differs from its file, as last found, and that
    /// world's ticks then.
    ///
    /// `None` once either may have changed.
    unsaved: Option<(u64, bool)>,
    /// The cells whose files a save would write, as last found with `unsaved`.
    unsaved_cells: Vec<Cell>,
    /// Whether the open scene's file, and any cell's, no longer loads, as `no_longer_load` last
    /// found.
    dont_load: [bool; 2],
    /// Whether `no_longer_load` reads the files again when it's next asked.
    reread: bool,
    /// Incremental dirty-scene tracker for the open scene's own file.
    open_tracker: OpenTracker,
    /// Incremental dirty-cell tracker and canonical baseline cache for cellular worlds.
    cells_tracker: CellsTracker,
    /// Generation bumped whenever watched `.ron` scene files change, synced to `gg-watch`.
    pub(crate) watch_gen: u64,
    /// The reads of scene files by `gg-watch`, waiting for `sync_watch`.
    pub(crate) reloaded: Vec<(String, SceneRead)>,
    /// Cells folder listing reread off the main thread by `gg-watch`, waiting for `sync_watch`.
    pub(crate) reloaded_cells: Option<(String, Arc<crate::cells::CellIndex>)>,
    /// The texts that a lockstep host's save wrote, by author, until the watch reads them.
    sent: Vec<(String, Arc<str>)>,
    /// How many times the edited world or its open scene may have changed, as
    /// [`SceneFiles::changed`] counts.
    pub(crate) changes: u64,
}

#[cfg(feature = "dev")]
impl ScenesDev {
    /// Whether `cell` in `folder` currently matches its baseline `file` text, reusing cached
    /// canonical cell baselines.
    pub(crate) fn cell_is_clean(
        &mut self,
        world: &World,
        folder: &str,
        cell: Cell,
        file: Option<&str>,
        roots: &[Entity],
    ) -> bool {
        self.cells_tracker
            .cell_is_clean(world, folder, cell, file, roots)
    }

    /// Drops any cached baseline and dirty evaluation for evicted `cell`.
    pub(crate) fn evict_cell_baseline(&mut self, cell: Cell) {
        self.cells_tracker.evict_baseline(cell);
    }
}

#[cfg(feature = "dev")]
#[derive(Default)]
pub(crate) struct OpenTracker {
    file_text: Option<Arc<str>>,
    baseline: Option<gg_world::SceneBaseline>,
    types_rev: u64,
    assets_rev: u64,
    serial: u64,
    extra_owned: Vec<EntityId>,
    excluded_under: Vec<EntityId>,
    missing_claimed: usize,
    structural_error: bool,
    saved_set: gg_world::SavedSet,
    saved_ids_snapshot: Vec<EntityId>,
    /// Whether `saved_set` saves the entities `baseline` holds, as of the last prepare.
    ///
    /// Both change only when the set is prepared again, which a new baseline forces. So a check
    /// reads this instead of comparing every ID, which kept it linear in the scene's entities.
    ids_match: bool,
    /// Change tick up to which all entities in `saved_set` are verified equal to `baseline`.
    /// Never advances on an early `true` return.
    clean_tick: u64,
    checked_tick: u64,
    last_answer: bool,
    dirty_witness: Option<(EntityId, Entity, u64)>,
    changed_buf: Vec<Entity>,
    scratch_out: String,
}

#[cfg(feature = "dev")]
#[derive(Default)]
struct CellsTracker {
    serial: u64,
    types_rev: u64,
    assets_rev: u64,
    folder: String,
    size_bits: u32,
    made_ptr: usize,
    checked_tick: u64,
    baselines: BTreeMap<Cell, CellBaseline>,
    made_texts: HashMap<(String, Cell), Arc<str>>,
    evaluated: BTreeMap<Cell, CellEval>,
    changed_buf: Vec<Entity>,
}

#[cfg(feature = "dev")]
struct CellBaseline {
    source: Arc<str>,
    file_ids: Vec<EntityId>,
    canonical: Option<Arc<str>>,
    canonical_computed: bool,
}

#[cfg(feature = "dev")]
struct CellEval {
    roots: Vec<Entity>,
    members: Vec<Entity>,
    came: bool,
    source: Option<Arc<str>>,
    reads_entities: bool,
    /// `Ok(false)` when clean, `Ok(true)` when dirty, `Err(())` when `save_cell_roots` failed.
    state: Result<bool, ()>,
}

impl SceneFiles {
    /// Keeps `file`, replacing one of the same path.
    pub(crate) fn loaded(&mut self, file: SceneFile) {
        self.files.retain(|kept| kept.path != file.path);
        self.files.push(file);
        #[cfg(feature = "dev")]
        {
            self.dev.watch_gen += 1;
        }
    }

    /// Keeps `file`'s text for scene changes, replacing one of the same author's.
    pub(crate) fn cache(&mut self, file: SceneFile) {
        cache(&mut self.cached, file);
        #[cfg(feature = "dev")]
        {
            self.dev.watch_gen += 1;
        }
    }

    /// Removes the cached scene text for `author` when unpinned and not in `files`.
    pub(crate) fn evict_cached(&mut self, author: &str) -> bool {
        if self.files.iter().any(|file| file.author == author) {
            return false;
        }
        let Some(at) = self
            .cached
            .iter()
            .position(|file| file.author == author && !file.pinned)
        else {
            return false;
        };
        self.cached.remove(at);
        #[cfg(feature = "dev")]
        {
            self.dev.watch_gen += 1;
        }
        true
    }

    /// Forgets what [`unsaved`] last found.
    ///
    /// Called when an edit or a scene file's save applied, or the world was restored.
    #[cfg(feature = "dev")]
    pub(crate) fn changed(&mut self) {
        self.dev.unsaved = None;
        // A save mends a file that didn't load.
        self.dev.reread |= self.dev.dont_load != [false; 2];
        self.dev.changes += 1;
        self.dev.watch_gen += 1;
    }

    /// [`changed`](Self::changed), and the files may no longer load though their texts are the same.
    ///
    /// Called when what texts load by changed: a prefab's text, a component's fields, the build or
    /// an asset's path.
    #[cfg(feature = "dev")]
    pub(crate) fn changed_under(&mut self) {
        self.changed();
        self.dev.reread = true;
    }
}

pub(crate) fn cache(cached: &mut Vec<SceneFile>, file: SceneFile) {
    match cached.iter_mut().find(|kept| kept.author == file.author) {
        #[cfg(feature = "dev")]
        Some(kept) => {
            kept.dev = FileDev {
                read_at: file.dev.read_at,
                read: None,
            };
            kept.text = file.text;
            kept.pinned |= file.pinned;
        }
        #[cfg(not(feature = "dev"))]
        Some(kept) => {
            kept.text = file.text;
            kept.pinned |= file.pinned;
        }
        None => cached.push(file),
    }
}

/// The open scene: its file, if titled, and the entities it owns beyond those in the file's text
/// as last applied.
///
/// A save writes the entities of both kinds that are alive.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Open {
    /// Its file's author, one of the scene files'.
    ///
    /// `None` while untitled: after the tool API's `scene new`, or in a game with no start scene.
    pub(crate) author: Option<String>,
    /// Owned entities its file's text doesn't hold.
    ///
    /// - Those authors' edits made into it.
    /// - Those a save left out: gone, or given by an instance that an undo may unlink.
    /// - Those an instance's prefab gave, once an author unlinked it.
    /// - Those its file's saves took out of the text.
    ///
    /// Each is listed once, in ID order. Gone ones are kept while a log keeps their IDs, for an
    /// undo. They go as the log lets the IDs go ([`forget_released`](Self::forget_released)). A
    /// snapshot keeps them with the logs.
    pub(crate) made: Vec<EntityId>,
    /// Whether an author's edit has applied since the scene was last saved, opened or made new, or
    /// since its file's save applied.
    ///
    /// It is the tool API status's `edited`. Ticks and a script's reload never set it. A file's
    /// save sets it where it drops a generator or a grid's shapes and leaves what they made only
    /// here. While any of that is left, only a save of the scene clears it. An undo back to the
    /// saved scene leaves it set. Snapshots keep it, and so does the edited world a playing copy
    /// replaces.
    pub(crate) edited: bool,
}

impl Open {
    /// The IDs in `made` of entities gone from `world` that a log keeps for an undo.
    ///
    /// [`forget_released`](Self::forget_released) takes them after the logs change. Empty, without
    /// a look, while no log keeps an ID.
    pub(crate) fn kept_gone(&self, world: &crate::World) -> Vec<EntityId> {
        if !world.keeps_ids() {
            return Vec::new();
        }
        let made = self.made.iter().copied();
        made.filter(|&id| world.entity(id).is_none() && world.keeps_id(id))
            .collect()
    }

    /// Drops from `made` each of `kept`, from [`kept_gone`](Self::kept_gone), that is gone for
    /// good: no entity of `world` has it, and no log keeps it.
    ///
    /// Only those IDs go, because others gone may come back otherwise, like a cell's entities as
    /// the cell comes in.
    pub(crate) fn forget_released(&mut self, world: &crate::World, kept: &[EntityId]) {
        let released = |id: &EntityId| world.entity(*id).is_none() && !world.keeps_id(*id);
        if kept.iter().any(released) {
            self.made
                .retain(|id| !(kept.binary_search(id).is_ok() && released(id)));
        }
    }
}

/// Whether `name` is a scene name: a path from the asset root that stays inside it on every OS and
/// in a package.
///
/// Its parts go between `/`, and none is empty, `.` or `..`, or holds `\`, `:` or a control
/// character ([`package::inside`](crate::package::inside)). Scene changes, the texts kept for them
/// and cells' folders take only such names.
pub(crate) fn scene_name(name: &str) -> bool {
    crate::package::inside(name) && !name.chars().any(char::is_control)
}

/// The path of the scene file `author` names under asset root `root`, or the run's working
/// directory without one.
///
/// For an author that isn't a scene name ([`scene_name`]), it's the empty path, which names no
/// file.
pub(crate) fn path_of(root: Option<&Path>, author: &str) -> PathBuf {
    match scene_name(author) {
        true => crate::package::under(root.unwrap_or(Path::new("")), author),
        false => PathBuf::new(),
    }
}

/// `files` restored with a world, each at its author's path under the run's asset root `root`
/// ([`path_of`]).
///
/// The world may be a lockstep host's or a server's, whose paths may name any file, such as one
/// outside the project. Its authors stay, so scene changes read the same texts on every peer.
/// When `pin` is true, each restored entry is pinned so cell eviction never replaces host or
/// replay texts with local files.
#[cfg(test)]
pub(crate) fn rooted(files: &[SceneFile], root: Option<&Path>, pin: bool) -> Vec<SceneFile> {
    restored(files, root, pin, true)
}

/// `files` restored from a snapshot, rooting project scenes under `root`.
///
/// Clears external paths when `enforce_root` is true (host, server, or `took` snapshots) while
/// preserving external `file.path` values for local snapshots. When `pin` is true, each restored
/// entry is pinned so cell eviction never replaces host or replay texts with local files.
///
/// A local snapshot's texts may be older than the files, so the watch reads each file again. The
/// files of a world from another run aren't its own, so only their later saves apply.
pub(crate) fn restored(
    files: &[SceneFile],
    root: Option<&Path>,
    pin: bool,
    enforce_root: bool,
) -> Vec<SceneFile> {
    let restored = files.iter().map(|file| SceneFile {
        path: if enforce_root || scene_name(&file.author) {
            path_of(root, &file.author)
        } else {
            file.path.clone()
        },
        pinned: file.pinned || pin,
        #[cfg(feature = "dev")]
        dev: FileDev {
            read_at: match enforce_root {
                true => file.dev.read_at,
                false => SystemTime::UNIX_EPOCH,
            },
            read: None,
        },
        ..file.clone()
    });
    restored.collect()
}

/// The open scene for a snapshot written before open scenes existed.
///
/// It's the start scene's file `start` if `files` holds it, else untitled.
pub(crate) fn opened(start: Option<&Path>, files: &[SceneFile]) -> Open {
    let start = start.and_then(|start| files.iter().find(|file| same_file(&file.path, start)));
    Open {
        author: start.map(|file| file.author.clone()),
        made: Vec::new(),
        edited: false,
    }
}

/// Checks that each part of `path`, from `root` with `/` between parts, is named on the disk
/// exactly as given, byte for byte.
///
/// A disk that ignores case or normalizes Unicode, like macOS's and Windows', finds files that a
/// package, or Linux's disk, wouldn't.
///
/// Fails with the path as the disk names it, each inexact part matched by Unicode lower case.
/// Fails with `None` for a part that isn't there even so.
pub(crate) fn named_exactly(root: &Path, path: &str) -> Result<(), Option<String>> {
    let mut dir = root.to_owned();
    let mut found = Vec::new();
    let mut exact = true;
    for part in path.split('/') {
        let names = fs::read_dir(&dir).map_err(|_| None)?;
        let names: Vec<String> = (names.flatten())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        let name = match names.iter().find(|name| *name == part) {
            Some(name) => name,
            None => {
                exact = false;
                let part = part.to_lowercase();
                let other = names.iter().find(|name| name.to_lowercase() == part);
                other.ok_or(None)?
            }
        };
        dir.push(name);
        found.push(name.clone());
    }
    if exact {
        Ok(())
    } else {
        Err(Some(found.join("/")))
    }
}

/// Whether paths `a` and `b` name the same file, compared [`canonical`].
///
/// One may be in another form, such as Windows' `\\?\` one, or through a link.
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    canonical(a) == canonical(b)
}

/// `path` made canonical.
///
/// It's the file's canonical path. For a file not there yet, it's its directory's canonical path
/// joined with its name. Otherwise it's `path` as given.
fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        let parent = path.parent().and_then(|dir| fs::canonicalize(dir).ok());
        match (parent, path.file_name()) {
            (Some(dir), Some(name)) => dir.join(name),
            _ => path.to_owned(),
        }
    })
}

/// Applies a client's `edit` through `apply`, and puts the entities it created or duplicated into
/// `cx`'s open scene.
///
/// Game code never puts entities in. Nor do scene file saves, whose text holds their entities. An
/// undo adds nothing, because the scene owns what it brings back already. A game that isn't a
/// project's has no open scene.
///
/// Fails as `apply` does.
pub(crate) fn client_edit(
    cx: &mut Context,
    edit: Edit,
    apply: impl FnOnce(&mut Context, Edit) -> Result<Done>,
) -> Result<Done> {
    // A refused append can roll back the preceding edit without taking a new log step.
    #[cfg(feature = "dev")]
    let (before, entries) = {
        let append = matches!(edit, Edit::Append { .. });
        let entries = append.then(|| cx.scene.authors.entries(cx.world()));
        (cx.world().author_steps(), entries)
    };
    let done = edit_open(cx, edit, apply);
    #[cfg(feature = "dev")]
    if cx.world().author_steps() != before
        || entries.is_some_and(|count| cx.scene.authors.entries(cx.world()) < count)
    {
        cx.dev.advance_edit(cx.dev.edited.is_none());
    }
    done
}

/// Adds new entities to the scene of the world in place, including when an edit passes through.
///
/// An edit that unlinks an instance the scene holds adds the entities its prefab gave. So does an
/// undo or redo that unlinks one.
pub(crate) fn edit_open(
    cx: &mut Context,
    edit: Edit,
    apply: impl FnOnce(&mut Context, Edit) -> Result<Done>,
) -> Result<Done> {
    #[cfg(feature = "dev")]
    let (author, undone) = (edit.author().to_owned(), matches!(edit, Edit::Undo { .. }));
    let done = apply(cx, edit);
    if cx.project.start.is_none() {
        return done;
    }
    if let Ok(Done::Applied(created)) = &done
        && !created.is_empty()
    {
        own(cx, created);
    }
    #[cfg(feature = "dev")]
    if done.is_ok() {
        own_unlinked(cx, &author, undone);
    }
    done
}

/// Adds what the prefabs gave the instances that `author`'s last step unlinked, or if `undone`,
/// its last undo, for those that `cx`'s open scene or its cells hold.
///
/// - It counts one whose root the same edit deleted, because the rest of it may stay.
/// - It counts one whose link an undo or redo took out, forced past the author who gave it, because
///   the entities that link gave stay.
#[cfg(feature = "dev")]
fn own_unlinked(cx: &mut Context, author: &str, undone: bool) {
    let world = cx.world();
    let mut unlinked = cx.scene.authors.unlinked(world, author, undone);
    let relinked = cx.scene.authors.relinked(world, author, undone);
    unlinked.extend(relinked.into_iter().filter(|&(root, prefab)| {
        let link = |root| world.get::<crate::PrefabRoot>(root);
        let now = world.entity(root).and_then(link);
        let now = now.map_or_else(Vec::new, |link| world.given_by(root, link.0));
        let gave = world.given_by(root, prefab);
        (gave.iter()).any(|id| world.entity(*id).is_some() && !now.contains(id))
    }));
    if unlinked.is_empty() {
        return;
    }
    let mut held = open_scene::held_ids(cx);
    let mut all = Vec::new();
    // One unlinked instance may have given another's root, in whichever order.
    let mut left = usize::MAX;
    while unlinked.len() < left {
        left = unlinked.len();
        unlinked.retain(|&(root, prefab)| {
            let holds = held.contains(&root);
            if holds {
                let given = cx.world().given_by(root, prefab);
                held.extend(&given);
                all.extend(given);
            }
            !holds
        });
    }
    own(cx, &all);
}

/// Adds the entities `ids` to those `cx`'s open scene owns beyond its file's.
fn own(cx: &mut Context, ids: &[EntityId]) {
    let made = &mut cx.scene.scenes.open.made;
    made.extend(ids);
    made.sort_unstable();
    made.dedup();
}

/// How many scene changes the world had once a session's host put in a scene as its file has it,
/// without its unsaved edits (`scene.as_saved`), until a save brings them.
///
/// It's a resource, so a rollback takes it back with the world, and a saved one, so a restart keeps
/// it. A joiner's world has its host's, and nothing there reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AsSaved(pub(crate) u64);

impl Saved for AsSaved {
    const NAME: &'static str = "as_saved";

    fn save(&self, _: &World) -> Result<String> {
        Ok(self.0.to_string())
    }

    fn load(text: &str, _: &World) -> Result<Self> {
        text.parse().map(Self).map_err(|_| {
            let message = format!("`{text}` isn't a count of scene changes");
            Error::new(gg_world::codes::SNAPSHOT_BAD, message)
        })
    }
}

#[cfg(feature = "dev")]
pub(crate) type SceneRead = Result<Arc<str>, gg_diag::Code>;

#[cfg(feature = "dev")]
mod watch {
    use std::collections::HashSet;
    use std::mem;
    use std::sync::Arc;
    use std::time::SystemTime;

    use tracing::{info, warn};

    use gg_core::{Error, Result};

    use super::{SceneFile, SceneFiles};
    use crate::assets::Asset;
    use crate::cells::WorldCellsInternal;
    use crate::codes;
    use crate::ecs::{Cut, SceneEdit};
    use crate::edits::rows::{Made, any_left};
    use crate::edits::{Done, Edit};
    use crate::layer::{Dev, Edited, Keeper, Stack};
    use crate::{Context, EntityId, World};

    #[cfg(test)]
    thread_local! {
        /// Counts the refused texts read to tell whether they may load.
        pub(crate) static READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    impl Context {
        // A cached file alone hasn't been interpreted. A copy and the world as edited
        // can have different files loaded.
        fn scene_loaded(&self, author: &str) -> bool {
            let held = self.dev.edited.iter().flat_map(|edited| &edited.scenes);
            let held = held.chain(self.dev.kept.iter().map(|kept| kept.file()));
            self.scene
                .scenes
                .files
                .iter()
                .chain(held)
                .any(|file| file.author == author)
        }

        /// Notes that the scene file with `author` applied, or was refused with `error`.
        ///
        /// A refusal has the asset thread scan now, because what the file names may have come
        /// with it.
        pub(crate) fn note_scene_reload(&mut self, author: &str, error: Option<gg_diag::Code>) {
            if error.is_some() {
                self.ask_assets();
            }
            if self.scene_loaded(author) && super::scene_name(author) {
                self.dev.counts.reloads += 1;
                self.dev.reload = Some(gg_api::SceneReload {
                    attempt: self.dev.counts.reloads,
                    path: author.to_owned(),
                    error: error.map(String::from),
                });
            }
        }

        pub(crate) fn forget_closed_reload(&mut self) {
            if let Some(reload) = &self.dev.reload
                && !self.scene_loaded(&reload.path)
            {
                self.dev.reload = None;
            }
        }

        /// Takes the watch's read of the scene file with `author`, begun at `began`, for the next
        /// [`sync_watch`].
        ///
        /// `text` may be older than what the run loaded or saved since, such as its own save before
        /// the last, which would take back what was edited between the two. Then what the file holds
        /// now stands for it.
        pub(crate) fn take_scene_read(
            &mut self,
            author: String,
            text: super::SceneRead,
            began: SystemTime,
        ) {
            let kept = self.dev.kept.iter().map(|kept| kept.file());
            let newer = watched(&self.scene.scenes, self.dev.edited.as_ref())
                .chain(kept)
                .find(|file| file.author == author && file.dev.read_at >= began)
                .map(|file| file.path.clone());
            let text = match (text, newer) {
                (Ok(_), Some(path)) => match crate::ecs::read_scene(&path) {
                    Ok(text) => Ok(text.into()),
                    // It changed again since that read, so the watch reads it once more.
                    Err(_) => return,
                },
                (text, _) => text,
            };
            self.scene.scenes.dev.reloaded.push((author, text));
        }

        /// Offers again each scene file's and prefab's text refused for want of an asset whose name
        /// `came` takes, at the next [`sync_watch`] and [`Context::retry_refused`].
        ///
        /// A pull brings files with the assets they name, and the watch may read them before a scan
        /// finds the assets. No later look offers a text again.
        pub(crate) fn offer_refused_again(&mut self, came: impl Fn(&str) -> bool) {
            self.offer_again(|cx, text| {
                let names = cx.world().scene_assets(text);
                names.is_ok_and(|names| names.iter().any(|asset| came(asset.name())))
            });
        }

        /// Like [`offer_refused_again`](Self::offer_refused_again), for each text refused that may
        /// load now, as once a prefab it links or a component type it names changed.
        ///
        /// It may lack only assets that its load then loads: a text refused for its components
        /// loaded none. It reads each of them, so [`Context::retry_refused`] calls it once a frame.
        pub(crate) fn offer_loadable_again(&mut self) {
            self.offer_again(|cx, text| {
                let world = cx.world();
                let may_load = |lacks: Vec<Asset<String>>| {
                    !lacks.is_empty() && lacks.iter().all(|asset| cx.may_load(asset.name()))
                };
                world.scene_loads(text).is_ok() || world.scene_assets(text).is_ok_and(may_load)
            });
        }

        /// Whether a scan of the assets may have a saved file apply, or go by its ID.
        ///
        /// It may for a scene file or a prefab whose text was refused or waits for a lockstep tick,
        /// and for a prefab whose ID no scan has found. A file gone since doesn't count.
        pub(crate) fn needs_scan(&self) -> bool {
            let kept = self.dev.kept.iter().map(|kept| kept.file());
            let files = watched(&self.scene.scenes, self.dev.edited.as_ref()).chain(kept);
            let files = files.filter(|file| file.dev.read.is_some());
            let assets = self.world().assets();
            let refused = self.dev.refused_prefabs.iter();
            let refused = refused.map(|refused| assets.prefab_path(refused.prefab));
            let unnamed = assets.prefab_texts().map(|(path, _)| path);
            let unnamed = unnamed.filter(|path| assets.catalog().id(path).is_none());
            let root = self.project.root.as_deref();
            let prefabs = refused.chain(unnamed);
            files
                .map(|file| file.path.clone())
                .chain(prefabs.map(|path| super::path_of(root, path)))
                .any(|path| path.exists())
        }

        fn offer_again(&mut self, due: impl Fn(&Self, &str) -> bool) {
            let waits = |text: &str| {
                #[cfg(test)]
                READ.set(READ.get() + 1);
                due(self, text)
            };
            // A read that waits is newer than the text refused, unless the watch read that again.
            let newer = |author: &str, text: &Arc<str>| {
                let mut reads = self.scene.scenes.dev.reloaded.iter();
                reads.any(|(by, read)| by == author && read.as_ref() != Ok(text))
            };
            let kept = self.dev.kept.iter().map(|kept| kept.file());
            let files = watched(&self.scene.scenes, self.dev.edited.as_ref()).chain(kept);
            // Several lists may hold a file with the text read of it, which is asked about once.
            let mut asked: Vec<(&str, &Arc<str>)> = Vec::new();
            let mut again: Vec<(String, Arc<str>)> = Vec::new();
            for file in files {
                if let Some(text) = &file.dev.read
                    && !asked.contains(&(&file.author, text))
                    && !again.iter().any(|(author, _)| *author == file.author)
                    && !newer(&file.author, text)
                {
                    asked.push((&file.author, text));
                    if waits(text) {
                        again.push((file.author.clone(), Arc::clone(text)));
                    }
                }
            }
            let prefabs = self.dev.refused_prefabs.iter();
            let prefabs: Vec<bool> = prefabs.map(|refused| waits(&refused.text)).collect();
            for (refused, again) in self.dev.refused_prefabs.iter_mut().zip(prefabs) {
                refused.again |= again;
            }
            let scenes = &mut self.scene.scenes;
            for file in held_mut(scenes, &mut self.dev) {
                if again.iter().any(|(author, _)| *author == file.author) {
                    file.dev.read = None;
                }
            }
            let again = again.into_iter().map(|(author, text)| (author, Ok(text)));
            scenes.dev.reloaded.extend(again);
        }
    }

    /// Every scene file held: the context's, the world as edited's and the kept scenes'.
    fn held_mut<'a>(
        scenes: &'a mut SceneFiles,
        dev: &'a mut Dev,
    ) -> impl Iterator<Item = &'a mut SceneFile> {
        let edited = dev.edited.iter_mut();
        let edited = edited.flat_map(|held| held.scenes.iter_mut().chain(&mut held.cached));
        let kept = dev.kept.iter_mut().map(|kept| kept.file_mut());
        let files = scenes.files.iter_mut().chain(&mut scenes.cached);
        files.chain(edited).chain(kept)
    }

    /// The scene files watched: the context's, then those that only the world as edited holds
    /// while a copy plays, such as the files of cells gone out of the copy.
    fn watched<'a>(
        scenes: &'a SceneFiles,
        edited: Option<&'a Edited>,
    ) -> impl Iterator<Item = &'a SceneFile> {
        let edited = edited.into_iter();
        let edited = edited.flat_map(|held| held.scenes.iter().chain(&held.cached));
        scenes.files.iter().chain(&scenes.cached).chain(edited)
    }

    /// Applies `.ron` scene and cells-folder reloads sent back by `gg-watch` and synchronizes the
    /// watched scene files and cells folder with `gg-watch`, at a frame's start, between ticks.
    pub(crate) fn sync_watch(cx: &mut Context, stack: &mut Stack) {
        // A joiner's files are its host's once the host's world comes. Until then its own saves
        // wait, for the run may leave without that world.
        if !stack.watches_files() && !stack.world_came() {
            return;
        }
        let reloaded = mem::take(&mut cx.scene.scenes.dev.reloaded);
        let reloaded_cells = cx.scene.scenes.dev.reloaded_cells.take();
        if !stack.watches_files() || cx.reads_package() {
            return;
        }
        for (author, text) in reloaded {
            match text {
                Ok(text) => reloaded_scene(cx, stack, author, text),
                Err(code) => cx.note_scene_reload(&author, Some(code)),
            }
        }
        if let Some((folder, listed)) = reloaded_cells
            && stack.refuses_stop().is_none()
        {
            cx.scene.cells.set_listed(&folder, listed);
        }
        if cx.dev.hot_reload.is_none() {
            return;
        }
        let watch_gen = cx.scene.scenes.dev.watch_gen;
        let cells_watch = if stack.refuses_stop().is_none() {
            match (cx.project.root.as_deref(), cx.world().world_cells()) {
                (Some(root), Some((_, cells, _))) if super::scene_name(&cells.folder) => {
                    let path = crate::package::under(root, &cells.folder);
                    Some((cells.folder.clone(), root.to_owned(), path))
                }
                _ => None,
            }
        } else {
            None
        };
        let (scenes, hot_reload) = (
            &cx.scene.scenes,
            cx.dev.hot_reload.as_mut().expect("checked"),
        );
        let desired = watched(scenes, cx.dev.edited.as_ref())
            .map(|file| (file.author.as_str(), file.path.as_path(), file.dev.read_at));
        hot_reload.sync_scenes(watch_gen, desired);
        let desired_cells = cells_watch.as_ref().map(|(folder, root, path)| {
            // The folder may have changed since it was listed, as in a session, which doesn't watch
            // it. So the watch lists it once as it starts.
            let listed_at = SystemTime::UNIX_EPOCH;
            (folder.as_str(), root.as_path(), path.clone(), listed_at)
        });
        hot_reload.sync_cells(desired_cells);
    }

    /// Offers a reread `.ron` scene file `text` for `author` when it differs from the file's last
    /// read text.
    pub(crate) fn reloaded_scene(
        cx: &mut Context,
        stack: &mut Stack,
        author: String,
        text: Arc<str>,
    ) {
        if !stack.watches_files() || cx.reads_package() {
            return;
        }
        let recovered = cx.dev.reload.as_ref().is_some_and(|reload| {
            reload.path == author
                && reload.error.as_deref() == Some(gg_world::codes::SCENE_FILE.as_str())
        });
        let scenes = &mut cx.scene.scenes;
        // The world as edited or a kept scene may have refused a text that the cached file took,
        // as before a rebuild.
        let mut changed = false;
        for file in held_mut(scenes, &mut cx.dev) {
            if file.author == author
                && (**file.last_read() != *text || (recovered && file.dev.read.is_some()))
            {
                file.set_read(Arc::clone(&text));
                changed = true;
            }
        }
        if changed {
            let sent = &mut cx.scene.scenes.dev.sent;
            let at = sent.iter().position(|(by, _)| *by == author);
            let wrote = at.is_some_and(|at| *sent.swap_remove(at).1 == *text);
            stack.offer_save(cx, author, text.to_string(), wrote);
        } else if recovered {
            // The same applied text came back after a failed read. No edit is due.
            cx.note_scene_reload(&author, None);
        }
    }

    /// Synchronous test look for contexts without a running `gg-watch` thread.
    #[cfg(test)]
    pub(crate) fn look_now(cx: &mut Context, stack: &mut Stack) {
        sync_watch(cx, stack);
        if !stack.watches_files() || cx.reads_package() {
            return;
        }
        let scenes = &mut cx.scene.scenes;
        let mut saves = mem::take(&mut scenes.dev.reloaded);
        for file in watched(scenes, cx.dev.edited.as_ref()) {
            if file.path.as_os_str().is_empty()
                || saves.iter().any(|(author, _)| *author == file.author)
            {
                continue;
            }
            let text = crate::ecs::read_scene(&file.path)
                .map(Arc::from)
                .map_err(|error| error.code());
            saves.push((file.author.clone(), text));
        }
        scenes.dev.reloaded = saves;
        sync_watch(cx, stack);
        if stack.refuses_stop().is_none() {
            cx.list_cells_again();
        }
    }

    /// Which of a run's worlds hold a scene file's save already, as the host's own save of its
    /// scene as edited wrote it.
    ///
    /// Such a world only keeps the save's text as last applied. Applied, the save would set back
    /// what the ticks did to its entities since the edits in it, and block those edits' undo.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Holds {
        /// The world that plays, unless its scene went in without those edits
        /// ([`AsSaved`](super::AsSaved)).
        pub(crate) playing: bool,
        /// What keeps edits while a copy plays: the world as edited and the kept scenes. A joiner's
        /// own, held aside as it plays its host's world, take no edits of the session's.
        pub(crate) kept: bool,
    }

    impl Holds {
        /// Those of a run that `hosts`, or that joins, whose playing world is `world`, for a save
        /// the host `wrote` itself or that someone else did
        /// ([`Outside::Scene`](crate::net::Outside::Scene)).
        pub(crate) fn here(wrote: Option<u64>, world: &World, hosts: bool) -> Self {
            Self {
                playing: wrote == Some(world.scene_changes()),
                kept: wrote.is_some() && hosts,
            }
        }
    }

    /// Applies the save of the scene file with `author`, its text now `text`, through `edit`, as
    /// [`reloaded_scene`] says. The worlds that `holds` names hold the save already.
    ///
    /// It also keeps the text through an edit, [`Edit::Scene`], so a replay and each lockstep peer
    /// keep it at the same tick. A file in the world keeps the text once applied. A kept-only file
    /// keeps it as saved. An author that isn't a scene name ([`scene_name`](super::scene_name))
    /// keeps none, because no scene change can name it. A kept cell file whose cell is in and whose
    /// file came in ([`World::filed_cell_in`](crate::cells::WorldCellsInternal::filed_cell_in))
    /// applies like a file in the world. Its roots are given `Streamed` in both texts, as the
    /// cell's load gives them.
    ///
    /// A kept scene ([`KeptScene`](crate::layer::KeptScene)) takes its file's save too.
    ///
    /// Fails with `scene.not_watched` for an author no scene file has, and as [`apply`] does.
    pub(crate) fn apply_save(
        cx: &mut Context,
        edit: &mut dyn FnMut(&mut Context, Edit) -> Result<Done>,
        author: &str,
        text: String,
        holds: Holds,
    ) -> Result<Done> {
        let pass = cx.dev.edited.is_some().then(|| text.clone());
        let kept = (cx.dev.kept.iter()).position(|kept| kept.name() == author);
        let kept = kept.map(|at| (at, text.clone()));
        let shown = (cx.scene.scenes.files.iter()).any(|file| file.author == author);
        let cell = cx.world().filed_cell_in(author).is_some();
        if kept.is_some() {
            // Loaded with every world in its place, so each shares what the text names.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a text that doesn't load is refused below"
            )]
            let _ = cx.load_scene_assets(&text);
        }
        let applied = apply_file(cx, edit, author, text, holds.playing);
        let took = (shown || cell).then_some(applied.is_ok());
        let held = pass.map(|text| pass_save(cx, author, text, took, holds.kept));
        let held = match kept {
            Some((at, text)) => {
                let took = shown.then_some(applied.is_ok());
                Some(keep_save(cx, at, text, took, holds.kept))
            }
            None => held,
        };
        let authored = held.as_ref().map_or(applied.is_ok(), Result::is_ok);
        if (applied.is_ok() || authored) && !(holds.playing && holds.kept) {
            cx.dev.advance_edit(authored && !holds.kept);
        }
        if holds.kept && shown && applied.is_ok() {
            cx.holds_edits();
        }
        // A file may be only the copy's, or only the world's that keeps edits.
        let held = held.as_ref().and_then(|held| held.as_ref().err());
        let mut refusals = applied.as_ref().err().into_iter().chain(held);
        let refused = refusals.find(|error| error.code() != codes::SCENE_NOT_WATCHED);
        cx.note_scene_reload(author, refused.map(Error::code));
        applied
    }

    fn apply_file(
        cx: &mut Context,
        edit: &mut dyn FnMut(&mut Context, Edit) -> Result<Done>,
        author: &str,
        text: String,
        holds: bool,
    ) -> Result<Done> {
        // `edited` keeps its value, except it clears for the open scene's own file, because that
        // file's save leaves the scene as saved. What a generator or a grid's shapes made and left
        // is in no file: a save that drops them sets `edited`. While any is left, that only
        // clears where the scene `holds` the save, which has them.
        let edited = cx.scene.scenes.open.edited;
        let made = Made::of(cx.world());
        let mut files = mem::take(&mut cx.scene.scenes.files);
        let kept = Edit::Scene {
            path: author.to_owned(),
            text: text.clone(),
        };
        let cached = (cx.scene.scenes.cached.iter()).find(|file| file.author == author);
        let cell = cached.filter(|_| !holds && cx.world().filed_cell_in(author).is_some());
        let mut cell = cell.cloned();
        let cached = cached.is_some();
        let applied = match files.iter_mut().find(|file| file.author == author) {
            Some(file) if holds => {
                keep(cx, file, text);
                Ok(0)
            }
            Some(file) => apply(cx, edit, file, text, false),
            None if let Some(file) = &mut cell => apply(cx, edit, file, text, true),
            None if cached => Ok(0),
            None => Err(Error::new(
                codes::SCENE_NOT_WATCHED,
                format!("no scene file the layers loaded is {author}"),
            )),
        };
        let applied = match applied {
            Ok(operations) if cached && super::scene_name(author) => {
                edit(cx, kept).map(|_| operations)
            }
            applied => applied,
        };
        files.append(&mut cx.scene.scenes.files);
        cx.scene.scenes.files = files;
        // The open scene's file text as last applied may have changed.
        cx.scene.scenes.changed();
        let own = cx.scene.scenes.open.author.as_deref() == Some(author);
        let stays = !own || applied.is_err() || (!holds && any_left(cx.world()));
        cx.scene.scenes.open.edited = (edited && stays) || made.left_in(cx.world());
        // An author may have given an instance it unlinked another prefab, whose entities no text
        // holds.
        if cx.project.start.is_some() && applied.as_ref().is_ok_and(|&operations| operations > 0) {
            super::own_unlinked(cx, author, false);
        }
        applied.map(|_| Done::Applied(Vec::new()))
    }

    /// While a copy plays, applies the save of `author`'s scene file, now `text`, to the world as
    /// edited too ([`Context::in_edited`]).
    ///
    /// It applies the save like [`apply_save`] does, or keeps its text where that world `holds` it
    /// already ([`Holds`]). The file is then read there as in the copy: `stop` keeps it, and a
    /// scene save writes it. A file the copy's layers loaded since `play` isn't that world's.
    ///
    /// `took` is whether the copy took the save, and `None` where the copy shows nothing of the
    /// file, such as a cell gone out of it. The copy then logged nothing, so what that world makes
    /// of the save is logged. Otherwise only its refusal of a save the copy took is, as
    /// `play.not_kept`.
    fn pass_save(
        cx: &mut Context,
        author: &str,
        text: String,
        took: Option<bool>,
        holds: bool,
    ) -> Result<Done> {
        let log = match took {
            Some(_) => tracing::Dispatch::none(),
            None => tracing::dispatcher::get_default(tracing::Dispatch::clone),
        };
        let held = cx
            .in_edited(|cx| {
                let edit = &mut |cx: &mut Context, edit| cx.keep_edit(edit);
                tracing::dispatcher::with_default(&log, || {
                    apply_file(cx, edit, author, text, holds)
                })
            })
            .expect("a copy plays");
        if let Err(error) = &held
            && took == Some(true)
            && error.code() != codes::SCENE_NOT_WATCHED
        {
            warn_refused(author, error);
        }
        held
    }

    /// Applies the save of the kept scene at `at`'s file, now `text`, to that scene, or keeps its
    /// text where that scene `holds` it already ([`Holds`]).
    ///
    /// `shown` is whether the context's world took the save, if it shows the scene. Its log then
    /// stands for both. It warns `play.not_kept` where only the kept scene refuses the save.
    fn keep_save(
        cx: &mut Context,
        at: usize,
        text: String,
        shown: Option<bool>,
        holds: bool,
    ) -> Result<Done> {
        let author = cx.dev.kept[at].name().to_owned();
        let apply = |cx: &mut Context| {
            let edit = &mut |cx: &mut Context, edit| cx.keep_edit(edit);
            apply_file(cx, edit, &author, text, holds)
        };
        let Some(took) = shown else {
            return cx.in_kept(at, apply);
        };
        let kept = cx.in_keeper(Keeper::Kept(at), apply);
        if let Err(error) = &kept
            && took
        {
            warn_refused(&author, error);
        }
        kept
    }

    /// Warns that only the playing copy took the save of `author`'s scene file.
    fn warn_refused(author: &str, error: &Error) {
        warn!(
            code = codes::PLAY_NOT_KEPT.as_str(),
            author,
            refused = error.code().as_str(),
            "the scene as edited refuses the save of {author} the playing copy took, so a stop \
             leaves that scene without it, and a scene save is refused until the file applies \
             there: {error:#}"
        );
    }

    /// Applies the edit from `file`'s text to `text`, its text now, through `edit`, as
    /// [`apply_save`] says.
    ///
    /// For a cell's file, `cell`, each text's roots are given `Streamed` first. For the open
    /// scene's file, the scene owns from then on the entities the edit takes out of the text,
    /// whether deleted or gone already.
    ///
    /// Returns how many operations the edit took. Fails, having warned, when the text's load or the
    /// edit fails.
    fn apply(
        cx: &mut Context,
        edit: &mut dyn FnMut(&mut Context, Edit) -> Result<Done>,
        file: &mut SceneFile,
        text: String,
        cell: bool,
    ) -> Result<usize> {
        let _zone = gg_core::zone!();
        // Load what the text names first, as a scene's load does. A text that doesn't load is
        // refused below.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a text that doesn't load is refused below"
        )]
        let _ = cx.load_scene_assets(&text);
        let path = file.path.display();
        let author = || file.author.clone();
        // The file as last applied, by its assets' names now if one was renamed since, or what still
        // reads of it once a rebuild took a field away or a prefab lost an entity. Where nothing
        // does, the world's entities stand for it.
        let mut cut = Vec::new();
        let last = match cx.world().scene_loads(&file.text) {
            Ok(()) => Ok(Arc::clone(&file.text)),
            Err(error) => {
                let renamed = cx.world().scene_renamed(&file.text);
                renamed.map(Arc::from).ok_or(error)
            }
        };
        let old = match last {
            Ok(text) => Some(text),
            Err(error) => {
                warn!(
                    code = codes::SCENE_OLD_TEXT.as_str(),
                    path = %path,
                    "{path}: the file as last applied no longer loads, so its save is compared \
                     with what still reads of it: {error:#}"
                );
                let readable = cx.world().scene_readable(&file.text).ok();
                readable.map(|(text, left_out)| {
                    cut = left_out;
                    Arc::from(text)
                })
            }
        };
        let deleted = match &old {
            Some(_) => taken_out(cx, file, &text),
            None => Vec::new(),
        };
        // A cell's roots stream in the world, because its load gave them `Streamed`.
        let (old, new) = match cell {
            true => {
                // One whose parent was cut is a root in `old` alone, not where the cell's load gave
                // roots theirs.
                let roots = cut.iter().filter(|cut| cut.component == "Parent");
                let roots: Vec<Cut> = roots
                    .map(|cut| Cut {
                        component: "Streamed".to_owned(),
                        ..cut.clone()
                    })
                    .collect();
                cut.extend(roots);
                let world = cx.world();
                let old = old.and_then(|old| world.streamed_text(&old).ok().map(Arc::<str>::from));
                (old, world.streamed_text(&text))
            }
            false => (old, Ok(text.clone())),
        };
        let mut operations = 0;
        let mut left_out = Vec::new();
        let applied = new.and_then(|new| {
            // Make the entities first, then the rest, which may hold them. An entity under one that
            // a prefab's instance gives comes after the instance, so creates can come several times.
            // They end: each link changes once at most, and other rounds only add the file's
            // entities. All of it is one edit: a refused append undoes what came before it.
            let mut begun = false;
            loop {
                let found = match cx.world().scene_edit_past(old.as_deref(), &cut, &new) {
                    Ok(found) => found,
                    Err(error) => {
                        if begun {
                            #[expect(
                                clippy::let_underscore_must_use,
                                reason = "a refused undo warns `ops.dropped` itself"
                            )]
                            let _ = edit(
                                cx,
                                Edit::Undo {
                                    author: author(),
                                    force: true,
                                },
                            );
                        }
                        return Err(error);
                    }
                };
                let (batch, last) = match found {
                    SceneEdit::Creates(creates) => (creates, false),
                    SceneEdit::Changes(changes) => (changes, true),
                };
                operations += batch.len();
                if begun {
                    let append = Edit::Append {
                        author: author(),
                        operations: batch,
                    };
                    edit(cx, append)?;
                } else if !batch.is_empty() {
                    let apply = Edit::Apply {
                        author: author(),
                        operations: batch,
                    };
                    edit(cx, apply)?;
                    begun = true;
                }
                if last {
                    break;
                }
            }
            // This is asked once the edit applied, when what the file adds is made. It's only
            // for the log. So a failure, which the edit's loads make unlikely, leaves the log
            // without it.
            if let Some(old) = &old {
                left_out = (cx.world().scene_left_out(old, &cut, &new)).unwrap_or_default();
            }
            Ok(())
        });
        match &applied {
            Ok(()) => {
                info!(
                    code = codes::SCENE_APPLIED.as_str(),
                    path = %path,
                    operations,
                    left_out = left_out.len(),
                    "Applied the scene file's changes to the world{}",
                    left_out_told(&left_out)
                );
                gg_sim::animation::warn_of_miscut(cx.world());
                file.set_applied(text.into());
                super::own(cx, &deleted);
            }
            Err(error) => {
                gg_core::log_warn!(
                    error,
                    scene = file.author,
                    path = %path,
                    "{path}: {error:#}; the world stays as it was, and the file's next save is \
                     compared with it as last applied"
                );
            }
        }
        applied.map(|()| operations)
    }

    /// Keeps `text`, which the world holds already ([`Holds`]), as `file`'s last applied.
    fn keep(cx: &mut Context, file: &mut SceneFile, text: String) {
        // The next save is compared with it, as it loads on every peer.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a text that doesn't load warns as the next save applies"
        )]
        let _ = cx.load_scene_assets(&text);
        let deleted = taken_out(cx, file, &text);
        file.set_applied(text.into());
        super::own(cx, &deleted);
    }

    /// The entities that the save `text` takes out of the open scene's `file`, which the scene owns
    /// from then on so an undo restores them. None for another file.
    ///
    /// They are each entity in the old text and not the new, though an edit deletes only the
    /// top-most. They include those already gone (a client's undo of its delete restores one). A
    /// child the game made under one, which no text holds, is never owned.
    fn taken_out(cx: &Context, file: &SceneFile, text: &str) -> Vec<EntityId> {
        if cx.project.start.is_none()
            || cx.scene.scenes.open.author.as_deref() != Some(file.author.as_str())
        {
            return Vec::new();
        }
        let Ok(now) = World::scene_ids(text) else {
            return Vec::new();
        };
        let now: HashSet<EntityId> = now.into_iter().collect();
        // A text as last applied loaded then, so it reads as a scene's RON.
        let held = World::scene_ids(&file.text).unwrap_or_default().into_iter();
        held.filter(|id| !now.contains(id)).collect()
    }

    /// How many entities left out a `scene.applied` names. It counts the rest.
    const NAMED: usize = 5;

    /// What a `scene.applied` message adds for the entities its edit left out, as
    /// [`World::scene_left_out`] gives them.
    ///
    /// Nothing for none.
    pub(super) fn left_out_told(left_out: &[(EntityId, Option<String>)]) -> String {
        if left_out.is_empty() {
            return String::new();
        }
        let named = left_out.iter().take(NAMED).map(|(id, name)| match name {
            Some(name) => format!("{name} ({id})"),
            None => id.to_string(),
        });
        let mut told = format!(
            ", leaving out its changes to entities the world has deleted since: {}",
            named.collect::<Vec<_>>().join(", ")
        );
        if left_out.len() > NAMED {
            told.push_str(&format!(" and {} more", left_out.len() - NAMED));
        }
        told.push_str("; reloading the scene brings them back");
        told
    }
}

#[cfg(feature = "dev")]
pub(crate) use watch::{Holds, apply_save, sync_watch};
#[cfg(all(test, feature = "dev"))]
pub(crate) use watch::{READ, look_now};

#[cfg(feature = "dev")]
mod open_scene {
    use std::borrow::Cow;
    use std::collections::HashSet;
    use std::fs;
    use std::mem;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Instant;

    use gg_world::WorldInternal;
    use tracing::{info, warn};

    use gg_core::{Error, Result};

    use super::{Open, SceneFile, same_file};
    use crate::cells::{Cell, CellState, MadeCells, WorldCellsInternal};
    use crate::codes;
    use crate::ecs::Operation;
    use crate::ecs::{SceneEdit, text_digest};
    #[cfg(doc)]
    use crate::layer::KeptScene;
    use crate::layer::{Keeper, Stack};
    use crate::snapshot::{MOST_BYTES, SavedWorld};
    use crate::{Context, Entity, EntityId, World};
    use crate::{package, perf};

    /// Where a scene save writes the open scene, as its file from then on.
    pub(crate) struct SaveTo {
        /// Its path and author, from [`resolve`].
        pub(crate) file: (PathBuf, String),
        /// Whether another file there is replaced, rather than the save refused.
        pub(crate) replace: bool,
    }

    /// The scene file `path` names for the tool API's `scene`: its path from the root, and its
    /// author.
    ///
    /// `path` is absolute or relative to the asset root. The author is the path from the root with
    /// `/` between parts, such as `scenes/level2.ron`. A file to open (`existing`) must be there.
    /// A file to save as needs its directory, because a save makes none. Each is compared
    /// canonical with the project's scenes folders.
    ///
    /// Fails with:
    ///
    /// - `engine.no_project` in a game that isn't a project's;
    /// - `scene.file`, naming the path, for a file to open that isn't there, or a directory to
    ///   save in that isn't;
    /// - `scene.bad_path` for a path outside the scenes folders.
    pub(crate) fn resolve(cx: &Context, path: &Path, existing: bool) -> Result<(PathBuf, String)> {
        let _zone = gg_core::zone!();
        let (Some(root), Some(_)) = (&cx.project.root, &cx.project.start) else {
            return Err(no_project());
        };
        let given = root.join(path);
        let found = if existing {
            fs::canonicalize(&given).map_err(|error| {
                let message = format!("can't read the scene from {}", given.display());
                Error::new(gg_world::codes::SCENE_FILE, message).with_source(error)
            })
        } else {
            let (dir, name) = (given.parent(), given.file_name());
            let dir = dir.map(fs::canonicalize).transpose();
            match (dir, name) {
                (Ok(Some(dir)), Some(name)) => Ok(dir.join(name)),
                (dir, _) => {
                    let message = format!(
                        "can't save the scene to {}, whose directory isn't there: a save makes \
                         none",
                        given.display()
                    );
                    let error = Error::new(gg_world::codes::SCENE_FILE, message);
                    Err(match dir {
                        Err(source) => error.with_source(source),
                        Ok(_) => error,
                    })
                }
            }
        }?;
        let root_found = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        let rest = found.strip_prefix(&root_found).ok();
        let Some(rest) = rest.filter(|_| in_folders(&cx.dev.folders, &found)) else {
            return Err(outside_folders(
                cx.project.root.as_deref(),
                &cx.dev.folders,
                &given,
            ));
        };
        let parts = rest.iter().map(|part| part.to_string_lossy());
        let author = parts.collect::<Vec<_>>().join("/");
        Ok((root.join(rest), author))
    }

    /// Whether `found`, a canonical path, is in one of the project's scenes folders, `folders`.
    fn in_folders(folders: &[PathBuf], found: &Path) -> bool {
        let mut folders = (folders.iter()).filter_map(|folder| fs::canonicalize(folder).ok());
        folders.any(|folder| found.starts_with(folder))
    }

    /// Whether a scene save may write `path`: whether it's in one of the project's scenes folders.
    pub(crate) fn in_scenes_folders(cx: &Context, path: &Path) -> bool {
        in_folders(&cx.dev.folders, &super::canonical(path))
    }

    /// The refusal of `path`, which isn't in one of the project's scenes folders, `folders` under
    /// asset root `root`: `scene.bad_path`.
    fn outside_folders(root: Option<&Path>, folders: &[PathBuf], path: &Path) -> Error {
        let named = (folders.iter()).map(|folder| crate::assets::name_of(root, folder));
        let message = format!(
            "{} isn't in one of the project's scenes folders, {}, where the game's scenes are",
            path.display(),
            crate::reflect::list(named)
        );
        Error::new(codes::SCENE_BAD_PATH, message)
    }

    /// The error for a game that isn't a project's. Such a game has no open scene.
    pub(crate) fn no_project() -> Error {
        let message = "the game isn't a project's, which has scenes to open and save: \
                       `App::project` makes it one";
        Error::new(codes::ENGINE_NO_PROJECT, message)
    }

    /// The author of the edited world's open scene file; `None` while untitled.
    pub(crate) fn title(cx: &Context) -> Option<&str> {
        as_edited(cx).2.author.as_deref()
    }

    /// The open scene's text as last applied to the world as edited.
    pub(crate) fn open_file(cx: &Context) -> Option<&SceneFile> {
        let (_, files, open) = as_edited(cx);
        file_of(files, open)
    }

    /// The text as last applied of the scene that keeps edits of the playing copy, or else of the
    /// open scene.
    pub(crate) fn edited_file(cx: &Context) -> Option<&SceneFile> {
        match cx.keeper_made() {
            Some(Keeper::Kept(at)) => Some(cx.dev.kept[at].file()),
            _ => open_file(cx),
        }
    }

    /// The edited world, its scene files and open scene.
    ///
    /// They're held aside while a copy plays ([`Stack::play`]). Otherwise they're the context's
    /// own.
    fn as_edited(cx: &Context) -> (&World, &[SceneFile], &Open) {
        match &cx.dev.edited {
            Some(edited) => (&edited.world, edited.scenes.as_slice(), &edited.open),
            None => (
                cx.world(),
                cx.scene.scenes.files.as_slice(),
                &cx.scene.scenes.open,
            ),
        }
    }

    fn cached_as_edited(cx: &Context) -> &[SceneFile] {
        match &cx.dev.edited {
            Some(edited) => &edited.cached,
            None => &cx.scene.scenes.cached,
        }
    }

    fn file_of<'f>(files: &'f [SceneFile], open: &Open) -> Option<&'f SceneFile> {
        let author = open.author.as_deref()?;
        files.iter().find(|file| file.author == author)
    }

    /// The IDs open scene `open` owns, alive or not, each once, in ID order.
    ///
    /// They are the IDs its file held as last applied, and those it made. The file's IDs are read
    /// only from the text's syntax, so a text that no longer loads still says what it holds.
    fn claimed(files: &[SceneFile], open: &Open) -> Vec<EntityId> {
        let text = file_of(files, open).map(|file| &*file.text);
        // A text as last applied loaded then, so it reads as a scene's RON.
        let mut ids = text.map_or_else(Vec::new, |text| World::scene_ids(text).unwrap_or_default());
        ids.extend(&open.made);
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Those of `claimed`, a scene's IDs, that its file's `text` as saved doesn't hold, except
    /// what's in a cell's file (`filed`).
    ///
    /// They stay the scene's. An undo may bring back one that's gone, or unlink an instance that
    /// gives one.
    fn unwritten(
        mut claimed: Vec<EntityId>,
        text: &str,
        filed: impl Fn(EntityId) -> bool,
    ) -> Vec<EntityId> {
        // The save wrote the text, so it reads as a scene's RON.
        let written: HashSet<EntityId> = (World::scene_ids(text).unwrap_or_default())
            .into_iter()
            .collect();
        claimed.retain(|&id| !written.contains(&id) && !filed(id));
        claimed
    }

    /// The live entities of [`claimed`]'s IDs, in ID order.
    pub(crate) fn owned(world: &World, files: &[SceneFile], open: &Open) -> Vec<Entity> {
        let ids = claimed(files, open).into_iter();
        ids.filter_map(|id| world.entity(id)).collect()
    }

    /// Streamed roots with their cell and ID, as
    /// [`World::streamed_roots`](crate::cells::WorldCellsInternal::streamed_roots) gives them.
    type Roots = Vec<(Cell, EntityId, Entity)>;

    /// If `world`'s cells stream ([`Cells`](crate::Cells)), their folder and the streamed roots.
    ///
    /// `None` for a world without cells, or with a cell size that isn't finite and positive. Such
    /// a world's streamed roots stream nowhere, and save like the rest.
    fn streaming(world: &World) -> Option<(&str, Roots)> {
        let (_, cells, _) = world.world_cells()?;
        let size = cells.size;
        if !(size.is_finite() && size > 0.0) {
            return None;
        }
        let mut roots = Vec::new();
        world.streamed_roots(size, &mut roots);
        Some((cells.folder.as_str(), roots))
    }

    /// `roots` and everything under them.
    fn under(world: &World, roots: &[(Cell, EntityId, Entity)]) -> HashSet<Entity> {
        let mut walk: Vec<Entity> = roots.iter().map(|&(.., root)| root).collect();
        let mut under = HashSet::new();
        while let Some(entity) = walk.pop() {
            under.insert(entity);
            walk.extend(world.children(entity).expect("alive"));
        }
        under
    }

    /// The entities that open scene `open` and its world's cells hold.
    ///
    /// A save writes these entities, and `scene new` and `open` delete them. They are:
    ///
    /// - those the scene owns ([`owned`]);
    /// - where cells stream ([`streaming`]), the streamed roots with everything under them, which
    ///   the cells' files hold;
    /// - live entities in the as-last-applied files of cells in (from `cached`). One example is an
    ///   entity whose `Streamed` was taken away, which the world's file holds from its next save.
    ///
    /// Returns them in ID order, and those the cells' files hold.
    fn held(
        world: &World,
        files: &[SceneFile],
        (cached, made): (&[SceneFile], Option<&MadeCells>),
        open: &Open,
    ) -> (Vec<Entity>, HashSet<Entity>) {
        let mut held = owned(world, files, open);
        let Some((folder, roots)) = streaming(world) else {
            return (held, HashSet::new());
        };
        let ids = cells_ids(world, folder, (cached, made)).into_iter();
        held.extend(ids.filter_map(|id| world.entity(id)));
        let under = under(world, &roots);
        held.extend(&under);
        held.sort_unstable_by_key(|&entity| world.id(entity).expect("alive"));
        held.dedup();
        (held, under)
    }

    /// The IDs in the files, as last applied, of `world`'s cells in, whose folder is `folder`.
    fn cells_ids(
        world: &World,
        folder: &str,
        cached: (&[SceneFile], Option<&MadeCells>),
    ) -> Vec<EntityId> {
        // A text as last applied loaded then, so it reads as a scene's RON.
        let ids = cells_texts(world, folder, cached)
            .map(|text| World::scene_ids(&text).unwrap_or_default());
        ids.flatten().collect()
    }

    /// The files' texts, as last applied, of `world`'s cells in, whose folder is `folder`.
    fn cells_texts<'a>(
        world: &'a World,
        folder: &'a str,
        (cached, made): (&'a [SceneFile], Option<&'a MadeCells>),
    ) -> impl Iterator<Item = Cow<'a, str>> {
        let state = world.resource::<CellState>().into_iter();
        let cells = state.flat_map(|state| {
            let cells = state.cells_in.iter();
            cells.filter(|cell| state.files.contains_key(cell))
        });
        cells.filter_map(move |&cell| applied(folder, cell, cached, made))
    }

    /// The IDs that `cx`'s open scene and its world's cells hold, as [`held`] finds them, with those
    /// gone since their file was last applied.
    pub(super) fn held_ids(cx: &Context) -> HashSet<EntityId> {
        let (scenes, world) = (&cx.scene.scenes, cx.world());
        let mut ids: HashSet<EntityId> = claimed(&scenes.files, &scenes.open).into_iter().collect();
        let Some((folder, roots)) = streaming(world) else {
            return ids;
        };
        let cached = (scenes.cached.as_slice(), made_for(cx, world));
        ids.extend(cells_ids(world, folder, cached));
        let under = under(world, &roots).into_iter();
        ids.extend(under.map(|entity| world.id(entity).expect("alive")));
        ids
    }

    /// The text of cell `cell`'s file in `folder` as last applied.
    ///
    /// It's the file's text in `cached`. For a cell without one, it's what the game makes of the
    /// cell (`made`), if the game makes it.
    fn applied<'a>(
        folder: &str,
        cell: Cell,
        cached: &'a [SceneFile],
        made: Option<&MadeCells>,
    ) -> Option<Cow<'a, str>> {
        let author = format!("{folder}/{cell}.ron");
        match cached.iter().find(|file| file.author == author) {
            Some(file) => Some(Cow::Borrowed(&*file.text)),
            None => (made.filter(|made| made.makes(cell))).map(|made| (made.text)(cell).into()),
        }
    }

    fn made_for<'a>(cx: &'a Context, world: &World) -> Option<&'a MadeCells> {
        let (_, cells, _) = world.world_cells()?;
        cx.scene.cells.made(&cells.folder)
    }

    /// What a save writes to the edited world's cells' files, where cells stream ([`streaming`]);
    /// else nothing.
    ///
    /// It covers each cell in, or with a streamed root in it, whose file would change
    /// ([`World::cell_written`](crate::cells::WorldCellsInternal::cell_written)). For each it gives
    /// the cell and its file under asset root `root`, or why the save is refused that cell. The
    /// last-applied file is [`applied`]'s. So a cell the game made gets a file once it changes, and
    /// the file stands for the game's making of it from then on.
    ///
    /// It refuses each cell with `scene.bad_path`, naming the file, while the cells' folder is
    /// outside the project's scenes folders, `folders`, like the open scene's file. The folder is
    /// world state, which a host's or a server's world names, or a lockstep peer's edit or a mod
    /// sets. A folder that isn't there passes, because a save makes no folder. It refuses a cell
    /// with `scene.changed`, naming the file, when the cell's file holds another text than the
    /// last applied, like the open scene's file. It refuses a cell with `scene.cell_out`, naming
    /// the file, when the file is there but hasn't come in. That is a cell refused, or not yet in,
    /// that a root was moved into, and a save would lose its entities.
    ///
    /// Fails with:
    ///
    /// - `scene.bad_path` for a cells' folder that isn't a path inside the asset root, as
    ///   [`list_cells`](crate::cells::list_cells) refuses, because a save writes nothing outside
    ///   the root;
    /// - `scene.no_root` in a run without an asset root;
    /// - when `cell_written` fails.
    fn cell_saves(
        world: &World,
        (cached, made): (&[SceneFile], Option<&MadeCells>),
        root: Option<&Path>,
        folders: &[PathBuf],
    ) -> Result<Vec<(Cell, Result<SceneFile>)>> {
        let Some((folder, roots)) = streaming(world) else {
            return Ok(Vec::new());
        };
        if !super::scene_name(folder) {
            let message = format!(
                "the world's cells' folder `{folder}` isn't a folder's path from the asset root, \
                 `/` between its parts, none of them empty, `.` or `..`, nor holding `\\`, `:` or \
                 a control character, so its cells' files would be written outside the root"
            );
            return Err(Error::new(codes::SCENE_BAD_PATH, message));
        }
        let Some(root) = root else {
            let message = "there's no asset root to save the world's cells' files under";
            return Err(Error::new(codes::SCENE_NO_ROOT, message));
        };
        // Only the cells a save would write are refused, so a world unchanged stays saved.
        let found = fs::canonicalize(package::under(root, folder)).ok();
        let outside = found.is_some_and(|found| !in_folders(folders, &found));
        let empty = CellState::default();
        let state = world.resource::<CellState>().unwrap_or(&empty);
        let rooted = roots.iter().map(|&(cell, ..)| cell);
        let mut cells: Vec<Cell> = state.cells_in.iter().copied().chain(rooted).collect();
        cells.sort_unstable();
        cells.dedup();
        let mut saves = Vec::new();
        for cell in cells {
            let author = format!("{folder}/{cell}.ron");
            let path = package::under(root, &author);
            let ours: Vec<Entity> = (roots.iter())
                .filter(|&&(at, ..)| at == cell)
                .map(|&(.., root)| root)
                .collect();
            let came = state.files.contains_key(&cell);
            let file = came.then(|| applied(folder, cell, cached, made)).flatten();
            let Some(text) = world.cell_written(file.as_deref(), &ours)? else {
                continue;
            };
            // What the game made of a cell has no file to compare.
            let file = file.filter(|_| cached.iter().any(|file| file.author == author));
            let refused = match file.as_deref() {
                _ if outside => Some(outside_folders(Some(root), folders, &path)),
                Some(file) => unchanged(&path, file).err(),
                None if fs::metadata(&path).is_ok() => {
                    let message = format!(
                        "{} is the file of cell {cell}, which a streamed root is in, but it hasn't \
                         come in, as when it was refused, or a root was just moved into it; \
                         saving would lose what it holds: save again once it's in",
                        path.display()
                    );
                    Some(Error::new(codes::SCENE_CELL_OUT, message))
                }
                None if !came && made.is_some_and(|made| made.makes(cell)) => {
                    let message = format!(
                        "the game makes cell {cell}, which a streamed root is in, but it hasn't \
                         come in, as when it was refused, or a root was just moved into it; \
                         saving would lose what the game makes of it: save again once it's in"
                    );
                    Some(Error::new(codes::SCENE_CELL_OUT, message))
                }
                None => None,
            };
            let save = match refused {
                Some(refused) => Err(refused),
                None => Ok(SceneFile::new(path, author, text)),
            };
            saves.push((cell, save));
        }
        Ok(saves)
    }

    /// A missing file can be recreated. Even a change that broke UTF-8 must survive a save.
    fn unchanged(path: &Path, applied: &str) -> Result<()> {
        match crate::dirs::read_file(path, applied.len() as u64 + 1) {
            Ok(bytes) if bytes == applied.as_bytes() => Ok(()),
            Ok(_) => {
                let message = format!(
                    "{} differs from what the game last applied. Saving would lose the change.",
                    path.display()
                );
                Err(Error::new(codes::SCENE_CHANGED, message))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                let message = format!("can't check {} before saving", path.display());
                Err(Error::new(gg_world::codes::SCENE_FILE, message).with_source(error))
            }
        }
    }

    /// Checks that `text`, which a save of `world` would write to `path`, loads.
    ///
    /// It wouldn't where code gave a prefab's entities another place or link, which a scene can't
    /// say. Fails like [`World::scene_loads`], so that the file keeps what loads.
    fn loads(world: &World, path: &Path, text: &str) -> Result<()> {
        world.scene_loads(text).map_err(|error| {
            let message = format!(
                "{} isn't saved, because it wouldn't load again: {error}. Undo what the message \
                 names, or unlink the instance",
                path.display()
            );
            error.with_message(message)
        })
    }

    /// Saves every scene with unsaved edits (the tool API's `scene save`): the open scene and those
    /// kept as a copy played them ([`KeptScene`]).
    ///
    /// The open scene is saved ([`save_open`]) where it has unsaved edits, where `to` asks for it,
    /// and where no kept scene has any. So a save of another scene's edits alone doesn't rewrite
    /// its file.
    ///
    /// Each kept scene goes to its own file. Its entities that stream go there too, because it
    /// holds none of its cells. A `sent` save only writes it, as `save_open` says.
    ///
    /// Fails, changing nothing:
    ///
    /// - when `save_open` fails;
    /// - with `scene.watched` for a `to` that is a kept scene's file with unsaved edits;
    /// - with `scene.bad_path`, `scene.changed` or `scene.file` for a kept scene's file, as
    ///   `save_open` refuses the open scene's;
    /// - when [`World::save_entities`] fails for a kept scene.
    /// - as `loads` does, for a kept scene.
    ///
    /// A kept scene's file that can't be written fails after the scenes before it are saved. The
    /// others keep their unsaved edits.
    pub(crate) fn save(cx: &mut Context, to: Option<SaveTo>, sent: bool) -> Result<()> {
        let mut over = None;
        if let Some((path, _)) = to.as_ref().map(|to| &to.file)
            && let Some(at) = (cx.dev.kept.iter()).position(|k| same_file(path, &k.file().path))
        {
            if cx.dev.kept[at].unsaved() {
                let message = format!(
                    "{} has unsaved edits of its own, made as the game played it, which the open \
                     scene saved there would lose: a save without a path writes them",
                    path.display()
                );
                return Err(Error::new(codes::SCENE_WATCHED, message));
            }
            over = Some(at);
        }
        let mut saves = Vec::new();
        for (at, kept) in cx.dev.kept.iter_mut().enumerate() {
            if !kept.unsaved() {
                continue;
            }
            let file = kept.file();
            let folders = &cx.dev.folders;
            if !in_folders(folders, &super::canonical(&file.path)) {
                let root = cx.project.root.as_deref();
                return Err(outside_folders(root, folders, &file.path));
            }
            crate::ecs::check_scene_save(&file.path)?;
            unchanged(&file.path, &file.text)?;
            let owned = owned(&kept.world, std::slice::from_ref(kept.file()), &kept.open);
            let saved = kept.world.save_entities_noting(&owned)?;
            loads(&kept.world, &file.path, &saved.0)?;
            saves.push((at, saved));
        }
        if to.is_some() || saves.is_empty() || unsaved(cx, cx.dev.sim.tick) {
            save_open(cx, to, sent)?;
        }
        for (at, (text, gone)) in saves {
            let kept = &mut cx.dev.kept[at];
            let file = kept.file();
            let mut saved = SceneFile::new(file.path.clone(), file.author.clone(), text);
            crate::ecs::write_scenes(&saved.path, &saved.text, std::iter::empty())?;
            saved.written();
            for gone in gone {
                let (component, saved_as) = (&*gone.component, gone.saved_as());
                warn_gone(&saved.path, gone.entity, component, gone.to, saved_as);
            }
            let entities = World::scene_ids(&saved.text).map_or(0, |ids| ids.len());
            info!(
                code = codes::SCENE_SAVED.as_str(),
                path = %saved.path.display(),
                entities,
                cells = 0,
                "Saved a scene edited as the game played to its file"
            );
            if sent {
                send(cx, saved);
                continue;
            }
            let files = std::slice::from_ref(file);
            let made = unwritten(claimed(files, &kept.open), &saved.text, |_| false);
            kept.saved(saved.clone(), made);
            // The copy may play it, and scene changes read its text.
            if let Some(file) =
                (cx.scene.scenes.files.iter_mut()).find(|file| file.author == saved.author)
            {
                file.clone_from(&saved);
            }
            if let Some(edited) = &mut cx.dev.edited {
                super::cache(&mut edited.cached, saved.clone());
            }
            cx.scene.scenes.cache(saved);
            cx.scene.scenes.changed();
        }
        if let Some(over) = over {
            cx.dev.kept.remove(over);
        }
        Ok(())
    }

    /// Notes that a lockstep host's save wrote `file`, for the next look to send as its own.
    fn send(cx: &mut Context, file: SceneFile) {
        let sent = &mut cx.scene.scenes.dev.sent;
        sent.retain(|(author, _)| *author != file.author);
        sent.push((file.author, file.text));
    }

    /// Saves the edited world's open scene.
    ///
    /// It saves to `to`, a path and author from [`resolve`], or else to the scene's own file. `to`
    /// replaces the scene's file, which is then unwatched. It writes exactly the entities the
    /// scene owns ([`owned`]), whole or not at all. It keeps the text as its file's last applied
    /// and read, so the watch's next look applies nothing. Gone entities stay owned, for an undo.
    ///
    /// Where cells stream, streamed roots and what's under them go to their cells' files. Entities
    /// from cells in that no longer stream go to the scene's own file ([`held`]). Each cell file
    /// that would change is written ([`cell_saves`]) and kept like the open scene's, and the cell
    /// is noted as come in.
    ///
    /// While a copy plays, it saves the world held aside, and the copy's scene files follow.
    /// Neither world applies the save. It changes no world except the cells' files' digests,
    /// records nothing, and logs `scene.saved` with how many cell files it wrote.
    ///
    /// Fails, changing nothing:
    ///
    /// - with `scene.untitled` for a save without `to` of an untitled scene;
    /// - with `scene.watched` for a path another scene file the game loaded has;
    /// - with `scene.exists` for a path any other file has, unless `to` says to replace it;
    /// - with `scene.bad_path` for a file outside the project's scenes folders, as the open scene's
    ///   own file may be, such as one that came with another run's world;
    /// - with `scene.changed`, naming the file, for a save to the open scene's file while the file
    ///   holds another text than the one last applied. That happens after an edit the watch
    ///   hasn't applied yet, or refused, and the refusal keeps the edit from being lost;
    /// - with `scene.file` if the existing file can't be read;
    /// - when `cell_saves` fails;
    /// - when [`World::save_entities`] fails;
    /// - as `loads` does.
    ///
    /// A failed publication restores the files together ([`crate::ecs::write_scenes`]).
    ///
    /// A lockstep host's save is `sent`. It writes only the files, keeping nothing yet. So its next
    /// look sends each file to both peers, and both keep its text as last applied at the same tick
    /// ([`Holds`](super::Holds)). If the host kept the save now, its texts last applied would part
    /// from its joiner's, and the next save of the file would apply differently on each. Such a save
    /// goes only to the open scene's own file, because another file isn't watched. It is refused
    /// with `scene.watched` otherwise.
    fn save_open(cx: &mut Context, to: Option<SaveTo>, sent: bool) -> Result<()> {
        let _zone = gg_core::zone!();
        let cached = cached_as_edited(cx);
        let (world, files, open) = as_edited(cx);
        let file = file_of(files, open);
        let replace = to.as_ref().is_some_and(|to| to.replace);
        let (path, author, own) = match (to.map(|to| to.file), file) {
            (None, None) => {
                let message = "the open scene is untitled, as after `scene new`: save it to a path";
                return Err(Error::new(codes::SCENE_UNTITLED, message));
            }
            (None, Some(file)) => (file.path.clone(), file.author.clone(), true),
            (Some((path, _)), Some(file)) if same_file(&path, &file.path) => {
                (file.path.clone(), file.author.clone(), true)
            }
            (Some((path, author)), _) => {
                if let Some(other) = files.iter().find(|other| same_file(&path, &other.path)) {
                    return Err(watched(other));
                }
                if sent {
                    let message = format!(
                        "a lockstep host saves the open scene to its own file alone, which it \
                         watches and sends both peers, not to {}",
                        path.display()
                    );
                    return Err(Error::new(codes::SCENE_WATCHED, message));
                }
                (path, author, false)
            }
        };
        // `resolve` gave `to` in them already. The open scene's own file may have come with
        // another run's world, or be a file of the game's outside them.
        let folders = &cx.dev.folders;
        if !in_folders(folders, &super::canonical(&path)) {
            return Err(outside_folders(cx.project.root.as_deref(), folders, &path));
        }
        crate::ecs::check_scene_save(&path)?;
        if let Some(file) = file.filter(|_| own) {
            unchanged(&path, &file.text)?;
        } else if !replace && fs::symlink_metadata(&path).is_ok() {
            let message = format!(
                "{} is there already, and isn't the open scene's file: saving the open scene \
                 there would lose what it holds. Save to another path, or say to replace it \
                 (`replace`, or `gg scene save`'s `--replace`)",
                path.display()
            );
            return Err(Error::new(codes::SCENE_EXISTS, message));
        }
        let made = made_for(cx, world);
        let (mut owned, under) = held(world, files, (cached, made), open);
        owned.retain(|entity| !under.contains(entity));
        let cells =
            cell_saves(world, (cached, made), cx.project.root.as_deref(), folders)?.into_iter();
        let cells = cells.map(|(cell, save)| save.map(|file| (cell, file)));
        let mut cells: Vec<(Cell, SceneFile)> = cells.collect::<Result<_>>()?;
        let (text, gone) = world.save_entities_noting(&owned)?;
        loads(world, &path, &text)?;
        let changes = cells
            .iter()
            .map(|(_, file)| (file.path.as_path(), &*file.text));
        crate::ecs::write_scenes(&path, &text, changes)?;
        cells.iter_mut().for_each(|(_, file)| file.written());
        for gone in gone {
            warn_gone(
                &path,
                gone.entity,
                &gone.component,
                gone.to,
                gone.saved_as(),
            );
        }
        if sent {
            info!(
                code = codes::SCENE_SAVED.as_str(),
                path = %path.display(),
                entities = owned.len(),
                cells = cells.len(),
                "Saved the open scene to its file, whose text goes to both peers"
            );
            send(cx, SceneFile::new(path, author, text));
            for (_, file) in cells {
                send(cx, file);
            }
            return Ok(());
        }
        let made = unwritten(claimed(files, open), &text, |id| {
            world
                .entity(id)
                .is_some_and(|entity| under.contains(&entity))
        });
        let (entities, old) = (owned.len(), open.author.clone());
        let (saved, old) = (SceneFile::new(path, author, text), old.as_deref());
        let scenes = &mut cx.scene.scenes;
        // Its text and its cells' files' texts are kept as read, for scene changes to come. The
        // watch applies nothing of them.
        let written = || std::iter::once(&saved).chain(cells.iter().map(|(_, file)| file));
        match &mut cx.dev.edited {
            Some(edited) => {
                follow(&mut edited.scenes, &mut edited.open, old, &saved);
                edited.open.made = made;
                edited.open.edited = false;
                // A copy that plays another scene holds nothing of this one.
                if scenes.open.author.as_deref() == old {
                    follow(&mut scenes.files, &mut scenes.open, old, &saved);
                }
                for file in written() {
                    super::cache(&mut edited.cached, file.clone());
                }
            }
            None => {
                follow(&mut scenes.files, &mut scenes.open, old, &saved);
                scenes.open.made = made;
                scenes.open.edited = false;
            }
        }
        for file in written() {
            scenes.cache(file.clone());
        }
        scenes.changed();
        if !own {
            cx.dev.advance_edit(false);
            cx.forget_closed_reload();
        }
        cx.note_filed(
            cells
                .iter()
                .map(|(cell, file)| (*cell, text_digest(&file.text))),
        );
        if !cells.is_empty()
            && let Some((_, world_cells, _)) = as_edited(cx).0.world_cells()
        {
            let folder = world_cells.folder.clone();
            cx.scene
                .cells
                .insert_listed(&folder, cells.iter().map(|&(cell, _)| cell));
        }
        info!(
            code = codes::SCENE_SAVED.as_str(),
            path = %saved.path.display(),
            entities,
            cells = cells.len(),
            "Saved the open scene to its file"
        );
        Ok(())
    }

    /// Warns that a save to `path` left out a reference, to `to`, an entity gone.
    fn warn_gone(path: &Path, entity: EntityId, component: &str, to: Entity, saved_as: &str) {
        warn!(
            code = gg_world::codes::SCENE_GONE_REFERENCE.as_str(),
            path = %path.display(),
            %entity,
            component,
            "{}: entity {entity}'s `{component}` refers to entity {to}, which was despawned, so \
             the file {saved_as}",
            path.display()
        );
    }

    /// Has `files` and `open` hold `saved`, the open scene's file as just saved.
    ///
    /// `saved` replaces the file whose author is `old`, or goes after the others if there's none.
    fn follow(files: &mut Vec<SceneFile>, open: &mut Open, old: Option<&str>, saved: &SceneFile) {
        match files
            .iter()
            .position(|file| Some(file.author.as_str()) == old)
        {
            Some(at) => files[at].clone_from(saved),
            None => files.push(saved.clone()),
        }
        open.author = Some(saved.author.clone());
    }

    /// The error for `other`: a scene file the game loaded that isn't the open scene's, and has
    /// the path asked for.
    fn watched(other: &SceneFile) -> Error {
        let message = format!(
            "{} is another scene file the game loaded, {}, which a save or an open in place of \
             the open scene would part from what the game made of it",
            other.path.display(),
            other.author
        );
        Error::new(codes::SCENE_WATCHED, message)
    }

    /// Refuses `scene new` and `scene open` while the open scene has unsaved edits, unless
    /// `discard`. Both leave the kept scenes ([`KeptScene`]) and their unsaved edits.
    ///
    /// [`unsaved`] finds the edits, at `ticks` unless a copy plays.
    ///
    /// Fails with `scene.unsaved`.
    pub(crate) fn check_unsaved(cx: &mut Context, ticks: u64, discard: bool) -> Result<()> {
        if discard || !unsaved(cx, ticks) {
            return Ok(());
        }
        let message = "the open scene has unsaved edits, which this would lose: save it first, or \
                       discard them";
        Err(Error::new(gg_api::codes::SCENE_UNSAVED, message))
    }

    /// Empties the open scene (`scene new`) once a copy that played has stopped.
    ///
    /// - Deletes the entities the scene and its cells hold ([`held`]), except the game's own
    ///   ([`emptying`]).
    /// - Empties the cells ([`Context::empty_cells`]).
    /// - Starts every author's edits afresh ([`Stack::rewrite`]), because none would undo the
    ///   emptying.
    /// - Leaves the scene untitled, its file unwatched and unchanged on disk.
    ///
    /// Logs `scene.new`.
    ///
    /// Fails, changing nothing, when the deletes fail.
    pub(crate) fn new(cx: &mut Context, stack: &mut Stack) -> Result<()> {
        let _zone = gg_core::zone!();
        let (scenes, world) = (&cx.scene.scenes, cx.world());
        let cached = (scenes.cached.as_slice(), made_for(cx, world));
        let (emptying, entities) = emptying(world, &scenes.files, cached, &scenes.open);
        stack.rewrite(cx, |world, log| log.apply_all(world, emptying))?;
        cx.empty_cells();
        let closed = close(cx);
        info!(
            code = codes::SCENE_NEW.as_str(),
            path = closed.as_ref().map(|path| path.display().to_string()),
            entities,
            "Emptied the open scene, which is untitled now"
        );
        Ok(())
    }

    /// A scene file to open, as [`check_open`] read it, and when the check started.
    pub(crate) struct Opening {
        path: PathBuf,
        author: String,
        text: String,
        /// The kept scene's file, open scene and undo history, where `text` is one's as edited.
        kept: Option<(SceneFile, Open, Option<SavedWorld>)>,
        started: Instant,
    }

    /// Checks that `file` can open in place of the open scene (`scene open`), and reads it,
    /// before anything changes.
    ///
    /// `file` is a path and author from [`resolve`]. The edited world is at `ticks` unless a copy
    /// plays. A kept scene ([`KeptScene`]) opens as edited, whether `discard` or not, because
    /// `discard` is for the open scene's edits.
    ///
    /// Fails:
    ///
    /// - with `scene.unsaved` like [`check_unsaved`] does, unless `discard`;
    /// - with `scene.watched` for a file that another scene file the game loaded has, except the
    ///   open one;
    /// - when [`read_scene`](crate::ecs::read_scene) fails;
    /// - when the text's load would fail, the path beginning its message;
    /// - with `ecs.id_taken` for an ID the file gives that an entity already has, where neither
    ///   the open scene nor its world's cells hold that entity ([`held`]). A model's node goes
    ///   with its root.
    pub(crate) fn check_open(
        cx: &mut Context,
        file: (PathBuf, String),
        ticks: u64,
        discard: bool,
    ) -> Result<Opening> {
        let _zone = gg_core::zone!();
        let started = Instant::now();
        let (path, author) = file;
        check_unsaved(cx, ticks, discard)?;
        let (_, files, open) = as_edited(cx);
        let mut others = files
            .iter()
            .filter(|other| open.author.as_ref() != Some(&other.author));
        if let Some(other) = others.find(|other| same_file(&path, &other.path)) {
            return Err(watched(other));
        }
        let kept = cx.dev.kept.iter().find(|kept| kept.name() == author);
        let (text, kept) = match kept {
            Some(kept) => {
                let kept_as = (
                    kept.file().clone(),
                    kept.open.clone(),
                    kept.history(MOST_BYTES),
                );
                (kept.text()?, Some(kept_as))
            }
            None => (crate::ecs::read_scene(&path)?, None),
        };
        // Load what it names first, as a scene's load does.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a text that doesn't load is refused below"
        )]
        let _ = cx.load_scene_assets(&text);
        let cached = cached_as_edited(cx);
        let (world, files, open) = as_edited(cx);
        world.scene_loads(&text).map_err(|error| {
            let message = format!("{}:{error}", path.display());
            error.with_message(message)
        })?;
        let cached = (cached, made_for(cx, world));
        let owned: HashSet<Entity> = held(world, files, cached, open).0.into_iter().collect();
        let theirs =
            |id: &EntityId| (world.entity(*id)).is_some_and(|e| !owned.contains(&world.owner(e)));
        if let Some(id) = World::scene_ids(&text)?.into_iter().find(theirs) {
            let message = format!(
                "{}: entity {id} is in the world already, and the open scene doesn't own it, so \
                 the game's own entity would give way to the file's",
                path.display()
            );
            return Err(Error::new(gg_world::codes::ECS_ID_TAKEN, message));
        }
        Ok(Opening {
            path,
            author,
            text,
            kept,
            started,
        })
    }

    /// Opens `opening` in place of the open scene (`scene open`) once a copy that played has
    /// stopped.
    ///
    /// One change of no author's, all or none, deletes what [`new`] deletes. The same change makes
    /// the file's entities ([`World::scene_edit`]) once the deleted ones are gone. Like `new`, it
    /// empties the cells and starts every author's edits afresh ([`Stack::rewrite`]). The file
    /// becomes the open scene's, watched from the next look, and the old file is unwatched. The
    /// open scene's own file opens again as on disk, reverting the scene. A kept scene opens as
    /// edited, unsaved, with its authors' history, and is kept no more. Cells come in from their
    /// files as [`Context::stream_stopped`] does. Logs `scene.opened`, with the time since the
    /// check, asset loads included.
    ///
    /// Fails, changing nothing, when the change fails.
    pub(crate) fn open(cx: &mut Context, stack: &mut Stack, opening: Opening) -> Result<()> {
        let _zone = gg_core::zone!();
        let Opening {
            path,
            author,
            text,
            kept,
            started,
        } = opening;
        let (scenes, world) = (&cx.scene.scenes, cx.world());
        let cached = (scenes.cached.as_slice(), made_for(cx, world));
        let (emptying, _) = emptying(world, &scenes.files, cached, &scenes.open);
        stack.rewrite(cx, |world, log| {
            log.apply_all(world, emptying)?;
            // Make the entities first, round by round, then the rest, which may hold them, like a
            // save applies.
            loop {
                match world.scene_edit(None, &text)? {
                    SceneEdit::Creates(creates) => log.append(world, creates)?,
                    SceneEdit::Changes(rest) => return log.append(world, rest),
                }
            }
        })?;
        if let Ok(ids) = World::scene_ids(&text) {
            let opened: Vec<Entity> = ids
                .into_iter()
                .filter_map(|id| cx.world().entity(id))
                .collect();
            cx.pin_roots_assets(&opened);
        }
        cx.empty_cells();
        close(cx);
        let entities = World::scene_ids(&text).map_or(0, |ids| ids.len());
        let file = match kept {
            Some((file, open, history)) => {
                cx.dev.kept.retain(|kept| kept.name() != author);
                let gone = |id: &EntityId| cx.world().entity(*id).is_none();
                let made = open.made.into_iter().filter(|id| !gone(id)).collect();
                cx.scene.scenes.open = Open { made, ..open };
                if let Some(history) = history {
                    cx.take_history(history, &author);
                }
                file
            }
            None => SceneFile::new(path.clone(), author.clone(), text),
        };
        cx.scene.scenes.cache(file.clone());
        cx.scene.scenes.loaded(file);
        cx.scene.scenes.open.author = Some(author);
        cx.scene.scenes.changed();
        info!(
            code = codes::SCENE_OPENED.as_str(),
            path = %path.display(),
            entities,
            ms = perf::millis(started.elapsed()),
            "Opened the scene file in place of the open scene"
        );
        gg_sim::animation::warn_of_miscut(cx.world());
        Ok(())
    }

    /// The operations that delete the entities [`held`] gives, and how many entities those are.
    ///
    /// A child of theirs that isn't held is made a root first, so it stays. The exception is a
    /// model's node or an instance's prefab entity: it goes with its root, with what's under it,
    /// like when its model or prefab changes. Then each held entity is deleted with its
    /// descendants when neither its parent nor the root its parent goes with is held. Those
    /// descendants are held once those children are roots, except models' nodes, prefabs'
    /// entities and what's under them.
    fn emptying(
        world: &World,
        files: &[SceneFile],
        cached: (&[SceneFile], Option<&MadeCells>),
        open: &Open,
    ) -> (Vec<Operation>, usize) {
        let (owned, _) = held(world, files, cached, open);
        let owns: HashSet<Entity> = owned.iter().copied().collect();
        let id = |entity| world.id(entity).expect("alive");
        let mut operations = Vec::new();
        for &entity in &owned {
            // Nothing leaves a node or an instance's entity. An undo would put it back under the
            // node, which operations refuse. And an instance loses none of its prefab's entities.
            let theirs = |child: &Entity| !owns.contains(child) && world.owner(*child) == *child;
            let children = world.children(entity).expect("alive");
            for child in children.filter(theirs) {
                let entity = id(child);
                operations.push(Operation::Reparent {
                    entity,
                    parent: None,
                });
            }
        }
        for &entity in &owned {
            if world.owner(entity) != entity {
                continue;
            }
            let parent = world.parent(entity).expect("alive");
            let parent = parent.map(|parent| world.owner(parent));
            if parent.is_none_or(|parent| !owns.contains(&parent)) {
                let entity = id(entity);
                operations.push(Operation::Delete { entity });
            }
        }
        (operations, owned.len())
    }

    /// Unwatches the open scene's file and leaves the scene untitled, owning nothing. Returns the
    /// file's path.
    fn close(cx: &mut Context) -> Option<PathBuf> {
        let author = mem::take(&mut cx.scene.scenes.open).author?;
        cx.scene.scenes.dev.watch_gen += 1;
        let files = &mut cx.scene.scenes.files;
        let at = files.iter().position(|file| file.author == author)?;
        Some(files.remove(at).path)
    }

    /// Whether the edited world's open scene differs from its file, as the tool API's status says.
    ///
    /// The world is at `ticks` unless a copy plays.
    ///
    /// - In a game that isn't a project's: never.
    /// - Untitled: while the scene owns an entity.
    /// - With a file whose text as last applied no longer loads: always.
    /// - Otherwise: while what [`save`] would write differs from that text in canonical form
    ///   ([`World::scene_canonical`]), so a hand-written file isn't unsaved as loaded. Also while
    ///   the save would be refused, and while a save would write or be refused a cell's file
    ///   ([`cell_saves`]).
    ///
    /// The answer is kept until the world at its ticks or its open scene changes
    /// ([`SceneFiles::changed`]), because clients ask often and a large scene saves slowly.
    ///
    /// [`SceneFiles::changed`]: super::SceneFiles::changed
    pub(crate) fn unsaved(cx: &mut Context, ticks: u64) -> bool {
        if cx.project.start.is_none() {
            return false;
        }
        let ticks = cx.dev.edited.as_ref().map_or(ticks, |edited| edited.ticks);
        if let Some((at, unsaved)) = cx.scene.scenes.dev.unsaved
            && at == ticks
        {
            return unsaved;
        }
        let _zone = gg_core::zone!();
        let mut cells_tracker = mem::take(&mut cx.scene.scenes.dev.cells_tracker);
        let mut open_tracker = mem::take(&mut cx.scene.scenes.dev.open_tracker);
        let cached = cached_as_edited(cx);
        let (world, files, open) = as_edited(cx);
        let made = made_for(cx, world);
        let root = cx.project.root.as_deref();
        let now_tick = world.take_change_tick();
        let mut cells = Vec::new();
        let (cells_unsaved, streaming_filter) =
            cells_tracker.check(world, (cached, made), root, now_tick, &mut cells);
        let unsaved = cells_unsaved
            || open_tracker.check(
                world,
                file_of(files, open),
                open,
                streaming_filter.as_ref(),
                now_tick,
            );
        cx.scene.scenes.dev.cells_tracker = cells_tracker;
        cx.scene.scenes.dev.open_tracker = open_tracker;
        cx.scene.scenes.dev.unsaved = Some((ticks, unsaved));
        cx.scene.scenes.dev.unsaved_cells = cells;
        unsaved
    }

    /// The kept scenes with unsaved edits, by path from the asset root ([`KeptScene`]).
    pub(crate) fn kept_unsaved(cx: &mut Context) -> Vec<String> {
        let kept = cx.dev.kept.iter_mut();
        let unsaved = kept.filter_map(|kept| kept.unsaved().then(|| kept.name().to_owned()));
        unsaved.collect()
    }

    /// Whether a scene holds what its file lacks and only a save keeps, the open scene or a kept
    /// one: its authors' edits, what a generator gone made ([`Open::edited`]), or a scene whose
    /// file or a cell's [`no_longer_load`]s.
    ///
    /// Ticks and the layers' attach leave a scene [`unsaved`] too, but make no edits.
    pub(crate) fn unsaved_edits(cx: &mut Context, ticks: u64) -> bool {
        let edited = authored(cx) && unsaved(cx, ticks);
        edited || no_longer_load(cx) != [false; 2] || !kept_unsaved(cx).is_empty()
    }

    /// Whether the edited world's open scene's file, as last applied, no longer loads, and whether
    /// that of any of its cells in doesn't. So the next run can't load it.
    ///
    /// It's so once a prefab's file drops an entity that the scene has something under, or names.
    /// It's so in a build without a component that the scene has, and once an asset that it names by
    /// path is renamed.
    ///
    /// The files are read only once something may have done that ([`SceneFiles::changed_under`]),
    /// because each snapshot asks between frames, and a large scene takes long to read.
    ///
    /// [`SceneFiles::changed_under`]: super::SceneFiles::changed_under
    fn no_longer_load(cx: &mut Context) -> [bool; 2] {
        if cx.project.start.is_some() && mem::take(&mut cx.scene.scenes.dev.reread) {
            let _zone = gg_core::zone!();
            let (world, files, open) = as_edited(cx);
            let fails = |text: &str| world.scene_loads(text).is_err();
            let scene = file_of(files, open).is_some_and(|file| fails(&file.text));
            let cached = (cached_as_edited(cx), made_for(cx, world));
            let cell = streaming(world).is_some_and(|(folder, _)| {
                cells_texts(world, folder, cached).any(|text| fails(&text))
            });
            cx.scene.scenes.dev.dont_load = [scene, cell];
        }
        cx.scene.scenes.dev.dont_load
    }

    /// Whether authors edited the open scene, in the world as edited, saved since or not.
    ///
    /// A save of its file clears the scene's mark, and leaves the edits that the file lacks, undone
    /// ones too. The authors' logs have those.
    fn authored(cx: &Context) -> bool {
        let authors = match &cx.dev.edited {
            Some(edited) => &edited.authors,
            None => &cx.scene.authors,
        };
        let (world, _, open) = as_edited(cx);
        let mut logs = authors.logs(world);
        open.edited
            || logs.any(|(name, log)| {
                open.author.as_deref() != Some(name)
                    && (log.undoable().is_some() || log.redoable().is_some())
            })
    }

    /// Scene `scene`'s text as its authors edited it, while a copy plays, if they did since it was
    /// saved.
    ///
    /// `None` otherwise, and for a scene that can't be saved, having warned. Its cells' edits stay
    /// out, because cells come in from their files' texts.
    pub(crate) fn text_as_edited(cx: &mut Context, scene: &str) -> Option<String> {
        let edited = cx.dev.edited.as_ref()?;
        let text = if edited.open.author.as_deref() == Some(scene) {
            // What the layers' attach changed isn't an edit, and goes as it does in a shipped game.
            // A scene whose own file no longer loads plays as the world as edited holds it.
            if !authored(cx) && !no_longer_load(cx)[0] {
                return None;
            }
            let (world, files, open) = as_edited(cx);
            let made = made_for(cx, world);
            let (mut owned, under) = held(world, files, (cached_as_edited(cx), made), open);
            owned.retain(|entity| !under.contains(entity));
            world.save_entities(&owned)
        } else {
            let kept = cx.dev.kept.iter_mut().find(|kept| kept.name() == scene)?;
            if !kept.unsaved() {
                return None;
            }
            kept.text()
        };
        match text {
            Ok(text) => Some(text),
            Err(error) => {
                gg_core::log_warn!(
                    error,
                    scene,
                    "{scene} plays as its file has it, without its unsaved edits, which don't \
                     save: {error:#}"
                );
                None
            }
        }
    }

    /// The cells whose files a save would write, or is refused, in order, as [`unsaved`] finds
    /// them.
    ///
    /// None where the save fails for all cells (a root it can't save). Then `unsaved` is true.
    pub(crate) fn unsaved_cells(cx: &mut Context, ticks: u64) -> &[Cell] {
        unsaved(cx, ticks);
        &cx.scene.scenes.dev.unsaved_cells
    }

    pub(super) struct StreamingFilter {
        under: HashSet<Entity>,
        unstreamed_cell_ids: Vec<EntityId>,
    }

    fn opt_arc_eq(a: &Option<Arc<str>>, b: &Option<Arc<str>>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || **a == **b,
            _ => false,
        }
    }

    impl super::CellsTracker {
        pub(super) fn evict_baseline(&mut self, cell: Cell) {
            self.baselines.remove(&cell);
            self.evaluated.remove(&cell);
            self.made_texts.retain(|&(_, c), _| c != cell);
        }

        pub(super) fn cell_is_clean(
            &mut self,
            world: &World,
            folder: &str,
            cell: Cell,
            file: Option<&str>,
            roots: &[Entity],
        ) -> bool {
            if roots.is_empty() && file.is_none() {
                return true;
            }
            let types_rev = world.types_revision();
            let assets_rev = world.assets().revision();
            if self.types_rev != types_rev || self.assets_rev != assets_rev {
                for base in self.baselines.values_mut() {
                    base.canonical = None;
                    base.canonical_computed = false;
                }
                self.types_rev = types_rev;
                self.assets_rev = assets_rev;
            }
            if self.folder != folder {
                self.baselines.clear();
                self.folder.clear();
                self.folder.push_str(folder);
            }
            let Ok((now, _)) = world.save_cell_roots(roots, None) else {
                return false;
            };
            let Some(file) = file else {
                return false;
            };
            let canonical = self.canonical_for_str(world, cell, file);
            canonical.as_deref() == Some(now.as_str())
        }

        fn canonical_for_str(&mut self, world: &World, cell: Cell, file: &str) -> Option<Arc<str>> {
            let needs_insert = self
                .baselines
                .get(&cell)
                .is_none_or(|base| *base.source != *file);
            if needs_insert {
                let source: Arc<str> = file.into();
                let mut file_ids = World::scene_ids(&source).unwrap_or_default();
                file_ids.sort_unstable();
                file_ids.dedup();
                self.baselines.insert(
                    cell,
                    super::CellBaseline {
                        source,
                        file_ids,
                        canonical: None,
                        canonical_computed: false,
                    },
                );
            }
            let base = self.baselines.get_mut(&cell).expect("inserted");
            if !base.canonical_computed {
                base.canonical = world
                    .cell_canonical(&base.source)
                    .ok()
                    .map(Arc::<str>::from);
                base.canonical_computed = true;
            }
            base.canonical.clone()
        }

        fn baseline_of(&mut self, cell: Cell, source: &Arc<str>) -> &mut super::CellBaseline {
            let needs_insert = self
                .baselines
                .get(&cell)
                .is_none_or(|base| !Arc::ptr_eq(&base.source, source) && *base.source != **source);
            if needs_insert {
                let mut file_ids = World::scene_ids(source).unwrap_or_default();
                file_ids.sort_unstable();
                file_ids.dedup();
                self.baselines.insert(
                    cell,
                    super::CellBaseline {
                        source: Arc::clone(source),
                        file_ids,
                        canonical: None,
                        canonical_computed: false,
                    },
                );
            }
            self.baselines.get_mut(&cell).expect("inserted")
        }

        fn applied_arc(
            &mut self,
            folder: &str,
            cell: Cell,
            cached: &[SceneFile],
            made: Option<&MadeCells>,
        ) -> Option<Arc<str>> {
            let author = format!("{folder}/{cell}.ron");
            if let Some(file) = cached.iter().find(|file| file.author == author) {
                return Some(Arc::clone(&file.text));
            }
            let made = made.filter(|made| made.makes(cell))?;
            let key = (folder.to_owned(), cell);
            if let Some(text) = self.made_texts.get(&key) {
                return Some(Arc::clone(text));
            }
            let text: Arc<str> = (made.text)(cell).into();
            self.made_texts.insert(key, Arc::clone(&text));
            Some(text)
        }

        pub(super) fn check(
            &mut self,
            world: &World,
            (cached, made): (&[SceneFile], Option<&MadeCells>),
            root: Option<&Path>,
            now_tick: u64,
            out_cells: &mut Vec<Cell>,
        ) -> (bool, Option<StreamingFilter>) {
            out_cells.clear();
            let Some((folder, roots)) = streaming(world) else {
                self.evaluated.clear();
                return (false, None);
            };
            let serial = world.serial();
            let types_rev = world.types_revision();
            let assets_rev = world.assets().revision();
            let size_bits = world.world_cells().map_or(0, |(_, c, _)| c.size.to_bits());
            let made_ptr = made.map_or(0, |m| Arc::as_ptr(&m.text).addr());
            if self.made_ptr != made_ptr {
                self.made_texts.clear();
                self.made_ptr = made_ptr;
            }
            if self.types_rev != types_rev || self.assets_rev != assets_rev {
                for base in self.baselines.values_mut() {
                    base.canonical = None;
                    base.canonical_computed = false;
                }
            }
            if self.folder != folder {
                self.baselines.clear();
            }
            let world_reset = self.serial != serial
                || self.types_rev != types_rev
                || self.assets_rev != assets_rev
                || self.folder != folder
                || self.size_bits != size_bits;
            if world_reset {
                self.evaluated.clear();
                self.serial = serial;
                self.types_rev = types_rev;
                self.assets_rev = assets_rev;
                self.folder.clear();
                self.folder.push_str(folder);
                self.size_bits = size_bits;
                self.checked_tick = 0;
            }
            let bad_folder = !super::scene_name(folder) || root.is_none();
            let empty = CellState::default();
            let state = world.resource::<CellState>().unwrap_or(&empty);
            let under_set = under(world, &roots);
            let mut unstreamed_cell_ids = Vec::new();
            for &cell in state
                .cells_in
                .iter()
                .filter(|cell| state.files.contains_key(cell))
            {
                if let Some(source) = self.applied_arc(folder, cell, cached, made) {
                    let base = self.baseline_of(cell, &source);
                    for &id in &base.file_ids {
                        if let Some(entity) = world.entity(id)
                            && !under_set.contains(&entity)
                        {
                            unstreamed_cell_ids.push(id);
                        }
                    }
                }
            }
            unstreamed_cell_ids.sort_unstable();
            unstreamed_cell_ids.dedup();
            let filter = Some(StreamingFilter {
                under: under_set,
                unstreamed_cell_ids,
            });
            if bad_folder {
                self.checked_tick = now_tick;
                return (true, filter);
            }

            let any_changed = world_reset || world.any_changed_since(self.checked_tick);
            let any_lived = world_reset || world.lived_since(self.checked_tick);
            if any_changed && !world_reset {
                world.entities_changed_since(self.checked_tick, &mut self.changed_buf);
            } else {
                self.changed_buf.clear();
            }
            let mut touched_roots = HashSet::new();
            for &entity in &self.changed_buf {
                let mut top = entity;
                while let Some(up) = world.parent(top).expect("alive") {
                    top = up;
                }
                touched_roots.insert(top);
            }

            let rooted = roots.iter().map(|&(cell, ..)| cell);
            let mut cells: Vec<Cell> = state.cells_in.iter().copied().chain(rooted).collect();
            cells.sort_unstable();
            cells.dedup();
            self.evaluated
                .retain(|cell, _| cells.binary_search(cell).is_ok());

            let mut any_error = false;
            for &cell in &cells {
                let start = roots.partition_point(|&(at, ..)| at < cell);
                let end = roots.partition_point(|&(at, ..)| at <= cell);
                let ours: Vec<Entity> = roots[start..end].iter().map(|&(.., root)| root).collect();
                let came = state.files.contains_key(&cell);
                let source = came
                    .then(|| self.applied_arc(folder, cell, cached, made))
                    .flatten();

                let reuse = !world_reset
                    && self.evaluated.get(&cell).is_some_and(|eval| {
                        eval.roots == ours
                            && eval.came == came
                            && opt_arc_eq(&eval.source, &source)
                            && !(any_lived
                                && (eval.reads_entities
                                    || eval.members.iter().any(|&m| !world.contains(m))))
                            && (self.changed_buf.is_empty()
                                || (!ours.iter().any(|r| touched_roots.contains(r))
                                    && !self.changed_buf.iter().any(|e| eval.members.contains(e))))
                    });
                let eval_state = if reuse {
                    self.evaluated.get(&cell).expect("checked").state
                } else if ours.is_empty() && source.is_none() {
                    let eval = super::CellEval {
                        roots: ours,
                        members: Vec::new(),
                        came,
                        source,
                        reads_entities: false,
                        state: Ok(false),
                    };
                    self.evaluated.insert(cell, eval);
                    Ok(false)
                } else {
                    let mut members = self
                        .evaluated
                        .remove(&cell)
                        .map_or_else(Vec::new, |eval| eval.members);
                    let eval_state = match world.save_cell_roots(&ours, Some(&mut members)) {
                        Err(_) => (false, Err(())),
                        Ok((now, reads_entities)) => {
                            let dirty = match &source {
                                None => true,
                                Some(src) => {
                                    let base = self.baseline_of(cell, src);
                                    if !base.canonical_computed {
                                        base.canonical = world
                                            .cell_canonical(&base.source)
                                            .ok()
                                            .map(Arc::<str>::from);
                                        base.canonical_computed = true;
                                    }
                                    base.canonical.as_deref() != Some(now.as_str())
                                }
                            };
                            (reads_entities, Ok(dirty))
                        }
                    };
                    let (reads_entities, state) = eval_state;
                    self.evaluated.insert(
                        cell,
                        super::CellEval {
                            roots: ours,
                            members,
                            came,
                            source,
                            reads_entities,
                            state,
                        },
                    );
                    state
                };

                match eval_state {
                    Ok(true) => out_cells.push(cell),
                    Ok(false) => {}
                    Err(()) => any_error = true,
                }
            }
            self.checked_tick = now_tick;
            if any_error {
                out_cells.clear();
                (true, filter)
            } else {
                (!out_cells.is_empty(), filter)
            }
        }
    }

    impl super::OpenTracker {
        /// Whether a kept scene's `world` differs from its `file`: its cells never came in.
        pub(crate) fn kept_unsaved(
            &mut self,
            world: &World,
            file: &SceneFile,
            open: &Open,
        ) -> bool {
            self.check(world, Some(file), open, None, world.take_change_tick())
        }

        pub(super) fn check(
            &mut self,
            world: &World,
            file: Option<&SceneFile>,
            open: &Open,
            streaming_filter: Option<&StreamingFilter>,
            now_tick: u64,
        ) -> bool {
            let Some(file) = file else {
                let is_under = |e: Entity| streaming_filter.is_some_and(|f| f.under.contains(&e));
                let any_made = open
                    .made
                    .iter()
                    .any(|&id| world.entity(id).is_some_and(|e| !is_under(e)));
                let any_cell = streaming_filter.is_some_and(|f| !f.unstreamed_cell_ids.is_empty());
                return any_made || any_cell;
            };

            let types_rev = world.types_revision();
            let assets_rev = world.assets().revision();
            let same_text = self
                .file_text
                .as_ref()
                .is_some_and(|was| Arc::ptr_eq(was, &file.text) || **was == *file.text);
            let baseline_changed =
                !same_text || self.types_rev != types_rev || self.assets_rev != assets_rev;
            if self.types_rev != types_rev {
                self.saved_set.clear_types_cache();
            }
            if baseline_changed {
                self.file_text = Some(Arc::clone(&file.text));
                self.baseline = Some(gg_world::SceneBaseline::build(world, &file.text));
                self.types_rev = types_rev;
                self.assets_rev = assets_rev;
            }
            let baseline = self.baseline.as_ref().expect("built");
            if baseline.saved_ids().is_none() {
                return true;
            }

            let mut extra_owned = open.made.clone();
            let mut excluded_under = Vec::new();
            if let Some(filter) = streaming_filter {
                extra_owned.extend_from_slice(&filter.unstreamed_cell_ids);
                extra_owned.sort_unstable();
                extra_owned.dedup();
                if !filter.under.is_empty() {
                    for &id in baseline.file_ids().iter().chain(&extra_owned) {
                        if let Some(entity) = world.entity(id)
                            && filter.under.contains(&entity)
                        {
                            excluded_under.push(id);
                        }
                    }
                    excluded_under.sort_unstable();
                    excluded_under.dedup();
                }
            }

            let world_reset = baseline_changed
                || self.serial != world.serial()
                || self.extra_owned != extra_owned
                || self.excluded_under != excluded_under;
            let any_changed = world_reset || world.any_changed_since(self.checked_tick);
            let any_lived = world_reset || world.lived_since(self.checked_tick);
            let need_rebuild_set = world_reset
                || (self.structural_error && (any_changed || any_lived))
                || world.any_slot_lived_since(self.saved_set.slot_mask(), self.checked_tick)
                || (self.missing_claimed > 0 && any_lived)
                || (self.saved_set.has_prefabs()
                    && (any_lived
                        || self
                            .saved_set
                            .prefab_roots()
                            .iter()
                            .any(|&r| world.get::<crate::PrefabRoot>(r).is_none())))
                || (any_changed
                    && (world.component_tables_changed::<crate::PrefabRoot>(self.checked_tick)
                        || world.component_tables_changed::<crate::ModelNode>(self.checked_tick)));

            if !need_rebuild_set && !any_changed && !any_lived {
                self.checked_tick = now_tick;
                return self.last_answer;
            }

            if need_rebuild_set {
                let mut claimed_ids =
                    Vec::with_capacity(baseline.file_ids().len() + extra_owned.len());
                claimed_ids.extend_from_slice(baseline.file_ids());
                claimed_ids.extend_from_slice(&extra_owned);
                claimed_ids.sort_unstable();
                claimed_ids.dedup();
                let mut owned = Vec::with_capacity(claimed_ids.len());
                let mut missing_claimed = 0;
                for id in claimed_ids {
                    if excluded_under.binary_search(&id).is_ok() {
                        continue;
                    }
                    match world.entity(id) {
                        Some(entity) => owned.push(entity),
                        None => missing_claimed += 1,
                    }
                }
                match world.prepare_saved_set(&owned, &mut self.saved_set) {
                    Err(_) => {
                        self.structural_error = true;
                        self.serial = world.serial();
                        self.extra_owned = extra_owned;
                        self.excluded_under = excluded_under;
                        self.missing_claimed = missing_claimed;
                        self.clean_tick = 0;
                        self.dirty_witness = None;
                        self.checked_tick = now_tick;
                        self.last_answer = true;
                        return true;
                    }
                    Ok(()) => {
                        let was_error = self.structural_error;
                        self.structural_error = false;
                        if world_reset
                            || was_error
                            || self.saved_ids_snapshot != self.saved_set.saved_ids()
                        {
                            self.saved_ids_snapshot.clear();
                            self.saved_ids_snapshot
                                .extend_from_slice(self.saved_set.saved_ids());
                            self.clean_tick = 0;
                            self.dirty_witness = None;
                        }
                        self.ids_match = baseline.saved_ids() == Some(self.saved_set.saved_ids());
                        self.serial = world.serial();
                        self.extra_owned = extra_owned;
                        self.excluded_under = excluded_under;
                        self.missing_claimed = missing_claimed;
                    }
                }
            }

            if self.structural_error {
                self.checked_tick = now_tick;
                self.last_answer = true;
                return true;
            }

            if !self.ids_match {
                self.checked_tick = now_tick;
                self.last_answer = true;
                return true;
            }

            if let Some((w_id, w_entity, w_tick)) = self.dirty_witness {
                if self.saved_set.contains_entity(w_id, w_entity) {
                    let needs_recheck = world.entity_changed_since(w_entity, w_tick)
                        || (world.lived_since(w_tick) && self.saved_set.is_entity_ref(w_id));
                    if !needs_recheck {
                        self.checked_tick = now_tick;
                        self.last_answer = true;
                        return true;
                    }
                    let expected = baseline
                        .block_of(w_id)
                        .expect("saved_ids matched expected_ids");
                    if !world.entity_matches_baseline(
                        &mut self.saved_set,
                        w_id,
                        w_entity,
                        expected,
                        &mut self.scratch_out,
                    ) {
                        self.dirty_witness = Some((w_id, w_entity, now_tick));
                        self.checked_tick = now_tick;
                        self.last_answer = true;
                        return true;
                    }
                }
                self.dirty_witness = None;
            }

            if self.clean_tick == 0 {
                let len = self.saved_set.saved().len();
                for at in 0..len {
                    let (id, entity) = self.saved_set.saved()[at];
                    let expected = baseline
                        .block_of(id)
                        .expect("saved_ids matched expected_ids");
                    if !world.entity_matches_baseline(
                        &mut self.saved_set,
                        id,
                        entity,
                        expected,
                        &mut self.scratch_out,
                    ) {
                        self.dirty_witness = Some((id, entity, now_tick));
                        self.checked_tick = now_tick;
                        self.last_answer = true;
                        return true;
                    }
                }
                self.clean_tick = now_tick;
                self.checked_tick = now_tick;
                self.last_answer = false;
                return false;
            }

            let refs_need_check =
                world.lived_since(self.clean_tick) && !self.saved_set.entity_refs().is_empty();
            if !world.any_changed_since(self.clean_tick) && !refs_need_check {
                self.clean_tick = now_tick;
                self.checked_tick = now_tick;
                self.last_answer = false;
                return false;
            }

            if world.any_changed_since(self.clean_tick) {
                world.entities_changed_since(self.clean_tick, &mut self.changed_buf);
                for at in 0..self.changed_buf.len() {
                    let entity = self.changed_buf[at];
                    if !self.saved_set.contains_slot(entity) {
                        continue;
                    }
                    let Some(id) = world.id(entity) else {
                        continue;
                    };
                    if !self.saved_set.contains_entity(id, entity) {
                        continue;
                    }
                    let expected = baseline
                        .block_of(id)
                        .expect("saved_ids matched expected_ids");
                    if !world.entity_matches_baseline(
                        &mut self.saved_set,
                        id,
                        entity,
                        expected,
                        &mut self.scratch_out,
                    ) {
                        self.dirty_witness = Some((id, entity, now_tick));
                        self.checked_tick = now_tick;
                        self.last_answer = true;
                        return true;
                    }
                }
            }

            if refs_need_check {
                let refs: Vec<(EntityId, Entity)> = self.saved_set.entity_refs().to_vec();
                for (id, entity) in refs {
                    let expected = baseline
                        .block_of(id)
                        .expect("saved_ids matched expected_ids");
                    if !world.entity_matches_baseline(
                        &mut self.saved_set,
                        id,
                        entity,
                        expected,
                        &mut self.scratch_out,
                    ) {
                        self.dirty_witness = Some((id, entity, now_tick));
                        self.checked_tick = now_tick;
                        self.last_answer = true;
                        return true;
                    }
                }
            }

            self.clean_tick = now_tick;
            self.checked_tick = now_tick;
            self.last_answer = false;
            false
        }
    }
}

#[cfg(feature = "dev")]
pub(crate) use open_scene::{
    SaveTo, check_open, check_unsaved, edited_file, in_scenes_folders, kept_unsaved, new,
    no_project, open, owned, resolve, save, text_as_edited, title, unsaved, unsaved_cells,
    unsaved_edits,
};

#[cfg(all(test, feature = "dev"))]
pub(crate) mod tests;

#[cfg(test)]
mod read_cap_tests {
    use super::*;
    use crate::package::{Kind, Package, Writer};

    #[test]
    fn oversized_scene_files_are_refused_from_disk_and_package() {
        let dir = std::env::temp_dir().join(format!("gg-scene-cap-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("made");
        let file = dir.join("big.ron");
        fs::write(&file, b"0123456789abcdefX").expect("written");
        let disk = Files::default();
        assert!(read_scene_within(&file, &disk, 16).is_err());
        assert_eq!(
            read_scene_within(&file, &disk, 17).expect("fits"),
            "0123456789abcdefX"
        );

        let mut writer = Writer::new(".", None, None);
        writer
            .add("big.ron", None, Kind::File, b"0123456789abcdefX".to_vec())
            .expect("added");
        let ggpk = dir.join("game.ggpk");
        writer.write(&ggpk).expect("written");
        let packaged = Files::package(Arc::new(Package::open(&ggpk).expect("opened")), dir.clone());
        assert!(read_scene_within(&file, &packaged, 16).is_err());
        assert_eq!(
            read_scene_within(&file, &packaged, 17).expect("fits"),
            "0123456789abcdefX"
        );
        fs::remove_dir_all(&dir).expect("removed");
    }
}
