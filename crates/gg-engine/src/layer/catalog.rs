//! A development build's asset database: scanning the asset root, and the thread keeping it.

use std::path::PathBuf;
use std::sync::Arc;
#[cfg(feature = "dev")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use gg_api::asset::{AssetId, AssetKind};

use super::Context;
use crate::Prefab;
use crate::asset_watch::AssetWatch;
use crate::assets::{self, Catalog, Prints};
use crate::hot_reload::HotReload;

/// How many times a context's asset database has changed in this process.
///
/// It's the process's rather than a context's, so that it only grows across a restart in place,
/// whose new context scans afresh. A client of the view lists the assets again as it moves
/// ([`gg_api::view::Writer::set_asset_changes`]).
#[cfg(feature = "dev")]
static CATALOG_CHANGES: AtomicU64 = AtomicU64::new(0);

/// Whether `catalog`'s last scan found the file of the asset that text names `name`.
///
/// The name is the asset's ID or path, or its model's with `#` and its place for a model's image.
#[cfg(feature = "dev")]
fn finds(catalog: &Catalog, name: &str) -> bool {
    let name = name.split_once('#').map_or(name, |(model, _)| model);
    let id = name.parse().ok().filter(|_| assets::is_id(name));
    let path = id.map_or(Some(name), |id| catalog.path(id));
    path.is_some_and(|path| catalog.present(path))
}

impl Context {
    /// Scans the assets under the app's root ([`assets::scan`]) for the worlds to share.
    ///
    /// Missing ID files are written if `writes`, else warned of. Callers are a test's context with
    /// a root, and the tool API in a run that no thread watches. A context without a root scans
    /// nothing. A context reading a package scans nothing, because the package's assets have their
    /// IDs. An asset takes its database ID as it's added, or by the scan that finds an ID file that
    /// came later.
    ///
    /// Each scan walks the root, reads every ID file and clones the catalog on the main thread.
    /// That costs O(files + assets), about 70 ms for 1,000 assets on Windows. ID files just copied
    /// in take a few milliseconds each on first read. Each ID file written is flushed, about 6 ms
    /// each.
    #[cfg(feature = "dev")]
    pub(crate) fn scan_assets(&mut self, writes: bool) {
        self.scan_with(&mut Prints::default(), writes);
    }

    /// Like [`scan_assets`](Self::scan_assets), pairing renames by `prints`.
    #[cfg(feature = "dev")]
    fn scan_with(&mut self, prints: &mut Prints, writes: bool) {
        // A run from a package reads its files and its assets' IDs only from the package.
        let Some(root) = (self.project.root.as_deref()).filter(|_| !self.reads_package()) else {
            return;
        };
        let _zone = gg_core::zone!();
        if let Some(catalog) = assets::scan(self.project.assets.catalog(), root, prints, writes) {
            self.set_catalog(catalog);
        }
    }

    /// Has the worlds share `catalog`, a scan's database.
    ///
    /// The reload thread then follows each texture, model, font and prefab whose file moved since
    /// ([`HotReload::follow`]). What was refused for want of an asset found since is offered again
    /// ([`offer_refused_again`](Self::offer_refused_again)). Each asset whose ID file came since it
    /// loaded goes by its ID ([`name_by_ids`](Self::name_by_ids)). A scene's file that names a
    /// moved asset by its old path no longer loads.
    #[cfg(feature = "dev")]
    fn set_catalog(&mut self, catalog: Catalog) {
        // Replays and joiners take their paths from the other run.
        let mut moved = std::collections::HashMap::new();
        if self.dev.given.is_none()
            && let Some(root) = &self.project.root
        {
            let assets = &self.project.assets;
            for (name, path) in assets.named_from((0, 0, 0, 0)) {
                let (base, image) = name
                    .split_once('#')
                    .map_or((name, None), |(n, i)| (n, Some(i)));
                let Ok(id) = base.parse() else { continue };
                let Some(to) = catalog.path(id) else {
                    continue;
                };
                // Keep the spelling the layer gave (such as `./`) until the file moves.
                if assets.catalog().path(id) != Some(to) {
                    let now = image.map_or_else(|| Arc::from(to), |i| format!("{to}#{i}").into());
                    moved.insert(Arc::from(path), now);
                }
            }
            if !moved.is_empty() {
                self.project.loaded.follow(assets, &moved, root);
            }
        }
        // Let go of before `add_assets`, which copies the assets if they're shared.
        let before = Arc::clone(&self.project.assets);
        self.offer_refused_again(|name| finds(&catalog, name) && !finds(before.catalog(), name));
        drop(before);
        self.add_assets(|assets| {
            if !moved.is_empty() {
                assets.follow_paths(&moved, |line| crate::snapshot::repointed(line, &moved));
            }
            assets.set_catalog(catalog);
        });
        if !moved.is_empty() {
            self.scene.scenes.changed_under();
        }
        self.name_by_ids();
        CATALOG_CHANGES.fetch_add(1, Ordering::Relaxed);
        let catalog = self.project.assets.catalog();
        self.ui.uis.follow(|asset| {
            let id = asset
                .parse::<AssetId>()
                .ok()
                .filter(|_| assets::is_id(asset))?;
            catalog.path(id).map(Arc::from)
        });
        if let (Some(hot_reload), Some(root)) = (&mut self.dev.hot_reload, &self.project.root) {
            hot_reload.follow(self.project.assets.catalog(), root);
        }
    }

    /// Starts the asset threads and scans the assets, as a run starts, before the layers load:
    ///
    /// 1. If a tool API `serves` the run, starts `hot_reload`'s thread. The thread reloads the
    ///    layers' shaders, textures, models, fonts, prefabs, sounds and music as their files
    ///    change. Warns if it can't start.
    /// 2. Scans the assets ([`scan_assets`](Self::scan_assets)). ID files left behind by renames
    ///    since the last run move beside their assets, by the cache's prints
    ///    ([`assets::scanned`]).
    /// 3. If the API serves the run, starts `asset_watch`'s thread, which keeps the database from
    ///    then on. If it can't start, warns, and the API's `assets` scans on the main thread.
    ///
    /// A context without a root scans nothing. A run reading its package scans nothing and
    /// reloads nothing.
    #[cfg(feature = "dev")]
    pub(crate) fn start_assets(&mut self, serves: bool, writes: bool) {
        if self.reads_package() {
            return;
        }
        if serves {
            match HotReload::start() {
                Ok(hot_reload) => self.dev.hot_reload = Some(hot_reload),
                Err(error) => gg_core::log_warn!(
                    error,
                    "{error:#}; assets don't reload as their files change"
                ),
            }
        }
        let Some(root) = self.project.root.clone() else {
            return;
        };
        let cache = self.dev.asset_cache.clone().filter(|_| writes);
        let mut prints = match &cache {
            Some(cache) => Prints::read(cache, &root),
            None => Prints::default(),
        };
        let scanned = SystemTime::now();
        self.scan_with(&mut prints, writes);
        if !serves {
            return;
        }
        let catalog = self.project.assets.catalog().clone();
        match AssetWatch::start(root, (catalog, scanned), prints, writes, cache) {
            Ok(watch) => self.dev.asset_watch = Some(watch),
            Err(error) => gg_core::log_warn!(
                error,
                "{error:#}; the tool API's `assets` scans the asset root itself"
            ),
        }
    }

    /// Takes the watching thread's database, if changed, for the worlds to share.
    ///
    /// Runs as a frame starts, before the tool API's requests.
    #[cfg(feature = "dev")]
    pub(crate) fn take_assets(&mut self) {
        let catalog = self.dev.asset_watch.as_mut().and_then(AssetWatch::take);
        if let Some(catalog) = catalog {
            self.set_catalog(catalog);
        }
    }

    /// Whether a thread watches the asset root.
    #[cfg(feature = "dev")]
    pub(crate) fn watches_assets(&self) -> bool {
        self.dev.asset_watch.is_some()
    }

    /// Asks the watching thread to look now, for the tool API's `assets`.
    ///
    /// Returns the look's number, or `None` if no thread watches.
    /// [`assets_answered`](Self::assets_answered) reaches that number once the look is taken.
    #[cfg(feature = "dev")]
    pub(crate) fn ask_assets(&self) -> Option<u64> {
        self.dev.asset_watch.as_ref().map(AssetWatch::ask)
    }

    /// The number of the last look taken; those up to it are answered.
    #[cfg(feature = "dev")]
    pub(crate) fn assets_answered(&self) -> u64 {
        self.dev
            .asset_watch
            .as_ref()
            .map_or(u64::MAX, AssetWatch::answered)
    }

    /// When the watching thread's last scan taken began: what was saved before is in the database.
    ///
    /// `None` if no thread watches.
    #[cfg(feature = "dev")]
    pub(crate) fn assets_scanned(&self) -> Option<SystemTime> {
        let watch = self.dev.asset_watch.as_ref();
        watch.and_then(AssetWatch::scanned)
    }

    /// How many times an asset database has changed in this process ([`CATALOG_CHANGES`]).
    ///
    /// Each scan that changed the database counts, and each asset bound as it's written.
    #[cfg(feature = "dev")]
    pub(crate) fn asset_changes(&self) -> u64 {
        CATALOG_CHANGES.load(Ordering::Relaxed)
    }

    /// The asset database, as the last scan left it.
    #[cfg(feature = "dev")]
    pub(crate) fn catalog(&self) -> &Catalog {
        self.project.assets.catalog()
    }

    /// Binds the `kind` asset just written at `path`, with ID `id`, into the database
    /// ([`Catalog::bind`]).
    ///
    /// Also asks the watching thread to look, so the thread's copy binds the asset too.
    #[cfg(feature = "dev")]
    pub(crate) fn bind_asset(&mut self, path: Arc<str>, kind: AssetKind, id: AssetId) {
        self.add_assets(|assets| assets.bind(path, kind, id));
        CATALOG_CHANGES.fetch_add(1, Ordering::Relaxed);
        self.ask_assets();
    }

    /// Adds the prefab of `text`, just written to a new file at `path`.
    ///
    /// `path` is from the asset root, `/` separated. `name` is the prefab's asset ID, else its
    /// path. The prefab is watched, like [`add_prefab`](Self::add_prefab). It's always a new
    /// prefab: a prefab loaded from a file there before and deleted since is named by neither
    /// `path` nor the file. That one goes by its ID, as its path too, and keeps its text through
    /// restarts. If it has no ID, its instances take the new text.
    #[cfg(feature = "dev")]
    pub(crate) fn add_saved_prefab(&mut self, path: &str, name: &str, text: String) -> Prefab {
        // The file holds the text now: a read begun now would give the text.
        let read_at = SystemTime::now();
        let file = match &self.project.root {
            Some(root) => root.join(path),
            None => PathBuf::from(path),
        };
        let text: Arc<str> = text.into();
        let (path, name): (Arc<str>, Arc<str>) = (path.into(), name.into());
        let (held, named) = (Arc::clone(&text), name.clone());
        let assets = &self.project.assets;
        let gone = assets.prefab(&path).map(|gone| assets.prefab_name(gone));
        if let (Some(gone), Some(root)) = (gone, &self.project.root) {
            // A snapshot tells prefabs apart by their paths.
            let moved = std::collections::HashMap::from([(Arc::clone(&path), gone.into())]);
            self.project.loaded.follow(assets, &moved, root);
            let repoint = |line: &str| crate::snapshot::repointed(line, &moved);
            self.add_assets(|assets| assets.follow_paths(&moved, repoint));
        }
        let prefab = self.add_assets(|assets| assets.add_saved_prefab(path.clone(), named, held));
        // A scene's file that names `path` loads by this text now.
        self.scene.scenes.changed_under();
        self.watch_prefab(prefab, &path, &file, read_at, &name);
        if let Some(resolved) = self.project.files.file_of(&file) {
            self.project.loaded.prefabs.insert(resolved, prefab);
        }
        self.added("prefab", &path);
        // What its text names is loaded already, by the entities it was saved from.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the entities it was saved from loaded what it names"
        )]
        let _ = self.load_scene_assets(&text);
        prefab
    }

    /// Whether a layer added the file at `path` from the root and hasn't removed it, and the
    /// digest of any texture bytes accepted.
    ///
    /// The layer may have added it by any form of its path, as a texture, sprite sheet, model,
    /// font, prefab or UI. Also true if a texture, model or UI that the file's asset ID names is
    /// loaded, such as one loaded before a rename. Resolving the file takes about 0.1 ms on
    /// Windows.
    #[cfg(feature = "dev")]
    pub(crate) fn loaded_asset(&self, path: &str) -> (bool, Option<&str>) {
        let file =
            (self.project.root.as_deref()).and_then(|root| assets::file_of(&root.join(path)));
        let loaded = &self.project.loaded;
        let assets = &self.project.assets;
        let id = assets.catalog().id(path).map(|id| id.to_string());
        let by_id = id.as_deref().and_then(|id| assets.live_texture(id));
        let by_file = file
            .as_ref()
            .and_then(|file| loaded.textures.get(file))
            .map(|&(texture, _)| texture);
        if let Some(texture) = by_id.or(by_file) {
            // A rename can leave the old path bound to a different texture.
            if by_file.is_some_and(|other| other != texture)
                || assets
                    .name(texture)
                    .is_some_and(|name| assets::is_id(name) && id.as_deref() != Some(name))
            {
                return (true, None);
            }
            return (true, self.gpu.loader.loaded_sha256(texture));
        }
        let by_file = file.as_ref().is_some_and(|file| {
            loaded.models.contains_key(file)
                || loaded.fonts.contains_key(file)
                || loaded.prefabs.contains_key(file)
        });
        let by_id = (id.as_deref()).is_some_and(|id| assets.live_model(id).is_some());
        let ui = || (self.ui.uis).file_of(id.as_deref().unwrap_or(path), file.as_deref());
        (by_file || by_id || ui().is_some(), None)
    }
}
