//! Assets by name, and the handles worlds hold of them.
//!
//! Scenes, snapshots, recordings, lockstep inputs, the world's hash and the tool API name a texture
//! by its asset ID, else by its path. They don't use a handle, because a handle is the renderer's
//! own, and a restart elsewhere must find the texture again.
//!
//! In development builds, `Catalog` is the asset database: the assets under the root and the IDs
//! their ID files hold. The engine's `assets` scans it, loads files, and keeps loaded files by the
//! file the OS resolves.

use std::collections::HashMap;
#[cfg(feature = "dev")]
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "dev")]
use gg_api::asset::{AssetId, AssetKind};
use gg_core::Result;
use gg_diag::Code;
use gg_renderer::{PackedSheet, PackedSheets, Texture};

use crate::models::{Model, Nodes};
use crate::reflect::Value;
use crate::sheet::Described;
use crate::{Component, Entity, Reflect, Transform, World};

/// What a diagnostic about the asset that `name` names is about: its ID where `name` is one, 16
/// lowercase hex digits not all zero, else its path.
pub(crate) fn about_asset(name: &str) -> gg_diag::About {
    let hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    let id = (name.len() == 16 && name.bytes().all(hex))
        .then(|| u64::from_str_radix(name, 16).ok())
        .flatten()
        .filter(|&id| id != 0);
    match id {
        Some(id) => gg_diag::About::default().asset(id),
        None => gg_diag::About::default().path(name),
    }
}

/// A font that `Context::add_font` or named text loaded.
///
/// It is the font's index in its context, held by `TextStyle` and `Text`. Scenes, recordings,
/// snapshots and the tool API name it like a texture: by asset ID, else by path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Font(u32);

impl Font {
    /// The font at `index` among its context's.
    #[doc(hidden)]
    pub fn new(index: usize) -> Self {
        Self(u32::try_from(index).expect("fewer than 2^32 fonts"))
    }

    /// Its index among its context's fonts.
    #[doc(hidden)]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A prefab added by `Context::add_prefab` or loaded from text: its index among its context's,
/// held by a [`PrefabRoot`].
///
/// Scenes, recordings, snapshots and the tool API name it like they name a texture: by asset ID,
/// else path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Prefab(u32);

impl Prefab {
    /// The prefab at `index` among its context's.
    #[doc(hidden)]
    pub fn new(index: usize) -> Self {
        Self(u32::try_from(index).expect("fewer than 2^32 prefabs"))
    }

    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }

    /// Spawns an instance at `at`, as [`PrefabRoot`] says, and returns its root.
    ///
    /// The root is a `PrefabRoot` entity at `at` with the prefab root's other components. The
    /// prefab's other entities go under it. The root's ID is drawn from the world's stream, and the
    /// others' IDs are mixed from it, so a world seeded alike spawns alike. Exclusive fields the
    /// instance holds true, such as a primary `Camera`'s, are made false on the world's other
    /// entities. It reads the prefab's text and allocates: spawn as a level loads,
    /// not each tick.
    ///
    /// Fails, spawning nothing, where a scene naming the prefab fails to load. Examples are
    /// `reflect.unknown_type` for a component type the world hasn't registered,
    /// `scene.prefab_cycle` for a prefab that links itself, and `scene.prefab_variant` for one
    /// whose root links another.
    ///
    /// # Panics
    ///
    /// - If `world` doesn't share the assets of the context that added the prefab. A layer's
    ///   world doesn't until it's the context's.
    pub fn spawn(self, world: &mut World, at: Transform) -> Result<Entity> {
        world.spawn_prefab(self, at)
    }
}

/// The root of a prefab's instance.
///
/// The world spawns the instance when an entity comes with this component ([`Prefab::spawn`], a
/// loaded scene, a tool's create or add) or is given another prefab. The world takes the instance
/// away along with the component. The root keeps its own [`Transform`], which places the instance,
/// and takes the prefab root's other components. The prefab's other entities go under it. Each
/// one's ID is mixed from the root's and the prefab's own. So only the root's ID is needed to give
/// them wherever it's loaded, made or restored, and references to the prefab's entities mean the
/// instance's. A prefab entity may link another prefab, whose IDs mix again from its own.
///
/// An instance keeps only what differs from its prefab, field by field, and a scene saves that.
/// In a development run that serves the tool API, fields left as the prefab has them follow its
/// file as it changes. Tools can change the instance's fields and add components and children.
/// They can't take away the prefab's entities or components (`ecs.prefab_entity`). They can
/// change the root's prefab, take it away with its entities, unlink the instance into plain
/// entities, and revert a field to the prefab's.
///
/// The world keeps it, like it keeps [`Parent`](crate::Parent): scenes, the tool API's operations
/// and [`Prefab::spawn`] give it. Code reads it but can't change it, because the entities under it
/// would then be another prefab's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Reflect)]
pub struct PrefabRoot(pub Prefab);

// Not `Writable`: only the world changes it, and the world spawns its instance when it does.
impl Component for PrefabRoot {}

/// The textures, models, fonts and prefabs a context added, by index, each with its file's path.
///
/// The path is relative to the app's root (`App::root`), with `/` between parts, or as given for
/// a file outside it. A model's images take the model's path and their order, as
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
pub struct Assets {
    textures: Vec<Option<Named>>,
    /// Each texture loaded from a file, by its name and by each path the layers gave its file.
    /// Where two textures have one key, the first added keeps it. The other `_names` maps are
    /// keyed alike.
    by_name: HashMap<Arc<str>, Texture>,
    models: Vec<NamedModel>,
    model_names: HashMap<Arc<str>, Model>,
    fonts: Vec<NamedFont>,
    font_names: HashMap<Arc<str>, Font>,
    prefabs: Vec<NamedPrefab>,
    prefab_names: HashMap<Arc<str>, Prefab>,
    /// What the layers added, plus textures loaded where text named them, and stand-ins, in order.
    /// Each line has how many meshes, shaders and textures there were after it, as
    /// `texture 1 1 2 assets/logo.png`. A snapshot reuses opaque indices only when assets match.
    /// A local restart can remap game draws by name and type. Named assets load again on restore.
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
    ///
    /// The line of an asset that goes by no name ([`forget`](Self::forget)) begins with
    /// `forgotten `, so a run that follows this one names it by none either.
    added: Vec<Arc<str>>,
    /// How many entries in `added` begin with `"engine "`.
    engine_noted: usize,
    /// Why each texture that text named by an unknown name couldn't load at the last try.
    ///
    /// Each holds the error's code and message, for refusing text that names the texture. Only the
    /// last try's failures are kept: that text is refused just after, so names that never load
    /// don't pile up.
    failed: HashMap<Arc<str>, (Code, Arc<str>)>,
    /// The asset database, as `Context::scan_assets` last left it.
    #[cfg(feature = "dev")]
    catalog: Catalog,
    /// Each path an asset lost as its file moved, with the asset. Only a text that loaded before
    /// reads by it ([`with_lost_paths`](Self::with_lost_paths)), because the next run finds nothing
    /// by it.
    #[cfg(feature = "dev")]
    lost: HashMap<Arc<str>, Value>,
    /// A serial no other assets' names have had, taken anew as names change. Two with one serial
    /// name each asset both hold alike, so the world's hash keeps terms that read them.
    names: u64,
    /// A serial bumped whenever an asset is added, removed, aliased, renamed or given new prefab
    /// text or model nodes.
    revision: u64,
    /// How the textures of trimmed sheets hold them, for draws, and a serial taken anew as it
    /// changes.
    packed: Arc<PackedSheets>,
    packed_serial: u64,
    /// The assets watched, each with whether a name has found it since
    /// ([`watch_names`](Self::watch_names)). Copies of these assets note it together.
    watched: Vec<(Value, Arc<AtomicBool>)>,
}

#[derive(Clone, Debug)]
struct Named {
    texture: Texture,
    /// Its ID, else its path.
    name: Arc<str>,
    /// The path as the first layer to add it wrote it, following moves.
    path: Arc<str>,
    /// See [`Assets::remove_texture`].
    removed: bool,
    /// See [`Assets::forget`].
    forgotten: bool,
    /// Its baked sheet's description, if a `.sheet` was beside its file.
    sheet: Option<Arc<Described>>,
}

/// A model as [`Assets`] holds it, named like a texture, with what its root spawns.
#[derive(Clone, Debug)]
struct NamedModel {
    name: Arc<str>,
    path: Arc<str>,
    nodes: Nodes,
    /// The parts and draws of `nodes` alone, which edits keep for an undo.
    #[cfg(feature = "dev")]
    kept: Arc<Nodes>,
    /// See [`Assets::remove_model`].
    removed: bool,
    /// See [`Assets::forget`].
    forgotten: bool,
}

/// A font as [`Assets`] holds it, named like a texture.
#[derive(Clone, Debug)]
struct NamedFont {
    name: Arc<str>,
    path: Arc<str>,
    /// See [`Assets::forget`].
    forgotten: bool,
}

#[cfg(feature = "dev")]
fn kept(nodes: &Nodes) -> Arc<Nodes> {
    Arc::new(Nodes {
        parts: nodes.parts.clone(),
        draws: nodes.draws.clone(),
        ..Nodes::default()
    })
}

/// A prefab as [`Assets`] holds it, named like a texture, with its file's text as last read.
/// The text is `None` for a stand-in, whose instances are only their roots.
#[derive(Clone, Debug)]
struct NamedPrefab {
    name: Arc<str>,
    path: Arc<str>,
    text: Option<Arc<str>>,
    /// See [`Assets::forget`].
    forgotten: bool,
}

/// How many textures, models, fonts and prefabs there are, including the white texture.
///
/// These are the indices the next added take, where [`Assets::named_from`] resumes.
pub type Counts = (usize, usize, usize, usize);

/// Texture, model and prefab handles collected from reflected components.
#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct AssetRefs {
    pub textures: Vec<Texture>,
    pub models: Vec<Model>,
    pub prefabs: Vec<Prefab>,
}

impl AssetRefs {
    /// Empties all lists while keeping their allocations.
    pub fn clear(&mut self) {
        self.textures.clear();
        self.models.clear();
        self.prefabs.clear();
    }

    /// Whether no textures, models or prefabs were collected.
    pub fn is_empty(&self) -> bool {
        self.textures.is_empty() && self.models.is_empty() && self.prefabs.is_empty()
    }
}

/// An asset that text names by name or path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asset<S> {
    Texture(S),
    Model(S),
    Font(S),
    Prefab(S),
}

impl<S: AsRef<str>> Asset<S> {
    /// The asset's name, whatever its kind.
    pub fn name(&self) -> &str {
        match self {
            Self::Texture(name) | Self::Model(name) | Self::Font(name) | Self::Prefab(name) => {
                name.as_ref()
            }
        }
    }

    /// The same asset, its name borrowed.
    pub fn as_deref(&self) -> Asset<&str> {
        match self {
            Self::Texture(name) => Asset::Texture(name.as_ref()),
            Self::Model(name) => Asset::Model(name.as_ref()),
            Self::Font(name) => Asset::Font(name.as_ref()),
            Self::Prefab(name) => Asset::Prefab(name.as_ref()),
        }
    }

    /// The same asset, its name owned.
    pub fn owned(&self) -> Asset<String> {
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
            engine_noted: 0,
            failed: HashMap::new(),
            #[cfg(feature = "dev")]
            catalog: Catalog::default(),
            #[cfg(feature = "dev")]
            lost: HashMap::new(),
            names: crate::ecs::next_serial(),
            revision: crate::ecs::next_serial(),
            packed: Arc::default(),
            packed_serial: 0,
            watched: Vec::new(),
        }
    }
}

impl Assets {
    /// A serial bumped whenever assets, their names, prefab texts or model nodes change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Bumps [`revision`](Self::revision).
    pub fn bump_revision(&mut self) {
        self.revision = crate::ecs::next_serial();
    }
    /// What was added and removed, in order, as the `added` field says.
    pub fn added(&self) -> &[Arc<str>] {
        &self.added
    }

    /// The serial of its names ([`Assets::names`]'s field). Assets added since keep it.
    pub(crate) fn names(&self) -> u64 {
        self.names
    }

    /// Notes `what` among [`added`](Self::added), such as a mesh's addition or removal.
    pub fn note(&mut self, what: String) {
        if what.starts_with("engine ") {
            self.engine_noted += 1;
        }
        self.added.push(what.into());
    }

    /// How many engine-added shader and mesh notes [`added`](Self::added) holds.
    pub fn engine_noted(&self) -> usize {
        self.engine_noted
    }

    /// The name of `texture`; `None` for a texture of no file.
    pub fn name(&self, texture: Texture) -> Option<&str> {
        let named = self.textures.get(texture.index() as usize)?.as_ref()?;
        Some(&named.name)
    }

    /// The path of `texture`'s file, for people: a path tells them more than an ID.
    pub fn path(&self, texture: Texture) -> Option<&str> {
        let named = self.textures.get(texture.index() as usize)?.as_ref()?;
        Some(&named.path)
    }

    /// The texture `name` names, a removed one too.
    ///
    /// Its names find it until another texture loads from its file, the same way the simulation
    /// finds it.
    pub fn texture(&self, name: &str) -> Option<Texture> {
        let texture = self.by_name.get(name).copied()?;
        self.found(Value::Texture(texture));
        Some(texture)
    }

    /// The texture of index `index`, if a name names it and it isn't removed.
    pub fn texture_at(&self, index: u32) -> Option<Texture> {
        let named = self.textures.get(index as usize)?.as_ref()?;
        (!named.removed).then_some(named.texture)
    }

    /// Like [`texture`](Self::texture), except not a removed one: what a load finds loaded.
    pub fn live_texture(&self, name: &str) -> Option<Texture> {
        self.texture(name).filter(|&texture| !self.removed(texture))
    }

    /// The texture of index `index`, if its file's path is `path` and it isn't removed.
    ///
    /// A run restored from a snapshot uses it to find what the snapshot's run removed.
    pub fn live_texture_at(&self, index: u32, path: &str) -> Option<Texture> {
        let named = self.textures.get(index as usize)?.as_ref()?;
        (&*named.path == path && !named.removed).then_some(named.texture)
    }

    /// Whether `texture` was removed ([`remove_texture`](Self::remove_texture)).
    pub fn removed(&self, texture: Texture) -> bool {
        let named = self.textures.get(texture.index() as usize);
        named.is_some_and(|named| named.as_ref().is_some_and(|named| named.removed))
    }

    /// Keeps its name and path.
    pub fn remove_texture(&mut self, texture: Texture) {
        let named = self.textures.get_mut(texture.index() as usize);
        let named = named.and_then(Option::as_mut);
        named.expect("a texture of a file is named").removed = true;
        self.bump_revision();
    }

    /// How many of each kind of asset there are ([`Counts`]).
    pub fn counts(&self) -> Counts {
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
    pub fn named_from(&self, from: Counts) -> impl Iterator<Item = (&str, &str)> {
        let named = self.each_from(from).filter(|(_, name, path)| name != path);
        named.map(|(_, name, path)| (name, path))
    }

    /// Each texture, model, font and prefab from `from` on (see [`counts`](Self::counts)), in the
    /// order added: the value a component holds of it, its name and its path.
    ///
    /// It leaves out those that go by no name ([`forget`](Self::forget)).
    pub fn each_from(&self, from: Counts) -> impl Iterator<Item = (Value, &str, &str)> {
        let textures = self.textures.iter().skip(from.0).flatten();
        let textures = textures
            .filter(|named| !named.forgotten)
            .map(|named| (Value::Texture(named.texture), &named.name, &named.path));
        let models = self.models.iter().enumerate().skip(from.1);
        let models = models
            .filter(|(_, model)| !model.forgotten)
            .map(|(at, model)| (Value::Model(Model::new(at)), &model.name, &model.path));
        let fonts = self.fonts.iter().enumerate().skip(from.2);
        let fonts = fonts
            .filter(|(_, font)| !font.forgotten)
            .map(|(at, font)| (Value::Font(Font::new(at)), &font.name, &font.path));
        let prefabs = self.prefabs.iter().enumerate().skip(from.3);
        let prefabs = prefabs
            .filter(|(_, prefab)| !prefab.forgotten)
            .map(|(at, prefab)| (Value::Prefab(Prefab::new(at)), &prefab.name, &prefab.path));
        let each = textures.chain(models).chain(fonts).chain(prefabs);
        each.map(|(asset, name, path)| (asset, &**name, &**path))
    }

    /// The name of `prefab`.
    pub fn prefab_name(&self, prefab: Prefab) -> &str {
        &self.prefabs[prefab.index()].name
    }

    /// For people, whom a path tells more than an ID.
    pub fn prefab_path(&self, prefab: Prefab) -> &str {
        &self.prefabs[prefab.index()].path
    }

    /// Whether these assets hold `prefab`. They don't if another context added it.
    pub(crate) fn has_prefab(&self, prefab: Prefab) -> bool {
        prefab.index() < self.prefabs.len()
    }

    /// The prefab named `name`, by its name or path.
    pub fn prefab(&self, name: &str) -> Option<Prefab> {
        let prefab = self.prefab_names.get(name).copied()?;
        self.found(Value::Prefab(prefab));
        Some(prefab)
    }

    /// The text of `prefab` as its file was last read. `None` for a stand-in, or a prefab another
    /// context added.
    pub fn prefab_text(&self, prefab: Prefab) -> Option<&Arc<str>> {
        self.prefabs.get(prefab.index())?.text.as_ref()
    }

    /// Each prefab's path and text, as its file was last read. It leaves out stand-ins.
    pub fn prefab_texts(&self) -> impl Iterator<Item = (&str, &str)> {
        let prefabs = self.prefabs.iter();
        prefabs.filter_map(|prefab| Some((&*prefab.path, &**prefab.text.as_ref()?)))
    }

    /// Adds the next prefab, named `name`, from the file `path` names, with `text` (`None` for a
    /// stand-in). Each of `name` and `path` names it, unless that one names a prefab already.
    pub fn add_prefab(&mut self, path: Arc<str>, name: Arc<str>, text: Option<Arc<str>>) -> Prefab {
        let prefab = Prefab::new(self.prefabs.len());
        self.prefabs.push(NamedPrefab {
            name: name.clone(),
            path: path.clone(),
            text,
            forgotten: false,
        });
        self.alias_prefab(prefab, name);
        self.alias_prefab(prefab, path);
        prefab
    }

    /// Makes `path`, another path to `prefab`'s file, name it too, unless `path` names a prefab
    /// already.
    pub fn alias_prefab(&mut self, prefab: Prefab, path: Arc<str>) {
        self.prefab_names.entry(path).or_insert(prefab);
        self.bump_revision();
    }

    /// Like [`add_prefab`](Self::add_prefab), with `text` the run just wrote to a new file at
    /// `path`. `path` names the new prefab in place of a prefab loaded there before and deleted
    /// since.
    #[cfg(feature = "dev")]
    pub fn add_saved_prefab(&mut self, path: Arc<str>, name: Arc<str>, text: Arc<str>) -> Prefab {
        self.prefab_names.remove(&path);
        self.add_prefab(path, name, Some(text))
    }

    /// Sets `prefab`'s text, from its file read again.
    #[cfg(feature = "dev")]
    pub fn set_prefab_text(&mut self, prefab: Prefab, text: Arc<str>) {
        self.prefabs[prefab.index()].text = Some(text);
        self.bump_revision();
    }

    /// The name of `font`.
    pub fn font_name(&self, font: Font) -> &str {
        &self.fonts[font.index()].name
    }

    /// For people, in the Inspector.
    #[cfg(feature = "dev")]
    pub fn font_path(&self, font: Font) -> &str {
        &self.fonts[font.index()].path
    }

    /// The font named `name`, by its name or path.
    pub fn font(&self, name: &str) -> Option<Font> {
        let font = self.font_names.get(name).copied()?;
        self.found(Value::Font(font));
        Some(font)
    }

    /// Adds `font`, the next added, from the file `path` names, named `name`.
    pub fn add_font(&mut self, font: Font, path: Arc<str>, name: Arc<str>) {
        assert_eq!(
            font.index(),
            self.fonts.len(),
            "fonts are named in the order they're added"
        );
        self.font_names.entry(name.clone()).or_insert(font);
        self.font_names.entry(path.clone()).or_insert(font);
        self.fonts.push(NamedFont {
            name,
            path,
            forgotten: false,
        });
        self.bump_revision();
    }

    /// Makes `path`, another path to `font`'s file, name it too, unless `path` names a font
    /// already.
    pub fn alias_font(&mut self, font: Font, path: Arc<str>) {
        self.font_names.entry(path).or_insert(font);
        self.bump_revision();
    }

    /// The name of `model`.
    pub fn model_name(&self, model: Model) -> &str {
        &self.models[model.index()].name
    }

    /// For people, whom a path tells more than an ID.
    pub fn model_path(&self, model: Model) -> &str {
        &self.models[model.index()].path
    }

    /// Like [`texture`](Self::texture), for models.
    pub fn model(&self, name: &str) -> Option<Model> {
        let model = self.model_names.get(name).copied()?;
        self.found(Value::Model(model));
        Some(model)
    }

    /// Notes that a name found `asset`, if it's watched.
    fn found(&self, asset: Value) {
        if let Some((_, found)) = self.watched.iter().find(|(watched, _)| *watched == asset) {
            found.store(true, Ordering::Relaxed);
        }
    }

    /// Notes from now on whether a name finds each of `assets`, stand-ins that a restart put in,
    /// until [`names_found`](Self::names_found).
    ///
    /// What the restart reads names its assets, so an asset that no name finds has no use left.
    pub fn watch_names(&mut self, assets: impl IntoIterator<Item = Value>) {
        let watched = assets.into_iter().map(|asset| (asset, Arc::default()));
        self.watched = watched.collect();
    }

    /// Whether any asset is watched ([`watch_names`](Self::watch_names)).
    pub fn watches_names(&self) -> bool {
        !self.watched.is_empty()
    }

    /// Ends the watch of [`watch_names`](Self::watch_names), and returns whether a name found each
    /// asset, in order.
    pub fn names_found(&mut self) -> Vec<bool> {
        let watched = std::mem::take(&mut self.watched).into_iter();
        let found = watched.map(|(_, found)| found.load(Ordering::Relaxed));
        found.collect()
    }

    /// Has `asset` go by no name for good, so a text that names it loads its file, as in any start.
    /// `line` is its line's place among [`added`](Self::added).
    ///
    /// It keeps its place, which other assets' indices count.
    pub fn forget(&mut self, asset: &Value, line: usize) {
        match *asset {
            Value::Texture(texture) => {
                self.by_name.retain(|_, named| *named != texture);
                let named = self.textures[texture.index() as usize].as_mut();
                named.expect("a texture of a file is named").forgotten = true;
            }
            Value::Model(model) => {
                self.model_names.retain(|_, named| *named != model);
                self.models[model.index()].forgotten = true;
            }
            Value::Font(font) => {
                self.font_names.retain(|_, named| *named != font);
                self.fonts[font.index()].forgotten = true;
            }
            Value::Prefab(prefab) => {
                self.prefab_names.retain(|_, named| *named != prefab);
                self.prefabs[prefab.index()].forgotten = true;
            }
            _ => unreachable!("each is an asset"),
        }
        self.added[line] = format!("forgotten {}", self.added[line]).into();
        self.bump_revision();
    }

    /// Like [`live_texture`](Self::live_texture), for models.
    pub fn live_model(&self, name: &str) -> Option<Model> {
        self.model(name).filter(|&model| !self.model_removed(model))
    }

    /// Like [`live_texture_at`](Self::live_texture_at), for models.
    pub fn live_model_at(&self, index: usize, path: &str) -> Option<Model> {
        let model = self.models.get(index)?;
        (&*model.path == path && !model.removed).then(|| Model::new(index))
    }

    /// Whether `model` was removed ([`remove_model`](Self::remove_model)).
    pub fn model_removed(&self, model: Model) -> bool {
        self.models
            .get(model.index())
            .is_some_and(|model| model.removed)
    }

    /// Keeps its name, path and what its root spawns.
    pub fn remove_model(&mut self, model: Model) {
        self.models[model.index()].removed = true;
        self.bump_revision();
    }

    /// What `model`'s root spawns. `None` for a model another context added.
    pub fn nodes(&self, model: Model) -> Option<&Nodes> {
        self.models.get(model.index()).map(|model| &model.nodes)
    }

    /// The parts and draws of [`nodes`](Self::nodes), to keep once the file changes.
    #[cfg(feature = "dev")]
    pub(crate) fn kept_nodes(&self, model: Model) -> Option<&Arc<Nodes>> {
        self.models.get(model.index()).map(|model| &model.kept)
    }

    /// Adds the next model, named `name`, from the file `path` names, whose root spawns `nodes`.
    /// Each of `name` and `path` names it, unless that one names an unremoved model already.
    pub fn add_model(&mut self, path: Arc<str>, name: Arc<str>, nodes: Nodes) -> Model {
        let model = Model::new(self.models.len());
        self.models.push(NamedModel {
            name: name.clone(),
            path: path.clone(),
            #[cfg(feature = "dev")]
            kept: kept(&nodes),
            nodes,
            removed: false,
            forgotten: false,
        });
        self.alias_model(model, name);
        self.alias_model(model, path);
        model
    }

    /// Makes `path`, another path to `model`'s file, name it too, unless `path` names an unremoved
    /// model.
    pub fn alias_model(&mut self, model: Model, path: Arc<str>) {
        let models = &self.models;
        let entry = self.model_names.entry(path).or_insert(model);
        if models[entry.index()].removed {
            *entry = model;
        }
        self.bump_revision();
    }

    /// Sets what `model`'s root spawns, from its file read again.
    #[cfg(feature = "dev")]
    pub fn set_nodes(&mut self, model: Model, nodes: Nodes) {
        let named = &mut self.models[model.index()];
        named.kept = kept(&nodes);
        named.nodes = nodes;
        self.bump_revision();
    }

    /// Adds `texture`, the next added, named `name`, from the file `path` names. Both `name` and
    /// `path` name it, except one that names an unremoved texture already.
    pub fn add_texture(&mut self, texture: Texture, path: Arc<str>, name: Arc<str>) {
        let named = Named {
            texture,
            name: name.clone(),
            path: path.clone(),
            removed: false,
            forgotten: false,
            sheet: None,
        };
        self.put_texture(texture, Some(named));
        self.alias(texture, name);
        self.alias(texture, path);
    }

    /// The description of the baked sheet `texture` holds the colors of, if it has one.
    pub fn sheet(&self, texture: Texture) -> Option<&Described> {
        let named = self.textures.get(texture.index() as usize)?.as_ref()?;
        named.sheet.as_deref()
    }

    /// Sets the description of the baked sheet `texture` holds the colors of, `None` for none. Its
    /// colors, normals and surfaces draw as it says their textures hold them.
    pub fn set_sheet(&mut self, texture: Texture, sheet: Option<Described>) {
        let packed = sheet.as_ref().and_then(|sheet| sheet.packed.clone());
        let maps = sheet.iter().flat_map(|sheet| [sheet.normal, sheet.surface]);
        for texture in maps.flatten().chain([texture]) {
            self.set_packed(texture, packed.clone());
        }
        let named = self.textures.get_mut(texture.index() as usize);
        if let Some(named) = named.and_then(Option::as_mut) {
            named.sheet = sheet.map(Arc::new);
        }
    }

    /// Has `texture`, a map of a trimmed sheet, draw as `packed` says it holds the cells, or whole for
    /// `None`.
    pub fn set_packed(&mut self, texture: Texture, packed: Option<Arc<PackedSheet>>) {
        if self.packed.get(texture) != packed.as_ref() {
            Arc::make_mut(&mut self.packed).set(texture, packed);
            self.packed_serial = crate::ecs::next_serial();
        }
    }

    /// How the textures of trimmed sheets hold them, for draws to take, and a serial that changes
    /// whenever it does.
    pub fn packed(&self) -> (&Arc<PackedSheets>, u64) {
        (&self.packed, self.packed_serial)
    }

    /// Adds `texture`, the next added, which no text names, such as a page of glyphs.
    pub fn add_unnamed(&mut self, texture: Texture) {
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
    pub fn alias(&mut self, texture: Texture, path: Arc<str>) {
        let textures = &self.textures;
        let entry = self.by_name.entry(path).or_insert(texture);
        let named = textures[entry.index() as usize].as_ref();
        if named.is_some_and(|named| named.removed) {
            *entry = texture;
        }
        self.bump_revision();
    }

    /// The refusal of text that names a `kind` of asset `name` that no asset has.
    ///
    /// It says that none is loaded, and why it couldn't be loaded, if it was tried. It names
    /// `name`, which a script may give, by its first bytes.
    pub fn not_found(&self, kind: &str, name: &str) -> String {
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
    pub fn failed(&mut self, failed: &[(&str, gg_core::Error)]) {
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
    pub fn has<S: AsRef<str>>(&self, asset: &Asset<S>) -> bool {
        match asset {
            Asset::Texture(name) => self.live_texture(name.as_ref()).is_some(),
            Asset::Model(name) => self.live_model(name.as_ref()).is_some(),
            Asset::Font(name) => self.font(name.as_ref()).is_some(),
            Asset::Prefab(name) => self.prefab(name.as_ref()).is_some(),
        }
    }

    /// Names each asset whose path `names` has by that name, and every other asset by its path.
    ///
    /// This is how a run takes the names that its recording's run, or its lockstep host, gave. One
    /// that goes by no name still does ([`forget`](Self::forget)).
    #[cfg(feature = "dev")]
    pub fn rename(&mut self, names: &HashMap<Arc<str>, Arc<str>>) {
        self.names = crate::ecs::next_serial();
        self.revision = self.names;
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
        for (index, prefab) in (prefabs.iter_mut().enumerate()).filter(|(_, one)| !one.forgotten) {
            let at = Prefab::new(index);
            if prefab.name != prefab.path && prefab_names.get(&prefab.name) == Some(&at) {
                prefab_names.remove(&prefab.name);
            }
            prefab.name = names.get(&prefab.path).unwrap_or(&prefab.path).clone();
        }
        for (index, prefab) in (prefabs.iter().enumerate()).filter(|(_, one)| !one.forgotten) {
            let at = Prefab::new(index);
            prefab_names.entry(prefab.name.clone()).or_insert(at);
        }
        for (index, font) in (fonts.iter_mut().enumerate()).filter(|(_, one)| !one.forgotten) {
            let at = Font::new(index);
            if font.name != font.path && font_names.get(&font.name) == Some(&at) {
                font_names.remove(&font.name);
            }
            font.name = names.get(&font.path).unwrap_or(&font.path).clone();
        }
        for (index, font) in (fonts.iter().enumerate()).filter(|(_, one)| !one.forgotten) {
            let at = Font::new(index);
            font_names.entry(font.name.clone()).or_insert(at);
        }
        for (index, model) in (models.iter_mut().enumerate()).filter(|(_, one)| !one.forgotten) {
            let at = Model::new(index);
            if model.name != model.path && model_names.get(&model.name) == Some(&at) {
                model_names.remove(&model.name);
            }
            model.name = names.get(&model.path).unwrap_or(&model.path).clone();
        }
        // Unremoved models go first, because a name finds one loaded since in place of one removed.
        for removed in [false, true] {
            let kept = models.iter().enumerate().filter(|(_, one)| !one.forgotten);
            for (index, model) in kept.filter(|(_, model)| model.removed == removed) {
                model_names
                    .entry(model.name.clone())
                    .or_insert(Model::new(index));
            }
        }
        // Every old name goes before any new one comes, because one texture may take another's.
        for named in textures.iter().flatten().filter(|one| !one.forgotten) {
            if named.name != named.path && by_name.get(&named.name) == Some(&named.texture) {
                by_name.remove(&named.name);
            }
        }
        for named in (textures.iter_mut().flatten()).filter(|one| !one.forgotten) {
            named.name = names.get(&named.path).unwrap_or(&named.path).clone();
        }
        for removed in [false, true] {
            let kept = textures.iter().flatten().filter(|one| !one.forgotten);
            for named in kept.filter(|named| named.removed == removed) {
                by_name.entry(named.name.clone()).or_insert(named.texture);
            }
        }
    }

    /// The asset database as the last scan left it.
    #[cfg(feature = "dev")]
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// Follows the paths of loaded assets whose IDs moved. Their names stay the same, and their old
    /// paths are lost ([`with_lost_paths`](Self::with_lost_paths)).
    #[cfg(feature = "dev")]
    pub fn follow_paths(
        &mut self,
        moved: &HashMap<Arc<str>, Arc<str>>,
        repoint: impl Fn(&str) -> Option<String>,
    ) {
        fn follow<'a, H: Copy + PartialEq>(
            names: &mut HashMap<Arc<str>, H>,
            entries: impl Iterator<Item = (H, &'a Arc<str>, &'a mut Arc<str>)>,
            index: impl Fn(H) -> usize,
            moved: &HashMap<Arc<str>, Arc<str>>,
            mut lose: impl FnMut(Arc<str>, H),
        ) {
            let mut keep = HashMap::new();
            let mut insert = Vec::new();
            for (handle, name, path) in entries {
                let Some(to) = moved.get(path) else {
                    continue;
                };
                keep.insert(index(handle), name);
                *path = to.clone();
                if names.get(name) == Some(&handle) {
                    insert.push((to.clone(), handle));
                }
            }
            // Discard all spellings of a moved file's old path before inserting any new
            // ones. Two assets can exchange paths in one scan.
            names.retain(|key, handle| {
                let keeps = keep.get(&index(*handle)).is_none_or(|name| *name == key);
                if !keeps {
                    lose(key.clone(), *handle);
                }
                keeps
            });
            names.extend(insert);
        }
        let lost = &mut self.lost;
        follow(
            &mut self.by_name,
            self.textures
                .iter_mut()
                .flatten()
                .filter(|t| !t.forgotten)
                .map(|t| (t.texture, &t.name, &mut t.path)),
            |t| t.index() as usize,
            moved,
            |path, texture| drop(lost.insert(path, Value::Texture(texture))),
        );
        follow(
            &mut self.model_names,
            self.models
                .iter_mut()
                .enumerate()
                .filter(|(_, m)| !m.forgotten)
                .map(|(i, m)| (Model::new(i), &m.name, &mut m.path)),
            Model::index,
            moved,
            |path, model| drop(lost.insert(path, Value::Model(model))),
        );
        follow(
            &mut self.prefab_names,
            self.prefabs
                .iter_mut()
                .enumerate()
                .filter(|(_, p)| !p.forgotten)
                .map(|(i, p)| (Prefab::new(i), &p.name, &mut p.path)),
            Prefab::index,
            moved,
            |path, prefab| drop(lost.insert(path, Value::Prefab(prefab))),
        );
        follow(
            &mut self.font_names,
            self.fonts
                .iter_mut()
                .enumerate()
                .filter(|(_, f)| !f.forgotten)
                .map(|(i, f)| (Font::new(i), &f.name, &mut f.path)),
            Font::index,
            moved,
            |path, font| drop(lost.insert(path, Value::Font(font))),
        );
        // A snapshot must tell a joiner to load from the path it gives the asset's ID.
        for line in &mut self.added {
            if let Some(now) = repoint(line) {
                *line = now.into();
            }
        }
        self.bump_revision();
    }

    /// Takes `catalog` as the asset database, after a scan.
    #[cfg(feature = "dev")]
    pub fn set_catalog(&mut self, catalog: Catalog) {
        self.catalog = catalog;
    }

    /// Names each asset of `named` by the name with it from now on. Its path finds it still.
    #[cfg(feature = "dev")]
    pub fn name_anew(&mut self, named: impl IntoIterator<Item = (Value, Arc<str>)>) {
        self.names = crate::ecs::next_serial();
        for (asset, name) in named {
            match asset {
                Value::Texture(texture) => {
                    let named = self.textures[texture.index() as usize].as_mut();
                    named.expect("a texture of a file is named").name = name.clone();
                    self.alias(texture, name);
                }
                Value::Model(model) => {
                    self.models[model.index()].name = name.clone();
                    self.alias_model(model, name);
                }
                Value::Font(font) => {
                    self.fonts[font.index()].name = name.clone();
                    self.alias_font(font, name);
                }
                Value::Prefab(prefab) => {
                    self.prefabs[prefab.index()].name = name.clone();
                    self.alias_prefab(prefab, name);
                }
                _ => unreachable!("each is an asset"),
            }
        }
    }

    /// These assets with each path that one lost finding it again, except one that names another by
    /// now. `None` if none lost a path.
    ///
    /// It's for reading a text that loaded before then. A text that comes later loads by the names
    /// there are, as the next run loads it.
    #[cfg(feature = "dev")]
    pub fn with_lost_paths(&self) -> Option<Self> {
        if self.lost.is_empty() {
            return None;
        }
        let mut before = self.clone();
        #[expect(
            clippy::iter_over_hash_type,
            reason = "each path goes to its own asset"
        )]
        for (path, asset) in &self.lost {
            let path = Arc::clone(path);
            match *asset {
                Value::Texture(texture) => _ = before.by_name.entry(path).or_insert(texture),
                Value::Model(model) => _ = before.model_names.entry(path).or_insert(model),
                Value::Font(font) => _ = before.font_names.entry(path).or_insert(font),
                Value::Prefab(prefab) => _ = before.prefab_names.entry(path).or_insert(prefab),
                _ => unreachable!("each is an asset"),
            }
        }
        // Templates are kept by revision.
        before.bump_revision();
        Some(before)
    }

    /// See `Catalog::bind`.
    #[cfg(feature = "dev")]
    pub fn bind(&mut self, path: Arc<str>, kind: AssetKind, id: AssetId) {
        self.catalog.bind(path, kind, id);
    }
}

/// The asset database: the textures, models, fonts and prefabs under the app's root as the scans
/// found them.
///
/// Each has its ID from its ID file, which gg-api reads. An asset the run has found keeps its ID
/// for the run even once its file is gone. It keeps the ID until the asset turns up renamed or
/// moved, and the renamed or moved asset takes the ID (see the engine's `assets::scanned`).
#[cfg(feature = "dev")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    /// By path from the root, `/` between parts.
    pub assets: BTreeMap<Arc<str>, Cataloged>,
    /// The path of the asset each ID is. An ID is bound once a run.
    pub ids: HashMap<AssetId, Arc<str>>,
    /// The ID files whose assets the last scan didn't find: path, asset's kind, and ID if it reads.
    pub orphans: Vec<(Arc<str>, AssetKind, Option<AssetId>)>,
    /// Why the root couldn't be listed at the last scan, if it couldn't.
    pub unlisted: Option<Arc<str>>,
    /// The problems warned of, by code and path. Each warns once a run.
    pub warned: HashSet<(Code, Arc<str>)>,
}

/// An asset in the [`Catalog`]: its kind, its ID if its ID file has one, and whether its file
/// is there.
#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cataloged {
    pub kind: AssetKind,
    pub id: Option<AssetId>,
    pub present: bool,
    /// What's wrong with its ID file at the last scan, if anything.
    pub problem: Option<Problem>,
}

/// A problem with an asset's ID file: its code (see the engine's `assets::scanned`) and its
/// warning's message.
#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub code: Code,
    pub message: Arc<str>,
}

#[cfg(feature = "dev")]
impl Problem {
    /// The problem of `code`, warned of with `message`.
    pub fn new(code: Code, message: String) -> Self {
        let message = message.into();
        Self { code, message }
    }
}

#[cfg(feature = "dev")]
impl Catalog {
    /// The assets the last scan found, in path order.
    pub fn listed(&self) -> impl Iterator<Item = (&str, &Cataloged)> {
        let present = self
            .assets
            .iter()
            .filter(|(_, cataloged)| cataloged.present);
        present.map(|(path, cataloged)| (&**path, cataloged))
    }

    /// Whether the last scan found an asset at `path`. `path` is from the root, with `/` between
    /// parts, as in the methods below.
    pub fn present(&self, path: &str) -> bool {
        self.assets.get(path).is_some_and(|asset| asset.present)
    }

    /// The ID the asset at `path` keeps for the run.
    pub fn id(&self, path: &str) -> Option<AssetId> {
        self.assets.get(path)?.id
    }

    /// The path of the asset whose ID is `id` this run.
    pub fn path(&self, id: AssetId) -> Option<&str> {
        let path = self.ids.get(&id)?;
        (self.id(path) == Some(id)).then_some(&**path)
    }

    /// The name by ID of the asset from the file at `path`, a model's image's place after its
    /// model's ID.
    pub fn name(&self, path: &str) -> Option<Arc<str>> {
        if let Some(id) = self.id(path) {
            return Some(id.to_string().into());
        }
        let (model, image) = path.rsplit_once('#')?;
        Some(format!("{}#{image}", self.id(model)?).into())
    }

    /// The ID files whose assets the last scan didn't find, in path order.
    pub fn orphans(&self) -> &[(Arc<str>, AssetKind, Option<AssetId>)] {
        &self.orphans
    }

    /// Why the root couldn't be listed at the last scan, if it couldn't.
    pub fn unlisted(&self) -> Option<&str> {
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
