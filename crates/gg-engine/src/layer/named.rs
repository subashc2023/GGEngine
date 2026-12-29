//! Loading the assets that text names, standing in for those that can't load, and naming them.

#[cfg(feature = "dev")]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "dev")]
use std::time::SystemTime;

#[cfg(feature = "dev")]
use gg_api::asset::AssetId;
use gg_core::{Error, Result};
use gg_diag::{About, Code};
use gg_renderer::{Map, Mipmaps, Texels, Texture};
use tracing::{debug, warn};

use super::Context;
use super::adds::{model_types, with_loading_named};
#[cfg(feature = "dev")]
use super::folders::stamp;
#[cfg(doc)]
use crate::World;
use crate::assets::Assets;
#[cfg(doc)]
use crate::assets::Loaded;
use crate::assets::{self, Asset};
#[cfg(feature = "dev")]
use crate::cells::WorldCellsInternal;
use crate::codes;
use crate::font::Font;
#[cfg(feature = "dev")]
use crate::hot_reload::Asset as HotAsset;
use crate::model::{Made, Nodes};
use crate::recording::text::Text;
use crate::reflect::Value;
use crate::sheet;
#[cfg(doc)]
use crate::snapshot::Snapshot;
use crate::snapshot::{self, Again};
use crate::{Model, Prefab, Shape};

/// An asset that stands in for one that couldn't load, and what its warning says.
pub(crate) struct StandIn {
    asset: Value,
    /// Its line's place among [`Assets::added`].
    line: usize,
    name: String,
    path: String,
    cause: Code,
    message: String,
}

impl StandIn {
    fn warn(&self) {
        warn!(
            code = codes::ASSET_STAND_IN.as_str(),
            name = self.name,
            path = self.path,
            cause = self.cause.as_str(),
            "{}",
            self.message
        );
    }
}

impl Context {
    /// Loads each texture, model, font and prefab that `names` names.
    ///
    /// Each loads like a file given to [`add_texture`](Self::add_texture),
    /// [`add_model`](Self::add_model), [`add_font`](Self::add_font) and
    /// [`add_prefab`](Self::add_prefab). It skips assets already loaded. A removed one loads anew
    /// ([`remove_texture`](Self::remove_texture)).
    ///
    /// It runs before the text is read, wherever a scene, the tool API, or a recorded or lockstep
    /// peer's command or edit names an asset (ARCHITECTURE.md's Project state). A model's image
    /// loads with its model. A name finds its file inside the asset root
    /// ([`asset_path`](Self::asset_path)). In a run that follows another, the asset takes the name
    /// its text gave. Its file is found by the names it was given first.
    ///
    /// An asset that can't load stands in if `stand_in` is set, as in a run that follows another,
    /// so its texts read as that run's did. The stand-in is a texture of magenta and black
    /// squares, a model of no nodes, or a font that draws in the engine's. It warns
    /// `asset.stand_in` with why. Otherwise the asset stays unloaded, and the refusal of what
    /// names it says why ([`Assets::not_found`]).
    pub(crate) fn load_named<S: AsRef<str>>(
        &mut self,
        names: impl IntoIterator<Item = Asset<S>>,
        stand_in: bool,
    ) {
        self.load_named_as(names, stand_in, true);
    }

    /// Like [`load_named`](Self::load_named), tagging emitted notes with `"named "` when `named`
    /// is true and leaving them unprefixed when `named` is false (replaying legacy or layer-added
    /// snapshot notes).
    fn load_named_as<S: AsRef<str>>(
        &mut self,
        names: impl IntoIterator<Item = Asset<S>>,
        stand_in: bool,
        named: bool,
    ) {
        with_loading_named(named, || {
            let names: Vec<Asset<S>> = names.into_iter().collect();
            let mut tried: Vec<Asset<&str>> = Vec::new();
            let mut failed = Vec::new();
            for asset in &names {
                let named = asset.as_deref();
                if self.project.assets.has(&named) {
                    if !self.scene.cells.assets.loading_cell {
                        match named {
                            Asset::Texture(name) => {
                                if let Some(texture) = self.project.assets.live_texture(name) {
                                    self.pin_texture(texture);
                                }
                            }
                            Asset::Model(name) => {
                                if let Some(model) = self.project.assets.live_model(name) {
                                    self.pin_model(model);
                                }
                            }
                            Asset::Prefab(name) => {
                                if let Some(prefab) = self.project.assets.prefab(name) {
                                    self.pin_prefab(prefab);
                                }
                            }
                            Asset::Font(_) => {}
                        }
                    }
                    continue;
                }
                if tried.contains(&named) {
                    continue;
                }
                tried.push(named);
                let (Asset::Texture(name)
                | Asset::Model(name)
                | Asset::Font(name)
                | Asset::Prefab(name)) = named;
                // From before the load, because a writer may finish the file as its text fails.
                #[cfg(feature = "dev")]
                let read = self.file_named(name).map(|file| (stamp(&file), file));
                let (path, loaded) = match named {
                    Asset::Texture(_) => self.load_texture_named(name, stand_in),
                    Asset::Model(_) => self.load_model_named(name, stand_in),
                    Asset::Font(_) => self.load_font_named(name, stand_in),
                    Asset::Prefab(_) => self.load_prefab_named(name, stand_in),
                };
                match (loaded, named) {
                    (Ok(()), _) => {}
                    (Err(error), Asset::Texture(_)) if stand_in => {
                        self.stand_in(name, path.as_deref(), &error);
                    }
                    (Err(error), Asset::Model(_)) if stand_in => {
                        self.stand_in_model(name, path.as_deref(), &error);
                    }
                    (Err(error), Asset::Font(_)) if stand_in => {
                        self.stand_in_font(name, path.as_deref(), &error);
                    }
                    (Err(error), Asset::Prefab(_)) if stand_in => {
                        self.stand_in_prefab(name, path.as_deref(), &error);
                    }
                    (Err(error), _) => {
                        #[cfg(feature = "dev")]
                        if let Some((then, file)) = read {
                            self.dev.unread.failed(name, file, then);
                        }
                        failed.push((name, error));
                    }
                }
            }
            if !tried.is_empty() {
                self.add_assets(|assets| assets.failed(&failed));
            }
        });
    }

    /// Like [`load_named`](Self::load_named), for the texture that text names `name`.
    ///
    /// A model's image loads its model if needed. Gives the path from the asset root that its name
    /// led to, if any.
    ///
    /// Fails like [`asset_path`](Self::asset_path) and [`add_texture`](Self::add_texture). For a
    /// model's image, it fails like [`load_model_named`](Self::load_model_named), and with
    /// `asset.model_image` for an image the model lacks.
    fn load_texture_named(&mut self, name: &str, stand_in: bool) -> (Option<Arc<str>>, Result<()>) {
        if let Some((model, image)) = name.rsplit_once('#')
            && !image.is_empty()
            && image.bytes().all(|b| b.is_ascii_digit())
        {
            let loaded = match self.project.assets.live_model(model) {
                Some(_) => Ok(()),
                None => self.load_model_named(model, stand_in).1,
            };
            // Look the image up by the model's own name, because another path to its file may name
            // the model.
            let found = loaded.and_then(|()| {
                let loaded = self.project.assets.live_model(model).expect("loaded");
                let named = format!("{}#{image}", self.project.assets.model_name(loaded));
                match self.project.assets.live_texture(&named) {
                    Some(texture) => {
                        self.alias(texture, &name.into());
                        self.pin_texture_if_not_cell(texture);
                        Ok(())
                    }
                    None => {
                        let message = format!(
                            "`{name}` names image {image} of model `{model}`, which hasn't it"
                        );
                        Err(Error::new(codes::ASSET_MODEL_IMAGE, message))
                    }
                }
            });
            return (None, found);
        }
        match self.asset_path(name, "texture", stand_in) {
            Ok(path) => {
                let loaded = self.load_path(name, &path);
                (Some(path), loaded)
            }
            Err(error) => (None, Err(error)),
        }
    }

    /// Like [`load_named`](Self::load_named), for the model that text names `name`.
    ///
    /// A file loaded already only takes the names ([`load_path`](Self::load_path)). Gives the path
    /// from the asset root that its name led to, if any.
    ///
    /// A `gg:` name is a [`Shape`]'s. Every run makes a shape alike, so no file or given name is
    /// looked for.
    ///
    /// Fails like [`asset_path`](Self::asset_path) and [`add_model`](Self::add_model). Also fails
    /// with `asset.outside_root` for a file outside the root, as through `..` or a link, and with
    /// `asset.unknown_shape` for a `gg:` name that isn't a shape's.
    fn load_model_named(&mut self, name: &str, stand_in: bool) -> (Option<Arc<str>>, Result<()>) {
        if let Some(shape) = Shape::named(name) {
            let added = shape.map(|shape| {
                self.shape(shape);
            });
            return (None, added);
        }
        let path = match self.asset_path(name, "model", stand_in) {
            Ok(path) => path,
            Err(error) => return (None, Err(error)),
        };
        let loaded = self.named_file(name, &path).and_then(|file| {
            let resolved = self.project.files.file_of(&file);
            let model = match self.loaded_model(&path, &file, resolved.as_deref()) {
                Some(model) => model,
                None => self.add_model(&path, &file)?,
            };
            for named in [&*path, name] {
                if self.project.assets.live_model(named).is_none() {
                    self.add_assets(|assets| assets.alias_model(model, named.into()));
                }
            }
            self.pin_model_if_not_cell(model);
            Ok(())
        });
        (Some(path), loaded)
    }

    /// Like [`load_model_named`](Self::load_model_named), for a font. Gives the path from the
    /// asset root its name led to, if any.
    ///
    /// Fails like [`asset_path`](Self::asset_path) and [`add_font`](Self::add_font), and with
    /// `asset.outside_root` for a file outside the root, as through `..` or a link.
    fn load_font_named(&mut self, name: &str, stand_in: bool) -> (Option<Arc<str>>, Result<()>) {
        let path = match self.asset_path(name, "font", stand_in) {
            Ok(path) => path,
            Err(error) => return (None, Err(error)),
        };
        let loaded = self.named_file(name, &path).and_then(|file| {
            let resolved = self.project.files.file_of(&file);
            let font = match self.loaded_font(&path, &file, resolved.as_deref()) {
                Some(font) => font,
                None => self.add_font(&path, &file)?,
            };
            for named in [&*path, name] {
                if self.project.assets.font(named).is_none() {
                    self.add_assets(|assets| assets.alias_font(font, named.into()));
                }
            }
            Ok(())
        });
        (Some(path), loaded)
    }

    /// Like [`load_model_named`](Self::load_model_named), for a prefab. Gives the path from the
    /// asset root its name led to, if any.
    ///
    /// Fails like [`asset_path`](Self::asset_path) and [`add_prefab`](Self::add_prefab), and with
    /// `asset.outside_root` for a file outside the root, as through `..` or a link.
    fn load_prefab_named(&mut self, name: &str, stand_in: bool) -> (Option<Arc<str>>, Result<()>) {
        let path = match self.asset_path(name, "prefab", stand_in) {
            Ok(path) => path,
            Err(error) => return (None, Err(error)),
        };
        let loaded = self.named_file(name, &path).and_then(|file| {
            let resolved = self.project.files.file_of(&file);
            let prefab = match self.loaded_prefab(&path, &file, resolved.as_deref()) {
                Some(prefab) => prefab,
                None => self.add_prefab(&path, &file)?,
            };
            for named in [&*path, name] {
                if self.project.assets.prefab(named).is_none() {
                    self.add_assets(|assets| assets.alias_prefab(prefab, named.into()));
                }
            }
            if !self.scene.cells.assets.loading_cell {
                self.pin_prefab(prefab);
            }
            Ok(())
        });
        (Some(path), loaded)
    }

    /// Replays the snapshot's asset notes that come after the notes this run's layers made alike.
    ///
    /// This run's layers made their notes as they loaded. `lines` are the snapshot's `asset` lines
    /// in order ([`Snapshot::added`]). A restored run, or a lockstep joiner given its host's world,
    /// does this before reading the world. Then its values find every asset they name, and what's
    /// opaque comes back where the assets line up with the snapshot's.
    ///
    /// - It loads each texture, model, font and prefab whose path a line gives and that no loaded
    ///   asset has. It loads like [`load_named`](Self::load_named) with `stand_in`, in the order
    ///   that run loaded them. So a texture's index, which what's opaque holds, is what it was. A
    ///   path outside the root, which only a layer gives, stands in.
    /// - It loads none that went by no name in that run ([`Assets::forget`]), and puts a stand-in of
    ///   no name in its place, unwarned.
    /// - It adds again each shader and mesh the engine added when first asked for, and notes it
    ///   where that run noted it ([`note_engine`](Self::note_engine)). That run's frames added it,
    ///   and this run hasn't drawn those frames yet. The addition shifts the indices of what came
    ///   after it.
    /// - It removes again what that run removed: a texture, model or mesh by its line's index. It
    ///   does so only while this run's notes are the snapshot's up to that line. A texture or model
    ///   goes only if the one at its index loaded from the line's path and isn't removed already.
    pub(crate) fn load_restored(&mut self, lines: &[String]) {
        // Leave replayed snapshot assets unpinned; non-streamed roots are pinned once the world
        // restores, so streamed cell-only assets remain eligible for eviction when cells leave.
        let was_loading_cell = self.scene.cells.assets.loading_cell;
        self.scene.cells.assets.loading_cell = true;
        let ours = self.project.assets.added();
        let common = (lines.iter().zip(ours))
            .take_while(|&(theirs, ours)| **theirs == **ours)
            .count();
        // Whether this run's notes are the snapshot's lines up to the one taken.
        let mut lined_up = ours.len() == common;
        for (at, line) in lines.iter().enumerate().skip(common) {
            match snapshot::again(line) {
                Some(Again::Load { asset, named }) => self.load_named_as([asset], true, named),
                Some(Again::Forgotten { asset, named }) => self.stand_in_unnamed(asset, named),
                Some(Again::Engine { mesh, index, name }) => {
                    let added = if mesh {
                        self.gpu.meshes.add_engine(name)
                    } else {
                        self.gpu.shaders.add_engine(name)
                    };
                    // Note it on its own and once, like `note_engine` noted it. Another one that
                    // this run's layers added as they loaded has its own line next.
                    let noted = (self.project.assets.added())
                        .iter()
                        .any(|note| **note == **line);
                    if added == Some(index) && !noted {
                        self.add_assets(|assets| assets.note(line.clone()));
                    } else {
                        debug!(
                            line = &**line,
                            ?added,
                            "Not noted again, as the run's assets part from the snapshot's before \
                             it"
                        );
                    }
                }
                // The removal's index may be another asset's if this run's assets part from the
                // snapshot's before it, as when newer layers add another first.
                Some(_) if !lined_up => debug!(
                    line = &**line,
                    "Not removed again, as the run's assets part from the snapshot's before it"
                ),
                Some(Again::RemoveTexture(index, path)) => {
                    let texture = self.project.assets.live_texture_at(index, path);
                    let texture = texture.filter(|&texture| self.unremovable(texture).is_none());
                    if let Some(texture) = texture {
                        self.drop_texture(texture, true);
                    }
                }
                Some(Again::RemoveModel(index, path)) => {
                    if let Some(model) = self.project.assets.live_model_at(index, path) {
                        self.remove_model(model);
                    }
                }
                Some(Again::RemoveMesh(index)) => {
                    let known = index < self.gpu.meshes.count();
                    if known && self.unremovable_mesh(index).is_none() {
                        self.drop_mesh(index);
                    }
                }
                None => {}
            }
            let added = self.project.assets.added();
            lined_up &= added.len() == at + 1 && *added[at] == **line;
        }
        self.scene.cells.assets.loading_cell = was_loading_cell;
    }

    /// Like [`load_named`](Self::load_named), for each unloaded asset that scene `text` names.
    ///
    /// It also loads, in turn, the assets its prefabs name. In a run that follows another, it
    /// stands in for what can't load. Returns the names still missing.
    ///
    /// Fails, loading nothing, like [`World::load_scene`] except for those.
    pub(crate) fn load_scene_assets(&mut self, text: &str) -> Result<Vec<String>> {
        self.load_scene_assets_as(text, self.session.follows, &[])
    }

    /// Like [`load_scene_assets`](Self::load_scene_assets), standing in if `stand_in` is set, in
    /// any run. It loads none of the assets named in `refused`, which stay missing.
    pub(super) fn load_scene_assets_as(
        &mut self,
        text: &str,
        stand_in: bool,
        refused: &[Arc<str>],
    ) -> Result<Vec<String>> {
        // `ping` reports the load, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let mut missing = Vec::new();
        // The loop ends only if the world shows what each pass loads.
        self.share_assets();
        // Loop while a prefab loads, because its text may name more. Each pass loads at least one.
        loop {
            let names = self.world.scene_assets(text)?;
            let loaded = (names.iter().map(Asset::as_deref))
                .filter(|asset| !refused.iter().any(|name| **name == *asset.name()));
            self.load_named(loaded, stand_in);
            let prefab = |asset: &Asset<String>| matches!(asset, Asset::Prefab(_));
            let more = names
                .iter()
                .any(|asset| prefab(asset) && self.project.assets.has(asset));
            for asset in names
                .into_iter()
                .filter(|asset| !self.project.assets.has(asset))
            {
                let name = asset.name().to_owned();
                if !missing.contains(&name) {
                    missing.push(name);
                }
            }
            if !more {
                return Ok(missing);
            }
        }
    }

    /// Like [`load_named`](Self::load_named) for each unloaded asset `text` names, standing in for
    /// what can't load.
    ///
    /// `text` is a value from a recording or lockstep peer. It names assets as the run that wrote
    /// it did.
    pub(crate) fn load_followed(&mut self, text: &Text) {
        let mut names = Vec::new();
        text.assets(&mut names);
        if !names.is_empty() {
            self.load_named(names, true);
        }
    }

    /// The path from the asset root of the file for the texture, model or font (`kind`) that text
    /// names `name`.
    ///
    /// [`load_named`](Self::load_named) loads the file at this path. The path is, in order:
    ///
    /// - in a run that follows another, the path given that name ([`name_as`](Self::name_as));
    /// - in a package run, the asset whose ID it is there;
    /// - in a development build, the asset whose ID it is in the database;
    /// - else `name` itself, as a path.
    ///
    /// Some runs follow another and aren't to stand in, such as a lockstep joiner asked by the
    /// tool API. Such a run finds only what it was given, so it names the asset as its host would.
    ///
    /// Fails with:
    ///
    /// - `asset.not_given` for what such a run wasn't given;
    /// - `asset.unknown_id` for an ID no asset has this run, naming the file the project's fetch
    ///   list gives it, if any ([`fetched`](Self::fetched)); or for any ID in a build without
    ///   `dev` that reads no package, because that build reads no ID file;
    /// - `asset.outside_root` for an absolute path.
    pub(super) fn asset_path(&self, name: &str, kind: &str, stand_in: bool) -> Result<Arc<str>> {
        #[cfg(feature = "dev")]
        if let Some(given) = &self.dev.given {
            if let Some((path, _)) = given.iter().find(|(_, given)| ***given == *name) {
                return Ok(path.clone());
            }
            if self.session.follows && !stand_in && !given.contains_key(name) {
                let message = format!(
                    "`{name}` isn't a name or a path that the lockstep host has given a {kind}, \
                     and a joiner loads only those, so that both peers name it alike: name it \
                     through the host"
                );
                return Err(Error::new(codes::ASSET_NOT_GIVEN, message));
            }
        }
        #[cfg(not(feature = "dev"))]
        let _ = stand_in;
        if assets::is_id(name) {
            if let Some(package) = self.project.files.packaged() {
                let id = u64::from_str_radix(name, 16).ok();
                if let Some(path) = id.and_then(|id| package.path_of(id)) {
                    return Ok(path.into());
                }
                let message = format!("no asset in the game's package has the ID {name}");
                return Err(Error::new(codes::ASSET_UNKNOWN_ID, message));
            }
            #[cfg(feature = "dev")]
            {
                let id = name.parse::<AssetId>().ok();
                if let Some(path) = id.and_then(|id| self.project.assets.catalog().path(id)) {
                    return Ok(path.into());
                }
                let mut message =
                    format!("no asset under the asset root has the ID {name} this run");
                if let Some(path) = id.and_then(|id| self.fetched(id)) {
                    message += &format!(
                        ", but the project's fetch list gives it to `{path}`: `cargo gg fetch`, \
                         in the project's directory, fetches it with its ID"
                    );
                }
                return Err(Error::new(codes::ASSET_UNKNOWN_ID, message));
            }
            #[cfg(not(feature = "dev"))]
            {
                let message = format!(
                    "{name} is an asset ID, but a build without `dev` reads no ID file, so it finds \
                     a {kind} by its path alone, but in its game's package"
                );
                return Err(Error::new(codes::ASSET_UNKNOWN_ID, message));
            }
        }
        let path = Path::new(name);
        let prefixed = matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(_))
        );
        if path.has_root() || prefixed {
            let message = format!(
                "`{name}` is an absolute path, which would name a file on this machine alone: a \
                 {kind} is named by its ID or by its path from the asset root"
            );
            let about = About::default().path(name);
            return Err(Error::new(codes::ASSET_OUTSIDE_ROOT, message).with_about(about));
        }
        Ok(name.into())
    }

    /// The file that text's asset name `name` leads to, its model's for a model's image.
    ///
    /// `None` where [`asset_path`](Self::asset_path) fails. It may not be there, as for a shape's.
    #[cfg(feature = "dev")]
    fn file_named(&self, name: &str) -> Option<PathBuf> {
        let image = |image: &str| !image.is_empty() && image.bytes().all(|b| b.is_ascii_digit());
        let file = match name.rsplit_once('#') {
            Some((model, at)) if image(at) => model,
            _ => name,
        };
        let path = self.asset_path(file, "asset", false).ok()?;
        Some(self.project.root.as_deref()?.join(&*path))
    }

    /// Whether the unloaded asset that text names `name` may load.
    ///
    /// That's a shape, or one whose file is there and didn't fail to load as it is.
    #[cfg(feature = "dev")]
    pub(crate) fn may_load(&self, name: &str) -> bool {
        match Shape::named(name) {
            Some(shape) => shape.is_ok(),
            None => {
                let file = self.file_named(name);
                file.is_some_and(|file| file.exists()) && !self.dev.unread.holds(name)
            }
        }
    }

    /// The path, from the project's directory, of the file that the fetch list gives asset ID `id`.
    ///
    /// The fetch list is `fetch.ron` (gg-api's `Fetch`). `gg fetch` fetches the file, so a
    /// checkout lacks it until then. `None` for a context that isn't a project's game, has no
    /// readable fetch list, or whose list gives `id` no file. It reads the list each time, because
    /// only an error asks.
    #[cfg(feature = "dev")]
    fn fetched(&self, id: AssetId) -> Option<String> {
        let list = gg_api::Fetch::read(self.dev.project_dir.as_deref()?).ok()?;
        let mut files = list.files();
        files.find(|file| file.id == Some(id)).map(|file| file.path)
    }

    /// Loads the texture at `path` from the asset root, which text names `name`.
    ///
    /// It loads like [`add_texture`](Self::add_texture). The texture is also named `name`, like a
    /// run that follows another names it. A file loaded already only takes the names, unnoted in
    /// [`Assets`]'s notes.
    ///
    /// Fails like [`named_file`](Self::named_file) and `add_texture`.
    fn load_path(&mut self, name: &str, path: &str) -> Result<()> {
        let file = self.named_file(name, path)?;
        let resolved = self.project.files.file_of(&file);
        let texture = match self.loaded_texture(path, &file, resolved.as_deref()) {
            Some((texture, _)) => texture,
            None => self.add_texture(path, &file)?,
        };
        for named in [path, name] {
            self.alias(texture, &named.into());
        }
        self.pin_texture_if_not_cell(texture);
        Ok(())
    }

    /// The file at `path` from the asset root, which text names `name`.
    ///
    /// From then on, a run that follows another names the file's asset `name`, like that run did.
    ///
    /// Fails with `asset.outside_root` for a file outside the root, as through `..` or a link.
    pub(super) fn named_file(&mut self, name: &str, path: &str) -> Result<PathBuf> {
        // Name it before anything can fail, so a stand-in is named the same way.
        #[cfg(feature = "dev")]
        if let Some(given) = &mut self.dev.given
            && name != path
            && !given.contains_key(path)
        {
            given.insert(path.into(), name.into());
        }
        #[cfg(not(feature = "dev"))]
        let _ = name;
        let file = match &self.project.root {
            Some(root) => root.join(path),
            None => PathBuf::from(path),
        };
        self.within_root(path, &file)?;
        Ok(file)
    }

    /// Fails with `asset.outside_root` if `file`, which `path` names, is outside the asset root.
    ///
    /// The file is checked as resolved (through `..` or a link), or as written in a package run.
    /// A file that doesn't resolve, such as a missing file, doesn't fail.
    pub(super) fn within_root(&self, path: &str, file: &Path) -> Result<()> {
        let within = self.project.root.as_deref().unwrap_or(Path::new("."));
        let outside = if self.reads_package() {
            self.project.files.within(file).is_none()
        } else {
            matches!(
                (assets::file_of(file), assets::file_of(within)),
                (Some(resolved), Some(within)) if !resolved.starts_with(&within)
            )
        };
        if outside {
            let message = format!(
                "`{path}` is outside the asset root, {}: an asset is named by its ID or by its path \
                 from the asset root",
                within.display()
            );
            return Err(Error::new(codes::ASSET_OUTSIDE_ROOT, message));
        }
        Ok(())
    }

    /// Puts a stand-in in place of the texture that text names `name`, warning `asset.stand_in`.
    ///
    /// The stand-in is a texture of magenta and black squares. The texture couldn't load for `why`
    /// from `path` (from the asset root, if the name led to one). The stand-in is named as the file
    /// would have been, else `name`. In a run that reloads assets, the file's image replaces it
    /// once the file loads, as after a checkout. Else the image of the asset whose ID `name` is
    /// replaces it, once an asset has that ID.
    fn stand_in(&mut self, name: &str, path: Option<&str>, why: &Error) {
        let map = path.and_then(|p| sheet::map_kind(Path::new(p)));
        let added = match map {
            Some(Map::Normal) => self.gpu.textures.add(
                name,
                [1, 1],
                &[128, 128, 255, 255][..],
                Texels::Map(Map::Normal),
            ),
            Some(Map::MetallicRoughness) => self.gpu.textures.add(
                name,
                [1, 1],
                &[255, 255, 0, 255][..],
                Texels::Map(Map::MetallicRoughness),
            ),
            None => {
                // 8 pixels across and down, in squares of 4.
                let pixels: Vec<u8> = (0..64)
                    .flat_map(|i| match (i % 8 / 4 + i / 8 / 4) % 2 {
                        0 => [255, 0, 255, 255],
                        _ => [0, 0, 0, 255],
                    })
                    .collect();
                self.gpu.textures.add(name, [8, 8], pixels, Mipmaps::None)
            }
        };
        let texture = match added {
            Ok(texture) => texture,
            Err(error) => {
                gg_core::log_warn!(
                    error,
                    name,
                    "Can't stand in for texture `{name}`: {error:#}"
                );
                return;
            }
        };
        let (path, named, file): (Arc<str>, Arc<str>, _) = match path {
            Some(path) => {
                let file = self
                    .project
                    .root
                    .as_deref()
                    .map_or(PathBuf::from(path), |root| root.join(path));
                let named = self.texture_name(path, &file, None, None);
                (path.into(), named, Some(file))
            }
            None => (name.into(), name.into(), None),
        };
        // The stand-in gives way to its texture once its file comes, or once an asset has its ID.
        // It never gives way to a file outside the asset root.
        #[cfg(feature = "dev")]
        match &file {
            Some(_) if why.code() == codes::ASSET_OUTSIDE_ROOT => {}
            Some(file) => self.watch_texture(texture, name, file, SystemTime::now(), &named),
            None => self.watch_for(texture, name),
        }
        #[cfg(not(feature = "dev"))]
        let _ = file;
        self.add_assets(|assets| assets.add_texture(texture, path.clone(), named));
        self.alias(texture, &name.into());
        self.added("texture", &path);
        self.pin_texture_if_not_cell(texture);
        let message = format!(
            "Texture `{name}` can't be loaded, so a stand-in of magenta and black squares takes \
             its place, as the run follows another, which names it: {why:#}"
        );
        self.stood_in(Value::Texture(texture), name, &path, why, message);
    }

    /// Like [`stand_in`](Self::stand_in), with a model of no nodes.
    ///
    /// What names the model reads, though its roots spawn nothing. The world's hash parts from its
    /// run's where their nodes were. The stand-in never gives way to its file, because a run that
    /// follows another takes no later nodes. In a run alone, a text that names it once a scan has
    /// found its file's ID loads the file as another model ([`name_by_ids`](Self::name_by_ids)).
    fn stand_in_model(&mut self, name: &str, path: Option<&str>, why: &Error) {
        let (path, named): (Arc<str>, Arc<str>) = match path {
            Some(path) => {
                let root = self.project.root.as_deref();
                let file = root.map_or(PathBuf::from(path), |root| root.join(path));
                (path.into(), self.texture_name(path, &file, None, None))
            }
            None => (name.into(), name.into()),
        };
        let model = self.add_assets(|assets| {
            let model = assets.add_model(path.clone(), named, Nodes::default());
            assets.alias_model(model, name.into());
            model
        });
        self.project.loaded.made.push(Made::default());
        self.added("model", &format!("{path} {}", model_types()));
        self.pin_model_if_not_cell(model);
        let message = format!(
            "Model `{name}` can't be loaded, so a stand-in of no nodes takes its place, as the run \
             follows another, which names it: {why:#}"
        );
        self.stood_in(Value::Model(model), name, &path, why, message);
    }

    /// Like [`stand_in`](Self::stand_in), with a font that draws in the engine's.
    ///
    /// In a run that reloads assets, its file's font takes its place once read. Else the font of
    /// the asset whose ID `name` is takes it, once an asset has that ID.
    fn stand_in_font(&mut self, name: &str, path: Option<&str>, why: &Error) {
        let font = self.gpu.fonts.push(None);
        let (path, named, file): (Arc<str>, Arc<str>, _) = match path {
            Some(path) => {
                let root = self.project.root.as_deref();
                let file = root.map_or(PathBuf::from(path), |root| root.join(path));
                let named = self.texture_name(path, &file, None, None);
                (path.into(), named, Some(file))
            }
            None => (name.into(), name.into(), None),
        };
        #[cfg(feature = "dev")]
        match &file {
            Some(_) if why.code() == codes::ASSET_OUTSIDE_ROOT => {}
            Some(file) => self.watch_font(font, name, file, SystemTime::now(), &named),
            None => self.watch_font_for(font, name),
        }
        #[cfg(not(feature = "dev"))]
        let _ = file;
        self.add_assets(|assets| {
            assets.add_font(font, path.clone(), named);
            assets.alias_font(font, name.into());
        });
        self.added("font", &path);
        let message = format!(
            "Font `{name}` can't be loaded, so text in it draws in the engine's own font, Inter, \
             as the run follows another, which names it: {why:#}"
        );
        self.stood_in(Value::Font(font), name, &path, why, message);
    }

    /// Like [`stand_in_model`](Self::stand_in_model), with a prefab whose instances are only their
    /// roots.
    ///
    /// What names the prefab reads, though its instances spawn nothing. The stand-in never gives
    /// way to its file, because a run that follows another takes no later entities. A restart puts
    /// back what the run before held of the prefab (`hold_prefabs`).
    fn stand_in_prefab(&mut self, name: &str, path: Option<&str>, why: &Error) {
        let (path, named): (Arc<str>, Arc<str>) = match path {
            Some(path) => {
                let root = self.project.root.as_deref();
                let file = root.map_or(PathBuf::from(path), |root| root.join(path));
                (path.into(), self.texture_name(path, &file, None, None))
            }
            None => (name.into(), name.into()),
        };
        let prefab = self.add_assets(|assets| {
            let prefab = assets.add_prefab(path.clone(), named, None);
            assets.alias_prefab(prefab, name.into());
            prefab
        });
        self.added("prefab", &path);
        let message = format!(
            "Prefab `{name}` can't be loaded, so a stand-in whose instances are their roots alone \
             takes its place, as the run follows another, which names it: {why:#}"
        );
        self.stood_in(Value::Prefab(prefab), name, &path, why, message);
    }

    /// Puts a stand-in of no name in the place of `asset`, which went by none in the run that this
    /// one goes on from, `named` like [`Again::Forgotten`]'s.
    ///
    /// Its file is left alone, there or not, so that every run finds nothing by its names.
    fn stand_in_unnamed(&mut self, asset: Asset<&str>, named: bool) {
        let waiting = self.project.stood_in.replace(Vec::new());
        let why = Error::new(codes::ASSET_STAND_IN, "nothing names it");
        with_loading_named(named, || match asset {
            Asset::Texture(path) => self.stand_in(path, Some(path), &why),
            Asset::Model(path) => self.stand_in_model(path, Some(path), &why),
            Asset::Font(path) => self.stand_in_font(path, Some(path), &why),
            Asset::Prefab(path) => self.stand_in_prefab(path, Some(path), &why),
        });
        let stood_in = std::mem::replace(&mut self.project.stood_in, waiting);
        for stand_in in stood_in.into_iter().flatten() {
            self.forget(&stand_in);
        }
    }

    /// Warns `asset.stand_in` with `message` that `asset` stands in for the one that text names
    /// `name`, from `path`, which couldn't load for `why`.
    ///
    /// Where a restart takes its snapshot's notes again, the warning waits until it's known whether
    /// anything uses the asset ([`load_restored_alone`](Self::load_restored_alone)).
    fn stood_in(&mut self, asset: Value, name: &str, path: &str, why: &Error, message: String) {
        let stand_in = StandIn {
            asset,
            line: self.project.assets.added().len() - 1,
            name: name.to_owned(),
            path: path.to_owned(),
            cause: why.code(),
            message,
        };
        match &mut self.project.stood_in {
            Some(waiting) => waiting.push(stand_in),
            None => stand_in.warn(),
        }
    }

    /// Like [`load_restored`](Self::load_restored), for a run alone. It returns the stand-ins it
    /// put in, and has warned of none.
    ///
    /// The snapshot notes each asset its run ever loaded, and one of a file deleted since may have
    /// no use left. What the snapshot holds, and the texts of the prefabs loaded, name those that do
    /// as they're read, which [`settle_stand_ins`](Self::settle_stand_ins) then tells.
    pub(crate) fn load_restored_alone(&mut self, lines: &[String]) -> Vec<StandIn> {
        self.project.stood_in = Some(Vec::new());
        self.load_restored(lines);
        let stand_ins = self.project.stood_in.take().unwrap_or_default();
        if !stand_ins.is_empty() {
            let assets = stand_ins.iter().map(|stand_in| stand_in.asset.clone());
            self.add_assets(|all| all.watch_names(assets));
        }
        stand_ins
    }

    /// Warns of each of `stand_ins`, from [`load_restored_alone`](Self::load_restored_alone), that
    /// something names, once the restart has read what its snapshot holds.
    ///
    /// The others go by no name from then on ([`Assets::forget`]). So a text that names one later
    /// loads its file, or is refused, as in any start.
    pub(crate) fn settle_stand_ins(&mut self, stand_ins: Vec<StandIn>) {
        if stand_ins.is_empty() {
            return;
        }
        let named = self.add_assets(Assets::names_found);
        for (stand_in, named) in stand_ins.into_iter().zip(named) {
            if named {
                stand_in.warn();
            } else {
                debug!(name = stand_in.name, "Not loaded again, as nothing uses it");
                self.forget(&stand_in);
            }
        }
    }

    /// Has `stand_in` go by no name from here on ([`Assets::forget`]).
    ///
    /// It gives way to no file either. Its file loads anew where a text names it, as an asset that
    /// the runs that follow this one load too.
    fn forget(&mut self, stand_in: &StandIn) {
        #[cfg(feature = "dev")]
        if let Some(hot_reload) = &mut self.dev.hot_reload {
            match stand_in.asset {
                Value::Texture(texture) => hot_reload.unwatch(HotAsset::Texture(texture)),
                Value::Font(font) => hot_reload.unwatch(HotAsset::Font(font)),
                // A model's or a prefab's is never watched.
                _ => {}
            }
        }
        self.add_assets(|assets| assets.forget(&stand_in.asset, stand_in.line));
    }

    /// The name of the texture or model loaded from `file`.
    ///
    /// A layer gave the file as `path`. Its path among assets is `named` ([`Assets`]). With
    /// `image`, the name is of the image at that index in the model. The name is, in order:
    ///
    /// - in a development build, the name given its path, if the run is given names
    ///   ([`name_as`](Self::name_as));
    /// - else its ID ([`id_of`]), an image's index after the model's;
    /// - else its path. A build without `dev` that reads no package names every one by its path.
    ///
    /// [`id_of`]: Self::id_of
    pub(super) fn texture_name(
        &self,
        named: &str,
        path: &Path,
        file: Option<&Path>,
        image: Option<usize>,
    ) -> Arc<str> {
        let at: Arc<str> = match image {
            Some(i) => format!("{named}#{i}").into(),
            None => named.into(),
        };
        #[cfg(feature = "dev")]
        if let Some(given) = &self.dev.given {
            return given.get(&at).cloned().unwrap_or(at);
        }
        match (self.id_of(path, file), image) {
            (Some(id), Some(i)) => format!("{id:016x}#{i}").into(),
            (Some(id), None) => format!("{id:016x}").into(),
            (None, _) => at,
        }
    }

    /// The ID of the asset at `path`, whose file is `file`.
    ///
    /// In a package run, it's the package's ID. Else, in a development build, it's the asset
    /// database's ([`asset_id`](Self::asset_id)). Else it's none, because a build without `dev`
    /// reads no ID file.
    fn id_of(&self, path: &Path, file: Option<&Path>) -> Option<u64> {
        if let Some(package) = self.project.files.packaged() {
            return package.id(&self.project.files.within(path)?);
        }
        #[cfg(feature = "dev")]
        return self.asset_id(path, file).map(AssetId::get);
        #[cfg(not(feature = "dev"))]
        {
            let _ = file;
            None
        }
    }

    /// The texture loaded from `file`, with its size, if one was loaded and isn't removed.
    ///
    /// A layer gave the file as `path`. Its path among assets is `named`. The texture is found by
    /// file ([`Loaded`]). Else, in a development build, it's the one its ID names, loaded before a
    /// rename or move. That texture is kept for `file` too from then on, so an asset loads once at
    /// any name of its file.
    pub(super) fn loaded_texture(
        &mut self,
        named: &str,
        path: &Path,
        file: Option<&Path>,
    ) -> Option<(Texture, [u32; 2])> {
        if let Some(&found) = file.and_then(|file| self.project.loaded.textures.get(file)) {
            return Some(found);
        }
        let id = self.texture_name(named, path, file, None);
        let texture = self
            .project
            .assets
            .live_texture(&id)
            .filter(|_| assets::is_id(&id))?;
        let loaded = self.project.loaded.textures.values();
        let found = loaded.copied().find(|&(loaded, _)| loaded == texture)?;
        if let Some(file) = file {
            self.project.loaded.textures.insert(file.to_owned(), found);
        }
        Some(found)
    }

    /// The model loaded from `file`; see [`loaded_texture`](Self::loaded_texture).
    pub(super) fn loaded_model(
        &mut self,
        named: &str,
        path: &Path,
        file: Option<&Path>,
    ) -> Option<Model> {
        if let Some(&found) = file.and_then(|file| self.project.loaded.models.get(file)) {
            return Some(found);
        }
        let id = self.texture_name(named, path, file, None);
        let model = (self.project.assets.live_model(&id)).filter(|_| assets::is_id(&id))?;
        // Only one loaded from a file, which a stand-in wasn't.
        if !(self.project.loaded.models.values()).any(|&loaded| loaded == model) {
            return None;
        }
        if let Some(file) = file {
            self.project.loaded.models.insert(file.to_owned(), model);
        }
        Some(model)
    }

    /// The font loaded from `file`; see [`loaded_texture`](Self::loaded_texture).
    pub(super) fn loaded_font(
        &mut self,
        named: &str,
        path: &Path,
        file: Option<&Path>,
    ) -> Option<Font> {
        if let Some(&found) = file.and_then(|file| self.project.loaded.fonts.get(file)) {
            return Some(found);
        }
        let id = self.texture_name(named, path, file, None);
        let font = (self.project.assets.font(&id)).filter(|_| assets::is_id(&id))?;
        // Only one loaded from a file, which a stand-in wasn't until its file came.
        if !(self.project.loaded.fonts.values()).any(|&loaded| loaded == font) {
            return None;
        }
        if let Some(file) = file {
            self.project.loaded.fonts.insert(file.to_owned(), font);
        }
        Some(font)
    }

    /// The prefab loaded from `file`; see [`loaded_texture`](Self::loaded_texture).
    pub(super) fn loaded_prefab(
        &mut self,
        named: &str,
        path: &Path,
        file: Option<&Path>,
    ) -> Option<Prefab> {
        if let Some(&found) = file.and_then(|file| self.project.loaded.prefabs.get(file)) {
            return Some(found);
        }
        let id = self.texture_name(named, path, file, None);
        let prefab = (self.project.assets.prefab(&id)).filter(|_| assets::is_id(&id))?;
        // Only one loaded from a file, which a stand-in wasn't.
        if !(self.project.loaded.prefabs.values()).any(|&loaded| loaded == prefab) {
            return None;
        }
        if let Some(file) = file {
            self.project.loaded.prefabs.insert(file.to_owned(), prefab);
        }
        Some(prefab)
    }

    /// The ID the asset database holds for `file`, which a layer gave as `path`.
    ///
    /// The ID is found by `path` from the root, if `path` is inside the root, because layers spell
    /// a path as its disk does. Else it's found by the path from the root of the file the OS
    /// resolves `path` to: through `..`, a link or (where names ignore it) case.
    #[cfg(feature = "dev")]
    pub(super) fn asset_id(&self, path: &Path, file: Option<&Path>) -> Option<AssetId> {
        let root = self.project.root.as_deref()?;
        let catalog = self.project.assets.catalog();
        let spelled = path.strip_prefix(root).ok();
        let spelled = spelled.and_then(|within| catalog.id(&assets::name_of(None, within)));
        spelled.or_else(|| {
            let within = file?.strip_prefix(assets::file_of(root)?).ok()?;
            catalog.id(&assets::name_of(None, within))
        })
    }

    /// Has the run name its layers' textures by `names` instead of by the database's IDs.
    ///
    /// Each of `names` is a name and the path it names. A texture whose path `names` gives takes
    /// that name, and every other takes its path. Textures added already are renamed. A replay
    /// names them as its recording's run did. A lockstep joiner names them as its host does,
    /// because its disk may not hold the host's ID files.
    #[cfg(feature = "dev")]
    pub(crate) fn name_as(&mut self, names: impl IntoIterator<Item = (Arc<str>, Arc<str>)>) {
        let given = names.into_iter().map(|(name, path)| (path, name)).collect();
        self.rename(given);
    }

    /// Like [`name_as`](Self::name_as), but keeps the names given already.
    ///
    /// A lockstep host names this way the textures it adds after its joiner has joined.
    #[cfg(feature = "dev")]
    pub(crate) fn name_also(&mut self, names: impl IntoIterator<Item = (Arc<str>, Arc<str>)>) {
        let mut given = self.dev.given.take().unwrap_or_default();
        given.extend(names.into_iter().map(|(name, path)| (path, name)));
        self.rename(given);
    }

    /// Has each asset that loaded before its ID file came go by its ID, as if that had been there:
    /// in the worlds, and in what their cells keep.
    ///
    /// Not in a session, a recorded run or a run given its names ([`name_as`](Self::name_as)),
    /// because ticks read the names, and another run was told the paths.
    ///
    /// Nor a prefab that stands in for a file: a text that names the ID loads the file. So does one
    /// that names a model's stand-in, which counts as removed from then on
    /// ([`Assets::remove_model`]), though what holds it is saved by the ID.
    #[cfg(feature = "dev")]
    pub(super) fn name_by_ids(&mut self) {
        if self.dev.given.is_some() || self.session.networked || self.session.own.recorded {
            return;
        }
        /// Whether no other asset goes by the name that finds `by`.
        fn free<T: PartialEq>(by: Option<T>, asset: T) -> bool {
            by.is_none_or(|by| by == asset)
        }
        let (assets, loaded) = (&self.project.assets, &self.project.loaded);
        let (mut paths, mut named, mut stand_ins) = (Vec::new(), Vec::new(), Vec::new());
        for (asset, name, path) in assets.each_from((0, 0, 0, 0)) {
            let id = assets.catalog().name(path).filter(|_| name == path);
            let Some(id) = id else { continue };
            let goes = match asset {
                Value::Texture(texture) => {
                    assets.live_texture(path) == Some(texture)
                        && free(assets.live_texture(&id), texture)
                }
                Value::Model(model) => {
                    let read = loaded.models.values().any(|&loaded| loaded == model);
                    // A stand-in gives way to the model that a text loads by the ID.
                    if !read {
                        stand_ins.push(model);
                    }
                    !read || free(assets.live_model(&id), model)
                }
                Value::Font(font) => {
                    assets.font(path) == Some(font) && free(assets.font(&id), font)
                }
                Value::Prefab(prefab) => {
                    assets.prefab(path) == Some(prefab)
                        && assets.prefab_text(prefab).is_some()
                        && free(assets.prefab(&id), prefab)
                }
                _ => unreachable!("each is an asset"),
            };
            if goes {
                paths.push(path.into());
                named.push((asset, id));
            }
        }
        if named.is_empty() {
            return;
        }
        let before = Arc::clone(assets);
        self.add_assets(|assets| {
            assets.name_anew(named);
            for model in stand_ins {
                assets.remove_model(model);
            }
        });
        self.world.rename_in_cells(&before, &paths);
        if let Some(edited) = &mut self.dev.edited {
            edited.world.rename_in_cells(&before, &paths);
        }
        for kept in &mut self.dev.kept {
            kept.world.rename_in_cells(&before, &paths);
        }
    }

    /// Names textures by `given`, and every other by its path, from now on.
    #[cfg(feature = "dev")]
    fn rename(&mut self, given: HashMap<Arc<str>, Arc<str>>) {
        self.add_assets(|assets| assets.rename(&given));
        self.dev.given = Some(given);
    }
}
