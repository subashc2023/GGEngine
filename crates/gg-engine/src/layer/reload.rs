//! A development build's reloads of assets as their files change: what's watched, what's read.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use gg_api::asset::AssetId;
use gg_core::math::Vec2;
use gg_renderer::{Mipmaps, Texels, Texture};
use tracing::{info, warn};

use super::Context;
#[cfg(doc)]
use crate::World;
use crate::assets;
use crate::audio::{Music, Sound};
use crate::font::{self, Font};
use crate::game_ui;
use crate::hot_reload::{Asset as HotAsset, HotReload, Reloaded, Source};
use crate::image::Image;
use crate::model;
use crate::{Prefab, gltf};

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
    /// [`reload_font`](Self::reload_font)).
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
        let Some(hot_reload) = &mut self.dev.hot_reload else {
            return;
        };
        hot_reload.watch_shaders(&self.shaders);
        // Read this before taking, so everything that look sent back is taken.
        let seen = hot_reload.seen();
        while let Some(reloaded) = self.dev.hot_reload.as_ref().and_then(HotReload::take) {
            match reloaded {
                Reloaded::Shader(compiled) => {
                    let source = compiled.source();
                    let (shader, path) = (source.name(), source.path().display());
                    let code = gg_api::events::SHADER_RELOADED;
                    info!(code, shader, path = %path, "Shader reloaded");
                    self.shaders.replace(compiled);
                }
                Reloaded::Texture {
                    texture,
                    path,
                    image,
                } => self.reload_texture(texture, &path, image),
                Reloaded::Model {
                    file,
                    path,
                    imported,
                } => self.reload_model(&file, &path, imported, recorded),
                Reloaded::Font { font, path, bake } => self.reload_font(font, &path, *bake),
                Reloaded::Prefab { prefab, path, text } => {
                    self.reload_prefab(prefab, &path, text, recorded);
                }
                Reloaded::Ui { ui, path, document } => self.reload_ui(ui, &path, document),
                Reloaded::Sound { sound, path, data } => {
                    let named = assets::name_of(self.root.as_deref(), &path);
                    let frames = data.data.num_frames();
                    self.audio.replace(sound, data.data, data.takes);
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
                    let named = assets::name_of(self.root.as_deref(), &path);
                    let frames = encoded.frames;
                    self.audio.replace_music(music, encoded);
                    info!(
                        code = gg_api::events::MUSIC_RELOADED,
                        music = &*named,
                        frames,
                        "Music reloaded"
                    );
                }
            }
        }
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            hot_reload.taken_up_to(seen);
        }
    }

    /// Puts `bake` in place of what `font` drew, at any size, logging `Font reloaded`
    /// (`font.reloaded`).
    ///
    /// `bake` is `font` baked again from `path`. A later add of its file, by any path, gives the
    /// font, as for a stand-in whose file came. A stand-in keeps its place rather than take a file
    /// outside the asset root, warning `asset.outside_root`. Text uses the new bake from the next
    /// frame.
    #[cfg(feature = "dev")]
    pub(super) fn reload_font(&mut self, font: Font, path: &Path, bake: font::Bake) {
        let named = assets::name_of(self.root.as_deref(), path);
        let was_loaded = self.loaded.fonts.values().any(|&loaded| loaded == font);
        if !was_loaded && let Err(error) = self.within_root(&named, path) {
            let consequence = "the stand-in keeps its place";
            warn!(
                code = error.code(),
                font = &*named,
                "{error:#}; {consequence}"
            );
            return;
        }
        let font::Bake {
            size,
            pixels,
            baked,
        } = bake;
        let field = self.fonts.field(font);
        let replaced = (self.textures).replace(&named, field, size, pixels, Texels::Data);
        if let Err(error) = replaced {
            let consequence = "the font keeps drawing as it did";
            warn!(
                code = error.code(),
                font = &*named,
                "{error:#}; {consequence}"
            );
            return;
        }
        self.fonts.set(font, baked);
        self.uis.font_changed(font);
        if let Some(file) = assets::file_of(path) {
            self.loaded.fonts.entry(file).or_insert(font);
        }
        info!(
            code = gg_api::events::FONT_RELOADED,
            font = &*named,
            path = %path.display(),
            ?size,
            "Font reloaded"
        );
    }

    /// Puts `image`, read again from `path`, in place of `texture`'s pixels, at any size.
    ///
    /// It logs `Texture reloaded` (`texture.reloaded`). A later add of its file, by any path, gives
    /// the texture, as for a stand-in whose file came. A baked sheet's description beside it is
    /// read again too, which a bake writes with it; a description changed alone waits for its
    /// colors.
    ///
    /// - A sprite sheet's texture keeps drawing as it did rather than take another size, because
    ///   another size would move its sprites' cells: `asset.sheet_resized`.
    /// - A stand-in keeps its place rather than take a file outside the asset root (through `..`
    ///   or a link): `asset.outside_root`.
    /// - A texture removed since its file was read takes nothing.
    ///
    /// The image replaces any its loader was still decoding.
    #[cfg(feature = "dev")]
    pub(super) fn reload_texture(&mut self, texture: Texture, path: &Path, image: Image) {
        if self.assets.removed(texture) {
            return;
        }
        let named = assets::name_of(self.root.as_deref(), path);
        let texels = image.texels(Texels::Color(Mipmaps::None));
        let Image { size, pixels, .. } = image;
        let loaded = self.loaded.textures.values();
        let was = loaded.copied().find(|&(loaded, _)| loaded == texture);
        // Only a stand-in was loaded from no file.
        if was.is_none()
            && let Err(error) = self.within_root(&named, path)
        {
            let consequence = "the stand-in keeps its place";
            warn!(
                code = error.code(),
                texture = &*named,
                "{error:#}; {consequence}"
            );
            return;
        }
        if let Some((_, was)) = was
            && was != size
            && self.loaded.sheets.contains(&texture)
        {
            warn!(
                code = "asset.sheet_resized",
                texture = &*named,
                "Texture `{named}` is {size:?} pixels across and down now, where it was {was:?}, \
                 but it's cut into a sprite sheet's cells, which a layer finds by its size as it \
                 adds it: it keeps drawing as it did until the run starts again"
            );
            return;
        }
        if let Err(error) = self.textures.replace(&named, texture, size, pixels, texels) {
            let consequence = "the texture keeps drawing as it did";
            warn!(
                code = error.code(),
                texture = &*named,
                "{error:#}; {consequence}"
            );
            return;
        }
        // The replacement fills the texture, so drop its pixels if they're still decoding.
        self.loader.forget(texture);
        for (loaded, was) in self.loaded.textures.values_mut() {
            if *loaded == texture {
                *was = size;
            }
        }
        self.uis
            .texture_resized(texture, Vec2::new(size[0] as f32, size[1] as f32));
        if let Some(file) = assets::file_of(path) {
            self.loaded.textures.entry(file).or_insert((texture, size));
        }
        // A bake writes a sheet's colors and its description together.
        self.describe_sheet(texture, path);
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
    /// `imported` is the model loaded from `file`, read again from `path`. All of it is taken. Its
    /// roots' nodes are fitted to its nodes ([`World::fit_model`]) in the world and the world as
    /// edited.
    ///
    /// If the run is `recorded`, in a lockstep session or follows another, it only takes meshes and
    /// images, because those worlds change only as their run did. Then it warns
    /// `asset.model_changed` of what stays as it was until the run starts again (nodes, materials,
    /// other counts).
    #[cfg(feature = "dev")]
    fn reload_model(&mut self, file: &Path, path: &Path, imported: gltf::Imported, recorded: bool) {
        let Some(&model) = self.loaded.models.get(file) else {
            return;
        };
        let named = assets::name_of(self.root.as_deref(), path);
        let whole = !recorded && self.player.is_none() && !self.follows;
        let was = self.assets.nodes(model).expect("a model loaded").clone();
        let made = &mut self.loaded.made[model.index()];
        let stores = model::Stores {
            meshes: &mut self.meshes,
            shaders: &mut self.shaders,
            textures: &mut self.textures,
            materials: &mut self.materials,
        };
        let replaced = imported.images.len().min(made.images.len());
        let reloaded = model::reload(&named, imported, made, &was, whole, stores);
        let (nodes, kept, added) = match reloaded {
            Ok(reloaded) => reloaded,
            Err(error) => {
                warn!(
                    code = error.code(),
                    model = &*named,
                    "{error:#}; the model keeps drawing as it did"
                );
                return;
            }
        };
        // The replaced images fill these textures, so drop their pixels if they're still decoding.
        for &(image, _) in &self.loaded.made[model.index()].images[..replaced] {
            self.loader.forget(image);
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
                code = "asset.model_changed",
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
    /// `text` is `prefab`'s file read again from `path`. Every instance, in the world and the
    /// world as edited, takes what changed ([`World::refit_prefab`]).
    ///
    /// - Where the run is `recorded`, in a lockstep session or follows another, the prefab keeps
    ///   what it held, warning `asset.prefab_changed`.
    /// - What the text names is loaded first.
    /// - Text that doesn't load into the world (an unknown type, a prefab that links it) warns
    ///   with its error's code. The prefab and its instances stay as they were.
    #[cfg(feature = "dev")]
    pub(super) fn reload_prefab(
        &mut self,
        prefab: Prefab,
        path: &Path,
        text: String,
        recorded: bool,
    ) {
        let named = assets::name_of(self.root.as_deref(), path);
        if recorded || self.player.is_some() || self.follows {
            warn!(
                code = "asset.prefab_changed",
                prefab = &*named,
                "Prefab `{named}` changed, which its instances keep as they were until the run \
                 starts again, as the run is recorded or in a lockstep session"
            );
            return;
        }
        if self
            .assets
            .prefab_text(prefab)
            .is_some_and(|was| **was == *text)
        {
            return;
        }
        let _ = self.load_scene_assets(&text);
        let text: Arc<str> = text.into();
        // Find each world's refits before either takes them, so both take the text or neither.
        let refits = self.world.refits(prefab, &text).and_then(|refits| {
            let edited = self.dev.edited.as_ref();
            let edited = edited.map(|edited| edited.world.refits(prefab, &text));
            Ok((refits, edited.transpose()?))
        });
        let (refits, edited_refits) = match refits {
            Ok(refits) => refits,
            Err(error) => {
                warn!(
                    code = error.code(),
                    prefab = &*named,
                    "{error:#}; the prefab and its instances stay as they were"
                );
                return;
            }
        };
        self.world.refit_prefab(refits);
        if let (Some(edited), Some(refits)) = (&mut self.dev.edited, edited_refits) {
            edited.world.refit_prefab(refits);
        }
        self.add_assets(|assets| assets.set_prefab_text(prefab, text));
        info!(
            code = gg_api::events::PREFAB_RELOADED,
            prefab = &*named,
            "Prefab reloaded"
        );
    }

    /// Puts `document` in place of what UI file `file` held, logging `UI reloaded`.
    ///
    /// `document` is the file read again from `path`. Every UI of the file takes its nodes
    /// ([`add_ui`](Self::add_ui)). Nothing happens if the file already holds the same document.
    /// What the document names is loaded first. A font or texture that doesn't load warns with its
    /// code, and the UI stays as it was. A UI's state belongs only to the run, so a recorded run or
    /// a lockstep peer takes the document too.
    #[cfg(feature = "dev")]
    fn reload_ui(&mut self, file: usize, path: &Path, mut document: game_ui::Document) {
        let named = assets::name_of(self.root.as_deref(), path);
        if let Err(error) = self.load_ui_assets(&mut document) {
            warn!(
                code = error.code(),
                ui = &*named,
                "{error:#}; the UI stays as it was"
            );
            return;
        }
        if self.uis.holds(file, &document) {
            return;
        }
        self.uis.reload(file, document);
        info!(
            code = gg_api::events::UI_RELOADED,
            ui = self.uis.path(file),
            "UI reloaded"
        );
    }

    /// Like [`watch_texture`](Self::watch_texture), for UI file `file`.
    #[cfg(feature = "dev")]
    pub(super) fn watch_ui(
        &mut self,
        file: usize,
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
                ui: file,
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

    /// Like [`watch_texture`](Self::watch_texture), for the model loaded as `name` from `path`.
    ///
    /// `path` resolved to `file`. The read at `read_at` read `files`.
    #[cfg(feature = "dev")]
    pub(super) fn watch_model(
        &mut self,
        file: &Path,
        name: &str,
        path: &Path,
        files: Vec<PathBuf>,
        read_at: SystemTime,
    ) {
        let (id, at) = self.followed(self.asset_id(path, Some(file)), path);
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            let source = Source::Model {
                file: file.to_owned(),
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
            .and_then(|id| self.assets.catalog().path(id))
            .map(Arc::from);
        let at = by_id.or_else(|| {
            let root = self.root.as_deref()?;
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
