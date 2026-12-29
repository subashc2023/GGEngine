//! The world: the layers' access to it, its scene files and changes, and edits from outside.

#[cfg(feature = "dev")]
use std::collections::HashSet;
use std::path::Path;
#[cfg(feature = "dev")]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gg_core::{Error, Result};
use gg_diag::About;
#[cfg(doc)]
use gg_renderer::{Circle, Sprite};
use gg_world::WorldInternal;
use tracing::{debug, error, info, warn};

use super::Context;
#[cfg(doc)]
use super::{Layer, Stack};
use crate::assets::{self, Asset};
use crate::cells::WorldCellsInternal;
use crate::codes;
#[cfg(doc)]
use crate::edits::Authors;
#[cfg(feature = "dev")]
use crate::edits::rows;
use crate::edits::{Done, Edit};
use crate::package::{self, Files};
use crate::perf;
#[cfg(feature = "dev")]
use crate::scene_files::AsSaved;
use crate::scene_files::{self, SceneFile};
#[cfg(doc)]
use crate::{App, MeshDraw, Transform};
use crate::{Entity, World, WorldSleep};

impl Context {
    /// The world, as the frame's ticks left it.
    ///
    /// After the layers' updates each frame, the engine draws what has a [`Transform`] and a
    /// [`Sprite`], [`Circle`], [`Text`](crate::Text) or [`MeshDraw`]. It draws them after what the
    /// layers drew, in this order:
    ///
    /// - Opaque-shader meshes come first at any z, sorted by shader, then mesh.
    /// - The rest go back to front by z.
    /// - At one z, sprites come first, then circles, then text, all under meshes. Each kind goes in
    ///   ID order, with children where their parents carry them.
    ///
    /// Each item is drawn on its way from where the latest tick started it to where the tick left
    /// it. So the drawing is up to a tick behind the world here.
    pub fn world(&self) -> &World {
        &self.world
    }

    /// The world, to change as a layer attaches or detaches.
    ///
    /// Otherwise the world changes only at ticks ([`Ticker::tick`](crate::Ticker::tick) is given
    /// it), and this panics. A layer queues a command for its next tick instead.
    pub fn world_mut(&mut self) -> &mut World {
        assert!(
            !self.run.attached,
            "a layer changes the world only as it attaches or detaches, and at its ticks: queue a \
             command for its next tick"
        );
        &mut self.world
    }

    /// Loads the scene file at `path` into the world as the layer attaches, and returns its roots.
    ///
    /// It is [`World::load_scene`] of what [`read_scene`](crate::ecs::read_scene) reads. It first
    /// loads each texture, model, font and prefab the scene names that no layer has added
    /// ([`add_texture`](Self::add_texture), [`add_model`](Self::add_model),
    /// [`add_font`](Self::add_font), [`add_prefab`](Self::add_prefab)). The scene names them by ID
    /// or by path from the asset root.
    ///
    /// A development build watches the file. A save while the game runs applies between ticks as
    /// operations. The operations take the world's entities from what the file held to what it
    /// holds, and keep what the file doesn't change. The edit's author is the file's path from the
    /// app's root, such as `scenes/level.ron`. The tool API's `undo` takes the edit back. A run
    /// restored from a snapshot watches the files its run had loaded, found by their authors under
    /// its asset root. So it doesn't watch a file outside the root.
    ///
    /// Logs `scene.loaded`, with the roots made and the time taken.
    ///
    /// Fails like `read_scene` and `load_scene`, with the path beginning the message. An asset
    /// that can't be loaded gives `asset.no_texture`, `asset.no_model`, `asset.no_font` or
    /// `asset.no_prefab`, with why. A replay or a lockstep joiner goes as another run went, so
    /// there such an asset stands in, warning `asset.stand_in`. A recording names the assets
    /// that refused a scene, and its replay refuses them again, standing in for none.
    ///
    /// # Panics
    ///
    /// Outside the layers' attach and detach, as [`world_mut`](Self::world_mut) does.
    pub fn load_scene_file(&mut self, path: impl AsRef<Path>) -> Result<Vec<Entity>> {
        let started = Instant::now();
        // `ping` says the game is loading, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = self.resolve_path(path.as_ref());
        let path = path.as_path();
        let text = crate::scene_files::read_scene_from(path, &self.project.files)?;
        let mut loaded = self.world_mut().load_scene(&text);
        // This is seldom: a scene that names only what's loaded is read once.
        if loaded.as_ref().is_err_and(|error| {
            let missing = [
                gg_world::codes::ASSET_NO_TEXTURE,
                gg_world::codes::ASSET_NO_MODEL,
                gg_world::codes::ASSET_NO_FONT,
                gg_world::codes::ASSET_NO_PREFAB,
            ];
            missing.iter().any(|&code| error.code() == code)
        }) {
            let refused = if self.session.follows {
                self.project.refused.clone()
            } else {
                Vec::new()
            };
            let missing = self.load_scene_assets_as(&text, self.session.follows, &refused);
            loaded = missing.and_then(|missing| {
                let loaded = self.world_mut().load_scene(&text);
                // A recording names them for its replay to refuse.
                if loaded.is_err() && !self.session.follows {
                    for name in missing {
                        if !(self.project.refused.iter()).any(|refused| **refused == *name) {
                            self.project.refused.push(name.into());
                        }
                    }
                }
                loaded
            });
        }
        let roots = loaded.map_err(|error| {
            let message = format!("{}:{error}", path.display());
            error.with_message(message)
        })?;
        self.pin_roots_assets(&roots);
        let author = assets::name_of(self.project.root.as_deref(), path).to_string();
        let start = self.project.start.as_deref();
        if start.is_some_and(|start| scene_files::same_file(start, path)) {
            self.scene.scenes.open.author = Some(author.clone());
        }
        let file = SceneFile::new(path.to_owned(), author, text);
        // Cached for the scene changes to come, which may name the file.
        self.scene.scenes.cache(file.clone());
        self.scene.scenes.loaded(file);
        info!(
            code = codes::SCENE_LOADED.as_str(),
            path = %path.display(),
            roots = roots.len(),
            ms = perf::millis(started.elapsed()),
            "Loaded the scene file"
        );
        gg_sim::animation::warn_of_miscut(self.world());
        Ok(roots)
    }

    /// Loads the project's start scene as the layer attaches, and returns its roots.
    ///
    /// It loads with [`load_scene_file`](Self::load_scene_file). The start scene is the open
    /// scene, which the tool API's `scene` saves, empties and replaces. The open scene owns the
    /// entities its file holds and those that clients' edits make into it. It never owns those the
    /// game's code makes. Its edits' author is its path from the asset root, such as
    /// `scenes/arena.ron`.
    ///
    /// Fails with `engine.no_project` for a game that isn't a project's
    /// ([`App::project`](crate::App::project)), and like `load_scene_file`.
    ///
    /// # Panics
    ///
    /// Outside the layers' attach and detach, as [`world_mut`](Self::world_mut) does.
    pub fn load_start_scene(&mut self) -> Result<Vec<Entity>> {
        let Some(start) = self.project.start.clone() else {
            let message = "the game isn't a project's, which has a start scene: `App::project` \
                           makes it one";
            return Err(Error::new(codes::ENGINE_NO_PROJECT, message));
        };
        self.load_scene_file(start)
    }

    /// Drops the scene a layer asked for outside a tick, warning `scene.not_in_tick`.
    ///
    /// Such a request is [`World::change_scene`] in a layer's `update`, `event` or `attach`. This
    /// runs as each tick starts, before the layers' ticks. So only what a tick asks for goes in,
    /// matching what a recording and the other lockstep peer have.
    pub(crate) fn drop_untimely_scene(&mut self) {
        drop_untimely_scene(&mut self.world);
    }

    /// Applies the world's deferred edits, then puts the scene the world's last tick asked for in
    /// place of the world's entities.
    ///
    /// This runs as each layer's tick returns, in a rollback or a SyncTest too. The edits apply in
    /// the order queued ([`World::apply_deferred`]), so the scene replaces the world they made.
    ///
    /// The tick asks with [`World::change_scene`], and this calls
    /// [`change_scene`](Self::change_scene). Logs `scene.entered` at the debug level.
    ///
    /// On an error the world stays as it was and notes the error for
    /// [`confirm_scene`](Self::confirm_scene) to log once the tick is final. Logging it now is
    /// wrong: a tick that may run again would log it twice, and a tick that never runs again would
    /// log a refusal that didn't happen.
    pub(crate) fn change_asked_scene(&mut self) {
        self.world.apply_deferred();
        let Some(scene) = self.world.take_asked_scene() else {
            return;
        };
        let _region = crate::hang::region(crate::hang::Region::Content);
        let started = Instant::now();
        match self.change_scene(&scene) {
            Ok(roots) => debug!(
                code = codes::SCENE_ENTERED.as_str(),
                scene = &*scene,
                roots,
                ms = perf::millis(started.elapsed()),
                "Put the scene's entities in place of the world's"
            ),
            Err(error) => {
                // What the world keeps of it, cut short: a script may ask for any path.
                let (code, scene, message) = self.world.refuse_scene(&scene, &error);
                debug!(
                    refused = &**code,
                    scene = &**scene,
                    "{message}; the world stays as it was"
                );
            }
        }
    }

    /// Puts scene file `scene` in place of the world's entities, and returns the roots made.
    ///
    /// `scene` is the file's path from the asset root, with `/` between parts. This is
    /// [`World::change_scene`], and the text is [`scene_text`](Self::scene_text)'s. While a copy
    /// plays, a scene with unsaved edits goes in as edited. Once a lockstep joiner has the world,
    /// it goes in as its file has it, because the joiner has only the file. The world notes that
    /// ([`AsSaved`]) for [`confirm_scene`](Self::confirm_scene) to warn of.
    ///
    /// Models and prefabs the scene names that no layer has added load first, and none stands in.
    /// Then textures and fonts load, standing in if they can't load. So whether the scene goes in
    /// depends only on its text and its models and prefabs. A server's session loads nothing, and
    /// its clients' sessions load nothing too. A client reads its server's states only of the
    /// assets loaded.
    ///
    /// Fails, changing nothing, with:
    ///
    /// - `scene.bad_path` for a name that isn't a path inside the asset root: absolute, empty, or
    ///   holding `.`, `..`, `\`, `:` or a control character.
    /// - `asset.no_model` or `asset.no_prefab`, saying why.
    /// - `net.no_scene_change` in a server's session for a scene that names an asset the layers
    ///   haven't loaded.
    /// - The errors of `scene_text`, and of [`World::load_scene`] into the world without its
    ///   entities, with the name beginning the message.
    pub(crate) fn change_scene(&mut self, scene: &str) -> Result<usize> {
        let _zone = gg_core::zone!();
        if !scene_files::scene_name(scene) {
            let message = format!(
                "`{scene}` isn't a scene file's path from the asset root, `/` between its parts, \
                 none of them empty, `.` or `..`, nor holding `\\`, `:` or a control character, \
                 which a game names its scenes by on every OS and in its package alike"
            );
            return Err(Error::new(codes::SCENE_BAD_PATH, message));
        }
        let text = self.scene_text(scene)?;
        // A playing copy plays the scene as its authors edited it.
        #[cfg(feature = "dev")]
        let (text, left_out) = match scene_files::text_as_edited(self, scene) {
            Some(edited) if self.session.shared => (text, Some(edited)),
            Some(edited) => (edited, None),
            None => (text, None),
        };
        self.load_assets_of(scene, &text)?;
        let old_folder = self
            .world
            .world_cells()
            .map(|(_, cells, _)| cells.folder.clone());
        let mut old_cells = Vec::new();
        if old_folder.is_some() {
            if let Some(state) = self.world.resource::<crate::cells::CellState>() {
                old_cells.extend(state.cells_in.iter().copied());
                old_cells.extend(state.coming.iter().copied());
                old_cells.extend(state.files.keys().copied());
            }
            old_cells.extend(self.scene.cells.preparing.cells.keys().copied());
            old_cells.sort_unstable();
            old_cells.dedup();
        }
        let roots = self.world.change_entities(scene, &text).map_err(|error| {
            let message = format!("{scene}:{error}");
            error.with_message(message)
        })?;
        // A guest's own scenes as edited are held aside from the session.
        #[cfg(feature = "dev")]
        if left_out.is_some_and(|edited| !self.guest() && self.differ(&text, &edited)) {
            let changes = self.world.scene_changes();
            self.world.insert_resource(AsSaved(changes));
        }
        self.scene.cells.preparing.cells.clear();
        if let Some(folder) = old_folder {
            for cell in old_cells {
                self.scene.cells.evicted_texts.push((folder.clone(), cell));
            }
        }
        let now = self.world.now();
        self.scene
            .cells
            .assets
            .release_all(now, &mut self.scene.cells.evicted_texts);
        self.pin_roots_assets(&roots);
        Ok(roots.len())
    }

    /// Whether scene texts `a` and `b` hold other entities or values, however each is written.
    #[cfg(feature = "dev")]
    fn differ(&self, a: &str, b: &str) -> bool {
        let canonical = |text| self.world.scene_canonical(text).ok();
        a != b && canonical(a).is_none_or(|a| canonical(b) != Some(a))
    }

    /// How many scene changes the final world had as it last held its scene's unsaved edits.
    ///
    /// That's as many as it has now, unless the scene went in without them ([`AsSaved`]).
    #[cfg(feature = "dev")]
    pub(crate) fn held_edits_at(&self) -> u64 {
        let changes = self.scene.changes_seen;
        let as_saved = self.world.resource::<AsSaved>() == Some(&AsSaved(changes));
        changes.saturating_sub(u64::from(as_saved))
    }

    /// Notes that the world holds its scene's unsaved edits, as once a save brought them.
    #[cfg(feature = "dev")]
    pub(crate) fn holds_edits(&mut self) {
        self.world.remove_resource::<AsSaved>();
    }

    /// Loads what `text`, of scene `scene`, names that no layer has added.
    ///
    /// It serves [`change_scene`](Self::change_scene). In a server's session it loads nothing, and
    /// refuses a scene that names what no layer loaded.
    ///
    /// Fails like `change_scene` for what the scene names, with the name beginning the message.
    pub(crate) fn load_assets_of(&mut self, scene: &str, text: &str) -> Result<()> {
        // A world put in the world's place, such as a SyncTest's copy, may share fewer assets
        // than the layers have added since. The scene may name the missing assets.
        self.share_assets();
        let named = |error: Error| {
            let message = format!("{scene}:{error}");
            error.with_message(message)
        };
        if !self.session.served {
            return self.load_change_assets(text).map_err(named);
        }
        let missing = self.world.scene_assets(text).map_err(named)?;
        if let Some(asset) = missing.first() {
            let message = format!(
                "{scene} names {}, which no layer has loaded, and a server's session loads none as \
                 it plays, so that its clients read its states: load what the game's scenes name as \
                 its layers load",
                asset.name()
            );
            return Err(Error::new(codes::NET_NO_SCENE_CHANGE, message));
        }
        Ok(())
    }

    /// Loads what scene `text` names that no layer has added, for
    /// [`change_scene`](Self::change_scene).
    ///
    /// Models and prefabs load first, with those the prefabs name in turn. None of them stands
    /// in, so a refusal leaves no stand-in behind. Then textures and fonts load, standing in if
    /// they can't be loaded.
    ///
    /// Fails like [`World::load_scene`] into the world without its entities, except for what the
    /// scene names. For a model or prefab, fails with `asset.no_model` or `asset.no_prefab`,
    /// saying why.
    fn load_change_assets(&mut self, text: &str) -> Result<()> {
        loop {
            let names = self.world.scene_assets(text)?;
            let heavy =
                |asset: &&Asset<String>| matches!(asset, Asset::Model(_) | Asset::Prefab(_));
            let heavy: Vec<&Asset<String>> = names.iter().filter(heavy).collect();
            if heavy.is_empty() {
                break;
            }
            self.load_named(heavy.iter().map(|asset| asset.as_deref()), false);
            if let Some(asset) = heavy
                .into_iter()
                .find(|asset| !self.project.assets.has(asset))
            {
                let (code, kind) = match asset {
                    Asset::Model(_) => (gg_world::codes::ASSET_NO_MODEL, "model"),
                    _ => (gg_world::codes::ASSET_NO_PREFAB, "prefab"),
                };
                let message = format!(
                    "{}; a scene change stands in for no model or prefab, which would leave the \
                     scene without what they hold",
                    self.project.assets.not_found(kind, asset.name())
                );
                return Err(Error::new(code, message));
            }
        }
        self.load_scene_assets_as(text, true, &[]).map(drop)
    }

    /// The text of scene file `scene`, its path from the asset root, for the run's scene changes.
    ///
    /// The text is kept as the run read it once, as it started or as a change first named it. A
    /// development build's edit may since have taken a save of it. So a tick run again, a replay
    /// and each lockstep peer read the same text. A text not yet kept is read now, from the
    /// package if the run reads one, else from disk, and kept.
    ///
    /// Fails with:
    ///
    /// - `scene.no_root` in a run without an asset root ([`App::root`]).
    /// - `scene.not_found` for a file that isn't there.
    /// - `scene.case` for a name that differs from the file's in case.
    /// - `asset.outside_root` for a link that leads outside the root.
    /// - `scene.file` for a file that can't be read, is over 16 MiB or isn't UTF-8.
    ///
    /// [`App::root`]: crate::App::root
    pub(crate) fn scene_text(&mut self, scene: &str) -> Result<String> {
        self.scene_text_checked(scene, true)
            .map(|text| text.to_string())
    }

    /// Like [`scene_text`](Self::scene_text), returning a shared [`Arc<str>`] and skipping the
    /// filesystem case check when `!named` (e.g. for a cell already verified via its folder index).
    pub(crate) fn scene_text_checked(&mut self, scene: &str, named: bool) -> Result<Arc<str>> {
        if let Some(file) = (self.scene.scenes.cached.iter()).find(|file| file.author == scene) {
            return Ok(Arc::clone(&file.text));
        }
        let Some(root) = self.project.root.clone() else {
            return Err(no_root(scene));
        };
        let path = package::under(&root, scene);
        let text: Arc<str> =
            Self::read_scene_text(&self.project.files, &root, scene, &path, named)?.into();
        (self.scene.scenes).cache(SceneFile::new(path, scene.to_owned(), Arc::clone(&text)));
        Ok(text)
    }

    /// Reads scene file `scene`, at `path` under `root`, from `files`, on any thread.
    ///
    /// It reads like [`scene_text`](Self::scene_text). If `named`, it checks the name against the
    /// disk's, part by part, for a name the disk didn't give.
    pub(crate) fn read_scene_text(
        files: &Files,
        root: &Path,
        scene: &str,
        path: &Path,
        named: bool,
    ) -> Result<String> {
        /// The most a scene file holds, the same as the most a prefab's file holds.
        const MOST: u64 = 16 << 20;
        let packaged = files.packaged().is_some();
        let not_found = |within: &str| {
            let message = format!("there's no scene {scene} in {within}");
            Error::new(codes::SCENE_NOT_FOUND, message).with_about(About::default().path(scene))
        };
        let case = |found: &str| {
            let message = format!(
                "the scene {scene} is {found}, in another case, which a package or a disk that \
                 tells case apart, as Linux's does, wouldn't find: name it as its file is named"
            );
            Error::new(codes::SCENE_CASE, message).with_about(About::default().path(scene))
        };
        if !packaged {
            let exactly = if named {
                scene_files::named_exactly(root, scene)
            } else {
                Ok(())
            };
            exactly.map_err(|found| {
                found.map_or_else(|| not_found("the asset root"), |found| case(&found))
            })?;
            let canonical = |path: &Path| std::fs::canonicalize(path).ok();
            if let (Some(root), Some(file)) = (canonical(root), canonical(path))
                && !file.starts_with(root)
            {
                let message = format!(
                    "the scene {scene} is a link to {}, outside the asset root, which a package \
                     wouldn't hold",
                    file.display()
                );
                return Err(Error::new(codes::ASSET_OUTSIDE_ROOT, message));
            }
            // Check the recovery file only after resolving the requested name inside the root.
            crate::ecs::check_scene_save(path)?;
        }
        let bytes = match files.read(path, MOST + 1) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && packaged => {
                let paths = files.paths();
                let other = (paths.iter())
                    .filter_map(|other| other.strip_prefix(root).ok())
                    .map(|other| other.to_string_lossy().replace('\\', "/"))
                    .find(|other| other.to_lowercase() == scene.to_lowercase());
                return Err(match other {
                    Some(other) => case(&other),
                    None => not_found("the game's package").with_source(error),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(not_found("the asset root").with_source(error));
            }
            Err(error) => {
                let message = format!("can't read the scene {scene}");
                let about = About::default().path(scene);
                return Err(Error::new(gg_world::codes::SCENE_FILE, message)
                    .with_about(about)
                    .with_source(error));
            }
        };
        if bytes.len() as u64 > MOST {
            let message = format!("the scene {scene} is more than 16 MiB, which no change reads");
            let about = About::default().path(scene);
            return Err(Error::new(gg_world::codes::SCENE_FILE, message).with_about(about));
        }
        String::from_utf8(bytes).map_err(|error| {
            let message = format!("the scene {scene} isn't UTF-8 text");
            let about = About::default().path(scene);
            Error::new(gg_world::codes::SCENE_FILE, message)
                .with_about(about)
                .with_source(error)
        })
    }

    /// Reads each scene file in the project's scenes folders, and keeps its text.
    ///
    /// This happens in a development build that reads the disk. The text is kept like
    /// [`scene_text`](Self::scene_text) keeps it. It runs as the run starts, so each lockstep peer
    /// and a replay reads the files then, not at a tick. A file that can't be read is left for a
    /// change to name, and that change fails like `scene_text`.
    #[cfg(feature = "dev")]
    pub(crate) fn read_scenes(&mut self) {
        let _zone = gg_core::zone!();
        let Some(root) = self.project.root.clone() else {
            return;
        };
        if self.reads_package() {
            return;
        }
        let mut found = Vec::new();
        // Each folder as the disk names it, so each directory is listed once.
        let named = |folder: &PathBuf| {
            let name = assets::name_of(Some(&root), folder);
            package::inside(&name) && scene_files::named_exactly(&root, &name).is_ok()
        };
        let mut folders: Vec<PathBuf> = self
            .dev
            .folders
            .iter()
            .filter(|f| named(f))
            .cloned()
            .collect();
        while let Some(folder) = folders.pop() {
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let hidden = entry.file_name().to_string_lossy().starts_with('.');
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() && !hidden => folders.push(path),
                    Ok(kind)
                        if kind.is_file()
                            && !hidden
                            && path.extension().is_some_and(|ext| ext == "ron") =>
                    {
                        found.push(path);
                    }
                    _ => {}
                }
            }
        }
        found.sort();
        let (mut non_cell, mut cell_named) = (Vec::new(), Vec::new());
        for path in found {
            let is_cell = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(crate::cells::Cell::of_file)
                .is_some();
            if is_cell {
                cell_named.push(path);
            } else {
                non_cell.push(path);
            }
        }
        let mut cell_folders: HashSet<String> = self
            .world
            .query::<&crate::cells::Cells>()
            .map(|cells| cells.folder.clone())
            .chain(
                self.scene
                    .cells
                    .made
                    .iter()
                    .map(|(folder, _)| folder.clone()),
            )
            .collect();
        for file in &self.scene.scenes.cached {
            if let Ok(folders) = crate::ecs::cells_folders(&file.text) {
                cell_folders.extend(folders);
            }
        }
        for path in non_cell {
            let scene = assets::name_of(Some(&root), &path).to_string();
            let cached = (self.scene.scenes.cached.iter()).any(|file| file.author == scene);
            if cached || !package::inside(&scene) {
                continue;
            }
            if let Ok(text) =
                Self::read_scene_text(&self.project.files, &root, &scene, &path, false)
            {
                if let Ok(folders) = crate::ecs::cells_folders(&text) {
                    cell_folders.extend(folders);
                }
                self.scene.scenes.cache(SceneFile::new(path, scene, text));
            }
        }
        for path in cell_named {
            let scene = assets::name_of(Some(&root), &path).to_string();
            if scene
                .rsplit_once('/')
                .is_some_and(|(dir, _)| cell_folders.contains(dir))
            {
                continue;
            }
            let cached = (self.scene.scenes.cached.iter()).any(|file| file.author == scene);
            if cached || !package::inside(&scene) {
                continue;
            }
            if let Ok(text) =
                Self::read_scene_text(&self.project.files, &root, &scene, &path, false)
            {
                self.scene.scenes.cache(SceneFile::new(path, scene, text));
            }
        }
    }

    /// Runs once a tick is final, and takes the scene changes since its last run.
    ///
    /// It runs:
    ///
    /// - at once, in a run on its own, a replay, a lockstep session that predicts nothing and a
    ///   server;
    /// - in a rollback session, once the tick has run on both peers' inputs;
    /// - as such a tick starts, because the world before it is final too.
    ///
    /// It takes what changed the world's scene since it last ran ([`World::change_scene`]),
    /// logging `scene.replaced`. The new scene's file then becomes the scene file in the world
    /// (the open scene in a project's game). A development build applies saves of that file. The
    /// file takes the place of the layers' loads, whose entities went. It also logs the last change
    /// refused since, at the error level, with its code and count. A client's ticks are never
    /// final. Its server's world is.
    ///
    /// It warns `scene.as_saved` where the scene went in without its unsaved edits.
    pub(crate) fn confirm_scene(&mut self) {
        self.confirm_scene_from(None);
        self.reclaim_evicted_cells();
    }

    /// Treats the world's scene and refused changes as already confirmed.
    ///
    /// It serves a world that comes in with its scene files: from a snapshot or a lockstep host,
    /// or held aside while a copy played.
    pub(crate) fn seen_scene(&mut self) {
        self.scene.changes_seen = self.world.scene_changes();
        self.scene.refused_seen = self.world.scenes_refused();
    }

    /// Runs [`confirm_scene`](Self::confirm_scene) on `world`, a final world.
    ///
    /// For `None` it runs on the context's own world. It allocates nothing while nothing changed.
    pub(crate) fn confirm_scene_from(&mut self, world: Option<&World>) {
        let world = match world {
            Some(world) => world,
            None => &self.world,
        };
        let (changes, refused) = (world.scene_changes(), world.scenes_refused());
        if (changes, refused) == (self.scene.changes_seen, self.scene.refused_seen) {
            return;
        }
        let changed = changes != self.scene.changes_seen;
        let scene = world.scene().filter(|_| changed).map(str::to_owned);
        // A rewind takes the count back with the world: what it took back was logged.
        let last = (refused > self.scene.refused_seen)
            .then(|| world.resource::<crate::scene_change::Refused>())
            .flatten()
            .and_then(|refused| refused.last.clone());
        let times = refused.saturating_sub(self.scene.refused_seen);
        #[cfg(feature = "dev")]
        let as_saved = world.resource::<AsSaved>() == Some(&AsSaved(changes));
        (self.scene.changes_seen, self.scene.refused_seen) = (changes, refused);
        if let Some((code, refused, message)) = last {
            error!(
                code = &*code,
                scene = &*refused,
                times,
                "{message}; the world stays as it was"
            );
        }
        let Some(scene) = scene else {
            return;
        };
        info!(
            code = codes::SCENE_REPLACED.as_str(),
            scene = &*scene,
            changes,
            "The scene's entities took the place of the world's"
        );
        gg_sim::animation::warn_of_miscut(world);
        #[cfg(feature = "dev")]
        if as_saved {
            warn!(
                code = codes::SCENE_AS_SAVED.as_str(),
                scene = &*scene,
                "{scene} plays as its file has it, without its unsaved edits, because the \
                 session's joiner has only the file: `scene save` brings them to both"
            );
        }
        let file = (self.scene.scenes.cached.iter())
            .find(|file| file.author == scene)
            .cloned();
        self.scene.scenes.files.clear();
        self.scene.scenes.open = scene_files::Open {
            author: (self.project.start.is_some() && file.is_some()).then(|| scene.clone()),
            ..scene_files::Open::default()
        };
        self.scene.scenes.files.extend(file);
        #[cfg(feature = "dev")]
        {
            self.scene.scenes.changed();
            self.forget_closed_reload();
        }
    }

    /// Applies `edit`, an author's edit from outside the layers, to the world between ticks.
    ///
    /// The edit goes unrecorded, like a replay applies it ([`Stack::edit`] records it first). A
    /// script's reload goes to the [`Scripts`](crate::Scripts) that loaded the script. No author
    /// undoes a reload.
    ///
    /// Fails like [`Authors::edit`] and [`Hosts::reload`](crate::luau::Hosts::reload). Fails with
    /// `scene.bad_path` for a scene's kept text whose author isn't a scene name
    /// ([`scene_files::scene_name`]).
    pub(crate) fn apply_edit(&mut self, edit: Edit) -> Result<Done> {
        // A sand grid's cells follow from the shapes it had, and a map keeps what is drawn on it as
        // its generator changes. So a replay, which draws no frame, makes them as the run did.
        self.apply_making(edit, |world| {
            crate::tile_gen::fill(world);
            crate::sand::show(world);
        })
    }

    /// Like [`apply_edit`](Self::apply_edit), for the world in the context's place that keeps edits
    /// while a copy plays, or a scene edited in play ([`Keeper`](super::Keeper)).
    ///
    /// No tick or frame makes that world's generated maps and sand grids, so this makes those the
    /// edit needs and no others ([`Authors::maps_of`]).
    #[cfg(feature = "dev")]
    pub(crate) fn keep_edit(&mut self, edit: Edit) -> Result<Done> {
        let maps = self.scene.authors.maps_of(&self.world, &edit);
        rows::make_maps(&mut self.world, &maps);
        let done = self.apply_making(edit, |_| {});
        rows::settle_maps(&mut self.world);
        done
    }

    /// Applies `edit`, with `make` before and after an author's.
    fn apply_making(&mut self, edit: Edit, make: fn(&mut World)) -> Result<Done> {
        debug_assert!(!self.run.lent, "an edit applies between batches of ticks");
        #[cfg(feature = "dev")]
        self.scene.scenes.changed();
        match edit {
            Edit::Script { path, text } => {
                #[cfg(feature = "dev")]
                let types = self.world.types_revision();
                self.script.hosts.reload(&mut self.world, &path, text)?;
                // The world as edited takes the script's fields too. A snapshot then holds them,
                // and a restart in place doesn't warn that it added them.
                #[cfg(feature = "dev")]
                {
                    if let Some(edited) = &mut self.dev.edited {
                        self.script.hosts.migrate(&mut edited.world);
                    }
                    for kept in &mut self.dev.kept {
                        self.script.hosts.migrate(&mut kept.world);
                    }
                    if self.world.types_revision() != types {
                        self.scene.scenes.changed_under();
                    }
                    self.dev.counts.scripts += 1;
                    self.dev.advance_edit(true);
                }
                Ok(Done::Applied(Vec::new()))
            }
            Edit::Scene { path, text } => {
                // A lockstep host's edit may name a path outside the root, which the watch reads.
                if !scene_files::scene_name(&path) {
                    let message = format!(
                        "`{path}` isn't a scene file's path from the asset root, `/` between its \
                         parts, none of them empty, `.` or `..`, nor holding `\\`, `:` or a control \
                         character, so no scene change could read the text kept for it"
                    );
                    return Err(Error::new(codes::SCENE_BAD_PATH, message));
                }
                // A cell that came in from another text no longer goes out as it came.
                if let Some(cell) = self.world.cell_of_file(&path) {
                    self.world.forget_came_as(cell);
                }
                let file = scene_files::path_of(self.project.root.as_deref(), &path);
                let mut file = SceneFile::new(file, path, text);
                file.pinned = self.session.follows || self.session.networked;
                self.scene.scenes.cache(file);
                Ok(Done::Applied(Vec::new()))
            }
            // Every log goes, the authors' and any layer's. The renewed world refuses those logs,
            // so nothing is freed twice. A rewind's copies go too, as the joiner starts with none.
            // Physics is made again from the components, as the joiner makes its own.
            Edit::Renew => {
                let dropped = self.scene.authors.steppable(&self.world);
                let kept = self.scene.scenes.open.kept_gone(&self.world);
                self.scene.authors.clear(&mut self.world);
                self.world.renew();
                crate::rewind::forget(&mut self.world);
                self.world.remove_resource::<crate::Navigation>();
                crate::physics::rebuild(&mut self.world, &crate::ecs::Budget::default(), None)
                    .expect("an unbounded rebuild charges nothing, so it isn't refused");
                self.scene.scenes.open.forget_released(&self.world, &kept);
                if dropped > 0 {
                    warn!(
                        code = codes::EDITS_HISTORY_CLEARED.as_str(),
                        dropped,
                        "Dropped the {dropped} edits the authors could undo or redo, as a lockstep \
                         joiner joined, or the peers' worlds were made the same again: no log of \
                         the joiner's holds them"
                    );
                }
                Ok(Done::Applied(Vec::new()))
            }
            edit => {
                // The open scene lets go of the entities gone for good as the logs let go of
                // their IDs. A refused step may drop its edit too.
                let kept = self.scene.scenes.open.kept_gone(&self.world);
                make(&mut self.world);
                let done = self.scene.authors.edit(&mut self.world, edit);
                make(&mut self.world);
                self.scene.scenes.open.forget_released(&self.world, &kept);
                let done = done?;
                // This marks the world in the context's place. A copy's edits pass through to the
                // world as edited, and set the mark there too.
                self.scene.scenes.open.edited = true;
                Ok(done)
            }
        }
    }

    /// Runs `f` with the world as edited in the copy's place.
    ///
    /// A playing copy holds the world as edited aside ([`Stack::play`]). The swap covers that
    /// world, its authors' edits, its scene files and its open scene. What `f` logs goes unlogged,
    /// because the copy logged it already and the caller warns of what differs. Returns `None`,
    /// running nothing, while no copy plays.
    #[cfg(feature = "dev")]
    pub(crate) fn in_edited<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        let mut edited = self.dev.edited.take()?;
        self.trade(&mut edited);
        let quiet = tracing::Dispatch::none();
        let done = tracing::dispatcher::with_default(&quiet, || f(self));
        self.trade(&mut edited);
        self.dev.edited = Some(edited);
        self.share_with_all();
        Some(done)
    }

    #[cfg(feature = "dev")]
    fn trade(&mut self, edited: &mut super::Edited) {
        std::mem::swap(&mut self.world, &mut edited.world);
        std::mem::swap(&mut self.scene.authors, &mut edited.authors);
        std::mem::swap(&mut self.scene.scenes.files, &mut edited.scenes);
        std::mem::swap(&mut self.scene.scenes.cached, &mut edited.cached);
        std::mem::swap(&mut self.scene.scenes.open, &mut edited.open);
    }
}

/// The refusal of `scene` in a run without an asset root ([`App::root`]): `scene.no_root`.
pub(super) fn no_root(scene: &str) -> Error {
    let message = format!(
        "there's no asset root to find the scene {scene} under: `App::root` or `App::project` \
         gives the game one"
    );
    Error::new(codes::SCENE_NO_ROOT, message)
}

/// [`Context::drop_untimely_scene`] on `world`, wherever the tick runs.
pub(crate) fn drop_untimely_scene(world: &mut World) {
    if let Some(scene) = world.take_asked_scene() {
        warn!(
            code = codes::SCENE_NOT_IN_TICK.as_str(),
            scene = &*scene,
            "A layer asked for the scene {scene} outside its tick, where the world doesn't \
             change, so it's dropped: a layer asks in its tick, as for a command it queued"
        );
    }
    // Likewise the edits queued outside a tick, such as in `attach`: a replay wouldn't have
    // them.
    let dropped = world.drop_deferred();
    if dropped > 0 {
        warn!(
            code = codes::ECS_DEFERRED_NOT_IN_TICK.as_str(),
            edits = dropped,
            "A layer queued {dropped} deferred edits outside its tick, so they're dropped: a \
             layer queues them in its tick, or applies them with `World::apply_deferred`"
        );
    }
}
