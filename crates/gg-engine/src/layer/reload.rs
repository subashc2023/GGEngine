//! A development build's reloads of assets as their files change: what's watched, what's read.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use gg_api::asset::AssetId;
use gg_core::math::Vec2;
use gg_renderer::{Texels, Texture};
use tracing::{info, warn};

use super::Context;
#[cfg(feature = "dev")]
use super::RefusedPrefab;
#[cfg(any(doc, feature = "dev"))]
use crate::World;
use crate::assets;
use crate::audio::{Music, Sound};
use crate::codes;
#[cfg(feature = "dev")]
use crate::edits::rows::{Made, settle_maps};
use crate::font::{self, Font};
use crate::hot_reload::{Asset as HotAsset, HotReload, ReadTexture, Reloaded, Source};
use crate::image::Image;
use crate::model;
#[cfg(feature = "dev")]
use crate::scene_files::Open;
use crate::{Model, Prefab, gltf};

impl Context {
    /// When the reload thread began a look before which each watched file's change is in place.
    ///
    /// The reload thread rereads the layers' assets. A change it couldn't put in place warned why
    /// not ([`HotReload::looked_at`]). `None` in a run
    /// without the thread, or before such a look.
    #[cfg(feature = "dev")]
    pub(crate) fn assets_looked(&self) -> Option<SystemTime> {
        self.dev.hot_reload.as_ref().and_then(HotReload::looked_at)
    }

    /// Takes up the reload thread's rereads as a frame starts.
    ///
    /// It sends the reload thread the shaders added since. It puts each asset the thread read
    /// again in place of the one loaded, under the same handle
    /// ([`reload_texture`](Self::reload_texture), [`reload_model`](Self::reload_model),
    /// [`reload_font`](Self::reload_font)). It also has the texts refused that may load now offered
    /// again: those naming an asset that didn't load and whose file changed since
    /// ([`offer_refused_again`](Self::offer_refused_again)), and those that a prefab or a component
    /// type since lets load ([`retry_refused`](Self::retry_refused)), before the assets read and
    /// after them.
    ///
    /// - The next frame handed off draws a reloaded texture, model or font.
    /// - A sound's next play plays the new sound (`Sound reloaded`).
    /// - Music's next play crossfades to the new music (`Music reloaded`).
    ///
    /// `recorded` says whether a recording follows the run. It allocates nothing once the shaders
    /// are sent, unless something came back. Then it notes when the thread began the look whose
    /// rereads are all in place ([`assets_looked`](Self::assets_looked)).
    #[cfg(feature = "dev")]
    pub(crate) fn take_reloaded(&mut self, recorded: bool) {
        let changed = self.dev.unread.changed();
        if !changed.is_empty() {
            self.offer_refused_again(|name| changed.iter().any(|changed| changed == name));
        }
        self.retry_refused(recorded);
        let Some(hot_reload) = &mut self.dev.hot_reload else {
            return;
        };
        hot_reload.watch_shaders(&self.gpu.shaders);
        // Read this before taking, so everything that look sent back is taken.
        let seen = hot_reload.seen();
        while let Some(reloaded) = self.dev.hot_reload.as_ref().and_then(HotReload::take) {
            // A scene watcher can echo a save or an open. Count it only when its text differs.
            if !matches!(reloaded, Reloaded::Scene { .. }) {
                self.dev.revisions += 1;
            }
            match reloaded {
                Reloaded::Shader(compiled) => {
                    let source = compiled.source();
                    let (shader, path) = (source.name(), source.path().display());
                    let code = gg_api::events::SHADER_RELOADED;
                    info!(code, shader, path = %path, "Shader reloaded");
                    self.gpu.shaders.replace(compiled);
                }
                Reloaded::Texture {
                    texture,
                    path,
                    read,
                } => self.reload_texture(texture, &path, read),
                Reloaded::Model {
                    model,
                    path,
                    imported,
                } => self.reload_model(model, &path, imported, recorded),
                Reloaded::Font { font, path, face } => self.reload_font(font, &path, *face),
                Reloaded::Prefab { prefab, path, text } => {
                    // One whose path is its ID lost its file, which is another prefab's now.
                    if !assets::is_id(self.project.assets.prefab_path(prefab)) {
                        self.reload_prefab(prefab, &path, text, recorded);
                    }
                }
                Reloaded::Ui { ui, text } => self.reload_ui(ui, &text),
                Reloaded::Sound { sound, path, data } => {
                    let named = assets::name_of(self.project.root.as_deref(), &path);
                    let frames = data.data.num_frames();
                    self.output.audio.replace(sound, data.data, data.takes);
                    info!(
                        code = gg_api::events::SOUND_RELOADED,
                        sound = &*named,
                        frames,
                        "Sound reloaded"
                    );
                }
                Reloaded::Music {
                    music,
                    path,
                    encoded,
                } => {
                    let named = assets::name_of(self.project.root.as_deref(), &path);
                    let frames = encoded.frames;
                    self.output.audio.replace_music(music, encoded);
                    info!(
                        code = gg_api::events::MUSIC_RELOADED,
                        music = &*named,
                        frames,
                        "Music reloaded"
                    );
                }
                Reloaded::Scene {
                    author,
                    text,
                    began,
                } => self.take_scene_read(author, text, began),
                Reloaded::Cells { folder, listed } => {
                    self.scene.scenes.dev.reloaded_cells = Some((folder, listed));
                }
            }
        }
        self.retry_refused(recorded);
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            hot_reload.taken_up_to(seen);
        }
    }

    /// Offers again the texts refused that may load now
    /// ([`offer_loadable_again`](Self::offer_loadable_again)), if a prefab came or took a text or a
    /// component type was registered since the last call, and reloads each refused prefab due.
    ///
    /// That reads each refused text whole, so it's done once for all that came together. The
    /// scenes' texts then wait for [`sync_watch`](crate::scene_files::sync_watch).
    #[cfg(feature = "dev")]
    pub(crate) fn retry_refused(&mut self, recorded: bool) {
        // It ends: only a prefab that takes its text makes others due, and it's refused no more.
        loop {
            let types = self.world.types_revision();
            let registered = std::mem::replace(&mut self.dev.types_seen, types) != types;
            if std::mem::take(&mut self.dev.prefabs_came) || registered {
                self.offer_loadable_again();
            }
            let refused = &mut self.dev.refused_prefabs;
            let due: Vec<_> = refused.extract_if(.., |refused| refused.again).collect();
            if due.is_empty() {
                return;
            }
            for due in due {
                self.reload_prefab(due.prefab, &due.path, due.text, recorded);
            }
        }
    }

    /// Puts `face` in place of what `font` drew, logging `Font reloaded` (`font.reloaded`).
    ///
    /// `face` is `font` read again from `path`. A later add of its file, by any path, gives the
    /// font, as for a stand-in whose file came. A stand-in keeps its place rather than take a file
    /// outside the asset root, warning `asset.outside_root`. Text uses the new face from the next
    /// frame, its glyphs baked again as it draws them.
    #[cfg(feature = "dev")]
    pub(super) fn reload_font(&mut self, font: Font, path: &Path, face: font::Face) {
        let named = assets::name_of(self.project.root.as_deref(), path);
        let was_loaded = (self.project.loaded.fonts.values()).any(|&loaded| loaded == font);
        if !was_loaded && let Err(error) = self.within_root(&named, path) {
            let consequence = "the stand-in keeps its place";
            gg_core::log_warn!(error, font = &*named, "{error:#}; {consequence}");
            return;
        }
        self.gpu.fonts.set(font, face);
        self.ui.uis.refresh();
        if let Some(file) = assets::file_of(path) {
            self.project.loaded.fonts.entry(file).or_insert(font);
        }
        info!(
            code = gg_api::events::FONT_RELOADED,
            font = &*named,
            path = %path.display(),
            "Font reloaded"
        );
    }

    /// Puts `read`, read again from `path`, in place of `texture`'s pixels, at any size, and of its
    /// baked sheet's description.
    ///
    /// It logs `Texture reloaded` (`texture.reloaded`). A later add of its file, by any path, gives
    /// the texture, as for a stand-in whose file came. A description changed alone, as when a
    /// clip's rate changes, keeps the pixels that are drawn.
    ///
    /// - A sprite sheet's texture keeps drawing as it did rather than take another size, because
    ///   another size would move its sprites' cells: `asset.sheet_resized`.
    /// - A texture whose file was renamed to or from a map's name (`<name>.normal.png`,
    ///   `<name>.surface.png`) keeps drawing as it did, because a texture stays the kind it was
    ///   added as: `asset.texture_changed`.
    /// - A stand-in keeps its place rather than take a file outside the asset root (through `..`
    ///   or a link): `asset.outside_root`.
    /// - A stand-in for an ID was added as colors, so it takes a map's file as colors.
    /// - A texture removed since its file was read takes nothing.
    ///
    /// The image replaces any its loader was still decoding.
    #[cfg(feature = "dev")]
    pub(super) fn reload_texture(&mut self, texture: Texture, path: &Path, read: ReadTexture) {
        if self.project.assets.removed(texture) {
            return;
        }
        let named = assets::name_of(self.project.root.as_deref(), path);
        let ReadTexture {
            image: Image { size, pixels, .. },
            mut texels,
            cells,
            sha256,
        } = read;
        let loaded = self.project.loaded.textures.values();
        let was = loaded.copied().find(|&(loaded, _)| loaded == texture);
        // Only a stand-in was loaded from no file.
        if was.is_none()
            && let Err(error) = self.within_root(&named, path)
        {
            let consequence = "the stand-in keeps its place";
            gg_core::log_warn!(error, texture = &*named, "{error:#}; {consequence}");
            return;
        }
        // Only a stand-in for an ID has the ID as its path, which it keeps once its file came.
        let for_id = self.project.assets.path(texture).is_some_and(assets::is_id);
        if for_id && matches!(texels, Texels::MapLevels(_)) {
            texels = Texels::ColorLevels;
        }
        let map = match texels {
            Texels::Map(map) | Texels::MapLevels(map) | Texels::CompressedMap { map, .. } => {
                Some(map)
            }
            _ => None,
        };
        let held = self.gpu.textures.map(texture);
        if map != held {
            warn!(
                code = codes::ASSET_TEXTURE_CHANGED.as_str(),
                texture = &*named,
                "Texture `{named}` is named as {} now, where it was loaded as {}: it keeps drawing \
                 as it did until the run starts again",
                gltf::holds(map),
                gltf::holds(held)
            );
            return;
        }
        // A trimmed sheet's colors change size with its pixels, and its cells stay where they were.
        let even = match &cells {
            Some(cells) => cells.size,
            None => (self.packed_at(path, size)).map_or(size, |(_, even)| even),
        };
        if let Some((_, was)) = was
            && was != even
            && self.project.loaded.sheets.contains(&texture)
        {
            warn!(
                code = codes::ASSET_SHEET_RESIZED.as_str(),
                texture = &*named,
                "Texture `{named}` is {even:?} pixels across and down now, where it was {was:?}, \
                 but it's cut into a sprite sheet's cells, which a layer finds by its size as it \
                 adds it: it keeps drawing as it did until the run starts again"
            );
            return;
        }
        // The same colors, drawn as a sheet's already: only the description changed.
        let drawn = self.gpu.loader.loaded_sha256(texture);
        let described = cells.is_some() && self.project.assets.sheet(texture).is_some();
        if !(described && drawn.is_some() && drawn == sha256.as_deref()) {
            if let Err(error) = (self.gpu.textures).replace(&named, texture, size, pixels, texels) {
                let consequence = "the texture keeps drawing as it did";
                gg_core::log_warn!(error, texture = &*named, "{error:#}; {consequence}");
                return;
            }
            // The replacement fills the texture, so drop its pixels if they're still decoding.
            self.gpu.loader.replaced(texture, sha256);
        }
        #[expect(
            clippy::iter_over_hash_type,
            reason = "each entry is set apart from the others"
        )]
        for (loaded, was) in self.project.loaded.textures.values_mut() {
            if *loaded == texture {
                *was = even;
            }
        }
        (self.ui.uis).texture_resized(texture, Vec2::new(even[0] as f32, even[1] as f32));
        if let Some(file) = assets::file_of(path) {
            (self.project.loaded.textures)
                .entry(file)
                .or_insert((texture, even));
        }
        self.set_cells(texture, path, size, cells);
        info!(
            code = gg_api::events::TEXTURE_RELOADED,
            texture = &*named,
            path = %path.display(),
            ?size,
            "Texture reloaded"
        );
    }

    /// Puts `imported` in place of what the model drew ([`model::reload`]), logging
    /// `Model reloaded` (`model.reloaded`).
    ///
    /// `imported` is `model`'s file read again from `path`. All of it is taken. Its roots' nodes are
    /// fitted to its nodes ([`World::fit_model`]) in the world and the world as edited. A model
    /// removed since its file was read takes nothing.
    ///
    /// If the run is `recorded`, in a lockstep session or follows another, it only takes meshes and
    /// images, because those worlds change only as their run did. Then it warns
    /// `asset.model_changed` of what stays as it was until the run starts again (nodes, materials,
    /// other counts).
    #[cfg(feature = "dev")]
    fn reload_model(
        &mut self,
        model: Model,
        path: &Path,
        imported: gltf::Imported,
        recorded: bool,
    ) {
        if self.project.assets.model_removed(model) {
            return;
        }
        let named = assets::name_of(self.project.root.as_deref(), path);
        let whole = !recorded && self.session.player.is_none() && !self.session.follows;
        let was = (self.project.assets.nodes(model))
            .expect("a model loaded")
            .clone();
        let made = &mut self.project.loaded.made[model.index()];
        let stores = model::Stores {
            meshes: &mut self.gpu.meshes,
            shaders: &mut self.gpu.shaders,
            textures: &mut self.gpu.textures,
            materials: &mut self.gpu.materials,
        };
        let replaced = imported.images.len().min(made.images.len());
        let reloaded = model::reload(&named, imported, made, &was, whole, stores);
        let (nodes, kept, added) = match reloaded {
            Ok(reloaded) => reloaded,
            Err(error) => {
                gg_core::log_warn!(
                    error,
                    model = &*named,
                    "{error:#}; the model keeps drawing as it did"
                );
                return;
            }
        };
        // The replaced images fill these textures, so drop their pixels if they're still decoding.
        let made = &self.project.loaded.made[model.index()];
        let images = made.images[..replaced].iter().map(|&(image, _)| image);
        for image in images.chain(made.spreads.iter().map(|&(_, spread)| spread)) {
            self.gpu.loader.forget(image);
        }
        self.add_assets(|assets| {
            let (name, at) = (assets.model_name(model), assets.model_path(model));
            let images: Vec<_> = (added.iter())
                .map(|&(i, image)| {
                    (
                        image,
                        format!("{at}#{i}").into(),
                        format!("{name}#{i}").into(),
                    )
                })
                .collect();
            for (image, path, name) in images {
                assets.add_texture(image, path, name);
            }
        });
        if !whole && !kept.is_empty() {
            warn!(
                code = codes::ASSET_MODEL_CHANGED.as_str(),
                model = &*named,
                "Model `{named}` reloaded its meshes and images, but its {} changed too, which the \
                 entities spawned from it keep as they were until the run starts again, as the run \
                 is recorded or in a lockstep session",
                kept.join(" and ")
            );
            return;
        }
        if nodes != was {
            self.add_assets(|assets| assets.set_nodes(model, nodes));
            self.world.fit_model(model, &was);
            if let Some(edited) = &mut self.dev.edited {
                edited.world.fit_model(model, &was);
            }
            for kept in &mut self.dev.kept {
                kept.world.fit_model(model, &was);
            }
            self.dev.advance_edit(true);
        }
        info!(
            code = gg_api::events::MODEL_RELOADED,
            model = &*named,
            path = %path.display(),
            "Model reloaded"
        );
    }

    /// Puts `text` in place of what `prefab` held, logging `Prefab reloaded`.
    ///
    /// `text` is `prefab`'s file read again from `path`. Every instance, in the world, the world as
    /// edited and the kept scenes, takes what changed ([`World::refit_prefab`]).
    ///
    /// - Where the run is `recorded`, in a lockstep session or follows another, the prefab keeps
    ///   what it held, warning `asset.prefab_changed`.
    /// - What the text names is loaded first.
    /// - Text that doesn't load into the world (an unknown type, a prefab that links it) warns
    ///   with its error's code. The prefab and its instances stay as they were. The text is kept
    ///   for once it may load ([`offer_refused_again`](Self::offer_refused_again)).
    /// - Once it takes the text, scene files and prefabs refused for it are offered again
    ///   ([`retry_refused`](Self::retry_refused)).
    #[cfg(feature = "dev")]
    pub(crate) fn reload_prefab(
        &mut self,
        prefab: Prefab,
        path: &Path,
        text: String,
        recorded: bool,
    ) {
        let named = assets::name_of(self.project.root.as_deref(), path);
        if recorded || self.session.player.is_some() || self.session.follows {
            warn_kept(&named);
            return;
        }
        let refused = &mut self.dev.refused_prefabs;
        refused.retain(|refused| refused.prefab != prefab);
        if self
            .project
            .assets
            .prefab_text(prefab)
            .is_some_and(|was| **was == *text)
        {
            return;
        }
        let text: Arc<str> = text.into();
        match self.refit_prefabs(&[(prefab, Arc::clone(&text))]) {
            Ok(()) => info!(
                code = gg_api::events::PREFAB_RELOADED,
                prefab = &*named,
                "Prefab reloaded"
            ),
            Err(error) => {
                gg_core::log_warn!(
                    error,
                    prefab = &*named,
                    "{error:#}; the prefab and its instances stay as they were"
                );
                self.dev.refused_prefabs.push(RefusedPrefab {
                    prefab,
                    path: path.to_owned(),
                    text: text.to_string(),
                    again: false,
                });
                // What the text names may have come with it.
                self.ask_assets();
            }
        }
    }

    /// Puts each text of `texts` in place of what its prefab held, in every world, or none of them
    /// ([`reload_prefab`](Self::reload_prefab)).
    ///
    /// Fails like [`World::refits_all`], changing nothing.
    #[cfg(feature = "dev")]
    fn refit_prefabs(&mut self, texts: &[(Prefab, Arc<str>)]) -> gg_core::Result<()> {
        for (_, text) in texts {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a text that doesn't load is refused below"
            )]
            let _ = self.load_scene_assets(text);
        }
        // Find each world's refits before any takes them.
        let refits = self.world.refits_all(texts)?;
        let edited_refits = self.dev.edited.as_ref();
        let edited_refits = edited_refits.map(|edited| edited.world.refits_all(texts));
        let edited_refits = edited_refits.transpose()?;
        let kept_refits = self
            .dev
            .kept
            .iter()
            .map(|kept| kept.world.refits_all(texts));
        let kept_refits = kept_refits.collect::<gg_core::Result<Vec<_>>>()?;
        // What a generator or shapes made, and the text no longer makes, is then in no file.
        let take = |world: &mut World, open: &mut Open, refits| {
            let made = Made::of(world);
            world.refit_prefab(refits);
            open.edited |= made.left_in(world);
        };
        take(&mut self.world, &mut self.scene.scenes.open, refits);
        if let (Some(edited), Some(refits)) = (&mut self.dev.edited, edited_refits) {
            take(&mut edited.world, &mut edited.open, refits);
            settle_maps(&mut edited.world);
        }
        for (kept, refits) in self.dev.kept.iter_mut().zip(kept_refits) {
            take(&mut kept.world, &mut kept.open, refits);
            settle_maps(&mut kept.world);
        }
        // What the scenes hold may differ from their files now, and a file may name what's gone.
        self.scene.scenes.changed_under();
        self.add_assets(|assets| {
            for (prefab, text) in texts {
                assets.set_prefab_text(*prefab, Arc::clone(text));
            }
        });
        self.dev.advance_edit(true);
        self.dev.prefabs_came = true;
        Ok(())
    }

    /// Has each prefab whose text the snapshot's run `held`, by path, hold that, and returns those
    /// whose files hold another text, with that text, or `None` where the file doesn't load.
    ///
    /// So the worlds, scenes and logs a restore reads find the prefabs that made their instances.
    /// [`take_prefabs`](Self::take_prefabs) then has the instances take the files' texts. A
    /// stand-in, for a file that doesn't load, is watched from here on like any other prefab.
    #[cfg(feature = "dev")]
    pub(crate) fn hold_prefabs(
        &mut self,
        held: &[(String, String)],
    ) -> Vec<(Prefab, Option<Arc<str>>)> {
        let mut changed = Vec::new();
        for (path, was) in held {
            let assets = &self.project.assets;
            let Some(prefab) = assets.prefab(path) else {
                continue;
            };
            let now = assets.prefab_text(prefab).cloned();
            if now.as_deref() == Some(was) {
                continue;
            }
            if now.is_none() {
                let name = assets.prefab_name(prefab).to_owned();
                let file = crate::scene_files::path_of(self.project.root.as_deref(), path);
                self.watch_prefab(prefab, path, &file, SystemTime::UNIX_EPOCH, &name);
            }
            self.add_assets(|assets| assets.set_prefab_text(prefab, was.as_str().into()));
            changed.push((prefab, now));
        }
        changed
    }

    /// Has each loaded prefab go on with what it held, `held` by path, as a lockstep peer restarts
    /// in place: both peers do, and no instance changes. It warns `asset.prefab_changed` of each
    /// whose file holds another text or doesn't load.
    ///
    /// One whose text no longer loads in this build takes its file's, if that loads.
    #[cfg(feature = "dev")]
    pub(crate) fn keep_prefabs(&mut self, held: &[(String, String)]) {
        for (prefab, now) in self.hold_prefabs(held) {
            let was = self.project.assets.prefab_text(prefab).expect("just held");
            match now {
                Some(now) if self.world.scene_loads(was).is_err() => {
                    self.add_assets(|assets| assets.set_prefab_text(prefab, now));
                }
                _ => warn_kept(self.project.assets.prefab_path(prefab)),
            }
        }
    }

    /// Has instances take their prefabs' files' texts, `changed` since the snapshot restored
    /// ([`hold_prefabs`](Self::hold_prefabs)), like [`reload_prefab`](Self::reload_prefab).
    ///
    /// They take all at once, because one may need another. Where one doesn't load, the others
    /// take what they can without it, and it warns with its error's code. It keeps what the
    /// snapshot held, even if this build can't load that, because its instances were made from it.
    /// So they take what changed once its file loads.
    #[cfg(feature = "dev")]
    pub(crate) fn take_prefabs(&mut self, changed: Vec<(Prefab, Option<Arc<str>>)>) {
        let changed = changed.into_iter();
        let mut changed: Vec<_> = changed.filter_map(|(of, now)| Some((of, now?))).collect();
        if changed.is_empty() {
            return;
        }
        let taken = |cx: &Self, prefab| {
            info!(
                code = gg_api::events::PREFAB_RELOADED,
                prefab = cx.project.assets.prefab_path(prefab),
                "Prefab changed since the snapshot, and its instances took the change"
            );
        };
        if self.refit_prefabs(&changed).is_ok() {
            changed.iter().for_each(|&(prefab, _)| taken(self, prefab));
            return;
        }
        let mut refused = Vec::new();
        let mut before = usize::MAX;
        while changed.len() < before {
            before = changed.len();
            refused.clear();
            changed.retain(|one| match self.refit_prefabs(std::slice::from_ref(one)) {
                Ok(()) => {
                    taken(self, one.0);
                    false
                }
                Err(error) => {
                    refused.push(error);
                    true
                }
            });
        }
        for ((prefab, text), error) in changed.into_iter().zip(refused) {
            let author = self.project.assets.prefab_path(prefab);
            gg_core::log_warn!(
                error,
                prefab = author,
                "{error:#}; the prefab changed since the snapshot, and its instances stay as the \
                 snapshot held them"
            );
            self.dev.refused_prefabs.push(RefusedPrefab {
                prefab,
                path: crate::scene_files::path_of(self.project.root.as_deref(), author),
                text: text.to_string(),
                again: false,
            });
        }
    }

    /// Like [`watch_texture`](Self::watch_texture), for the UI file or theme of watch `watch`
    /// ([`Uis::take_unwatched`](crate::game_ui::Uis::take_unwatched)).
    #[cfg(feature = "dev")]
    pub(super) fn watch_ui(
        &mut self,
        watch: usize,
        name: &str,
        path: &Path,
        read_at: SystemTime,
        named: &str,
    ) {
        let id = named
            .parse::<AssetId>()
            .ok()
            .filter(|_| assets::is_id(named));
        let (id, at) = self.followed(id, path);
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            let source = Source::Ui {
                ui: watch,
                name: name.to_owned(),
                path: path.to_owned(),
                read_at,
            };
            hot_reload.watch(source, id, at);
        }
    }

    /// Like [`watch_texture`](Self::watch_texture), for `prefab`.
    #[cfg(feature = "dev")]
    pub(super) fn watch_prefab(
        &mut self,
        prefab: Prefab,
        name: &str,
        path: &Path,
        read_at: SystemTime,
        named: &str,
    ) {
        let id = named
            .parse::<AssetId>()
            .ok()
            .filter(|_| assets::is_id(named));
        let (id, at) = self.followed(id, path);
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            let source = Source::Prefab {
                prefab,
                name: name.to_owned(),
                path: path.to_owned(),
                read_at,
            };
            hot_reload.watch(source, id, at);
        }
    }

    /// Has the reload thread, if there is one, watch `texture`.
    ///
    /// `texture` was loaded as `name` from `path` by a read begun at `read_at`. The thread follows
    /// the file as it's renamed or moved ([`followed`](Self::followed)), by its asset ID if
    /// `named` is one.
    #[cfg(feature = "dev")]
    pub(super) fn watch_texture(
        &mut self,
        texture: Texture,
        name: &str,
        path: &Path,
        read_at: SystemTime,
        named: &str,
    ) {
        let id = named
            .parse::<AssetId>()
            .ok()
            .filter(|_| assets::is_id(named));
        let (id, at) = self.followed(id, path);
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            let source = Source::Texture {
                texture,
                name: name.to_owned(),
                path: path.to_owned(),
                read_at,
            };
            hot_reload.watch(source, id, at);
        }
    }

    /// Has the reload thread put the file of asset ID `name` in place of the stand-in `texture`.
    ///
    /// It does so only if `name` is an asset ID and there is a reload thread, once a file has
    /// that ID.
    #[cfg(feature = "dev")]
    pub(super) fn watch_for(&mut self, texture: Texture, name: &str) {
        let id = name.parse::<AssetId>().ok().filter(|_| assets::is_id(name));
        if let (Some(hot_reload), Some(id)) = (&mut self.dev.hot_reload, id) {
            hot_reload.watch_for(HotAsset::Texture(texture), name, id);
        }
    }

    /// Like [`watch_texture`](Self::watch_texture), for `model`, loaded as `name` from `path`.
    ///
    /// `path` resolved to `file`. The read at `read_at` read `files`.
    #[cfg(feature = "dev")]
    pub(super) fn watch_model(
        &mut self,
        model: Model,
        file: &Path,
        name: &str,
        path: &Path,
        files: Vec<PathBuf>,
        read_at: SystemTime,
    ) {
        let (id, at) = self.followed(self.asset_id(path, Some(file)), path);
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            let source = Source::Model {
                model,
                name: name.to_owned(),
                path: path.to_owned(),
                files,
                read_at,
            };
            hot_reload.watch(source, id, at);
        }
    }

    /// Like [`watch_texture`](Self::watch_texture), for `font`.
    #[cfg(feature = "dev")]
    pub(super) fn watch_font(
        &mut self,
        font: Font,
        name: &str,
        path: &Path,
        read_at: SystemTime,
        named: &str,
    ) {
        let id = named
            .parse::<AssetId>()
            .ok()
            .filter(|_| assets::is_id(named));
        let (id, at) = self.followed(id, path);
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            let source = Source::Font {
                font,
                name: name.to_owned(),
                path: path.to_owned(),
                read_at,
            };
            hot_reload.watch(source, id, at);
        }
    }

    /// Like [`watch_texture`](Self::watch_texture), for `sound`, by its path only, because no asset
    /// ID names a sound. `files` is what its load read, its own first: a sound file's recordings
    /// follow.
    #[cfg(feature = "dev")]
    pub(super) fn watch_sound(
        &mut self,
        sound: Sound,
        name: &str,
        path: &Path,
        files: Vec<PathBuf>,
        read_at: SystemTime,
    ) {
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            let source = Source::Sound {
                sound,
                name: name.to_owned(),
                path: path.to_owned(),
                files,
                read_at,
            };
            hot_reload.watch(source, None, None);
        }
    }

    /// Like [`watch_texture`](Self::watch_texture), for `music`, by its path only, because no asset
    /// ID names music.
    #[cfg(feature = "dev")]
    pub(super) fn watch_music(
        &mut self,
        music: Music,
        name: &str,
        path: &Path,
        read_at: SystemTime,
    ) {
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            let source = Source::Music {
                music,
                name: name.to_owned(),
                path: path.to_owned(),
                read_at,
            };
            hot_reload.watch(source, None, None);
        }
    }

    /// Has the reload thread bake the file of asset ID `name` in place of the stand-in `font`.
    ///
    /// It does so only if `name` is an asset ID and there is a reload thread, once a file has
    /// that ID.
    #[cfg(feature = "dev")]
    pub(super) fn watch_font_for(&mut self, font: Font, name: &str) {
        let id = name.parse::<AssetId>().ok().filter(|_| assets::is_id(name));
        if let (Some(hot_reload), Some(id)) = (&mut self.dev.hot_reload, id) {
            hot_reload.watch_for(HotAsset::Font(font), name, id);
        }
    }

    /// What the reload thread follows the file at `path` by, as it's renamed or moved.
    ///
    /// See [`HotReload::watch`]. It's the file's asset ID `id`, if it has one, and its path from
    /// the asset root. That path is the asset database's by that ID, else as `path` gives it, else
    /// as the OS resolves it. So the database can give a new file an ID later. The path is none
    /// outside the root.
    #[cfg(feature = "dev")]
    fn followed(&self, id: Option<AssetId>, path: &Path) -> (Option<AssetId>, Option<Arc<str>>) {
        let by_id = id
            .and_then(|id| self.project.assets.catalog().path(id))
            .map(Arc::from);
        let at = by_id.or_else(|| {
            let root = self.project.root.as_deref()?;
            let spelled = path
                .strip_prefix(root)
                .ok()
                .map(|within| assets::name_of(None, within));
            spelled.or_else(|| {
                let within = assets::file_of(path)?;
                Some(assets::name_of(
                    None,
                    within.strip_prefix(assets::file_of(root)?).ok()?,
                ))
            })
        });
        (id, at)
    }
}

/// Warns that prefab `named`'s file changed, and that this run takes no such change.
#[cfg(feature = "dev")]
fn warn_kept(named: &str) {
    warn!(
        code = codes::ASSET_PREFAB_CHANGED.as_str(),
        prefab = named,
        "Prefab `{named}` changed, which its instances keep as they were until the run starts \
         again, as the run is recorded or in a lockstep session"
    );
}
