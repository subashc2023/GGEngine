//! Hot reload of games' shaders, textures, models, fonts, prefabs, UIs, themes, sounds and music,
//! in development runs that serve the tool API.
//!
//! The `gg-watch` thread watches the files each asset read as it loaded, and rereads the asset off
//! the main thread as they change. A shader's files include its includes. A model's are its glTF
//! file and those it names. The main thread puts the result in place of the asset, under the same
//! handle.
//!
//! The renderer draws the new asset once its frames have streamed it, and the old asset until
//! then. A shader draws from the next frame, a sound's next play plays it, and music's play
//! crossfades to it.
//!
//! A change warns if it doesn't compile, decode, read or bake, or if a shader's change breaks the
//! contract `Shaders::add` describes. The asset then keeps drawing or playing as it did. Until a
//! change reads, a change to any file beside the asset's files rereads it too. A failed compile
//! lists no files it read, so an include it couldn't find would otherwise be missed. So does a
//! change to a file slangc's errors name, such as a broken include in a subfolder.
//!
//! A texture rereads with what goes with it: a baked sheet's description, or the normal map that a
//! surface map's levels widen by. A change to any of them rereads the texture. A description and
//! colors that don't agree yet, as while a bake replaces its files, wait for each other.
//!
//! The thread follows a texture, model, font, prefab or UI whose file is renamed or moved,
//! according to the asset database. The main thread tells the thread. A sound or music has no
//! asset ID, so it's watched where it was loaded from. A removed texture or model is watched no
//! more.

use std::collections::BTreeMap;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gg_api::asset::AssetId;
use gg_core::{Error, Result};
use gg_renderer::{
    Compiled, Map, Mipmaps, ShaderSource, Shaders, Texels, Texture, clear_rims, files_slangc_named,
};

use crate::assets::Catalog;
use crate::audio::{self, Encoded};
use crate::codes;
use crate::font::{self, Face};
use crate::game_ui;
use crate::gltf::{self, Imported};
use crate::image::{self, Format, Image};
use crate::loader;
use crate::model;
use crate::package;
use crate::prefab;
use crate::sheet::{self, SheetCells};
use crate::{Font, Model, Music, Prefab, Sound};

/// How long the thread waits between looks. A change reads on the look after the one that sees it.
const LOOK: Duration = Duration::from_millis(100);

/// How long before an asset's loading read its files those files must have last changed.
///
/// Only then did the read see them as they are. File times can trail the read's clock: Windows and
/// Linux stamp from a coarse clock, and FAT keeps 2 s. A file changed within the margin rereads the
/// asset, at worst for nothing.
const MARGIN: Duration = Duration::from_secs(2);

/// How many looks a failing asset's change waits for the directories beside its files to hold too.
///
/// Something may write there all the time (a log), which would block the reread.
const SETTLE: u32 = 10;

/// How long the run's end waits for a read under way.
///
/// The wait lets a shader's compile (about 0.1 s) remove what slangc wrote. A read that hangs holds
/// the end up no longer.
const STOP: Duration = Duration::from_secs(1);

/// An asset as it was loaded. Each file-backed kind has its handle, `name`, file `path` and
/// `read_at`, when its loading read began.
pub(crate) enum Source {
    Shader(ShaderSource),
    Texture {
        texture: Texture,
        name: String,
        path: PathBuf,
        read_at: SystemTime,
    },
    /// `files` is what the read read, its own first.
    Model {
        model: Model,
        name: String,
        path: PathBuf,
        files: Vec<PathBuf>,
        read_at: SystemTime,
    },
    Font {
        font: Font,
        name: String,
        path: PathBuf,
        read_at: SystemTime,
    },
    Prefab {
        prefab: Prefab,
        name: String,
        path: PathBuf,
        read_at: SystemTime,
    },
    /// A UI file or a theme. `ui` is the watch's number among the UIs'.
    Ui {
        ui: usize,
        name: String,
        path: PathBuf,
        read_at: SystemTime,
    },
    /// `files` is what the read read, its own first: a sound file's recordings follow.
    Sound {
        sound: Sound,
        name: String,
        path: PathBuf,
        files: Vec<PathBuf>,
        read_at: SystemTime,
    },
    Music {
        music: Music,
        name: String,
        path: PathBuf,
        read_at: SystemTime,
    },
    Scene {
        author: String,
        path: PathBuf,
        read_at: SystemTime,
    },
    Cells {
        folder: String,
        root: PathBuf,
        path: PathBuf,
        read_at: SystemTime,
    },
}

impl Source {
    fn name(&self) -> &str {
        match self {
            Self::Shader(shader) => shader.name(),
            Self::Texture { name, .. }
            | Self::Model { name, .. }
            | Self::Font { name, .. }
            | Self::Prefab { name, .. }
            | Self::Ui { name, .. }
            | Self::Sound { name, .. }
            | Self::Music { name, .. } => name,
            Self::Scene { author, .. } => author,
            Self::Cells { folder, .. } => folder,
        }
    }

    fn path(&self) -> &Path {
        match self {
            Self::Shader(shader) => shader.path(),
            Self::Texture { path, .. }
            | Self::Model { path, .. }
            | Self::Font { path, .. }
            | Self::Prefab { path, .. }
            | Self::Ui { path, .. }
            | Self::Sound { path, .. }
            | Self::Music { path, .. }
            | Self::Scene { path, .. }
            | Self::Cells { path, .. } => path,
        }
    }

    fn files(&self) -> &[PathBuf] {
        match self {
            Self::Shader(shader) => shader.files(),
            Self::Texture { path, .. }
            | Self::Font { path, .. }
            | Self::Prefab { path, .. }
            | Self::Ui { path, .. }
            | Self::Music { path, .. }
            | Self::Scene { path, .. }
            | Self::Cells { path, .. } => slice::from_ref(path),
            Self::Model { files, .. } | Self::Sound { files, .. } => files,
        }
    }

    fn read_at(&self) -> SystemTime {
        match self {
            Self::Shader(shader) => shader.compiled_at(),
            Self::Texture { read_at, .. }
            | Self::Model { read_at, .. }
            | Self::Font { read_at, .. }
            | Self::Prefab { read_at, .. }
            | Self::Ui { read_at, .. }
            | Self::Sound { read_at, .. }
            | Self::Music { read_at, .. }
            | Self::Scene { read_at, .. }
            | Self::Cells { read_at, .. } => *read_at,
        }
    }

    /// The file that its read also reads if it's there, whose change or coming rereads it.
    ///
    /// A baked sheet's colors read the sheet's description. A surface map reads its normal map.
    fn beside(&self) -> Option<PathBuf> {
        let Self::Texture { path, .. } = self else {
            return None;
        };
        match sheet::map_kind(path) {
            None => Some(sheet::beside(path)),
            Some(Map::MetallicRoughness) => sheet::normal_beside(path),
            Some(_) => None,
        }
    }

    /// `None` for a shader, sound or music, which have no asset ID.
    fn asset(&self) -> Option<Asset> {
        match self {
            Self::Shader(_) | Self::Sound { .. } | Self::Music { .. } => None,
            Self::Texture { texture, .. } => Some(Asset::Texture(*texture)),
            Self::Model { model, .. } => Some(Asset::Model(*model)),
            Self::Font { font, .. } => Some(Asset::Font(*font)),
            Self::Prefab { prefab, .. } => Some(Asset::Prefab(*prefab)),
            Self::Ui { ui, .. } => Some(Asset::Ui(*ui)),
            Self::Scene { author, .. } => Some(Asset::Scene(author.clone())),
            Self::Cells { folder, .. } => Some(Asset::Cells(folder.clone())),
        }
    }

    /// Rereads it as it was loaded, and checks a shader against its types' contract too.
    ///
    /// Returns what it read and the files it read, its own first.
    ///
    /// Fails like loading it does.
    fn read(&self) -> Result<(Reloaded, Vec<PathBuf>)> {
        match self {
            Self::Shader(shader) => {
                let compiled = shader.compile()?;
                let files = compiled.files().to_vec();
                Ok((Reloaded::Shader(compiled), files))
            }
            Self::Texture {
                texture,
                name,
                path,
                ..
            } => {
                let reloaded = Reloaded::Texture {
                    texture: *texture,
                    path: path.clone(),
                    read: ReadTexture::read(name, path)?,
                };
                let mut files = vec![path.clone()];
                files.extend(self.beside());
                Ok((reloaded, files))
            }
            Self::Model {
                model, name, path, ..
            } => {
                let read = gltf::read_listing(name, path, &package::Files::default());
                let (mut imported, files) = read?;
                // Decoded here, not by the loader, because the model takes them at once.
                imported.decode_images(name, path)?;
                model::clear_image_rims(&mut imported);
                let reloaded = Reloaded::Model {
                    model: *model,
                    path: path.clone(),
                    imported,
                };
                Ok((reloaded, files))
            }
            Self::Font {
                font, name, path, ..
            } => {
                let face = Box::new(font::read(name, path)?);
                let reloaded = Reloaded::Font {
                    font: *font,
                    path: path.clone(),
                    face,
                };
                Ok((reloaded, vec![path.clone()]))
            }
            Self::Prefab {
                prefab, name, path, ..
            } => {
                let reloaded = Reloaded::Prefab {
                    prefab: *prefab,
                    path: path.clone(),
                    text: prefab::read(name, path, &package::Files::default())?,
                };
                Ok((reloaded, vec![path.clone()]))
            }
            // The main thread parses it, with the files it goes with.
            Self::Ui { ui, path, .. } => {
                let reloaded = Reloaded::Ui {
                    ui: *ui,
                    text: game_ui::read(path, &package::Files::default())?,
                };
                Ok((reloaded, vec![path.clone()]))
            }
            Self::Sound {
                sound, name, path, ..
            } => {
                let decoded = audio::decode(name, path, &package::Files::default())?;
                let files = decoded.files.clone();
                let reloaded = Reloaded::Sound {
                    sound: *sound,
                    path: path.clone(),
                    data: Box::new(decoded),
                };
                Ok((reloaded, files))
            }
            Self::Music {
                music, name, path, ..
            } => {
                let reloaded = Reloaded::Music {
                    music: *music,
                    path: path.clone(),
                    encoded: audio::read_music(name, path, &package::Files::default())?,
                };
                Ok((reloaded, vec![path.clone()]))
            }
            Self::Scene { author, path, .. } => {
                let began = SystemTime::now();
                let text: Arc<str> = crate::ecs::read_scene(path)?.into();
                let reloaded = Reloaded::Scene {
                    author: author.clone(),
                    text: Ok(text),
                    began,
                };
                Ok((reloaded, vec![path.clone()]))
            }
            Self::Cells {
                folder, root, path, ..
            } => {
                let listed =
                    crate::cells::list_cells(Some(root), &package::Files::default(), folder)?;
                let reloaded = Reloaded::Cells {
                    folder: folder.clone(),
                    listed,
                };
                Ok((reloaded, vec![path.clone()]))
            }
        }
    }
}

/// An asset by the main thread's key: handle (texture, model, font, prefab), a watch's number (UI),
/// a scene's author or a cells folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asset {
    Texture(Texture),
    Model(Model),
    Font(Font),
    Prefab(Prefab),
    Ui(usize),
    Scene(String),
    Cells(String),
}

/// An asset reread from `path`, for the main thread to put in place of the one loaded.
pub(crate) enum Reloaded {
    Shader(Compiled),
    Texture {
        texture: Texture,
        path: PathBuf,
        read: ReadTexture,
    },
    Model {
        model: Model,
        path: PathBuf,
        /// As [`model::clear_image_rims`] leaves it.
        imported: Imported,
    },
    /// Boxed, because a face is far larger than the rest.
    Font {
        font: Font,
        path: PathBuf,
        face: Box<Face>,
    },
    Prefab {
        prefab: Prefab,
        path: PathBuf,
        text: String,
    },
    Ui {
        ui: usize,
        text: String,
    },
    /// Boxed, because kira's data, settings included, is over 400 bytes, twice the next largest.
    Sound {
        sound: Sound,
        path: PathBuf,
        data: Box<audio::Decoded>,
    },
    Music {
        music: Music,
        path: PathBuf,
        encoded: Encoded,
    },
    /// `began` is when the read of `text` began.
    Scene {
        author: String,
        text: crate::scene_files::SceneRead,
        began: SystemTime,
    },
    Cells {
        folder: String,
        listed: Arc<crate::cells::CellIndex>,
    },
}

/// What the main thread sends the thread.
/// A texture's file read again and decoded, with what goes with it, off the main thread.
pub(crate) struct ReadTexture {
    /// Its pixels, with the levels that `texels` say.
    pub(crate) image: Image,
    pub(crate) texels: Texels,
    /// What the description beside a baked sheet's colors says, which agrees with `image`.
    pub(crate) cells: Option<SheetCells>,
    pub(crate) sha256: Option<String>,
}

impl ReadTexture {
    /// Reads texture `name`'s file at `path` like a first load does.
    ///
    /// Fails like a load does, and with `asset.bad_sheet` for a description that doesn't read or
    /// doesn't agree with the files beside it.
    fn read(name: &str, path: &Path) -> Result<Self> {
        let image = image::load_image(name, path, &package::Files::default())?;
        let sha256 = loader::source_sha256(path, &image);
        Self::of(
            name,
            path,
            image::decode_texture(name, path, image)?,
            sha256,
        )
    }

    /// Reads what goes with `image`, texture `name`'s, decoded from `path`, and makes its levels.
    ///
    /// Fails with `asset.bad_sheet` for a description that doesn't read, and for one that says
    /// another size than `image`'s or names a map that isn't there, as while a bake replaces its
    /// files. The texture then draws as it did until the files agree.
    pub(crate) fn of(
        name: &str,
        path: &Path,
        mut image: Image,
        sha256: Option<String>,
    ) -> Result<Self> {
        let files = package::Files::default();
        let map = sheet::map_kind(path);
        let cells = match map {
            None => crate::layer::cells_beside(name, path)?,
            Some(_) => None,
        };
        if let Some(cells) = &cells {
            let disagrees = |problem: String| {
                let sheet = sheet::beside(path);
                let message = format!("the sheet {} {problem}", sheet.display());
                Error::new(gg_world::codes::ASSET_BAD_SHEET, message)
            };
            if cells.texture_size() != image.size {
                let ([wide, tall], [width, height]) = (cells.texture_size(), image.size);
                return Err(disagrees(format!(
                    "describes colors {wide}x{tall} pixels, but {} is {width}x{height}",
                    path.display()
                )));
            }
            for (named, map) in [(cells.normal, "normal"), (cells.surface, "surface")] {
                let file = sheet::map_of(path, map);
                if named && !file.is_file() {
                    let missing = file.display();
                    return Err(disagrees(format!("names {missing}, which isn't there")));
                }
            }
        }
        let texels = image.texels(match map {
            Some(map) => Texels::Map(map),
            None if cells.is_some() => Texels::Color(Mipmaps::AlphaWeighted),
            None => Texels::Color(Mipmaps::None),
        });
        let mut leveled = texels;
        if image.format == Format::Rgba8 {
            let normals = (map == Some(Map::MetallicRoughness))
                .then(|| sheet::normal_beside(path))
                .flatten()
                .and_then(|file| image::load_image("normal map", &file, &files).ok())
                .map(|normals| (normals, 1.0));
            loader::add_paired_levels(&mut image.pixels, image.size, texels, normals);
            if loader::rimless(path, &image, texels) {
                clear_rims(&mut image.pixels, image.size);
            }
            leveled = texels.with_levels();
        }
        Ok(Self {
            image,
            texels: leveled,
            cells,
            sha256,
        })
    }
}

enum Message {
    Watch(Source),
    /// `asset`'s file is at a new path (renamed or moved) and holds what it did. Its log lines
    /// call it `name` from then on.
    Moved {
        asset: Asset,
        name: String,
        path: PathBuf,
    },
    /// A removed texture or model: watch it no more.
    Unwatch(Asset),
}

/// The thread, from the main thread's side. Dropping it ends the thread.
pub(crate) struct HotReload {
    /// How many shader sources it's been sent.
    sent: usize,
    /// `None` once dropping.
    messages: Option<Sender<Message>>,
    reloaded: Receiver<Reloaded>,
    followed: Vec<Followed>,
    /// The thread's [`Seen`].
    seen: Arc<Seen>,
    /// What [`taken_up_to`](Self::taken_up_to) last noted.
    looked_at: Option<SystemTime>,
    /// Last synced [`ScenesDev::watch_gen`](crate::scene_files::ScenesDev::watch_gen).
    scenes_gen: u64,
    /// Watched `.ron` scene files by author.
    watched_scenes: BTreeMap<String, PathBuf>,
    /// Watched cells folder `(folder, path)`.
    watched_cells: Option<(String, PathBuf)>,
}

/// When the look began before which the thread has sent every file's change, in ms since the Unix
/// epoch.
///
/// It's 0 before a look. A change reads on the look after the one that sees it, so this is the look
/// before the one that ended last. It's stored after what that look sent, so a reader who then
/// takes all that came back has it.
#[derive(Default)]
struct Seen(AtomicU64);

/// An asset whose file is under the asset root. [`HotReload::follow`] follows it.
struct Followed {
    asset: Asset,
    /// The name it was loaded as, which its log lines give. A name that is its path moves with it.
    name: String,
    /// Its asset ID, once the database has one for its file.
    ///
    /// A stand-in's new file has none until the next scan.
    id: Option<AssetId>,
    /// Its path from the asset root as the database last had it, else as loaded.
    ///
    /// `None` while the thread doesn't watch it, as for a stand-in for a texture whose ID no asset
    /// has.
    at: Option<Arc<str>>,
}

impl HotReload {
    /// Starts the thread. Fails with `engine.hot_reload` if it can't start.
    pub(crate) fn start() -> Result<Self> {
        let (messages, to_watch) = mpsc::channel();
        let (back, reloaded) = mpsc::channel();
        let seen = Arc::new(Seen::default());
        let sees = Arc::clone(&seen);
        thread::Builder::new()
            // Within the 15 bytes Linux keeps of a thread's name.
            .name("gg-watch".to_owned())
            .spawn(move || watch(&to_watch, &back, &sees))
            .map_err(|error| {
                let message = "can't start the thread that watches assets' files";
                Error::new(codes::ENGINE_HOT_RELOAD, message).with_source(error)
            })?;
        Ok(Self {
            sent: 0,
            messages: Some(messages),
            reloaded,
            followed: Vec::new(),
            seen,
            looked_at: None,
            scenes_gen: 0,
            watched_scenes: BTreeMap::new(),
            watched_cells: None,
        })
    }

    /// When the thread's look began before which it has sent back every watched file's change.
    ///
    /// See [`Seen`]. `None` before its second look. Read it before taking what came back
    /// ([`take`](Self::take)), and note it once all is taken ([`taken_up_to`](Self::taken_up_to)).
    pub(crate) fn seen(&self) -> Option<SystemTime> {
        let ms = self.seen.0.load(Ordering::Acquire);
        (ms > 0).then(|| SystemTime::UNIX_EPOCH + Duration::from_millis(ms))
    }

    /// Notes that what came back by `seen` (from [`seen`](Self::seen)) is in place.
    pub(crate) fn taken_up_to(&mut self, seen: Option<SystemTime>) {
        if seen.is_some() {
            self.looked_at = seen;
        }
    }

    /// When the thread began a look before which each watched file's change is in place, or warned
    /// why not.
    ///
    /// It's what the tool API's `files_looked` says. `None` until there is such a look.
    pub(crate) fn looked_at(&self) -> Option<SystemTime> {
        self.looked_at
    }

    /// Sends the thread the shaders added since the last call. Allocates nothing once all are sent.
    pub(crate) fn watch_shaders(&mut self, shaders: &Shaders) {
        for source in &shaders.sources()[self.sent..] {
            self.send(Message::Watch(Source::Shader(source.clone())));
        }
        self.sent = shaders.sources().len();
    }

    /// Watches `source`. If it's at `at` from the asset root, its file is followed
    /// ([`follow`](Self::follow)) by `id`, or by the ID the database later gives the file.
    pub(crate) fn watch(&mut self, source: Source, id: Option<AssetId>, at: Option<Arc<str>>) {
        if let (Some(at), Some(asset)) = (at, source.asset()) {
            let name = source.name().to_owned();
            let at = Some(at);
            self.followed.push(Followed {
                asset,
                name,
                id,
                at,
            });
        }
        self.send(Message::Watch(source));
    }

    /// Watches `asset` (loaded as `name`), a stand-in for the one with asset ID `id`.
    ///
    /// No asset has that ID yet. Once one does, [`follow`](Self::follow) finds it and reads its
    /// file in place.
    pub(crate) fn watch_for(&mut self, asset: Asset, name: &str, id: AssetId) {
        self.followed.push(Followed {
            asset,
            name: name.to_owned(),
            id: Some(id),
            at: None,
        });
    }

    /// Follows each watched texture, model and font whose file has moved since the last call, by
    /// ID.
    ///
    /// `catalog` is the database of asset root `root`, and it has the file elsewhere. An asset
    /// without an ID takes one from the database once the database has one. The asset is watched
    /// at the new path, because a renamed or moved file holds what it held. A stand-in, whose ID no
    /// asset had, reads the file now at its path.
    pub(crate) fn follow(&mut self, catalog: &Catalog, root: &Path) {
        let mut messages = Vec::new();
        for followed in &mut self.followed {
            if followed.id.is_none() {
                followed.id = followed.at.as_deref().and_then(|at| catalog.id(at));
            }
            let Some(at) = followed.id.and_then(|id| catalog.path(id)) else {
                continue;
            };
            if followed.at.as_deref() == Some(at) {
                continue;
            }
            let path = root.join(at);
            if followed.at.as_deref() == Some(&*followed.name) {
                at.clone_into(&mut followed.name);
            }
            let name = followed.name.clone();
            // Never read, so the first look reads it.
            let read_at = SystemTime::UNIX_EPOCH;
            messages.push(match (&followed.at, &followed.asset) {
                (None, &Asset::Texture(texture)) => Message::Watch(Source::Texture {
                    texture,
                    name,
                    path,
                    read_at,
                }),
                (None, &Asset::Font(font)) => Message::Watch(Source::Font {
                    font,
                    name,
                    path,
                    read_at,
                }),
                (_, asset) => Message::Moved {
                    asset: asset.clone(),
                    name,
                    path,
                },
            });
            followed.at = Some(at.into());
        }
        for message in messages {
            self.send(message);
        }
    }

    /// Stops watching removed `asset`. The main thread drops what was read of it meanwhile.
    pub(crate) fn unwatch(&mut self, asset: Asset) {
        self.followed.retain(|followed| followed.asset != asset);
        self.send(Message::Unwatch(asset));
    }

    /// Synchronizes watched `.ron` scene files when `watch_gen` has advanced.
    pub(crate) fn sync_scenes<'a>(
        &mut self,
        watch_gen: u64,
        desired: impl Iterator<Item = (&'a str, &'a Path, SystemTime)>,
    ) {
        if self.scenes_gen == watch_gen {
            return;
        }
        self.scenes_gen = watch_gen;
        let mut next: BTreeMap<String, (PathBuf, SystemTime)> = BTreeMap::new();
        for (author, path, read_at) in desired {
            if !path.as_os_str().is_empty() && !next.contains_key(author) {
                next.insert(author.to_owned(), (path.to_owned(), read_at));
            }
        }
        let mut to_remove = Vec::new();
        for (author, old_path) in &self.watched_scenes {
            if next
                .get(author)
                .is_none_or(|(new_path, _)| new_path != old_path)
            {
                to_remove.push(author.clone());
            }
        }
        for author in to_remove {
            self.watched_scenes.remove(&author);
            self.send(Message::Unwatch(Asset::Scene(author)));
        }
        for (author, (path, read_at)) in next {
            if !self.watched_scenes.contains_key(&author) {
                self.watched_scenes.insert(author.clone(), path.clone());
                self.send(Message::Watch(Source::Scene {
                    author,
                    path,
                    read_at,
                }));
            }
        }
    }

    /// Synchronizes the watched cells directory `(folder, root, path)`, or unwatches when `None`.
    pub(crate) fn sync_cells(&mut self, desired: Option<(&str, &Path, PathBuf, SystemTime)>) {
        let same = match (&self.watched_cells, &desired) {
            (None, None) => true,
            (Some((old_folder, old_path)), Some((folder, _, path, _))) => {
                old_folder == folder && old_path == path
            }
            _ => false,
        };
        if same {
            return;
        }
        if let Some((old_folder, _)) = self.watched_cells.take() {
            self.send(Message::Unwatch(Asset::Cells(old_folder)));
        }
        if let Some((folder, root, path, read_at)) = desired {
            self.watched_cells = Some((folder.to_owned(), path.clone()));
            self.send(Message::Watch(Source::Cells {
                folder: folder.to_owned(),
                root: root.to_owned(),
                path,
                read_at,
            }));
        }
    }

    pub(crate) fn take(&self) -> Option<Reloaded> {
        self.reloaded.try_recv().ok()
    }

    fn send(&self, message: Message) {
        if let Some(messages) = &self.messages {
            // The thread runs until this side drops or it panics (the log has that).
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the thread has ended only at shutdown or a panic the log records"
            )]
            let _ = messages.send(message);
        }
    }
}

impl Drop for HotReload {
    /// Ends the thread, waiting up to [`STOP`] for a read under way.
    ///
    /// The thread starts no read once this side lets go. The wait lets a read under way remove
    /// what slangc wrote, because slangc outlives a process that ends first. What's read meanwhile
    /// isn't put in place.
    fn drop(&mut self) {
        drop(self.messages.take());
        let until = Instant::now() + STOP;
        // Until the thread ends and lets go of its side.
        while (self.reloaded)
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .is_ok()
        {}
    }
}

/// The thread: looks at each asset's files every [`LOOK`], sends `back` what rereads, and notes in
/// `seen` when the look before the last began.
fn watch(messages: &Receiver<Message>, back: &Sender<Reloaded>, seen: &Seen) {
    // `None` where an asset is unwatched, until the look ends.
    let mut watched: Vec<Option<(Source, Files)>> = Vec::new();
    let mut before: Option<SystemTime> = None;
    // Streaming can send watches faster than LOOK. Keep the deadline across messages.
    let mut next = Instant::now() + LOOK;
    loop {
        if let Some(left) = next.checked_duration_since(Instant::now()) {
            match messages.recv_timeout(left) {
                Ok(message) => {
                    take(message, &mut watched, &mut before);
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let began = SystemTime::now();
        if !look(messages, &mut watched, back, &mut before) {
            return;
        }
        let since = before.and_then(|before| before.duration_since(SystemTime::UNIX_EPOCH).ok());
        if let Some(since) = since {
            let ms = u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
            seen.0.store(ms, Ordering::Release);
        }
        before = Some(began);
        next = Instant::now() + LOOK;
    }
}

/// Looks at each `watched` asset's files in order, and rereads those that changed and held.
///
/// [`Files::look`] tells which changed and held, and [`read`] sends `back` what reads. Before each
/// read it takes `messages` ([`take`]), so no read starts once the main thread's side has let go.
/// An asset sent meanwhile is looked at next look. An asset unwatched meanwhile isn't read, and
/// keeps its place as `None` until the look ends, so later places don't shift. Returns false once
/// that side has let go.
fn look(
    messages: &Receiver<Message>,
    watched: &mut Vec<Option<(Source, Files)>>,
    back: &Sender<Reloaded>,
    before: &mut Option<SystemTime>,
) -> bool {
    let _zone = gg_core::zone!("look at assets' files");
    for at in 0..watched.len() {
        let Some((_, files)) = &mut watched[at] else {
            continue;
        };
        if !files.look(stamp) {
            continue;
        }
        if !take_all(messages, watched, before) {
            return false;
        }
        if let Some((source, files)) = &mut watched[at] {
            read(source, files, back);
        }
    }
    watched.retain(Option::is_some);
    true
}

/// Applies `message` to `watched`. Unwatching leaves `None`.
fn take(
    message: Message,
    watched: &mut Vec<Option<(Source, Files)>>,
    before: &mut Option<SystemTime>,
) {
    match message {
        Message::Watch(source) => {
            let _zone = gg_core::zone!("watch an asset");
            let mut files = Files::new(source.files(), source.read_at(), stamp);
            if let Some(beside) = source.beside() {
                files.also(beside, source.read_at(), stamp);
            }
            watched.push(Some((source, files)));
            // A newly watched file needs two full looks before pre-watch edits are guaranteed
            // read and sent back.
            *before = None;
        }
        Message::Moved { asset, name, path } => {
            let found = (watched.iter_mut().flatten())
                .find(|(source, _)| source.asset() == Some(asset.clone()));
            if let Some((source, files)) = found {
                files.moved(&path);
                match source {
                    Source::Shader(_) => {}
                    Source::Texture {
                        path: at, name: of, ..
                    }
                    | Source::Model {
                        path: at, name: of, ..
                    }
                    | Source::Font {
                        path: at, name: of, ..
                    }
                    | Source::Prefab {
                        path: at, name: of, ..
                    }
                    | Source::Ui {
                        path: at, name: of, ..
                    }
                    | Source::Sound {
                        path: at, name: of, ..
                    }
                    | Source::Music {
                        path: at, name: of, ..
                    } => (*at, *of) = (path, name),
                    Source::Scene { path: at, .. } | Source::Cells { path: at, .. } => *at = path,
                }
            }
        }
        Message::Unwatch(asset) => {
            for entry in watched {
                let of = entry.as_ref().and_then(|(source, _)| source.asset());
                if of.is_some_and(|of| of == asset) {
                    *entry = None;
                }
            }
        }
    }
}

/// Takes what was sent since the last look. False once the main thread's side has let go.
fn take_all(
    messages: &Receiver<Message>,
    watched: &mut Vec<Option<(Source, Files)>>,
    before: &mut Option<SystemTime>,
) -> bool {
    loop {
        match messages.try_recv() {
            Ok(message) => take(message, watched, before),
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

/// Rereads `source` ([`Source::read`]), notes in `files` the files it lists, and sends it `back`.
///
/// On failure, warns why, unless it did last time from the same files.
fn read(source: &Source, files: &mut Files, back: &Sender<Reloaded>) {
    // Taken as the read begins, so a change while it fails rereads.
    let dirs = files.dirs(stamp);
    let began = SystemTime::now();
    match source.read() {
        Ok((reloaded, listed)) => {
            files.succeeded(&listed, stamp);
            // Fails only if the main thread's side has let go, which ends the thread next.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the main thread let go, which ends the thread next"
            )]
            let _ = back.send(reloaded);
        }
        Err(error) => {
            let why = format!("{error:#}");
            let mut dirs = dirs;
            if let Source::Shader(_) = source {
                let named = files_slangc_named(&why);
                dirs.extend(named.into_iter().map(|file| {
                    let stamped = stamp_before(&file, began, stamp);
                    (file, stamped)
                }));
            }
            let news = files.failed(dirs, &why);
            let path = source.path().display();
            match source {
                Source::Shader(_) if news => gg_core::log_warn!(
                    error,
                    shader = source.name(),
                    path = %path,
                    "{why}; the shader keeps drawing as it did"
                ),
                Source::Texture { name, .. } if news => gg_core::log_warn!(
                    error,
                    texture = name,
                    path = %path,
                    "{why}; the texture keeps drawing as it did"
                ),
                Source::Model { name, .. } if news => gg_core::log_warn!(
                    error,
                    model = name,
                    path = %path,
                    "{why}; the model keeps drawing as it did"
                ),
                Source::Font { name, .. } if news => gg_core::log_warn!(
                    error,
                    font = name,
                    path = %path,
                    "{why}; the font keeps drawing as it did"
                ),
                Source::Prefab { name, .. } if news => gg_core::log_warn!(
                    error,
                    prefab = name,
                    path = %path,
                    "{why}; the prefab and its instances stay as they were"
                ),
                Source::Ui { name, .. } if news => gg_core::log_warn!(
                    error,
                    ui = name,
                    path = %path,
                    "{why}; the UI stays as it was"
                ),
                Source::Sound { name, .. } if news => gg_core::log_warn!(
                    error,
                    sound = name,
                    path = %path,
                    "{why}; the sound plays as it did"
                ),
                Source::Music { name, .. } if news => gg_core::log_warn!(
                    error,
                    music = name,
                    path = %path,
                    "{why}; the music plays as it did"
                ),
                Source::Scene { author, .. } if news => {
                    gg_core::log_warn!(
                        error,
                        scene = author,
                        path = %path,
                        "{why}; the scene stays as it was"
                    );
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the main thread let go, which ends the thread next"
                    )]
                    let _ = back.send(Reloaded::Scene {
                        author: author.clone(),
                        text: Err(error.code()),
                        began,
                    });
                }
                Source::Cells { folder, .. } if news => gg_core::log_warn!(
                    error,
                    folder,
                    path = %path,
                    "{why}; the cells' listing stays as it was"
                ),
                _ => gg_core::log_debug!(
                    error,
                    asset = source.name(),
                    path = %path,
                    "Fails as it did"
                ),
            }
        }
    }
}

/// A file's change time and length. `None` while unreadable, as while an editor replaces it.
type Stamp = Option<(SystemTime, u64)>;

/// The stamp of `path` through `stamp`, as a read that began at `began` found it.
///
/// `None` if it changed within [`MARGIN`] of `began` or since, because the read may have found it
/// as it was before. So a change written during the read rereads once it holds.
fn stamp_before(path: &Path, began: SystemTime, stamp: impl Fn(&Path) -> Stamp) -> Stamp {
    let stamped = stamp(path)?;
    let old = (began.duration_since(stamped.0)).is_ok_and(|age| age > MARGIN);
    old.then_some(stamped)
}

/// The stamp of `path`.
///
/// A directory's stamp is its latest entry's time and a digest of the entries' names and stamps.
/// So it changes as a file in it is made, removed or changed, but not as one in a subdirectory
/// does.
fn stamp(path: &Path) -> Stamp {
    let metadata = fs::metadata(path).ok()?;
    if metadata.is_dir() {
        return entries(path);
    }
    Some((metadata.modified().ok()?, metadata.len()))
}

/// The stamp of `dir`, read from its entries each time.
///
/// Reading them each time sets a ceiling of a few thousand files. The OS's change notifications
/// would lift that ceiling.
fn entries(dir: &Path) -> Stamp {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        // An entry removed as it's listed is gone.
        let Ok(entry) = entry else { continue };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        entries.push((entry.file_name(), modified, metadata.len()));
    }
    // Directories list their entries in no particular order.
    entries.sort_unstable();
    let mut digest = DefaultHasher::new();
    entries.hash(&mut digest);
    let latest = entries.iter().map(|&(_, modified, _)| modified).max();
    Some((latest.unwrap_or(SystemTime::UNIX_EPOCH), digest.finish()))
}

/// The files an asset read, each with its stamp as the asset was last read from it.
struct Files {
    /// Its own first, then the rest its load or last successful read listed (a shader's includes,
    /// a model's buffers and images).
    files: Vec<(PathBuf, Stamp)>,
    /// While its last read failed: those files' directories, with their stamps as the read began,
    /// then the files a failed compile's errors named ([`stamp_before`]).
    ///
    /// A failed read lists no files, so a change to any file there rereads the asset. Such a file
    /// may be an include it couldn't find, or found broken. A directory's stamp misses an edit in
    /// its subfolders, so a broken include there is watched by the name slangc gave.
    dirs: Vec<(PathBuf, Stamp)>,
    /// Why its last read failed, and its files' stamps as it began. Failing alike isn't news.
    failure: Option<(String, Vec<Stamp>)>,
    /// The last look's stamps (files, then directories), where they differed from those it was
    /// read from.
    ///
    /// A change reads once it holds for a look, so an editor's partial writes and atomic renames
    /// settle first.
    changing: Option<Vec<Stamp>>,
    /// Looks in a row its changed files have held while its directories haven't.
    unsettled: u32,
}

impl Files {
    /// The files `listed` (own first) of an asset loaded by a read begun at `read_at`, stamped
    /// through `stamp` now.
    ///
    /// The stamps are what the asset was read from if each file last changed more than [`MARGIN`]
    /// before. If one changed since or about then, or is missing, the asset may be older than its
    /// files. Then it starts with no stamps and is reread once they hold for a look.
    fn new(listed: &[PathBuf], read_at: SystemTime, stamp: impl Fn(&Path) -> Stamp) -> Self {
        let mut files: Vec<(PathBuf, Stamp)> = (listed.iter())
            .map(|path| (path.clone(), stamp(path)))
            .collect();
        let as_read = files.iter().all(|(_, stamped)| {
            stamped.is_some_and(|(modified, _)| {
                (read_at.duration_since(modified)).is_ok_and(|age| age > MARGIN)
            })
        });
        if !as_read {
            for (_, stamped) in &mut files {
                *stamped = None;
            }
        }
        Self {
            files,
            dirs: Vec::new(),
            failure: None,
            changing: None,
            unsettled: 0,
        }
    }

    /// Also watches `path`, which the read at `read_at` read if it was there.
    ///
    /// The asset rereads as the file comes, changes or goes. A file changed since the read, or
    /// about then, rereads it like [`new`](Self::new)'s.
    fn also(&mut self, path: PathBuf, read_at: SystemTime, stamp: impl Fn(&Path) -> Stamp) {
        let stamped = stamp(&path);
        let as_read = stamped.is_none_or(|(modified, _)| {
            (read_at.duration_since(modified)).is_ok_and(|age| age > MARGIN)
        });
        self.files
            .push((path, if as_read { stamped } else { None }));
    }

    /// Looks at the files, and at the directories while its last read failed, through `stamp`.
    ///
    /// Returns whether to reread: the stamps differ from what it was last read from and match the
    /// previous look. Its stamps then become the new ones, as the read will find them, so a change
    /// during the read rereads it. A failed read waits for the next change. A missing own file is
    /// waited for. A held change to its files waits for the directories to hold too, for at most
    /// [`SETTLE`] looks.
    fn look(&mut self, stamp: impl Fn(&Path) -> Stamp) -> bool {
        let watched = || self.files.iter().chain(&self.dirs);
        let now: Vec<Stamp> = watched().map(|(path, _)| stamp(path)).collect();
        if watched().zip(&now).all(|((_, then), now)| then == now) {
            self.changing = None;
            self.unsettled = 0;
            return false;
        }
        let files = self.files.len();
        let (files_held, dirs_held) = (self.changing.as_ref()).map_or((false, false), |was| {
            (was[..files] == now[..files], was[files..] == now[files..])
        });
        let changed = (self.files.iter().zip(&now)).any(|((_, then), now)| then != now);
        self.unsettled = if files_held && changed && !dirs_held {
            self.unsettled + 1
        } else {
            0
        };
        let held = files_held && now[0].is_some() && (dirs_held || self.unsettled >= SETTLE);
        if held {
            let stamped = self.files.iter_mut().chain(&mut self.dirs);
            for ((_, then), now) in stamped.zip(now) {
                *then = now;
            }
            self.changing = None;
            self.unsettled = 0;
        } else {
            self.changing = Some(now);
        }
        held
    }

    /// Takes the files `listed` by a successful read.
    ///
    /// Watched files keep their stamps from before the read. New ones, such as a shader's new
    /// include, take `stamp`'s as it ends, so one that changes during the read waits for the next
    /// change. The directories are watched no longer.
    fn succeeded(&mut self, listed: &[PathBuf], stamp: impl Fn(&Path) -> Stamp) {
        let files = (listed.iter())
            .map(|path| {
                let watched = self.files.iter().find(|(file, _)| file == path);
                let stamped = watched.map_or_else(|| stamp(path), |&(_, stamped)| stamped);
                (path.clone(), stamped)
            })
            .collect();
        self.files = files;
        self.dirs.clear();
        self.failure = None;
    }

    fn dirs(&self, stamp: impl Fn(&Path) -> Stamp) -> Vec<(PathBuf, Stamp)> {
        let mut dirs: Vec<(PathBuf, Stamp)> = Vec::new();
        for dir in self.files.iter().filter_map(|(file, _)| file.parent()) {
            if dirs.iter().all(|(seen, _)| seen != dir) {
                dirs.push((dir.to_owned(), stamp(dir)));
            }
        }
        dirs
    }

    /// Notes a failed read: `why`, and the files' `dirs` as it began.
    ///
    /// The directories are watched until a read succeeds. Returns whether the failure is news. It
    /// isn't if the last read failed the same way from the same files, as when only a change beside
    /// them set this one off.
    fn failed(&mut self, dirs: Vec<(PathBuf, Stamp)>, why: &str) -> bool {
        self.dirs = dirs;
        let read: Vec<Stamp> = self.files.iter().map(|&(_, stamped)| stamped).collect();
        let news = (self.failure.as_ref()).is_none_or(|(was, then)| was != why || *then != read);
        self.failure = Some((why.to_owned(), read));
        news
    }

    /// Takes `path` as the own file, with the stamp it was read with.
    ///
    /// A rename or move keeps time and length. An edit since the read, at either path, rereads it.
    /// A rename without an edit doesn't.
    fn moved(&mut self, path: &Path) {
        if let Some((own, _)) = self.files.first_mut() {
            path.clone_into(own);
        }
        self.changing = None;
        self.unsettled = 0;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::thread::JoinHandle;

    use gg_renderer::{Blend, Mipmaps, Textures};
    use tracing::Level;
    use tracing_subscriber::Layer;
    use tracing_subscriber::filter::Targets;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::dirs::tests::Scratch;
    use crate::math::Vec4;
    use crate::testing::Codes;

    /// Stamps a test sets: a number per file version.
    #[derive(Default)]
    struct Disk(RefCell<HashMap<PathBuf, Stamp>>);

    impl Disk {
        fn set(&self, path: &str, version: Option<u64>) {
            let stamp = version.map(|version| (SystemTime::UNIX_EPOCH, version));
            self.0.borrow_mut().insert(PathBuf::from(path), stamp);
        }

        fn stamp(&self) -> impl Fn(&Path) -> Stamp + '_ {
            |path| self.0.borrow().get(path).copied().flatten()
        }
    }

    /// A shader of `own.slang`, which includes `shared.slang`, both version 1, compiled long after.
    fn watched(disk: &Disk) -> Files {
        disk.set("own.slang", Some(1));
        disk.set("shared.slang", Some(1));
        let listed = ["own.slang", "shared.slang"].map(PathBuf::from);
        Files::new(&listed, SystemTime::UNIX_EPOCH + MARGIN * 2, disk.stamp())
    }

    #[test]
    fn a_change_compiles_once_it_holds_for_a_look() {
        let disk = Disk::default();
        let mut files = watched(&disk);
        assert!(!files.look(disk.stamp()), "nothing changed");
        // An include edited in three writes, then left.
        for version in 2..5 {
            disk.set("shared.slang", Some(version));
            assert!(!files.look(disk.stamp()), "still changing at {version}");
        }
        assert!(files.look(disk.stamp()), "held for a look");
        assert!(!files.look(disk.stamp()), "compiled from as it is");
        assert_eq!(files.files[1].1, Some((SystemTime::UNIX_EPOCH, 4)));
    }

    #[test]
    fn a_change_while_it_compiles_or_after_it_fails_compiles_again() {
        let disk = Disk::default();
        let mut files = watched(&disk);
        disk.set("own.slang", Some(2));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
        // Changed again mid-compile. The compile lists files with their earlier stamps.
        disk.set("own.slang", Some(3));
        let listed = ["own.slang", "shared.slang"].map(PathBuf::from);
        files.succeeded(&listed, disk.stamp());
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()), "the change during the compile");
        // That compile failed, noting nothing, so the same files wait for the next change.
        assert!(!files.look(disk.stamp()));
        assert!(!files.look(disk.stamp()));
        disk.set("own.slang", Some(4));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
    }

    #[test]
    fn a_missing_file_waits_until_it_returns() {
        let disk = Disk::default();
        let mut files = watched(&disk);
        // Replaced by an editor that deletes it first.
        disk.set("own.slang", None);
        for _ in 0..3 {
            assert!(!files.look(disk.stamp()), "its own file is missing");
        }
        disk.set("own.slang", Some(2));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
        // A missing include does compile, and slangc fails it and says why.
        disk.set("shared.slang", None);
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
    }

    #[test]
    fn files_a_compile_lists_anew_are_watched_from_then_on() {
        let disk = Disk::default();
        let mut files = watched(&disk);
        disk.set("other.slang", Some(7));
        let listed = ["own.slang", "other.slang"].map(PathBuf::from);
        files.succeeded(&listed, disk.stamp());
        // The file it no longer includes, and the one it includes now.
        disk.set("shared.slang", Some(2));
        assert!(!files.look(disk.stamp()));
        assert!(!files.look(disk.stamp()));
        disk.set("other.slang", Some(8));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
    }

    #[test]
    fn a_shader_whose_files_changed_as_it_was_added_compiles_once_they_hold() {
        let disk = Disk::default();
        disk.set("own.slang", Some(1));
        disk.set("shared.slang", Some(1));
        let listed = ["own.slang", "shared.slang"].map(PathBuf::from);
        // Changed just before its compile began, by a file system clock that can trail. So it may
        // have read the older text.
        let mut files = Files::new(&listed, SystemTime::UNIX_EPOCH + MARGIN / 2, disk.stamp());
        assert!(!files.look(disk.stamp()), "a look for them to hold");
        assert!(files.look(disk.stamp()), "held for a look");
        assert!(!files.look(disk.stamp()), "compiled from as they are");

        // Its own file is gone by the first look (an editor replacing it), so it waits.
        disk.set("own.slang", None);
        let mut files = Files::new(&listed, SystemTime::UNIX_EPOCH + MARGIN * 2, disk.stamp());
        for _ in 0..3 {
            assert!(!files.look(disk.stamp()), "its own file is missing");
        }
        disk.set("own.slang", Some(2));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
    }

    #[test]
    fn a_failed_compile_watches_its_files_directories_until_one_succeeds() {
        let disk = Disk::default();
        disk.set("shaders/own.slang", Some(1));
        disk.set("shaders/shared.slang", Some(1));
        disk.set("shaders", Some(1));
        let listed = ["shaders/own.slang", "shaders/shared.slang"].map(PathBuf::from);
        let mut files = Files::new(&listed, SystemTime::UNIX_EPOCH + MARGIN * 2, disk.stamp());
        // While it compiles, a change beside its files isn't one.
        disk.set("shaders", Some(2));
        assert!(!files.look(disk.stamp()));
        assert!(!files.look(disk.stamp()));

        // An edit naming an include that isn't there, which fails.
        disk.set("shaders/own.slang", Some(2));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
        let dirs = files.dirs(disk.stamp());
        assert!(files.failed(dirs, "no extra.slang"), "the first failure");
        assert!(!files.look(disk.stamp()), "nothing changed since");

        // The include is made beside them and the directory shows it, so it compiles again.
        disk.set("shaders", Some(3));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
        // Failing as it did, from the same files, isn't news. Failing from a file changed since is.
        let dirs = files.dirs(disk.stamp());
        assert!(!files.failed(dirs, "no extra.slang"), "the same failure");
        disk.set("shaders/own.slang", Some(3));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
        let dirs = files.dirs(disk.stamp());
        assert!(files.failed(dirs, "no extra.slang"), "from an edited file");

        // Once one compiles, the directory is watched no longer.
        disk.set("shaders", Some(4));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
        disk.set("shaders/extra.slang", Some(1));
        let mut listed = listed.to_vec();
        listed.push(PathBuf::from("shaders/extra.slang"));
        files.succeeded(&listed, disk.stamp());
        disk.set("shaders", Some(5));
        assert!(!files.look(disk.stamp()));
        assert!(!files.look(disk.stamp()));
    }

    #[test]
    fn a_failing_shaders_fix_compiles_while_something_writes_beside_it() {
        let disk = Disk::default();
        disk.set("shaders/own.slang", Some(1));
        disk.set("shaders", Some(1));
        let listed = [PathBuf::from("shaders/own.slang")];
        let mut files = Files::new(&listed, SystemTime::UNIX_EPOCH + MARGIN * 2, disk.stamp());
        // An edit that doesn't compile, so that its directory is watched.
        disk.set("shaders/own.slang", Some(2));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()));
        let dirs = files.dirs(disk.stamp());
        assert!(files.failed(dirs, "a syntax error"));
        // Something writing beside it every look, like a log, compiles nothing by itself.
        let mut written = 1;
        let mut write = || {
            written += 1;
            disk.set("shaders", Some(written));
        };
        for _ in 0..SETTLE * 2 {
            write();
            assert!(!files.look(disk.stamp()), "the directory never holds");
        }
        // The fix waits for the directory to hold, but not for long.
        disk.set("shaders/own.slang", Some(3));
        for look in 0..SETTLE {
            write();
            assert!(!files.look(disk.stamp()), "waiting, at look {look}");
        }
        write();
        assert!(files.look(disk.stamp()), "waiting no longer");
    }

    #[test]
    fn a_file_moved_is_watched_where_it_is_as_it_was_read() {
        let disk = Disk::default();
        let mut files = watched(&disk);
        // Renamed, keeping time and length: gone from the old path, and as read at the new one.
        disk.set("own.slang", None);
        disk.set("moved.slang", Some(1));
        assert!(!files.look(disk.stamp()), "missing, so waiting");
        files.moved(Path::new("moved.slang"));
        for _ in 0..3 {
            assert!(!files.look(disk.stamp()), "as it was read");
        }
        disk.set("moved.slang", Some(2));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()), "edited where it is");

        // Renamed again and edited before the move is known, so reread once the move is known.
        disk.set("moved.slang", None);
        disk.set("again.slang", Some(3));
        assert!(!files.look(disk.stamp()), "missing, so waiting");
        files.moved(Path::new("again.slang"));
        assert!(!files.look(disk.stamp()));
        assert!(files.look(disk.stamp()), "edited as it moved");
    }

    #[test]
    fn dropping_ends_the_thread_at_once_between_reads() {
        let hot_reload = HotReload::start().expect("the thread");
        let stopping = Instant::now();
        drop(hot_reload);
        assert!(stopping.elapsed() < STOP, "{:?}", stopping.elapsed());
    }

    fn flat_color() -> String {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/flat_color.slang");
        fs::read_to_string(fixture).expect("the fixture")
    }

    /// Writes `bytes` to `path`, dated an hour back, so an asset is loaded from its file as is.
    fn written_long_ago(path: &Path, bytes: impl AsRef<[u8]>) {
        fs::write(path, bytes).expect("an asset's file");
        let an_hour_ago = SystemTime::now() - Duration::from_secs(60 * 60);
        let file = fs::File::options().write(true).open(path);
        (file.and_then(|file| file.set_modified(an_hour_ago))).expect("its time");
    }

    /// The thread watching `sources`.
    ///
    /// Gives its side (drop ends it), what it sends back, the codes of the warnings it logs, and
    /// the thread. A failed read sends nothing back.
    fn started(
        sources: impl IntoIterator<Item = Source>,
    ) -> (
        Sender<Message>,
        Receiver<Reloaded>,
        Receiver<String>,
        JoinHandle<()>,
    ) {
        let (messages, to_watch) = mpsc::channel();
        let (back, reloaded) = mpsc::channel();
        let (codes, warned) = mpsc::channel();
        let warnings = Targets::new()
            .with_target("gg_engine::hot_reload", Level::WARN)
            .with_target("gg_renderer::shader", Level::WARN);
        let subscriber = tracing_subscriber::registry().with(Codes(codes).with_filter(warnings));
        let thread = thread::spawn(move || {
            tracing::subscriber::with_default(subscriber, || {
                watch(&to_watch, &back, &Seen::default());
            });
        });
        for source in sources {
            messages.send(Message::Watch(source)).expect("the thread");
        }
        (messages, reloaded, warned, thread)
    }

    fn shaders_of(shaders: &Shaders) -> Vec<Source> {
        shaders
            .sources()
            .iter()
            .cloned()
            .map(Source::Shader)
            .collect()
    }

    fn compiled(reloaded: Reloaded) -> Compiled {
        match reloaded {
            Reloaded::Shader(compiled) => compiled,
            _ => panic!("a shader compiled again"),
        }
    }

    #[test]
    fn a_scene_reloads_while_unrelated_watches_keep_changing() {
        let dir = Scratch::new("watch-traffic");
        fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("main.ron");
        fs::write(&path, "(entities: {})").unwrap();
        let (messages, reloaded, _, watcher) = started([Source::Scene {
            path,
            author: "main".into(),
            read_at: SystemTime::UNIX_EPOCH,
        }]);
        let start = Instant::now();
        loop {
            messages
                .send(Message::Unwatch(Asset::Scene("another".into())))
                .unwrap();
            match reloaded.recv_timeout(LOOK / 4) {
                Ok(Reloaded::Scene { text: Ok(_), .. }) => break,
                Err(RecvTimeoutError::Timeout) if start.elapsed() < Duration::from_secs(10) => {}
                _ => panic!("the watcher missed an edit"),
            }
        }
        drop(messages);
        watcher.join().unwrap();
    }

    #[test]
    fn edits_before_the_thread_looks_or_after_come_back_compiled() {
        let scratch = Scratch::new("watch");
        let dir = &scratch.0;
        fs::create_dir_all(dir).expect("a directory");
        let text = flat_color();
        let paths = ["a.slang", "b.slang"].map(|file| dir.join(file));
        let mut shaders = Shaders::default();
        for (name, path) in ["a", "b"].into_iter().zip(&paths) {
            written_long_ago(path, &text);
            let added = shaders.add::<[f32; 3], Vec4>(name, path, Blend::Opaque);
            added.expect("a shader");
        }
        let edit = |path: &Path, edit: u32| {
            fs::write(path, format!("{text}\n// Edit {edit}.\n")).expect("an edit");
        };
        // b, edited after adding but before the thread's first look.
        edit(&paths[1], 1);

        let (messages, reloaded, _, thread) = started(shaders_of(&shaders));
        let a_while = Duration::from_secs(30);
        let came_back = |what: &str| compiled(reloaded.recv_timeout(a_while).expect(what));
        let b = came_back("b comes back compiled");
        assert_eq!(b.source(), &shaders.sources()[1]);
        // a compiles only once edited.
        let more = reloaded.recv_timeout(LOOK * 5);
        assert!(more.is_err(), "nothing else comes back");
        edit(&paths[0], 2);
        let a = came_back("a comes back compiled");
        assert_eq!(a.source(), &shaders.sources()[0]);
        assert_eq!(a.files().len(), 1, "{a:?}");
        shaders.replace(a);
        shaders.replace(b);
        drop(messages);
        thread.join().expect("the thread ends as its side drops");
    }

    fn names(compiled: &Compiled) -> Vec<&str> {
        (compiled.files().iter())
            .filter_map(|file| file.file_name()?.to_str())
            .collect()
    }

    #[test]
    fn an_edit_that_warns_or_an_include_fixed_after_it_failed_comes_back_compiled() {
        let scratch = Scratch::new("watch-includes");
        let dir = &scratch.0;
        fs::create_dir_all(dir).expect("a directory");
        let text = flat_color();
        let path = dir.join("shader.slang");
        written_long_ago(&path, &text);
        let mut shaders = Shaders::default();
        let added = shaders.add::<[f32; 3], Vec4>("shader", &path, Blend::Opaque);
        added.expect("a shader");

        let (messages, reloaded, warned, thread) = started(shaders_of(&shaders));
        let a_while = Duration::from_secs(30);
        let came_back = |what: &str| compiled(reloaded.recv_timeout(a_while).expect(what));
        // A compile that fails warns, and sends nothing back.
        let failed = |what: &str| {
            let warning = warned.recv_timeout(a_while);
            assert_eq!(warning.as_deref(), Ok("renderer.bad_shader"), "{what}");
            assert!(reloaded.try_recv().is_err(), "{what}");
        };

        // Parameters read as another type than Rust writes, though they compile.
        let retyped = (text.replace("float4 color;", "uint4 color;"))
            .replace("[input.instance].color", "[input.instance].color * 1.0");
        assert_ne!(retyped, text);
        fs::write(&path, &retyped).expect("an edit");
        came_back("it compiles with its parameters retyped");
        let warning = warned.recv_timeout(a_while);
        assert_eq!(warning.as_deref(), Ok("renderer.shader_fields"));

        // An include not there yet, made after the compile failed.
        fs::write(&path, format!("#include \"extra.slang\"\n{text}")).expect("an edit");
        failed("it doesn't compile without its include");
        fs::write(dir.join("extra.slang"), "static const float EXTRA = 1.0;\n").expect("one");
        let extra = came_back("it compiles with its include made");
        assert_eq!(names(&extra), ["shader.slang", "extra.slang"]);

        // A broken include, fixed in place after the compile failed.
        fs::write(dir.join("fix.slang"), "static const float FIX = ;\n").expect("one");
        fs::write(&path, format!("#include \"fix.slang\"\n{text}")).expect("an edit");
        failed("it doesn't compile with its include broken");
        fs::write(dir.join("fix.slang"), "static const float FIX = 1.0;\n").expect("the fix");
        let fixed = came_back("it compiles with its include fixed");
        assert_eq!(names(&fixed), ["shader.slang", "fix.slang"]);

        // A broken include in a subfolder, fixed in place after the compile failed. The folder's
        // stamp doesn't show the fix, so the include is watched by the name slangc gave.
        let deep = dir.join("lib/deep.slang");
        fs::create_dir_all(dir.join("lib")).expect("a subfolder");
        written_long_ago(&deep, "static const float DEEP = ;\n");
        fs::write(&path, format!("#include \"lib/deep.slang\"\n{text}")).expect("an edit");
        failed("it doesn't compile with its include in a subfolder broken");
        fs::write(&deep, "static const float DEEP = 1.0;\n").expect("the fix");
        let deep = came_back("it compiles with its include in a subfolder fixed");
        assert_eq!(names(&deep), ["shader.slang", "deep.slang"]);

        shaders.replace(extra);
        shaders.replace(fixed);
        shaders.replace(deep);
        drop(messages);
        thread.join().expect("the thread ends as its side drops");
    }

    /// A PNG `width` by 1 pixels, every RGBA8 byte `byte`.
    fn png(width: u32, byte: u8) -> Vec<u8> {
        let pixels = vec![byte; width as usize * 4];
        let (color, depth) = (::png::ColorType::Rgba, ::png::BitDepth::Eight);
        crate::image::tests::png(color, depth, width, &pixels, None)
    }

    /// Once its file is renamed, an asset's log lines name it by its new path, unless a layer named
    /// it otherwise.
    #[test]
    fn a_renamed_file_s_asset_is_named_by_its_new_path() {
        let (messages, sent) = mpsc::channel();
        let mut hot = HotReload {
            sent: 0,
            messages: Some(messages),
            reloaded: mpsc::channel().1,
            followed: Vec::new(),
            seen: Arc::default(),
            looked_at: None,
            scenes_gen: 0,
            watched_scenes: BTreeMap::new(),
            watched_cells: None,
        };
        let id: AssetId = "5f3c9a1e07b2d846".parse().expect("an ID");
        let root = Path::new("root");
        let mut watched = Vec::new();
        for (index, name) in ["models/floor.model", "the floor"].into_iter().enumerate() {
            let source = Source::Model {
                model: Model::new(index),
                name: name.to_owned(),
                path: root.join("models/floor.model"),
                files: Vec::new(),
                read_at: SystemTime::now(),
            };
            hot.watch(source, Some(id), Some("models/floor.model".into()));
        }
        let mut catalog = Catalog::default();
        for renamed in ["models/deck.model", "models/plank.model"] {
            let deck = crate::assets::Cataloged {
                kind: gg_api::asset::AssetKind::Model,
                id: Some(id),
                present: true,
                problem: None,
            };
            catalog.assets.insert(renamed.into(), deck);
            catalog.ids.insert(id, renamed.into());
            hot.follow(&catalog, root);
            for message in sent.try_iter() {
                take(message, &mut watched, &mut None);
            }
            let named = watched.iter().flatten().map(|(source, _)| source.name());
            assert_eq!(named.collect::<Vec<_>>(), [renamed, "the floor"]);
        }
    }

    #[test]
    fn a_texture_or_a_model_edited_comes_back_read_and_one_moved_is_followed() {
        let scratch = Scratch::new("watch-assets");
        let dir = &scratch.0;
        fs::create_dir_all(dir).expect("a directory");
        let (image, model) = (dir.join("a.png"), dir.join("m.glb"));
        written_long_ago(&image, png(1, 9));
        written_long_ago(&model, gltf::tests::model());
        let read_at = SystemTime::now();
        let (mut imported, files) =
            gltf::read_listing("m", &model, &package::Files::default()).expect("a model");
        // Read like a reload reads it: images decoded, their rims cleared.
        imported
            .decode_images("m", &model)
            .expect("its images decode");
        model::clear_image_rims(&mut imported);
        let texture = Source::Texture {
            texture: Texture::WHITE,
            name: "a".to_owned(),
            path: image.clone(),
            read_at,
        };
        let handle = Model::new(1);
        let model = Source::Model {
            model: handle,
            name: "m".to_owned(),
            path: model,
            files,
            read_at,
        };
        let (messages, reloaded, warned, thread) = started([texture, model]);
        let a_while = Duration::from_secs(30);
        let came_back = |what: &str| reloaded.recv_timeout(a_while).expect(what);
        let more = reloaded.recv_timeout(LOOK * 5);
        assert!(more.is_err(), "nothing comes back as it was loaded");

        // An image edited, at another size.
        fs::write(&image, png(2, 7)).expect("an edit");
        let Reloaded::Texture {
            texture,
            path,
            read,
        } = came_back("the image")
        else {
            panic!("the texture comes back");
        };
        let read = read.image;
        assert_eq!(
            (texture, &path, read.size),
            (Texture::WHITE, &image, [2, 1])
        );
        // Written over with what's no image, which warns, then fixed.
        fs::write(&image, b"not an image").expect("an edit");
        let warning = warned.recv_timeout(a_while);
        assert_eq!(warning.as_deref(), Ok("asset.bad_texture"));
        fs::write(&image, png(3, 5)).expect("the fix");
        let Reloaded::Texture { read, .. } = came_back("the image fixed") else {
            panic!("the texture comes back");
        };
        assert_eq!(read.image.size, [3, 1]);

        // Renamed and followed: it holds what was read until edited in place.
        let renamed = dir.join("b.png");
        fs::rename(&image, &renamed).expect("renamed");
        let asset = Asset::Texture(Texture::WHITE);
        messages
            .send(Message::Moved {
                asset,
                name: "b.png".to_owned(),
                path: renamed.clone(),
            })
            .expect("sent");
        let more = reloaded.recv_timeout(LOOK * 5);
        assert!(more.is_err(), "nothing comes back as it was");
        fs::write(&renamed, png(4, 3)).expect("an edit");
        let Reloaded::Texture { path, read, .. } = came_back("the image renamed") else {
            panic!("the texture comes back");
        };
        assert_eq!((path, read.image.size), (renamed, [4, 1]));

        // The model written again: read whole.
        let model = dir.join("m.glb");
        fs::write(&model, gltf::tests::model()).expect("an edit");
        let Reloaded::Model {
            model: reread,
            path,
            imported: read,
        } = came_back("the model")
        else {
            panic!("the model comes back");
        };
        assert_eq!((reread, path, read), (handle, model, imported));
        drop(messages);
        thread.join().expect("the thread ends as its side drops");
    }

    /// A model read again brings its cutouts' levels cleared of rims, as the cooker makes them, so
    /// an edit doesn't bring the rims back.
    #[test]
    fn a_models_cutouts_are_read_again_without_rims() {
        let scratch = Scratch::new("watch-cutout");
        let dir = &scratch.0;
        fs::create_dir_all(dir).expect("a directory");
        let leaf = [[200, 40, 30, 255], [0; 4], [0; 4], [0; 4]].concat();
        let (color, depth) = (png::ColorType::Rgba, png::BitDepth::Eight);
        let leaf = crate::image::tests::png(color, depth, 4, &leaf, None);
        fs::write(dir.join("leaf.png"), leaf).expect("an image");
        let path = dir.join("m.gltf");
        let corners = [
            0.0_f32, 0., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1., 0., 0., 1.,
        ];
        let bytes: Vec<u8> = corners.iter().flat_map(|at| at.to_le_bytes()).collect();
        let gltf = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                "material": 0,
            }]}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2"},
            ],
            "materials": [{
                "alphaMode": "MASK",
                "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}},
            }],
            "textures": [{"source": 0}],
            "images": [{"uri": "leaf.png"}],
            "buffers": [{
                "byteLength": 60,
                "uri": format!(
                    "data:application/octet-stream;base64,{}",
                    gg_core::base64::encode(&bytes)
                ),
            }],
            "bufferViews": [
                {"buffer": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 24},
            ],
        });
        fs::write(&path, gltf.to_string()).expect("a model");
        let source = Source::Model {
            model: Model::new(0),
            name: "m".to_owned(),
            path: path.clone(),
            files: Vec::new(),
            read_at: SystemTime::now(),
        };
        let (Reloaded::Model { imported, .. }, _) = source.read().expect("read again") else {
            panic!("the model comes back");
        };
        let pixels = &imported.images[0].pixels;
        assert_eq!(pixels[4..8], [200, 40, 30, 0], "beside what shows");
        let cooked = crate::cook::read_model("m", &path).expect("the model");
        assert_eq!(*pixels, crate::cook::levels(&cooked, 0), "every level");
    }

    /// A sheet's description changed alone comes back with its colors. One that disagrees with them
    /// waits, whichever changed first, and so does one naming a map that isn't there.
    #[test]
    fn a_sheets_description_comes_back_once_it_agrees_with_its_colors() {
        let scratch = Scratch::new("watch-sheet");
        let dir = &scratch.0;
        fs::create_dir_all(dir).expect("a directory");
        let (colors, described) = (dir.join("a.png"), dir.join("a.sheet"));
        let sheet = |width: u32, rate: f32, maps: &[&str]| {
            let clip = gg_api::SheetClip {
                model: "a".to_owned(),
                name: "walk".to_owned(),
                first: 0,
                frames: 1,
                rate,
                loops: true,
                speed: 0.0,
            };
            let sheet = gg_api::Sheet {
                look: None,
                models: vec!["a".to_owned()],
                maps: maps.iter().map(|&map| map.to_owned()).collect(),
                size: [width, 1],
                cell: [1, 1],
                gutter: 0,
                columns: width,
                directions: 1,
                front: gg_api::Sheet::AS_MADE,
                tile: Some(1.0),
                pixels_per_metre: 1.0,
                y_scale: 1.0,
                span: 1.0,
                pivot: [0.0, 0.0],
                camera: [0.0, 0.0, 0.0, 1.0],
                glow: 0.0,
                relief: None,
                repeats: None,
                crisp: false,
                clips: vec![clip],
                packed: None,
            };
            sheet.text()
        };
        written_long_ago(&colors, png(1, 9));
        written_long_ago(&described, sheet(1, 8.0, &["color"]));
        let texture = Source::Texture {
            texture: Texture::WHITE,
            name: "a".to_owned(),
            path: colors.clone(),
            read_at: SystemTime::now(),
        };
        let (messages, reloaded, warned, thread) = started([texture]);
        let a_while = Duration::from_secs(30);
        let more = reloaded.recv_timeout(LOOK * 5);
        assert!(more.is_err(), "nothing comes back as it was loaded");
        let came_back = |what: &str| {
            let Reloaded::Texture { read, .. } = reloaded.recv_timeout(a_while).expect(what) else {
                panic!("{what}: the texture comes back");
            };
            let cells = read.cells.expect("described");
            (read.image.size[0], cells.names[0].rate)
        };
        let waits = |what: &str| {
            let warning = warned.recv_timeout(a_while);
            assert_eq!(warning.as_deref(), Ok("asset.bad_sheet"), "{what}");
            assert!(reloaded.try_recv().is_err(), "{what}");
        };

        fs::write(&described, sheet(1, 12.0, &["color"])).expect("an edit");
        assert_eq!(came_back("the rate"), (1, 12.0));
        fs::write(&described, sheet(2, 12.0, &["color"])).expect("an edit");
        waits("a description of other colors");
        fs::write(&colors, png(2, 9)).expect("an edit");
        assert_eq!(came_back("the colors it describes"), (2, 12.0));
        fs::write(&colors, png(3, 9)).expect("an edit");
        waits("colors of another description");
        fs::write(&described, sheet(3, 4.0, &["color", "normal"])).expect("an edit");
        waits("a map not there yet");
        fs::write(dir.join("a.normal.png"), png(3, 9)).expect("its map");
        assert_eq!(came_back("the sheet whole"), (3, 4.0));
        drop(messages);
        thread.join().expect("the thread ends as its side drops");
    }

    /// A texture unwatched mid-look isn't read and shifts nothing after it.
    ///
    /// Its message is taken before the look reads a later changed texture. The changed one is
    /// read, and the look ends with the unwatched one gone from `watched`.
    #[test]
    fn a_texture_unwatched_while_a_look_is_under_way_shifts_none_it_reads() {
        let scratch = Scratch::new("unwatched-mid-look");
        let dir = &scratch.0;
        fs::create_dir_all(dir).expect("a directory");
        let mut textures = Textures::default();
        let read_at = SystemTime::now();
        // The one unwatched first, then the one that changes, then one that doesn't.
        let (handles, mut watched): (Vec<Texture>, Vec<_>) = ["gone", "changed", "kept"]
            .into_iter()
            .map(|name| {
                let path = dir.join(format!("{name}.png"));
                written_long_ago(&path, png(1, 9));
                let added = textures.add(name, [1, 1], &[0; 4], Mipmaps::None);
                let texture = added.expect("a texture");
                let files = Files::new(slice::from_ref(&path), read_at, stamp);
                let source = Source::Texture {
                    texture,
                    name: name.to_owned(),
                    path,
                    read_at,
                };
                (texture, Some((source, files)))
            })
            .unzip();
        let (messages, to_watch) = mpsc::channel();
        let (back, reloaded) = mpsc::channel();
        fs::write(dir.join("changed.png"), png(2, 7)).expect("an edit");
        // A look sees it change, and the next look reads it, because it holds.
        let mut before = None;
        assert!(look(&to_watch, &mut watched, &back, &mut before));
        assert!(reloaded.try_recv().is_err(), "read once it holds");
        let gone = Message::Unwatch(Asset::Texture(handles[0]));
        messages.send(gone).expect("sent");
        assert!(
            look(&to_watch, &mut watched, &back, &mut before),
            "the look goes on"
        );
        let Ok(Reloaded::Texture { texture, read, .. }) = reloaded.try_recv() else {
            panic!("the changed texture read again");
        };
        assert_eq!((texture, read.image.size), (handles[1], [2, 1]));
        assert!(reloaded.try_recv().is_err(), "nothing else read");
        let still: Vec<Texture> = (watched.iter().flatten())
            .filter_map(|(source, _)| match source.asset() {
                Some(Asset::Texture(texture)) => Some(texture),
                _ => None,
            })
            .collect();
        assert_eq!(still, handles[1..]);
    }
}
