//! Assets by name.
//!
//! Scenes, snapshots, recordings, lockstep inputs, the world's hash and the tool API name a texture
//! by its asset ID, else by its path. They don't use a handle, because a handle is the renderer's
//! own, and a restart elsewhere must find the texture again. Loaded files are keyed as the OS
//! resolves them, so a file loads once however its path is written.
//!
//! In development builds, `Catalog` is the asset database: the assets under the root and the IDs
//! their ID files hold. gg-api owns the ID files' text and scan. An ID goes with its asset through
//! a rename or move. Where a rename left its ID file behind, the pair is found by what the file
//! holds.

use std::collections::HashMap;
#[cfg(feature = "dev")]
use std::collections::{BTreeMap, HashSet};
use std::fs;
#[cfg(feature = "dev")]
use std::fs::File;
use std::io;
#[cfg(feature = "dev")]
use std::io::Read;
#[cfg(feature = "dev")]
use std::mem;
use std::path::{self, Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "dev")]
use std::time::{Duration, SystemTime};

#[cfg(feature = "dev")]
use gg_api::Failure;
#[cfg(feature = "dev")]
use gg_api::asset::{self as asset_files, AssetId, AssetKind, Meta, Orphan, Scan, Scanned, Stamp};
use gg_renderer::Texture;
#[cfg(feature = "dev")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "dev")]
use tracing::{info, warn};

#[cfg(feature = "dev")]
use crate::dirs::{self, Kind};
#[cfg(feature = "dev")]
use crate::ecs::mix64;
use crate::model::{Made, Nodes};
use crate::sheet::Described;
use crate::{Font, Model, Music, Prefab, Sound};

/// The textures, models, fonts and prefabs a context added, by index, each with its file's path.
///
/// The path is relative to the app's [root](crate::App::root), with `/` between parts, or as given
/// for a file outside it. A model's images take the model's path and their order, as
/// `assets/truck.glb#0`.
///
/// If the context gave an asset an ID when adding it or since, text names the asset by that ID. A
/// texture's is its asset ID (16 hex digits). A model's image's is its model's ID and its order, as
/// `5f3c9a1e07b2d846#0`. Otherwise text names an asset by path. A lockstep joiner takes its host's
/// names. A stand-in takes the name it stands in for. The white texture has no name.
///
/// A context's worlds and copies share it. Loads from text find assets here by name or path, like
/// an entity is found by its ID. Unknown text names nothing, and says why it couldn't load, if
/// tried. A removed texture or model keeps its name and path, and its names go on finding it. That
/// way what the simulation reads doesn't change with when the asset was removed. A load by name
/// treats a removed asset as none: it loads the file anew and names the new one from then on.
/// Development builds also hold the asset database as the last scan left it.
#[derive(Clone, Debug)]
pub(crate) struct Assets {
    textures: Vec<Option<Named>>,
    /// Each texture loaded from a file, by its name and by each path the layers gave its file.
    /// Where two textures have one key, the first added keeps it. The other `_names` maps are
    /// keyed alike.
    by_name: HashMap<Arc<str>, Texture>,
    models: Vec<NamedModel>,
    model_names: HashMap<Arc<str>, Model>,
    fonts: Vec<(Arc<str>, Arc<str>)>,
    font_names: HashMap<Arc<str>, Font>,
    prefabs: Vec<NamedPrefab>,
    prefab_names: HashMap<Arc<str>, Prefab>,
    /// What the layers added, plus textures loaded where text named them, and stand-ins, in order.
    /// Each line has how many meshes, shaders and textures there were after it, as
    /// `texture 1 1 2 assets/logo.png`. So a snapshot's opaque indices come back only into a run
    /// whose layers added the same. Those named load again on restore.
    ///
    /// A mesh's, shader's and model's line also gives the types their draws hold the bytes of, by
    /// name and size. A shader's line also gives its blend, as
    /// `shader 1 2 1 shaders/colored.slang game::Colored 28 () 0 Opaque`. A draw comes back only
    /// where its bytes mean what they did.
    ///
    /// A file a layer adds again counts again. A file that text names and that is already loaded
    /// doesn't count again. A run that names it otherwise loads it where that run doesn't. An
    /// example is a lockstep joiner that names it by path where its host has the ID.
    ///
    /// A removal is noted by index and path, as `removed texture 2 assets/logo.png`, `removed
    /// model 0 models/truck.glb` and `removed mesh 3`. A restored run then removes it again, where
    /// its own assets line up.
    added: Vec<Arc<str>>,
    /// Why each texture that text named by an unknown name couldn't load at the last try.
    ///
    /// Each holds the error's code and message, for refusing text that names the texture. Only the
    /// last try's failures are kept: that text is refused just after, so names that never load
    /// don't pile up.
    failed: HashMap<Arc<str>, (&'static str, Arc<str>)>,
    /// The asset database, as [`Context::scan_assets`](crate::Context::scan_assets) last left it.
    #[cfg(feature = "dev")]
    catalog: Catalog,
    /// A serial no other assets' names have had, taken anew as names change. Two with one serial
    /// name each asset both hold alike, so the world's hash keeps terms that read them.
    names: u64,
}

#[derive(Clone, Debug)]
struct Named {
    texture: Texture,
    /// Its ID, else its path.
    name: Arc<str>,
    /// The path as the first layer to add it wrote it.
    path: Arc<str>,
    /// See [`Assets::remove_texture`].
    removed: bool,
    /// Its baked sheet's description, if a `.sheet` was beside its file.
    sheet: Option<Arc<Described>>,
}

/// A model as [`Assets`] holds it, named like a texture, with what its root spawns.
#[derive(Clone, Debug)]
struct NamedModel {
    name: Arc<str>,
    path: Arc<str>,
    nodes: Nodes,
    /// See [`Assets::remove_model`].
    removed: bool,
}

/// A prefab as [`Assets`] holds it, named like a texture, with its file's text as last read.
/// The text is `None` for a stand-in, whose instances are only their roots.
#[derive(Clone, Debug)]
struct NamedPrefab {
    name: Arc<str>,
    path: Arc<str>,
    text: Option<Arc<str>>,
}

/// How many textures, models, fonts and prefabs there are, including the white texture.
///
/// These are the indices the next added take, where [`Assets::named_from`] resumes.
pub(crate) type Counts = (usize, usize, usize, usize);

/// An asset that text names by name or path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asset<S> {
    Texture(S),
    Model(S),
    Font(S),
    Prefab(S),
}

impl<S: AsRef<str>> Asset<S> {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Texture(name) | Self::Model(name) | Self::Font(name) | Self::Prefab(name) => {
                name.as_ref()
            }
        }
    }

    pub(crate) fn as_deref(&self) -> Asset<&str> {
        match self {
            Self::Texture(name) => Asset::Texture(name.as_ref()),
            Self::Model(name) => Asset::Model(name.as_ref()),
            Self::Font(name) => Asset::Font(name.as_ref()),
            Self::Prefab(name) => Asset::Prefab(name.as_ref()),
        }
    }

    pub(crate) fn owned(&self) -> Asset<String> {
        match self {
            Self::Texture(name) => Asset::Texture(name.as_ref().to_owned()),
            Self::Model(name) => Asset::Model(name.as_ref().to_owned()),
            Self::Font(name) => Asset::Font(name.as_ref().to_owned()),
            Self::Prefab(name) => Asset::Prefab(name.as_ref().to_owned()),
        }
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Texture(_) => "texture",
            Self::Model(_) => "model",
            Self::Font(_) => "font",
            Self::Prefab(_) => "prefab",
        }
    }
}

impl Default for Assets {
    /// Only the white texture, which every renderer's textures start with.
    fn default() -> Self {
        Self {
            textures: vec![None],
            by_name: HashMap::new(),
            models: Vec::new(),
            model_names: HashMap::new(),
            fonts: Vec::new(),
            font_names: HashMap::new(),
            prefabs: Vec::new(),
            prefab_names: HashMap::new(),
            added: Vec::new(),
            failed: HashMap::new(),
            #[cfg(feature = "dev")]
            catalog: Catalog::default(),
            names: crate::ecs::next_serial(),
        }
    }
}

impl Assets {
    pub(crate) fn added(&self) -> &[Arc<str>] {
        &self.added
    }

    /// The serial of its names ([`Assets::names`]'s field). Assets added since keep it.
    pub(crate) fn names(&self) -> u64 {
        self.names
    }

    pub(crate) fn note(&mut self, what: String) {
        self.added.push(what.into());
    }

    pub(crate) fn name(&self, texture: Texture) -> Option<&str> {
        let named = self.textures.get(texture.index() as usize)?.as_ref()?;
        Some(&named.name)
    }

    /// The path of `texture`'s file, for people: a path tells them more than an ID.
    pub(crate) fn path(&self, texture: Texture) -> Option<&str> {
        let named = self.textures.get(texture.index() as usize)?.as_ref()?;
        Some(&named.path)
    }

    /// The texture `name` names, a removed one too.
    ///
    /// Its names find it until another texture loads from its file, the same way the simulation
    /// finds it.
    pub(crate) fn texture(&self, name: &str) -> Option<Texture> {
        self.by_name.get(name).copied()
    }

    /// The texture of index `index`, if a name names it and it isn't removed.
    pub(crate) fn texture_at(&self, index: u32) -> Option<Texture> {
        let named = self.textures.get(index as usize)?.as_ref()?;
        (!named.removed).then_some(named.texture)
    }

    /// Like [`texture`](Self::texture), except not a removed one: what a load finds loaded.
    pub(crate) fn live_texture(&self, name: &str) -> Option<Texture> {
        self.texture(name).filter(|&texture| !self.removed(texture))
    }

    /// The texture of index `index`, if its file's path is `path` and it isn't removed.
    ///
    /// A run restored from a snapshot uses it to find what the snapshot's run removed.
    pub(crate) fn live_texture_at(&self, index: u32, path: &str) -> Option<Texture> {
        let named = self.textures.get(index as usize)?.as_ref()?;
        (&*named.path == path && !named.removed).then_some(named.texture)
    }

    pub(crate) fn removed(&self, texture: Texture) -> bool {
        let named = self.textures.get(texture.index() as usize);
        named.is_some_and(|named| named.as_ref().is_some_and(|named| named.removed))
    }

    /// Keeps its name and path.
    pub(crate) fn remove_texture(&mut self, texture: Texture) {
        let named = self.textures.get_mut(texture.index() as usize);
        let named = named.and_then(Option::as_mut);
        named.expect("a texture of a file is named").removed = true;
    }

    pub(crate) fn counts(&self) -> Counts {
        let (textures, models) = (self.textures.len(), self.models.len());
        (textures, models, self.fonts.len(), self.prefabs.len())
    }

    /// The name and path of each texture, model, font and prefab from `from` on (see [`counts`])
    /// that isn't named by its path, in the order added.
    ///
    /// Such an asset is named by its ID, for example. A run that names assets by IDs tells the runs
    /// that follow it, like a recording tells its replay and a lockstep host tells its joiner.
    ///
    /// [`counts`]: Self::counts
    pub(crate) fn named_from(&self, from: Counts) -> impl Iterator<Item = (&str, &str)> {
        let textures = self.textures.iter().skip(from.0).flatten();
        let textures = textures.map(|named| (&named.name, &named.path));
        let models = self.models.iter().skip(from.1);
        let models = models.map(|model| (&model.name, &model.path));
        let fonts = self
            .fonts
            .iter()
            .skip(from.2)
            .map(|(name, path)| (name, path));
        let prefabs = self.prefabs.iter().skip(from.3);
        let prefabs = prefabs.map(|prefab| (&prefab.name, &prefab.path));
        let named = textures.chain(models).chain(fonts).chain(prefabs);
        let named = named.filter(|(name, path)| name != path);
        named.map(|(name, path)| (&**name, &**path))
    }

    pub(crate) fn prefab_name(&self, prefab: Prefab) -> &str {
        &self.prefabs[prefab.index()].name
    }

    /// For people, whom a path tells more than an ID.
    pub(crate) fn prefab_path(&self, prefab: Prefab) -> &str {
        &self.prefabs[prefab.index()].path
    }

    /// Whether these assets hold `prefab`. They don't if another context added it.
    pub(crate) fn has_prefab(&self, prefab: Prefab) -> bool {
        prefab.index() < self.prefabs.len()
    }

    pub(crate) fn prefab(&self, name: &str) -> Option<Prefab> {
        self.prefab_names.get(name).copied()
    }

    /// The text of `prefab` as its file was last read. `None` for a stand-in, or a prefab another
    /// context added.
    pub(crate) fn prefab_text(&self, prefab: Prefab) -> Option<&Arc<str>> {
        self.prefabs.get(prefab.index())?.text.as_ref()
    }

    /// Adds the next prefab, named `name`, from the file `path` names, with `text` (`None` for a
    /// stand-in). Each of `name` and `path` names it, unless that one names a prefab already.
    pub(crate) fn add_prefab(
        &mut self,
        path: Arc<str>,
        name: Arc<str>,
        text: Option<Arc<str>>,
    ) -> Prefab {
        let prefab = Prefab::new(self.prefabs.len());
        self.prefabs.push(NamedPrefab {
            name: name.clone(),
            path: path.clone(),
            text,
        });
        self.alias_prefab(prefab, name);
        self.alias_prefab(prefab, path);
        prefab
    }

    /// Makes `path`, another path to `prefab`'s file, name it too, unless `path` names a prefab
    /// already.
    pub(crate) fn alias_prefab(&mut self, prefab: Prefab, path: Arc<str>) {
        self.prefab_names.entry(path).or_insert(prefab);
    }

    /// Like [`add_prefab`](Self::add_prefab), with `text` the run just wrote to a new file at
    /// `path`. `path` names the new prefab in place of a prefab loaded there before and deleted
    /// since.
    #[cfg(feature = "dev")]
    pub(crate) fn add_saved_prefab(
        &mut self,
        path: Arc<str>,
        name: Arc<str>,
        text: Arc<str>,
    ) -> Prefab {
        self.prefab_names.remove(&path);
        self.add_prefab(path, name, Some(text))
    }

    /// Sets `prefab`'s text, from its file read again.
    #[cfg(feature = "dev")]
    pub(crate) fn set_prefab_text(&mut self, prefab: Prefab, text: Arc<str>) {
        self.prefabs[prefab.index()].text = Some(text);
    }

    pub(crate) fn font_name(&self, font: Font) -> &str {
        &self.fonts[font.index()].0
    }

    /// For people, in the Inspector.
    #[cfg(feature = "dev")]
    pub(crate) fn font_path(&self, font: Font) -> &str {
        &self.fonts[font.index()].1
    }

    pub(crate) fn font(&self, name: &str) -> Option<Font> {
        self.font_names.get(name).copied()
    }

    /// Adds `font`, the next added, from the file `path` names, named `name`.
    pub(crate) fn add_font(&mut self, font: Font, path: Arc<str>, name: Arc<str>) {
        assert_eq!(
            font.index(),
            self.fonts.len(),
            "fonts are named in the order they're added"
        );
        self.font_names.entry(name.clone()).or_insert(font);
        self.font_names.entry(path.clone()).or_insert(font);
        self.fonts.push((name, path));
    }

    /// Makes `path`, another path to `font`'s file, name it too, unless `path` names a font
    /// already.
    pub(crate) fn alias_font(&mut self, font: Font, path: Arc<str>) {
        self.font_names.entry(path).or_insert(font);
    }

    pub(crate) fn model_name(&self, model: Model) -> &str {
        &self.models[model.index()].name
    }

    /// For people, whom a path tells more than an ID.
    pub(crate) fn model_path(&self, model: Model) -> &str {
        &self.models[model.index()].path
    }

    /// Like [`texture`](Self::texture), for models.
    pub(crate) fn model(&self, name: &str) -> Option<Model> {
        self.model_names.get(name).copied()
    }

    /// Like [`live_texture`](Self::live_texture), for models.
    pub(crate) fn live_model(&self, name: &str) -> Option<Model> {
        self.model(name).filter(|&model| !self.model_removed(model))
    }

    /// Like [`live_texture_at`](Self::live_texture_at), for models.
    pub(crate) fn live_model_at(&self, index: usize, path: &str) -> Option<Model> {
        let model = self.models.get(index)?;
        (&*model.path == path && !model.removed).then(|| Model::new(index))
    }

    pub(crate) fn model_removed(&self, model: Model) -> bool {
        self.models
            .get(model.index())
            .is_some_and(|model| model.removed)
    }

    /// Keeps its name, path and what its root spawns.
    pub(crate) fn remove_model(&mut self, model: Model) {
        self.models[model.index()].removed = true;
    }

    /// What `model`'s root spawns. `None` for a model another context added.
    pub(crate) fn nodes(&self, model: Model) -> Option<&Nodes> {
        self.models.get(model.index()).map(|model| &model.nodes)
    }

    /// Adds the next model, named `name`, from the file `path` names, whose root spawns `nodes`.
    /// Each of `name` and `path` names it, unless that one names an unremoved model already.
    pub(crate) fn add_model(&mut self, path: Arc<str>, name: Arc<str>, nodes: Nodes) -> Model {
        let model = Model::new(self.models.len());
        self.models.push(NamedModel {
            name: name.clone(),
            path: path.clone(),
            nodes,
            removed: false,
        });
        self.alias_model(model, name);
        self.alias_model(model, path);
        model
    }

    /// Makes `path`, another path to `model`'s file, name it too, unless `path` names an unremoved
    /// model.
    pub(crate) fn alias_model(&mut self, model: Model, path: Arc<str>) {
        let models = &self.models;
        let entry = self.model_names.entry(path).or_insert(model);
        if models[entry.index()].removed {
            *entry = model;
        }
    }

    /// Sets what `model`'s root spawns, from its file read again.
    #[cfg(feature = "dev")]
    pub(crate) fn set_nodes(&mut self, model: Model, nodes: Nodes) {
        self.models[model.index()].nodes = nodes;
    }

    /// Adds `texture`, the next added, named `name`, from the file `path` names. Both `name` and
    /// `path` name it, except one that names an unremoved texture already.
    pub(crate) fn add_texture(&mut self, texture: Texture, path: Arc<str>, name: Arc<str>) {
        let named = Named {
            texture,
            name: name.clone(),
            path: path.clone(),
            removed: false,
            sheet: None,
        };
        self.put_texture(texture, Some(named));
        self.alias(texture, name);
        self.alias(texture, path);
    }

    /// The description of the baked sheet `texture` holds the colors of, if it has one.
    pub(crate) fn sheet(&self, texture: Texture) -> Option<&Described> {
        let named = self.textures.get(texture.index() as usize)?.as_ref()?;
        named.sheet.as_deref()
    }

    /// Sets the description of the baked sheet `texture` holds the colors of, `None` for none.
    pub(crate) fn set_sheet(&mut self, texture: Texture, sheet: Option<Described>) {
        let named = self.textures.get_mut(texture.index() as usize);
        if let Some(named) = named.and_then(Option::as_mut) {
            named.sheet = sheet.map(Arc::new);
        }
    }

    /// Adds `texture`, the next added, which no text names, such as a font's field.
    pub(crate) fn add_unnamed(&mut self, texture: Texture) {
        self.put_texture(texture, None);
    }

    /// Puts `named` at `texture`'s index. Nothing names those before it that aren't here yet:
    /// frames add textures of their own, such as sand's, with no word to the assets.
    fn put_texture(&mut self, texture: Texture, named: Option<Named>) {
        let at = texture.index() as usize;
        assert!(
            at >= self.textures.len(),
            "textures are named in the order they're added"
        );
        self.textures.resize_with(at, || None);
        self.textures.push(named);
    }

    /// Makes `path`, another path to `texture`'s file, name it too, unless `path` names an
    /// unremoved texture. `texture` keeps its first path.
    pub(crate) fn alias(&mut self, texture: Texture, path: Arc<str>) {
        let textures = &self.textures;
        let entry = self.by_name.entry(path).or_insert(texture);
        let named = textures[entry.index() as usize].as_ref();
        if named.is_some_and(|named| named.removed) {
            *entry = texture;
        }
    }

    /// The refusal of text that names a `kind` of asset `name` that no asset has.
    ///
    /// It says that none is loaded, and why it couldn't be loaded, if it was tried. It names
    /// `name`, which a script may give, by its first bytes.
    pub(crate) fn not_found(&self, kind: &str, name: &str) -> String {
        let failed = self.failed.get(name);
        let name = crate::reflect::shown(name);
        match failed {
            Some((code, why)) => {
                format!(
                    "no {kind} has the ID or path `{name}`, and it can't be loaded ({code}): {why}"
                )
            }
            None => format!("no {kind} loaded has the ID or path `{name}`"),
        }
    }

    /// Keeps why the last try couldn't load each asset, for [`not_found`](Self::not_found). It
    /// replaces earlier tries' reasons.
    pub(crate) fn failed(&mut self, failed: &[(&str, gg_core::Error)]) {
        let why = |error: &gg_core::Error| (error.code(), format!("{error:#}").into());
        let failed = failed
            .iter()
            .map(|(name, error)| ((*name).into(), why(error)));
        self.failed = failed.collect();
    }

    pub(crate) fn has_failed(&self, name: &str) -> bool {
        self.failed.contains_key(name)
    }

    /// Whether `asset` names one loaded and not removed, the way a load treats it.
    pub(crate) fn has<S: AsRef<str>>(&self, asset: &Asset<S>) -> bool {
        match asset {
            Asset::Texture(name) => self.live_texture(name.as_ref()).is_some(),
            Asset::Model(name) => self.live_model(name.as_ref()).is_some(),
            Asset::Font(name) => self.font(name.as_ref()).is_some(),
            Asset::Prefab(name) => self.prefab(name.as_ref()).is_some(),
        }
    }

    /// Names each asset whose path `names` has by that name, and every other asset by its path.
    ///
    /// This is how a run takes the names that its recording's run, or its lockstep host, gave.
    #[cfg(feature = "dev")]
    pub(crate) fn rename(&mut self, names: &HashMap<Arc<str>, Arc<str>>) {
        self.names = crate::ecs::next_serial();
        let Self {
            textures,
            by_name,
            models,
            model_names,
            fonts,
            font_names,
            prefabs,
            prefab_names,
            ..
        } = self;
        for (index, prefab) in prefabs.iter_mut().enumerate() {
            let at = Prefab::new(index);
            if prefab.name != prefab.path && prefab_names.get(&prefab.name) == Some(&at) {
                prefab_names.remove(&prefab.name);
            }
            prefab.name = names.get(&prefab.path).unwrap_or(&prefab.path).clone();
        }
        for (index, prefab) in prefabs.iter().enumerate() {
            let at = Prefab::new(index);
            prefab_names.entry(prefab.name.clone()).or_insert(at);
        }
        for (index, (name, path)) in fonts.iter_mut().enumerate() {
            let at = Font::new(index);
            if name != path && font_names.get(name) == Some(&at) {
                font_names.remove(name);
            }
            *name = names.get(path).unwrap_or(path).clone();
        }
        for (index, (name, _)) in fonts.iter().enumerate() {
            font_names.entry(name.clone()).or_insert(Font::new(index));
        }
        for (index, model) in models.iter_mut().enumerate() {
            let at = Model::new(index);
            if model.name != model.path && model_names.get(&model.name) == Some(&at) {
                model_names.remove(&model.name);
            }
            model.name = names.get(&model.path).unwrap_or(&model.path).clone();
        }
        // Unremoved models go first, because a name finds one loaded since in place of one removed.
        for removed in [false, true] {
            let kept = models.iter().enumerate();
            for (index, model) in kept.filter(|(_, model)| model.removed == removed) {
                model_names
                    .entry(model.name.clone())
                    .or_insert(Model::new(index));
            }
        }
        // Every old name goes before any new one comes, because one texture may take another's.
        for named in textures.iter().flatten() {
            if named.name != named.path && by_name.get(&named.name) == Some(&named.texture) {
                by_name.remove(&named.name);
            }
        }
        for named in textures.iter_mut().flatten() {
            named.name = names.get(&named.path).unwrap_or(&named.path).clone();
        }
        for removed in [false, true] {
            for named in (textures.iter().flatten()).filter(|named| named.removed == removed) {
                by_name.entry(named.name.clone()).or_insert(named.texture);
            }
        }
    }

    #[cfg(feature = "dev")]
    pub(crate) fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    #[cfg(feature = "dev")]
    pub(crate) fn set_catalog(&mut self, catalog: Catalog) {
        self.catalog = catalog;
    }

    /// See [`Catalog::bind`].
    #[cfg(feature = "dev")]
    pub(crate) fn bind(&mut self, path: Arc<str>, kind: AssetKind, id: AssetId) {
        self.catalog.bind(path, kind, id);
    }
}

/// What the layers loaded, or what was loaded where text named it, by file as [`file_of`] resolves
/// it.
///
/// So a file added again by any form of its path isn't loaded again. Removed assets are the
/// exception: their files load anew.
#[derive(Default)]
pub(crate) struct Loaded {
    /// Textures and sprite sheets share it: the texture and its size in pixels. A sheet is cut by
    /// that size.
    pub(crate) textures: HashMap<PathBuf, (Texture, [u32; 2])>,
    pub(crate) models: HashMap<PathBuf, Model>,
    pub(crate) fonts: HashMap<PathBuf, Font>,
    pub(crate) prefabs: HashMap<PathBuf, Prefab>,
    pub(crate) sounds: HashMap<PathBuf, Sound>,
    pub(crate) music: HashMap<PathBuf, Music>,
    /// What each model is made of on the renderer, by index. It's nothing for a stand-in. A reload
    /// replaces it and a removal removes it.
    pub(crate) made: Vec<Made>,
    /// Each path a shader's file was added by, with the file it resolves to. The renderer knows
    /// the shader by that path.
    pub(crate) shaders: HashMap<PathBuf, PathBuf>,
    /// The textures cut into sprite sheets. A reload at another size would move their cells.
    #[cfg(feature = "dev")]
    pub(crate) sheets: Vec<Texture>,
}

/// The name of the file at `path`: relative to `root` if it's in `root`, else as given.
///
/// Either way, it has `/` between parts. It's as the layer wrote it, not as the disk spells it, so
/// every checkout names its files alike. A case-ignoring file system may keep the case an editor
/// last saved.
pub(crate) fn name_of(root: Option<&Path>, path: &Path) -> Arc<str> {
    let relative = root.and_then(|root| path.strip_prefix(root).ok());
    let text = relative.unwrap_or(path).to_string_lossy();
    if path::MAIN_SEPARATOR == '/' {
        text.into()
    } else {
        text.replace(path::MAIN_SEPARATOR, "/").into()
    }
}

/// The files on the disk in `folder` and the folders inside it that `keep` takes, in no set order.
/// A folder not there holds none.
///
/// A link to a folder isn't followed, so a link back up can't loop.
pub(crate) fn files_in(folder: &Path, keep: impl Fn(&Path) -> bool) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        let entries = match fs::read_dir(&folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                folders.push(path);
            } else if keep(&path) {
                files.push(path);
            }
        }
    }
    Ok(files)
}

/// Whether the file at `path` has one of `extensions`, in any case.
pub(crate) fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    let extension = path.extension();
    extension.is_some_and(|extension| {
        (extensions.iter()).any(|wanted| extension.eq_ignore_ascii_case(wanted))
    })
}

/// The file at `path` as the OS resolves `.`, `..`, links and (on Windows) case, so one file is one
/// file however its path is written. `None` if the path doesn't resolve.
pub(crate) fn file_of(path: &Path) -> Option<PathBuf> {
    let _zone = gg_core::zone!();
    fs::canonicalize(path).ok()
}

/// Whether `name` is an asset ID, 16 lowercase hex digits, rather than a path (ARCHITECTURE.md's
/// Project state).
pub(crate) fn is_id(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The asset database: the textures, models, fonts and prefabs under the app's root as the scans
/// found them.
///
/// Each has its ID from its ID file, which gg-api reads. An asset the run has found keeps its ID
/// for the run even once its file is gone. It keeps the ID until the asset turns up renamed or
/// moved, and the renamed or moved asset takes the ID (see [`scanned`]).
#[cfg(feature = "dev")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Catalog {
    /// By path from the root, `/` between parts.
    assets: BTreeMap<Arc<str>, Cataloged>,
    /// The path of the asset each ID is. An ID is bound once a run.
    ids: HashMap<AssetId, Arc<str>>,
    /// The ID files whose assets the last scan didn't find: path, asset's kind, and ID if it reads.
    orphans: Vec<(Arc<str>, AssetKind, Option<AssetId>)>,
    /// Why the root couldn't be listed at the last scan, if it couldn't.
    unlisted: Option<Arc<str>>,
    /// The problems warned of, by code and path. Each warns once a run.
    warned: HashSet<(&'static str, Arc<str>)>,
}

#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cataloged {
    pub(crate) kind: AssetKind,
    pub(crate) id: Option<AssetId>,
    pub(crate) present: bool,
    /// What's wrong with its ID file at the last scan, if anything.
    pub(crate) problem: Option<Problem>,
}

/// A problem with an asset's ID file: its code (see [`scanned`]) and its warning's message.
#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Problem {
    pub(crate) code: &'static str,
    pub(crate) message: Arc<str>,
}

#[cfg(feature = "dev")]
impl Problem {
    fn new(code: &'static str, message: String) -> Self {
        let message = message.into();
        Self { code, message }
    }
}

#[cfg(feature = "dev")]
impl Catalog {
    /// The assets the last scan found, in path order.
    pub(crate) fn listed(&self) -> impl Iterator<Item = (&str, &Cataloged)> {
        let present = self
            .assets
            .iter()
            .filter(|(_, cataloged)| cataloged.present);
        present.map(|(path, cataloged)| (&**path, cataloged))
    }

    /// Whether the last scan found an asset at `path`. `path` is from the root, with `/` between
    /// parts, as in the methods below.
    pub(crate) fn present(&self, path: &str) -> bool {
        self.assets.get(path).is_some_and(|asset| asset.present)
    }

    /// The ID the asset at `path` keeps for the run.
    pub(crate) fn id(&self, path: &str) -> Option<AssetId> {
        self.assets.get(path)?.id
    }

    /// The path of the asset whose ID is `id` this run.
    pub(crate) fn path(&self, id: AssetId) -> Option<&str> {
        let path = self.ids.get(&id)?;
        (self.id(path) == Some(id)).then_some(&**path)
    }

    /// The ID files whose assets the last scan didn't find, in path order.
    pub(crate) fn orphans(&self) -> &[(Arc<str>, AssetKind, Option<AssetId>)] {
        &self.orphans
    }

    pub(crate) fn unlisted(&self) -> Option<&str> {
        self.unlisted.as_deref()
    }

    /// Takes in the asset of `kind` that the run just wrote at `path`, with its ID file holding
    /// `id`.
    ///
    /// No asset has `id` this run. This does what the next scan would, so the ID finds the asset at
    /// once.
    pub(crate) fn bind(&mut self, path: Arc<str>, kind: AssetKind, id: AssetId) {
        let cataloged = Cataloged {
            kind,
            id: Some(id),
            present: true,
            problem: None,
        };
        self.assets.insert(Arc::clone(&path), cataloged);
        self.ids.insert(id, path);
    }
}

/// Scans the assets under `root` with gg-api's `scan`, then [`scanned`].
#[cfg(feature = "dev")]
pub(crate) fn scan(
    catalog: &Catalog,
    root: &Path,
    prints: &mut Prints,
    writes: bool,
) -> Option<Catalog> {
    scanned(catalog, &asset_files::scan(root), prints, writes)
}

/// What `catalog` becomes of `found`, what a scan found under the asset root.
///
/// Returns `None` if nothing changed. Warns of each problem once a run, and writes the missing ID
/// files if `writes`.
///
/// The problems:
///
/// - `asset.no_id`: no ID file, where the run writes none.
/// - `asset.bad_meta`: an ID file that doesn't read. Its asset goes without an ID. One that reads
///   as part written is read again first ([`rewritten`]).
/// - `asset.meta_case`: a misnamed ID file, left so.
/// - `asset.duplicate_id`.
/// - `asset.orphaned`: an ID file without its asset.
/// - `asset.id_changed`.
/// - `asset.unwritten` and `asset.unlisted`: what the scan couldn't take.
///
/// The run rewrites no ID file for these problems, because one that doesn't read may be a merge's
/// conflict or someone's edit. It also warns of an ID file holding settings this engine doesn't
/// know (`asset.meta_unknown`), whose asset keeps its ID, so it isn't the asset's problem.
///
/// An asset found gets the ID its ID file holds, unless another asset has that ID this run. It
/// keeps that ID for the run, even if its ID file changes later. At a run's first scan, where two
/// hold one ID, the first by path keeps it. An asset whose ID file holds the ID of a gone asset the
/// run had takes that ID and logs `asset.renamed`. That happens after a rename that took the ID
/// file along.
///
/// Where the run `writes`, an asset's misnamed ID file is renamed for it (see [`respelled`]). An
/// asset new to the run without an ID file takes one a rename left behind, moved beside it. It
/// takes it if its file holds what that ID's asset last held (see [`renamed`]), as `prints` tell.
/// Any other asset without an ID file gets one written whole beside it. The file holds the ID the
/// asset has this run, else a drawn one. No file is written if another ID file holds that ID now.
#[cfg(feature = "dev")]
pub(crate) fn scanned<'f>(
    catalog: &Catalog,
    found: &'f Scan,
    prints: &mut Prints,
    writes: bool,
) -> Option<Catalog> {
    let mut next = catalog.clone();
    for cataloged in next.assets.values_mut() {
        cataloged.present = false;
        cataloged.problem = None;
    }
    let root_unread = found.unread.iter().find(|unread| unread.path == ".");
    next.unlisted = root_unread.map(|unread| unread.error.as_str().into());
    // All assets found are present before any takes an ID. So a duplicate's holder and a renamed
    // asset's former self are told present or gone at any path order.
    for scanned in &found.assets {
        let cataloged = (next.assets.entry(scanned.path.as_str().into())).or_insert(Cataloged {
            kind: scanned.kind,
            id: None,
            present: true,
            problem: None,
        });
        cataloged.kind = scanned.kind;
        cataloged.present = true;
    }
    let respelled = if writes {
        respelled(found)
    } else {
        HashMap::new()
    };
    let renamed = if writes {
        renamed(&next, found, &respelled, prints)
    } else {
        HashMap::new()
    };
    // Each asset's ID file as found, as renamed for it or as moved beside it.
    let moved: HashMap<&str, Result<Meta, Failure>> = (renamed.iter())
        .map(|(&path, &(_, meta))| (path, Ok(meta.clone())))
        .chain(respelled)
        .collect();
    // Each ID file another run was writing as the scan read it, as read again.
    let bad = |scanned: &&Scanned| {
        let failure = scanned.meta.as_ref().and_then(|meta| meta.as_ref().err());
        failure.is_some_and(|failure| failure.code == "asset.bad_meta")
    };
    let reread: HashMap<&str, Result<Meta, Failure>> = (found.assets.iter().filter(bad))
        .filter_map(|scanned| {
            let meta = rewritten(&Meta::path(&scanned.file), pause)?;
            Some((scanned.path.as_str(), meta))
        })
        .collect();
    let meta_of = |scanned: &'f Scanned| {
        let path = scanned.path.as_str();
        (moved.get(path))
            .or(reread.get(path))
            .or(scanned.meta.as_ref())
    };
    // Each ID an ID file holds, by the path of the first that holds it.
    let ids = (found.assets.iter()).filter_map(|scanned| match meta_of(scanned) {
        Some(Ok(meta)) => Some((format!("{}.{}", scanned.path, Meta::EXTENSION), meta.id)),
        _ => None,
    });
    let left = |orphan: &&Orphan| !renamed.values().any(|&(from, _)| from == orphan.path);
    let orphaned = (found.orphans.iter().filter(left))
        .filter_map(|orphan| Some((orphan.path.clone(), orphan.meta.as_ref().ok()?.id)));
    let mut holders: Vec<_> = ids.chain(orphaned).collect();
    holders.sort_unstable();
    let mut held = HashMap::new();
    for (path, id) in holders {
        held.entry(id).or_insert(path);
    }
    // Each ID an asset's ID file holds, by the first such asset's path. A run's first scan gives
    // the ID to that asset.
    let mut first = HashMap::new();
    for scanned in &found.assets {
        if let Some(Ok(meta)) = meta_of(scanned) {
            first.entry(meta.id).or_insert(scanned.path.as_str());
        }
    }
    for scanned in &found.assets {
        let paired = moved.contains_key(scanned.path.as_str());
        let meta = meta_of(scanned);
        let (id, problem) = identify(&mut next, &held, &first, scanned, meta, writes, paired);
        if let Some(Ok(meta)) = meta
            && !meta.unknown.is_empty()
        {
            unknown_settings(&mut next, &scanned.path, meta);
        }
        let cataloged = (next.assets.get_mut(scanned.path.as_str())).expect("found");
        (cataloged.id, cataloged.problem) = (id, problem);
    }
    let mut orphans = Vec::with_capacity(found.orphans.len());
    for orphan in found.orphans.iter().filter(left) {
        let path: Arc<str> = orphan.path.as_str().into();
        let asset = path.rsplit_once('.').map_or(&*path, |(asset, _)| asset);
        let code = "asset.orphaned";
        if once(&mut next.warned, code, &path) {
            match &orphan.meta {
                Ok(Meta { id, .. }) => warn!(
                    code,
                    path = &*path,
                    id = %id,
                    "{path} holds the ID {id}, but its asset, {asset}, isn't there: if it was \
                     renamed or moved, move this file beside it, named for it, in place of any ID \
                     file a run wrote it, and it takes this ID from the next run; otherwise delete \
                     this file"
                ),
                Err(failure) => warn!(
                    code,
                    path = &*path,
                    "{path} is the ID file of {asset}, which isn't there, and doesn't read: \
                     {failure}; delete it, or fix it and move it beside its asset, named for it, if \
                     that was renamed or moved"
                ),
            }
        }
        let id = orphan.meta.as_ref().ok().map(|meta| meta.id);
        orphans.push((path, orphan.kind, id));
    }
    next.orphans = orphans;
    for unread in &found.unread {
        let (path, error) = (&*unread.path, &*unread.error);
        let code = "asset.unlisted";
        if once(&mut next.warned, code, path) {
            warn!(
                code,
                path, error, "Can't scan {path}: {error}; no asset in it or of it has an ID"
            );
        }
    }
    (next != *catalog).then_some(next)
}

/// The ID and problem, if any, that `scanned` gets from its ID file `meta`.
///
/// `meta` was found beside the asset, or renamed for it or moved there (`paired`). [`respelled`]
/// and [`renamed`] logged that rename or move. Warns of the problem once a run. Writes the ID file
/// if it's missing and the run `writes`. Binds the ID in `next` if it's new there (see
/// [`scanned`]).
///
/// - `held`: each ID an ID file holds, by the path of the first that holds it.
/// - `first`: each ID an asset's ID file holds, by the first such asset's path.
///
/// The asset's ID this run, if any, is already in `next`.
#[cfg(feature = "dev")]
fn identify(
    next: &mut Catalog,
    held: &HashMap<AssetId, String>,
    first: &HashMap<AssetId, &str>,
    scanned: &Scanned,
    meta: Option<&Result<Meta, Failure>>,
    writes: bool,
    paired: bool,
) -> (Option<AssetId>, Option<Problem>) {
    let path = scanned.path.as_str();
    let had = next.assets[path].id;
    let written;
    let meta = match meta {
        Some(meta) => meta,
        None if !writes => {
            let code = "asset.no_id";
            let message = format!(
                "{path} has no ID file, and this run writes none, serving no tool API or joining \
                 a lockstep session: `gg run` writes one, to commit beside {path}. Until then, \
                 scenes name it by its path"
            );
            if once(&mut next.warned, code, path) {
                warn!(code, path, "{message}");
            }
            return (had, Some(Problem::new(code, message)));
        }
        None => {
            // If its ID were written back, the ID would be in two files.
            if let Some(id) = had
                && let Some(holder) = held.get(&id)
            {
                let code = "asset.duplicate_id";
                let message = format!(
                    "{path} has no ID file, and its ID this run, {id}, is in {holder} now: none is \
                     written for {path}, and the next run that writes ID files gives it a fresh one"
                );
                if once(&mut next.warned, code, path) {
                    warn!(code, path, holder = &**holder, id = %id, "{message}");
                }
                return (had, Some(Problem::new(code, message)));
            }
            let id = had.unwrap_or_else(|| {
                loop {
                    let drawn = AssetId::draw();
                    if !next.ids.contains_key(&drawn) && !held.contains_key(&drawn) {
                        break drawn;
                    }
                }
            });
            let file = Meta::path(&scanned.file);
            written = match crate::dirs::create(&file, Meta::new(id).text().as_bytes()) {
                Ok(()) => {
                    info!(
                        code = "asset.id_written",
                        path,
                        id = %id,
                        "Gave {path} the ID {id}, in its ID file {path}.meta, to commit with it"
                    );
                    Ok(Meta::new(id))
                }
                // Another run wrote it first, or is writing it.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    rewritten(&file, pause).unwrap_or_else(|| Meta::read(&file))
                }
                Err(error) => {
                    let code = "asset.unwritten";
                    let kept = match had {
                        Some(id) => {
                            format!("{path} keeps the ID {id} this run, which no file holds")
                        }
                        None => format!("{path} has no ID"),
                    };
                    let message = format!("Can't write {path}.meta: {error}; {kept}");
                    if once(&mut next.warned, code, path) {
                        warn!(code, path, error = %error, "{message}");
                    }
                    return (had, Some(Problem::new(code, message)));
                }
            };
            &written
        }
    };
    match meta {
        Ok(meta) => match had {
            Some(had) if had == meta.id => (Some(had), None),
            Some(had) => {
                let code = "asset.id_changed";
                let held = meta.id;
                let message = format!(
                    "{path}.meta now holds {held}, but {path} keeps the ID {had} until the next \
                     run, so that nothing this run names changes"
                );
                if once(&mut next.warned, code, path) {
                    warn!(code, path, id = %had, %held, "{message}");
                }
                (Some(had), Some(Problem::new(code, message)))
            }
            None => {
                let id = meta.id;
                let holder = next.ids.entry(id).or_insert_with(|| path.into());
                if **holder == *path {
                    return (Some(id), None);
                }
                let holder = Arc::clone(holder);
                let present = next
                    .assets
                    .get(&holder)
                    .is_some_and(|holder| holder.present);
                // A run's first scan gives an ID to the first by path whose ID file holds it.
                let takes = first.get(&id) == Some(&path);
                if takes && !present {
                    // The asset was renamed or moved, its ID file with it or moved after it. The ID
                    // goes with it, and the old asset is no more.
                    next.ids.insert(id, path.into());
                    next.assets.remove(&holder);
                    if !paired {
                        info!(
                            code = "asset.renamed",
                            path,
                            from = &*holder,
                            id = %id,
                            "{holder} is now {path}, its ID file with it: it keeps the ID {id}"
                        );
                    }
                    return (Some(id), None);
                }
                let code = "asset.duplicate_id";
                let message = if takes {
                    format!(
                        "{path}.meta holds {id}, {holder}'s ID this run: from the next run, {path} \
                         takes it, as the first by path whose ID file holds it, and {holder} goes \
                         without, unless {path}.meta is removed before then, for a run that writes \
                         ID files to write {path} a fresh one"
                    )
                } else {
                    format!(
                        "{path}.meta holds {id}, {holder}'s ID: {path} has no ID until its ID file \
                         is removed, after which a run that writes ID files writes it a fresh one"
                    )
                };
                if once(&mut next.warned, code, path) {
                    warn!(code, path, holder = &*holder, id = %id, "{message}");
                }
                (None, Some(Problem::new(code, message)))
            }
        },
        Err(failure) => {
            if failure.code == "asset.meta_case" {
                let code = "asset.meta_case";
                let name = path.rsplit('/').next().unwrap_or(path);
                let kept = match had {
                    Some(id) => format!("{path} keeps the ID {id} until the next run"),
                    None => format!("until then {path} has no ID"),
                };
                let message = format!(
                    "{path}: {failure}, which some file systems tell apart: rename it \
                     `{name}.meta`; {kept}"
                );
                if once(&mut next.warned, code, path) {
                    let file = scanned.misnamed.as_deref();
                    warn!(code, path, file, "{message}");
                }
                (had, Some(Problem::new(code, message)))
            } else {
                let code = "asset.bad_meta";
                let file = format!("{path}.{}", Meta::EXTENSION);
                let kept = match had {
                    Some(id) => format!("its asset keeps the ID {id} until the next run"),
                    None => "its asset has no ID".to_owned(),
                };
                let message = format!(
                    "{file} doesn't read as an ID file: {failure}; {kept}, and the file is left as \
                     it is, as it may be a merge's conflict or someone's edit: fix it, or remove it \
                     for a run that writes ID files to write a fresh one"
                );
                if once(&mut next.warned, code, &file) {
                    let id = had.map(|id| id.to_string());
                    warn!(code, path = &*file, id, "{message}");
                }
                (had, Some(Problem::new(code, message)))
            }
        }
    }
}

/// Warns once a run that the ID file of the asset at `path` holds settings this engine doesn't know
/// (`asset.meta_unknown`), such as a newer engine's.
///
/// The asset keeps the ID the file holds, and the run never rewrites the file. It isn't a
/// [`Problem`], because the ID reads.
#[cfg(feature = "dev")]
fn unknown_settings(next: &mut Catalog, path: &str, meta: &Meta) {
    let code = "asset.meta_unknown";
    let file = format!("{path}.{}", Meta::EXTENSION);
    if once(&mut next.warned, code, &file) {
        let (names, id) = (meta.unknown_names(), meta.id);
        warn!(
            code,
            path = &*file,
            id = %id,
            settings = &*names,
            "{file} holds settings this engine doesn't know, {names}, as a newer engine's or \
             misspelt ones: {path} keeps the ID {id}, the settings are ignored and kept in the \
             file, and the cooker refuses them; remove or fix them, or run the engine that wrote \
             them"
        );
    }
}

/// How many times an ID file read as part written is read again, at most.
///
/// Where hard links fail, as on FAT and exFAT, another run writes an ID file in place
/// ([`dirs::create`]). Its text is under 40 bytes, written at once, so it shows whole within
/// moments. One that stays part written costs a scan `REREADS` × [`PAUSE`], 20 ms.
#[cfg(feature = "dev")]
const REREADS: u32 = 5;

/// The wait before each read again.
#[cfg(feature = "dev")]
const PAUSE: Duration = Duration::from_millis(4);

#[cfg(feature = "dev")]
fn pause() {
    std::thread::sleep(PAUSE);
}

/// What the ID file at `file` holds once whole, if it may have been read part written.
///
/// It reads the file again while its text is part written ([`part_written`]), calling `wait`
/// before each read again, up to [`REREADS`] times. Returns:
///
/// - what the first text not part written holds, or why it doesn't read;
/// - `None` if the file can't be read as text, or stays part written. The first read's failure
///   then stands.
#[cfg(feature = "dev")]
fn rewritten(file: &Path, mut wait: impl FnMut()) -> Option<Result<Meta, Failure>> {
    for read in 0..=REREADS {
        if read > 0 {
            wait();
        }
        let text = fs::read_to_string(file).ok()?;
        if !part_written(&text) {
            return Some(Meta::parse(&text));
        }
    }
    None
}

/// Whether `text` begins an ID file as a run writes one ([`Meta::text`]), and stops short.
///
/// An empty file counts, because a run creates the file before writing it.
#[cfg(feature = "dev")]
fn part_written(text: &str) -> bool {
    // Every ID's text has one length and shape. Its digits match any hex digit.
    const ID: &str = "5f3c9a1e07b2d846";
    let whole = Meta::new(ID.parse().expect("an ID")).text();
    let digits = whole.find(ID).expect("the text holds its ID");
    let digits = digits..digits + ID.len();
    let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    text.len() < whole.len()
        && (text.bytes().zip(whole.bytes()).enumerate())
            .all(|(at, (b, w))| if digits.contains(&at) { hex(b) } else { b == w })
}

/// The assets `found` that take an ID file a rename left behind.
///
/// Such an asset is new to the run and has no ID file. Its file holds what the ID file's asset last
/// held (per `prints`), and what no other left-behind ID file's asset held. Each asset comes by its
/// path, with that ID file's path and what it holds. The ID file is moved beside the asset. Logs
/// `asset.renamed`.
///
/// An ID file is left behind if the scan finds it without its asset, and it holds an ID that no
/// asset has this run. No asset found may hold that ID in its ID file either, as found or
/// `respelled`. Two new assets alike, or two ID files left behind whose assets were alike, pair
/// with none, because a copy may be either. The move never writes over an ID file there. Of runs
/// moving one ID file at once, only one moves it ([`dirs::move_once`]). A failed move leaves the ID
/// file where it was.
///
/// Reads each new asset's file of a length such an asset had (see [`Prints`]).
#[cfg(feature = "dev")]
fn renamed<'f>(
    next: &Catalog,
    found: &'f Scan,
    respelled: &HashMap<&str, Result<Meta, Failure>>,
    prints: &mut Prints,
) -> HashMap<&'f str, (&'f str, &'f Meta)> {
    let as_found = (found.assets.iter()).filter_map(|scanned| scanned.meta.as_ref());
    let held: HashSet<AssetId> = (as_found.chain(respelled.values()))
        .filter_map(|meta| Some(meta.as_ref().ok()?.id))
        .collect();
    let taken = |id: &AssetId| {
        let holder = next.ids.get(id).and_then(|holder| next.assets.get(holder));
        held.contains(id) || holder.is_some_and(|holder| holder.present)
    };
    let mut left: HashMap<Print, Vec<(&Orphan, &Meta)>> = HashMap::new();
    for orphan in &found.orphans {
        if let Ok(meta) = &orphan.meta
            && !taken(&meta.id)
            && let Some(&print) = prints.by_id.get(&meta.id)
        {
            left.entry(print).or_default().push((orphan, meta));
        }
    }
    if left.is_empty() {
        return HashMap::new();
    }
    let lengths: HashSet<u64> = left.keys().map(|print| print.length).collect();
    let mut new: HashMap<Print, Vec<&Scanned>> = HashMap::new();
    for scanned in &found.assets {
        let fresh = scanned.meta.is_none() && next.id(&scanned.path).is_none();
        let alike = (scanned.stamp).is_none_or(|(_, length)| lengths.contains(&length));
        if fresh
            && alike
            && let Some(print) = prints.of(scanned)
        {
            new.entry(print).or_default().push(scanned);
        }
    }
    let mut renamed = HashMap::new();
    #[expect(
        clippy::iter_over_hash_type,
        reason = "each print moves files of its own, so the order reaches only the log"
    )]
    for (print, assets) in &new {
        let ([asset], Some(&[(orphan, meta)])) = (&assets[..], left.get(print).map(Vec::as_slice))
        else {
            continue;
        };
        if dirs::move_once(&orphan.file, &Meta::path(&asset.file)).is_err() {
            continue;
        }
        let (path, from, id) = (asset.path.as_str(), orphan.path.as_str(), meta.id);
        let was = from.rsplit_once('.').map_or(from, |(asset, _)| asset);
        info!(
            code = "asset.renamed",
            path,
            from = was,
            id = %id,
            "{was} is now {path}, its file as it was: its ID file is moved beside it, so that it \
             keeps the ID {id}"
        );
        renamed.insert(path, (from, meta));
    }
    renamed
}

/// The assets `found` whose ID files are misnamed (`asset.meta_case`).
///
/// Each comes by its path, with what its ID file holds once renamed for it ([`dirs::respell`]).
/// Logs `asset.meta_renamed` for each. One that can't be renamed is left out, and warned of as
/// misnamed.
#[cfg(feature = "dev")]
fn respelled(found: &Scan) -> HashMap<&str, Result<Meta, Failure>> {
    let mut respelled = HashMap::new();
    for scanned in &found.assets {
        let (Some(Err(failure)), Some(misnamed)) = (&scanned.meta, &scanned.misnamed) else {
            continue;
        };
        let name = misnamed.rsplit('/').next().unwrap_or(misnamed);
        let (from, to) = (scanned.file.with_file_name(name), Meta::path(&scanned.file));
        if failure.code != "asset.meta_case" || dirs::respell(&from, &to).is_err() {
            continue;
        }
        let path = scanned.path.as_str();
        info!(
            code = "asset.meta_renamed",
            path,
            from = &**misnamed,
            "Renamed {misnamed} {path}.meta, as {path} is spelled: their names differed in case or \
             Unicode form alone, which some file systems tell apart"
        );
        respelled.insert(path, Meta::read(&to));
    }
    respelled
}

/// What tells a renamed asset's file from another: its length and a hash of its bytes.
///
/// The hash mixes in each 8 bytes in turn by SplitMix64's mix. Files of one length collide by
/// chance about once in 2^64 pairs.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Print {
    length: u64,
    hash: u64,
}

#[cfg(feature = "dev")]
impl Print {
    /// How much of a file is read at a time. It's a multiple of 8, so only the last part ends
    /// mid-word.
    const CHUNK: usize = 1 << 16;

    /// The print of the file at `path`. Fails like reading it.
    fn of(path: &Path) -> io::Result<Self> {
        let _zone = gg_core::zone!();
        let mut file = File::open(path)?;
        let mut chunk = Vec::with_capacity(Self::CHUNK);
        let (mut length, mut hash) = (0, 0);
        loop {
            chunk.clear();
            (&mut file)
                .take(Self::CHUNK as u64)
                .read_to_end(&mut chunk)?;
            length += chunk.len() as u64;
            hash = mixed(hash, &chunk);
            if chunk.len() < Self::CHUNK {
                return Ok(Self { length, hash });
            }
        }
    }
}

/// `hash` with `bytes` mixed into it, as little-endian words of 8, the last padded with zeros.
#[cfg(feature = "dev")]
pub(crate) fn mixed(hash: u64, bytes: &[u8]) -> u64 {
    bytes.chunks(8).fold(hash, |hash, word| {
        let mut padded = [0; 8];
        padded[..word.len()].copy_from_slice(word);
        mix64(hash ^ u64::from_le_bytes(padded))
    })
}

/// The assets' [`Print`]s, which pair a renamed asset with the ID file its rename left behind (see
/// [`scanned`]).
///
/// It holds each file's print, by path from the root, with its stamp as read. So a file is read
/// again only once it changes. It also holds each ID's print, of what its asset last held, for
/// assets found and for those whose ID files are left behind. A run that writes ID files keeps the
/// prints in its clone's [`cache`] for the next run. So a rename made while no run watched pairs as
/// the next run starts.
#[cfg(feature = "dev")]
#[derive(Debug, Default)]
pub(crate) struct Prints {
    by_path: HashMap<Arc<str>, (Option<Stamp>, Print)>,
    by_id: HashMap<AssetId, Print>,
    /// Whether the cache couldn't be written this run. The failure warns once.
    unsaved: bool,
}

/// What a clone's cache holds: the prints of the assets under the asset root, which resolves to
/// `root`.
///
/// The cache file's name is a hash of `root`. A file's entry is its path from the root, when it
/// last changed in nanoseconds since 1970, its length and its hash. An ID's entry is the ID, length
/// and hash.
#[cfg(feature = "dev")]
#[derive(Serialize, Deserialize)]
struct Cached {
    root: String,
    files: Vec<(String, u64, u64, u64)>,
    ids: Vec<(String, u64, u64)>,
}

/// The most a cache file may hold, because it's read whole.
#[cfg(feature = "dev")]
const MOST_CACHED: u64 = 1 << 26;

#[cfg(feature = "dev")]
impl Prints {
    /// What the cache at `cache` holds of `root`. None if the cache is missing, unreadable or
    /// another root's.
    pub(crate) fn read(cache: &Path, root: &Path) -> Self {
        let _zone = gg_core::zone!();
        let read = dirs::read_file(cache, MOST_CACHED).ok();
        let cached = read.and_then(|bytes| serde_json::from_slice::<Cached>(&bytes).ok());
        let root = file_of(root).map(|root| root.to_string_lossy().into_owned());
        let Some(cached) = cached.filter(|cached| Some(&cached.root) == root.as_ref()) else {
            return Self::default();
        };
        let files = cached.files.into_iter().map(|(path, nanos, length, hash)| {
            let changed = SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos);
            (
                path.into(),
                (Some((changed, length)), Print { length, hash }),
            )
        });
        let ids = (cached.ids.into_iter())
            .filter_map(|(id, length, hash)| Some((id.parse().ok()?, Print { length, hash })));
        Self {
            by_path: files.collect(),
            by_id: ids.collect(),
            unsaved: false,
        }
    }

    /// Writes the prints of `root` to the cache at `cache`, whole like [`dirs::write`]. Warns
    /// `asset.no_cache` once a run if it can't.
    pub(crate) fn save(&mut self, cache: &Path, root: &Path) {
        let _zone = gg_core::zone!();
        let nanos = |stamp: &Option<Stamp>| {
            let (changed, _) = (*stamp)?;
            let since = changed.duration_since(SystemTime::UNIX_EPOCH).ok()?;
            u64::try_from(since.as_nanos()).ok()
        };
        let files = self.by_path.iter().filter_map(|(path, (stamp, print))| {
            Some((path.to_string(), nanos(stamp)?, print.length, print.hash))
        });
        let ids = (self.by_id.iter()).map(|(id, print)| (id.to_string(), print.length, print.hash));
        let cached = Cached {
            root: file_of(root).map_or_else(String::new, |root| root.to_string_lossy().into()),
            files: files.collect(),
            ids: ids.collect(),
        };
        let text = serde_json::to_vec(&cached).expect("prints serialize");
        if let Err(error) = dirs::write(cache, &text)
            && !mem::replace(&mut self.unsaved, true)
        {
            warn!(
                code = "asset.no_cache",
                path = %cache.display(),
                error = %error,
                "Can't keep the assets' prints in {}: {error}; an asset renamed while no run \
                 watches the asset root gets a fresh ID at the next",
                cache.display()
            );
        }
    }

    /// The print of `scanned`'s file, read unless kept since it last changed. `None` if unreadable.
    fn of(&mut self, scanned: &Scanned) -> Option<Print> {
        if let Some(&(stamp, print)) = self.by_path.get(scanned.path.as_str())
            && stamp.is_some()
            && stamp == scanned.stamp
        {
            return Some(print);
        }
        let print = Print::of(&scanned.file).ok()?;
        let path = scanned.path.as_str().into();
        self.by_path.insert(path, (scanned.stamp, print));
        Some(print)
    }

    /// Takes the prints of the assets `found` that have IDs in `catalog`, each as its ID's print
    /// too.
    ///
    /// Reads again the files that changed since last read. Keeps the prints of the IDs that the ID
    /// files `found` left behind hold, and forgets the rest. Returns whether any changed.
    pub(crate) fn update(&mut self, catalog: &Catalog, found: &Scan) -> bool {
        let was = mem::take(&mut self.by_path);
        let mut changed = false;
        let mut ids = HashSet::new();
        for scanned in &found.assets {
            let Some(id) = catalog.id(&scanned.path) else {
                continue;
            };
            ids.insert(id);
            let path: Arc<str> = scanned.path.as_str().into();
            let print = match was.get(&path) {
                Some(&(stamp, print)) if stamp.is_some() && stamp == scanned.stamp => print,
                // The file may be being written, or held by its writer: a later look reads it.
                _ => match Print::of(&scanned.file) {
                    Ok(print) => {
                        changed = true;
                        print
                    }
                    Err(_) => continue,
                },
            };
            self.by_path.insert(path, (scanned.stamp, print));
            changed |= self.by_id.insert(id, print) != Some(print);
        }
        let left = found.orphans.iter();
        ids.extend(left.filter_map(|orphan| Some(orphan.meta.as_ref().ok()?.id)));
        let count = self.by_id.len();
        self.by_id.retain(|id, _| ids.contains(id));
        changed || self.by_id.len() != count || self.by_path.len() != was.len()
    }
}

/// Where the [`Prints`] of the assets under `root` are kept between runs of app `app`.
///
/// It's a file named by a hash of the path the root resolves to, in the app's cache directory (see
/// [`dirs::dir`]). So each clone of a game keeps its own, whichever build runs it. `None` without
/// the directory, or for a root that doesn't resolve.
#[cfg(feature = "dev")]
pub(crate) fn cache(app: &str, root: &Path) -> Option<PathBuf> {
    let root = file_of(root)?;
    let dir = dirs::dir(app, Kind::Cache, std::env::consts::OS, |name| {
        std::env::var_os(name)
    })?;
    let key = mixed(0, root.as_os_str().as_encoded_bytes());
    Some(dir.join("assets").join(format!("{key:016x}.json")))
}

/// Whether the problem `code` with what's at `about` is new to `warned`, which then holds it.
#[cfg(feature = "dev")]
fn once(warned: &mut HashSet<(&'static str, Arc<str>)>, code: &'static str, about: &str) -> bool {
    warned.insert((code, about.into()))
}

#[cfg(test)]
mod tests;
