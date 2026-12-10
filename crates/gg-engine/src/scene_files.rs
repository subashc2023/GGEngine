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

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(feature = "dev")]
use std::time::{Duration, Instant, SystemTime};

use gg_core::Result;

use crate::edits::{Done, Edit};
use crate::package::Files;
use crate::{Context, EntityId};

/// The text of the scene file at `path` from `files`, the disk or the game's package, whole.
///
/// Fails like [`read_scene`](crate::ecs::read_scene).
pub(crate) fn read_scene_from(path: &Path, files: &Files) -> Result<String> {
    let _zone = gg_core::zone!();
    crate::ecs::scene_text(path, files.read(path, u64::MAX))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SceneFile {
    /// As the game named it, or from its author for a file restored with a world ([`rooted`]).
    ///
    /// The empty path is a sentinel: it names no file, so nothing reads or writes it.
    pub(crate) path: PathBuf,
    /// Its path from the app's root, as assets are named. It is the author of the file's edits.
    pub(crate) author: String,
    /// Its text as loaded, or as last applied since.
    pub(crate) text: String,
    /// What a development build's watch keeps of the file.
    #[cfg(feature = "dev")]
    dev: FileDev,
}

/// What a development build's watch keeps of a scene file.
#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq)]
struct FileDev {
    /// Modified time and size at the last look; `None` before the first.
    stamp: Option<(SystemTime, u64)>,
    /// Its text as last read, which the next save is compared with.
    ///
    /// In a lockstep session a save applies at a tick to come. After that tick, `text` is what was
    /// read.
    read: String,
}

impl SceneFile {
    pub(crate) fn new(path: PathBuf, author: String, text: String) -> Self {
        Self {
            path,
            author,
            #[cfg(feature = "dev")]
            dev: FileDev {
                stamp: None,
                read: text.clone(),
            },
            text,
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
    looked: Option<Instant>,
    /// When the last full look started, by the wall clock.
    ///
    /// A full look reads every file saved before it started.
    pub(crate) looked_at: Option<SystemTime>,
    /// Whether the edited world's open scene differs from its file, as last found, and that
    /// world's ticks then.
    ///
    /// `None` once either may have changed.
    unsaved: Option<(u64, bool)>,
    /// The cells whose files a save would write, as last found with `unsaved`.
    unsaved_cells: Vec<crate::cells::Cell>,
    /// The open scene's file text as last applied, and its canonical form.
    ///
    /// The scene as it would be saved is compared with the canonical form. The form is `None` if
    /// the text no longer loads.
    canonical: Option<(String, Option<String>)>,
    /// How many times the edited world or its open scene may have changed, as
    /// [`SceneFiles::changed`] counts.
    pub(crate) changes: u64,
}

impl SceneFiles {
    /// Keeps `file`, replacing one of the same path.
    pub(crate) fn loaded(&mut self, file: SceneFile) {
        self.files.retain(|kept| kept.path != file.path);
        self.files.push(file);
    }

    /// Keeps `file`'s text for scene changes, replacing one of the same author's.
    pub(crate) fn cache(&mut self, file: SceneFile) {
        cache(&mut self.cached, file);
    }

    /// Forgets what [`unsaved`] last found.
    ///
    /// Called when an edit or a scene file's save applied, or the world was restored.
    #[cfg(feature = "dev")]
    pub(crate) fn changed(&mut self) {
        self.dev.unsaved = None;
        self.dev.changes += 1;
    }
}

fn cache(cached: &mut Vec<SceneFile>, file: SceneFile) {
    match cached.iter_mut().find(|kept| kept.author == file.author) {
        #[cfg(feature = "dev")]
        Some(kept) => {
            kept.dev.read.clone_from(&file.text);
            kept.text = file.text;
        }
        #[cfg(not(feature = "dev"))]
        Some(kept) => kept.text = file.text,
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
    /// - Those a save left out as gone.
    /// - Those its file's saves took out of the text.
    ///
    /// Each is listed once, in ID order. Gone ones are kept while a log keeps their IDs, for an
    /// undo. They go as the log lets the IDs go ([`forget_released`](Self::forget_released)), and
    /// snapshots leave them out, because no log of a restored run brings them back.
    pub(crate) made: Vec<EntityId>,
    /// Whether an author's edit has applied since the scene was last saved, opened or made new, or
    /// since its file's save applied.
    ///
    /// It is the tool API status's `edited`. Ticks and a script's reload never set it. An undo back
    /// to the saved scene leaves it set. Snapshots keep it, and so does the edited world a playing
    /// copy replaces.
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
pub(crate) fn rooted(files: &[SceneFile], root: Option<&Path>) -> Vec<SceneFile> {
    let rooted = files.iter().map(|file| SceneFile {
        path: path_of(root, &file.author),
        ..file.clone()
    });
    rooted.collect()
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
    let done = apply(cx, edit);
    if cx.project.start.is_some()
        && let Ok(Done::Applied(created)) = &done
        && !created.is_empty()
    {
        let made = &mut cx.scene.scenes.open.made;
        made.extend(created);
        made.sort_unstable();
        made.dedup();
    }
    done
}

/// How long a development build waits between looks at the scene files.
///
/// A save applies at most this long after it's made.
#[cfg(feature = "dev")]
const LOOK: Duration = Duration::from_millis(200);

#[cfg(feature = "dev")]
mod watch {
    use std::collections::HashSet;
    use std::fs;
    use std::mem;
    use std::time::{Instant, SystemTime};

    use tracing::{info, warn};

    use gg_core::{Error, Result};

    use super::{LOOK, SceneFile};
    use crate::cells::WorldCellsInternal;
    use crate::codes;
    use crate::ecs::SceneEdit;
    use crate::edits::{Done, Edit};
    use crate::layer::Stack;
    use crate::{Context, EntityId, World};

    /// Applies scene files saved since the last look, at a frame's start, between ticks.
    ///
    /// It looks at most once per [`LOOK`]. The edit goes from the file's text as last applied to
    /// its text now, through `stack`, which records it. It logs `scene.applied`, naming the
    /// entities whose changes it left out because the world has deleted them since
    /// ([`World::scene_left_out`]).
    ///
    /// A file that doesn't load, or whose edit the world refuses, warns with the error's code and
    /// changes nothing. The next save is compared with the file as last applied. In lockstep the
    /// host offers each save for a tick, and both peers apply the save before that tick
    /// ([`Stack::offer_save`]). A joiner doesn't look. Neither does a run reading a package, whose
    /// scenes aren't files.
    pub(crate) fn look(cx: &mut Context, stack: &mut Stack) {
        let now = Instant::now();
        if !stack.watches_files()
            || cx.reads_package()
            || (cx.scene.scenes.files.is_empty() && cx.scene.scenes.cached.is_empty())
            || cx
                .scene
                .scenes
                .dev
                .looked
                .is_some_and(|looked| now.duration_since(looked) < LOOK)
        {
            return;
        }
        cx.scene.scenes.dev.looked = Some(now);
        let started = SystemTime::now();
        let mut read_all = true;
        let mut saves: Vec<(String, String)> = Vec::new();
        // Files in the world first: a save of one takes its kept text too.
        let scenes = &mut cx.scene.scenes;
        for file in scenes.files.iter_mut().chain(&mut scenes.cached) {
            let stamp = fs::metadata(&file.path)
                .and_then(|meta| Ok((meta.modified()?, meta.len())))
                .ok();
            if stamp.is_none() || stamp == file.dev.stamp {
                continue;
            }
            // The file is being written, or held by its writer. A later look reads it, because its
            // kept stamp stays unchanged.
            let Ok(text) = crate::ecs::read_scene(&file.path) else {
                read_all = false;
                continue;
            };
            file.dev.stamp = stamp;
            if text != file.dev.read {
                file.dev.read.clone_from(&text);
                if !saves.iter().any(|(author, _)| *author == file.author) {
                    saves.push((file.author.clone(), text));
                }
            }
        }
        // After the loop, so a save finds its own file in place, applying now or later.
        for (author, text) in saves {
            stack.offer_save(cx, author, text);
        }
        if read_all {
            cx.scene.scenes.dev.looked_at = Some(started);
        }
        // A cell's file may have been made or taken away since. Its cell then comes in from it,
        // or no longer does. This doesn't happen in a run that can't stop, because its recording
        // or session lists the cells once.
        if stack.refuses_stop().is_none() {
            cx.list_cells_again();
        }
    }

    /// Applies the save of the scene file with `author`, its text now `text`, through `edit`, as
    /// [`look`] says.
    ///
    /// It also keeps the text through an edit, [`Edit::Scene`], so a replay and each lockstep peer
    /// keep it at the same tick. A file in the world keeps the text once applied. A kept-only file
    /// keeps it as saved. An author that isn't a scene name ([`scene_name`](super::scene_name))
    /// keeps none, because no scene change can name it. A kept cell file whose cell is in and whose
    /// file came in ([`World::filed_cell_in`](crate::cells::WorldCellsInternal::filed_cell_in))
    /// applies like a file in the world. Its roots are given `Streamed` in both texts, as the
    /// cell's load gives them.
    ///
    /// Fails with `scene.not_watched` for an author no scene file has, and as [`apply`] does.
    pub(crate) fn apply_save(
        cx: &mut Context,
        edit: &mut dyn FnMut(&mut Context, Edit) -> Result<Done>,
        author: &str,
        text: String,
    ) -> Result<Done> {
        // `edited` keeps its value, except it clears for the open scene's own file, because that
        // file's save leaves the scene as saved.
        let edited =
            cx.scene.scenes.open.edited && cx.scene.scenes.open.author.as_deref() != Some(author);
        let mut files = mem::take(&mut cx.scene.scenes.files);
        let kept = Edit::Scene {
            path: author.to_owned(),
            text: text.clone(),
        };
        let cached = (cx.scene.scenes.cached.iter()).find(|file| file.author == author);
        let cell = cached.filter(|_| cx.world().filed_cell_in(author).is_some());
        let mut cell = cell.cloned();
        let cached = cached.is_some();
        let applied = match files.iter_mut().find(|file| file.author == author) {
            Some(file) => apply(cx, edit, file, text, false),
            None if let Some(file) = &mut cell => apply(cx, edit, file, text, true),
            None if cached => Ok(()),
            None => Err(Error::new(
                codes::SCENE_NOT_WATCHED,
                format!("no scene file the layers loaded is {author}"),
            )),
        };
        let applied = match applied {
            Ok(()) if cached && super::scene_name(author) => edit(cx, kept).map(drop),
            applied => applied,
        };
        files.append(&mut cx.scene.scenes.files);
        cx.scene.scenes.files = files;
        // The open scene's file text as last applied may have changed.
        cx.scene.scenes.changed();
        cx.scene.scenes.open.edited = edited;
        applied.map(|()| Done::Applied(Vec::new()))
    }

    /// While a copy plays, applies the save of `author`'s scene file, now `text`, to the world as
    /// edited too ([`Context::in_edited`]).
    ///
    /// It applies the save like [`apply_save`] does. The file is then read there as in the copy:
    /// `stop` keeps it, and a scene save writes it. It warns `play.not_kept` where that world
    /// refuses a save the copy `took`. A file the copy's layers loaded since `play` isn't that
    /// world's.
    pub(crate) fn pass_save(cx: &mut Context, author: &str, text: String, took: bool) {
        if cx.dev.edited.is_none() {
            return;
        }
        let scenes = &cx.scene.scenes;
        let mut files = scenes.files.iter().chain(&scenes.cached);
        let read = files.find(|file| file.author == author);
        let read = read.map(|file| (file.dev.stamp, file.dev.read.clone()));
        let refused = cx.in_edited(|cx| {
            let scenes = &mut cx.scene.scenes;
            let files = scenes.files.iter_mut().chain(&mut scenes.cached);
            if let Some((stamp, read)) = &read {
                for file in files.filter(|file| file.author == author) {
                    file.dev.stamp = *stamp;
                    file.dev.read.clone_from(read);
                }
            }
            let edit = &mut |cx: &mut Context, edit| cx.apply_edit(edit);
            apply_save(cx, edit, author, text).err()
        });
        match refused.flatten() {
            Some(error) if took && error.code() != codes::SCENE_NOT_WATCHED => warn!(
                code = codes::PLAY_NOT_KEPT.as_str(),
                author,
                refused = error.code().as_str(),
                "the world as edited refuses the save of {author} the playing copy took, so a stop \
                 brings that world back without it, and a scene save is refused until the file \
                 applies there: {error:#}"
            ),
            _ => {}
        }
    }

    /// Applies the edit from `file`'s text to `text`, its text now, through `edit`, as [`look`]
    /// says.
    ///
    /// For a cell's file, `cell`, each text's roots are given `Streamed` first. For the open
    /// scene's file, the scene owns from then on the entities the edit takes out of the text,
    /// whether deleted or gone already.
    ///
    /// Fails, having warned, when the text's load or the edit fails.
    fn apply(
        cx: &mut Context,
        edit: &mut dyn FnMut(&mut Context, Edit) -> Result<Done>,
        file: &mut SceneFile,
        text: String,
        cell: bool,
    ) -> Result<()> {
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
        // The file as last applied, unless it no longer loads (a rebuild took a field away). Then
        // the world's entities stand for it.
        let old = match cx.world().scene_loads(&file.text) {
            Ok(()) => Some(file.text.clone()),
            Err(error) => {
                warn!(
                    code = codes::SCENE_OLD_TEXT.as_str(),
                    path = %path,
                    "{path}: the file as last applied no longer loads, so its save applies as it \
                     is, each field of its entities that the world holds otherwise set, and \
                     nothing removed or deleted: {error:#}"
                );
                None
            }
        };
        // Entities the save takes out of the text, owned from now on so an undo restores them.
        // They are each entity in the old text and not the new, though the edit deletes only the
        // top-most. They include those already gone (a client's undo of its delete restores
        // one). A child the game made under one, which no text holds, is never owned.
        let mut deleted = Vec::new();
        if cx.project.start.is_some()
            && cx.scene.scenes.open.author.as_deref() == Some(file.author.as_str())
            && let Some(old) = &old
            && let Ok(now) = World::scene_ids(&text)
        {
            let now: HashSet<EntityId> = now.into_iter().collect();
            // A text as last applied loaded then, so it reads as a scene's RON.
            let held = World::scene_ids(old).unwrap_or_default().into_iter();
            deleted.extend(held.filter(|id| !now.contains(id)));
        }
        // A cell's roots stream in the world, because its load gave them `Streamed`.
        let (old, new) = match cell {
            true => {
                let world = cx.world();
                let old = old.and_then(|old| world.streamed_text(&old).ok());
                (old, world.streamed_text(&text))
            }
            false => (old, Ok(text.clone())),
        };
        let mut operations = 0;
        let mut left_out = Vec::new();
        let applied = new.and_then(|new| {
            let found = cx.world().scene_edit(old.as_deref(), &new)?;
            match found {
                SceneEdit::Changes(changes) => {
                    operations = changes.len();
                    if !changes.is_empty() {
                        let apply = Edit::Apply {
                            author: author(),
                            operations: changes,
                        };
                        edit(cx, apply)?;
                    }
                }
                SceneEdit::Creates(creates) => {
                    operations = creates.len();
                    let apply = Edit::Apply {
                        author: author(),
                        operations: creates,
                    };
                    edit(cx, apply)?;
                    // With the entities made, apply the rest, which may hold them. If the rest
                    // is refused, the append undoes the creates too.
                    let rest = match cx.world().scene_edit(old.as_deref(), &new) {
                        Ok(SceneEdit::Changes(rest)) => rest,
                        Ok(SceneEdit::Creates(_)) => unreachable!("every entity is made"),
                        Err(error) => {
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
                            return Err(error);
                        }
                    };
                    operations += rest.len();
                    let append = Edit::Append {
                        author: author(),
                        operations: rest,
                    };
                    edit(cx, append)?;
                }
            }
            // This is asked once the edit applied, when what the file adds is made. It's only
            // for the log. So a failure, which the edit's loads make unlikely, leaves the log
            // without it.
            if let Some(old) = &old {
                left_out = cx.world().scene_left_out(old, &new).unwrap_or_default();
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
                file.text = text;
                let made = &mut cx.scene.scenes.open.made;
                made.extend(deleted);
                made.sort_unstable();
                made.dedup();
            }
            Err(error) => {
                warn!(
                    code = error.code().as_str(),
                    path = %path,
                    "{path}: {error:#}; the world stays as it was, and the file's next save is \
                     compared with it as last applied"
                );
            }
        }
        applied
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
pub(crate) use watch::{apply_save, look, pass_save};

#[cfg(feature = "dev")]
mod open_scene {
    use std::borrow::Cow;
    use std::collections::HashSet;
    use std::fs;
    use std::mem;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use tracing::{info, warn};

    use gg_core::{Error, Result};

    use super::{Open, SceneFile, same_file};
    use crate::cells::{Cell, CellState, MadeCells, WorldCellsInternal};
    use crate::codes;
    use crate::ecs::Operation;
    use crate::ecs::{SceneEdit, text_digest};
    use crate::layer::Stack;
    use crate::{Context, Entity, EntityId, World};
    use crate::{package, perf};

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
        let text = file_of(files, open).map(|file| file.text.as_str());
        // A text as last applied loaded then, so it reads as a scene's RON.
        let mut ids = text.map_or_else(Vec::new, |text| World::scene_ids(text).unwrap_or_default());
        ids.extend(&open.made);
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// The live entities of [`claimed`]'s IDs, in ID order.
    pub(super) fn owned(world: &World, files: &[SceneFile], open: &Open) -> Vec<Entity> {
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
        let empty = CellState::default();
        let state = world.resource::<CellState>().unwrap_or(&empty);
        for &cell in state
            .cells_in
            .iter()
            .filter(|cell| state.files.contains_key(cell))
        {
            let Some(text) = applied(folder, cell, cached, made) else {
                continue;
            };
            // A text as last applied loaded then, so it reads as a scene's RON.
            let ids = World::scene_ids(&text).unwrap_or_default();
            held.extend(ids.into_iter().filter_map(|id| world.entity(id)));
        }
        let under = under(world, &roots);
        held.extend(&under);
        held.sort_unstable_by_key(|&entity| world.id(entity).expect("alive"));
        held.dedup();
        (held, under)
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
            Some(file) => Some(Cow::Borrowed(file.text.as_str())),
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
                Some(file) => crate::ecs::read_scene(&path)
                    .ok()
                    .filter(|now| now != file)
                    .map(|_| {
                        let message = format!(
                            "{} holds another text than the one the game last applied, as after an \
                         edit the game hasn't applied yet, or refused; saving would lose it",
                            path.display()
                        );
                        Error::new(codes::SCENE_CHANGED, message)
                    }),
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

    /// Saves the edited world's open scene (the tool API's `scene save`).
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
    /// - with `scene.bad_path` for a file outside the project's scenes folders, as the open scene's
    ///   own file may be, such as one that came with another run's world;
    /// - with `scene.changed`, naming the file, for a save to the open scene's file while the file
    ///   holds another text than the one last applied. That happens after an edit the watch
    ///   hasn't applied yet, or refused, and the refusal keeps the edit from being lost;
    /// - when `cell_saves` fails;
    /// - when [`World::save_entities`] fails.
    ///
    /// After writing some files, fails when [`write_scene`](crate::ecs::write_scene) fails.
    ///
    /// A lockstep host's save is `sent`. It writes only the files, keeping nothing. So its next
    /// look sends each file to both peers, like any save of the file, and both apply it at the
    /// same tick ([`apply_save`](super::apply_save)). If the host kept the save, its texts last
    /// applied would part from its joiner's, and the next save of the file would apply
    /// differently on each. Such a save goes only to the open scene's own file, because another
    /// file isn't watched. It is refused with `scene.watched` otherwise.
    pub(crate) fn save(cx: &mut Context, to: Option<(PathBuf, String)>, sent: bool) -> Result<()> {
        let _zone = gg_core::zone!();
        let cached = cached_as_edited(cx);
        let (world, files, open) = as_edited(cx);
        let file = file_of(files, open);
        let (path, author, own) = match (to, file) {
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
        if let Some(file) = file.filter(|_| own)
            && let Ok(text) = crate::ecs::read_scene(&path)
            && text != file.text
        {
            let message = format!(
                "{} holds another text than the one the game last applied, as after an edit the \
                 game hasn't applied yet, or refused; saving would lose it",
                path.display()
            );
            return Err(Error::new(codes::SCENE_CHANGED, message));
        }
        let made = made_for(cx, world);
        let (mut owned, under) = held(world, files, (cached, made), open);
        owned.retain(|entity| !under.contains(entity));
        let cells =
            cell_saves(world, (cached, made), cx.project.root.as_deref(), folders)?.into_iter();
        let cells = cells.map(|(cell, save)| save.map(|file| (cell, file)));
        let cells: Vec<(Cell, SceneFile)> = cells.collect::<Result<_>>()?;
        let (text, gone) = world.save_entities_noting(&owned)?;
        // The cells' files are written first. So a write that fails leaves an entity moved
        // between the world's file and a cell's in both files, which a load refuses, rather than
        // in neither.
        for (_, file) in &cells {
            crate::ecs::write_scene(&file.path, &file.text)?;
        }
        crate::ecs::write_scene(&path, &text)?;
        for gone in gone {
            let (entity, component, to) = (gone.entity, &gone.component, gone.to);
            warn!(
                code = gg_world::codes::SCENE_GONE_REFERENCE.as_str(),
                path = %path.display(),
                %entity,
                component,
                "{}: entity {entity}'s `{component}` refers to entity {to}, which was despawned, \
                 so the file {}",
                path.display(),
                gone.saved_as()
            );
        }
        if sent {
            info!(
                code = codes::SCENE_SAVED.as_str(),
                path = %path.display(),
                entities = owned.len(),
                cells = cells.len(),
                "Saved the open scene to its file, which goes to both peers as a save of it does"
            );
            return Ok(());
        }
        let gone = claimed(files, open).into_iter();
        let made: Vec<EntityId> = gone.filter(|&id| world.entity(id).is_none()).collect();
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
                follow(&mut scenes.files, &mut scenes.open, old, &saved);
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
        cx.note_filed(
            cells
                .iter()
                .map(|(cell, file)| (*cell, text_digest(&file.text))),
        );
        info!(
            code = codes::SCENE_SAVED.as_str(),
            path = %saved.path.display(),
            entities,
            cells = cells.len(),
            "Saved the open scene to its file"
        );
        Ok(())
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
    /// `discard`.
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
        started: Instant,
    }

    /// Checks that `file` can open in place of the open scene (`scene open`), and reads it,
    /// before anything changes.
    ///
    /// `file` is a path and author from [`resolve`]. The edited world is at `ticks` unless a copy
    /// plays.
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
        let text = crate::ecs::read_scene(&path)?;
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
    /// open scene's own file opens again as on disk, reverting the scene. Cells come in from their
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
            started,
        } = opening;
        let (scenes, world) = (&cx.scene.scenes, cx.world());
        let cached = (scenes.cached.as_slice(), made_for(cx, world));
        let (emptying, _) = emptying(world, &scenes.files, cached, &scenes.open);
        stack.rewrite(cx, |world, log| {
            log.apply_all(world, emptying)?;
            // Make the entities first, then the rest, which may hold them, like a save applies.
            let rest = match world.scene_edit(None, &text)? {
                SceneEdit::Creates(creates) => {
                    log.append(world, creates)?;
                    world.scene_edit(None, &text)?
                }
                changes @ SceneEdit::Changes(_) => changes,
            };
            let SceneEdit::Changes(rest) = rest else {
                unreachable!("every entity is made");
            };
            log.append(world, rest)
        })?;
        cx.empty_cells();
        close(cx);
        let entities = World::scene_ids(&text).map_or(0, |ids| ids.len());
        let file = SceneFile::new(path.clone(), author.clone(), text);
        cx.scene.scenes.cache(file.clone());
        cx.scene.scenes.loaded(file);
        cx.scene.scenes.open.author = Some(author);
        info!(
            code = codes::SCENE_OPENED.as_str(),
            path = %path.display(),
            entities,
            ms = perf::millis(started.elapsed()),
            "Opened the scene file in place of the open scene"
        );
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
        let mut canonical = mem::take(&mut cx.scene.scenes.dev.canonical);
        let cached = cached_as_edited(cx);
        let (world, files, open) = as_edited(cx);
        let cached = (cached, made_for(cx, world));
        let (mut owned, under) = held(world, files, cached, open);
        owned.retain(|entity| !under.contains(entity));
        let cells = cell_saves(world, cached, cx.project.root.as_deref(), &cx.dev.folders);
        let cells_unsaved = cells.as_ref().map_or(true, |saves| !saves.is_empty());
        // The cells it would write, or is refused. None where it fails, such as for a root it
        // can't save.
        let cells = cells.map(|saves| saves.into_iter().map(|(cell, _)| cell).collect());
        let cells: Vec<Cell> = cells.unwrap_or_default();
        let unsaved = cells_unsaved
            || match file_of(files, open) {
                None => !owned.is_empty(),
                Some(file) => {
                    // Made again only as the text changes.
                    if (canonical.as_ref()).is_none_or(|(text, _)| *text != file.text) {
                        let loaded = world.scene_canonical(&file.text).ok();
                        canonical = Some((file.text.clone(), loaded));
                    }
                    let loaded = canonical.as_ref().and_then(|(_, loaded)| loaded.as_ref());
                    let saved = world.save_entities(&owned).ok();
                    loaded.is_none() || saved.as_ref() != loaded
                }
            };
        cx.scene.scenes.dev.canonical = canonical;
        cx.scene.scenes.dev.unsaved = Some((ticks, unsaved));
        cx.scene.scenes.dev.unsaved_cells = cells;
        unsaved
    }

    /// The cells whose files a save would write, or is refused, in order, as [`unsaved`] finds
    /// them.
    ///
    /// None where the save fails for all cells (a root it can't save). Then `unsaved` is true.
    pub(crate) fn unsaved_cells(cx: &mut Context, ticks: u64) -> &[Cell] {
        unsaved(cx, ticks);
        &cx.scene.scenes.dev.unsaved_cells
    }
}

#[cfg(feature = "dev")]
pub(crate) use open_scene::{
    check_open, check_unsaved, new, no_project, open, resolve, save, title, unsaved, unsaved_cells,
};

#[cfg(all(test, feature = "dev"))]
pub(crate) mod tests;
