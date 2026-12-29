//! Folders of UI files, sounds, prefabs and music. A development build watches those of UI files,
//! sounds and prefabs for files added to them.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "dev")]
use std::time::{Duration, Instant, SystemTime};

use gg_core::{Error, Result};
#[cfg(feature = "dev")]
use tracing::{info, warn};

use super::Context;
use super::uis::own_uis;
use crate::assets;
use crate::audio::{self, Music, Sound};
use crate::codes;
use crate::game_ui::{GameUi, UiEvent};
use crate::{Event, Prefab};

/// The least time between looks at a folder, the same as scripts'.
#[cfg(feature = "dev")]
const LOOK: Duration = Duration::from_millis(200);

/// The extensions of audio files, which a sounds folder and a music folder add.
const AUDIO: [&str; 4] = ["wav", "ogg", "flac", "mp3"];

fn is_ui(path: &Path) -> bool {
    assets::has_extension(path, &["ui"])
}

fn is_audio(path: &Path) -> bool {
    assets::has_extension(path, &AUDIO)
}

/// Whether a sounds folder adds the file at `path`: an audio file or a sound file.
fn is_sound(path: &Path) -> bool {
    is_audio(path) || audio::is_sound_file(path)
}

fn is_prefab(path: &Path) -> bool {
    assets::has_extension(path, &["prefab"])
}

/// The UIs of a folder's UI files, from [`Context::add_uis`], in the order of their names.
///
/// [`draw`](Self::draw) draws them, so the last is on top, and [`event`](Self::event) gives them
/// input, the top first. A layer that sets one finds it by its name ([`named`](Self::named)). It
/// derefs to the [`GameUi`]s.
///
/// A development build adds a UI file saved to the folder as the game runs, as a frame starts, so
/// scripts set it in that frame's ticks:
///
/// - it looks at most every 200 ms;
/// - the added UI takes its place among the others by its name at the next draw or event;
/// - a file that doesn't read as a UI warns with its code, and is added once it's saved and reads;
/// - a file removed keeps its UI until the game restarts.
///
/// It doesn't watch a folder read from a package. Its default holds none and watches no folder.
#[derive(Debug, Default)]
pub struct UiFolder {
    uis: Vec<GameUi>,
    /// Each UI's file's path within the folder, in the order the UIs keep.
    keys: Vec<Arc<str>>,
    /// The folder's index among the context's watched UI folders, and how many of the UIs added
    /// to it since it loaded this holds. `None` for a folder read from a package, which isn't
    /// saved to as the game runs.
    #[cfg(feature = "dev")]
    watch: Option<(usize, usize)>,
}

impl Deref for UiFolder {
    type Target = [GameUi];

    fn deref(&self) -> &Self::Target {
        &self.uis
    }
}

impl<'a> IntoIterator for &'a UiFolder {
    type Item = &'a GameUi;
    type IntoIter = std::slice::Iter<'a, GameUi>;

    fn into_iter(self) -> Self::IntoIter {
        self.uis.iter()
    }
}

impl UiFolder {
    /// The UI named `name`, its file's path within the folder without the extension: `hud`,
    /// `menus/pause`.
    ///
    /// ```no_run
    /// # use gg_engine::{Context, UiFolder};
    /// # fn update(cx: &mut Context, uis: &mut UiFolder, gold: u32) {
    /// if let Some(hud) = uis.named("hud") {
    ///     hud.set(cx, "gold", gold);
    /// }
    /// # }
    /// ```
    ///
    /// One whose file is saved to the folder as the game runs is here from the next
    /// [`draw`](Self::draw) or [`event`](Self::event) on.
    pub fn named(&self, name: &str) -> Option<GameUi> {
        let mut keys = self.keys.iter();
        let at = keys.position(|key| without_extension(key) == name)?;
        Some(self.uis[at])
    }

    /// Draws the UIs this frame, in order, so the last is on top ([`GameUi::draw`]).
    ///
    /// The [front end](crate::FrontEnd)'s menus have the view to themselves, so it draws none while
    /// they show ([`Context::in_menus`]). In a development build, it first takes up the UIs added
    /// to the folder since.
    pub fn draw(&mut self, cx: &mut Context) {
        #[cfg(feature = "dev")]
        self.take_added(cx);
        if cx.in_menus() {
            return;
        }
        for &ui in &self.uis {
            ui.draw(cx);
        }
    }

    /// Gives `event` to the UIs, the top first, until one is the one it's for ([`GameUi::event`]):
    /// the one under the pointer, or the one with the focus.
    ///
    /// So a click or a press acts once, where UIs lie over each other. Those under that one only
    /// let go of what they hold. Returns the UI that acted, and what it did. In a development
    /// build, it first takes up the UIs added to the folder since.
    pub fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> Option<(GameUi, UiEvent)> {
        #[cfg(feature = "dev")]
        self.take_added(cx);
        let below = match event {
            Event::CursorMoved { .. } => Some(Event::CursorLeft),
            event => event.let_go(),
        };
        let (mut sent, mut acted) = (*event, None);
        for &ui in self.uis.iter().rev() {
            let done = ui.event(cx, &sent);
            acted = acted.or(done.map(|done| (ui, done)));
            if acted.is_some() || cx.ui.uis.kept() {
                match below {
                    Some(below) => sent = below,
                    None => break,
                }
            }
        }
        acted
    }

    /// Takes up the UIs the context added to the folder since, each in its place by its name.
    #[cfg(feature = "dev")]
    fn take_added(&mut self, cx: &Context) {
        let Some((folder, taken)) = &mut self.watch else {
            return;
        };
        let added = &cx.dev.ui_folders[*folder].uis;
        for (key, ui) in &added[*taken..] {
            let at = self.keys.partition_point(|kept| kept < key);
            self.keys.insert(at, Arc::clone(key));
            self.uis.insert(at, *ui);
        }
        *taken = added.len();
    }
}

impl Context {
    /// Adds each UI file in `folder` and the folders inside it, and returns their UIs in the order
    /// of their names.
    ///
    /// A UI file is a file whose extension is `ui`, in any case. Each is named by its path within
    /// `folder`, without the extension, `/` between parts: `ui/hud.ui` is `hud`, and
    /// `ui/menus/pause.ui` is `menus/pause`. Scripts set and read them by those names
    /// (docs/LUAU.md's A game's UI). Each is added like [`add_ui`](Self::add_ui) adds it. A folder
    /// not there holds none, and a development build adds the files saved to it later
    /// ([`UiFolder`]).
    ///
    /// The files that replace the engine's own are left out: `ui/gg.ui` and those in
    /// `ui/front_end`. A file that only others use is a UI of no nodes, which draws nothing.
    ///
    /// # Errors
    ///
    /// - `ui.unreadable` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_ui`](Self::add_ui), at the first UI that fails.
    pub fn add_uis(&mut self, folder: impl AsRef<Path>) -> Result<UiFolder> {
        let folder = self.resolve_path(folder);
        let folder = folder.as_path();
        let paths = self.files_in(folder, is_ui).map_err(|error| {
            let message = format!("can't read the UIs in {}: {error}", folder.display());
            Error::new(codes::UI_UNREADABLE, message)
        })?;
        let paths = own_uis(self.project.root.as_deref(), paths);
        let mut uis = UiFolder::default();
        for path in &paths {
            uis.uis
                .push(self.add_ui(&named_within(folder, path), path)?);
            uis.keys.push(assets::name_of(Some(folder), path));
        }
        #[cfg(feature = "dev")]
        if self.project.files.packaged().is_none() {
            let folders = &mut self.dev.ui_folders;
            let at = match folders
                .iter()
                .position(|watch| watch.added.folder == folder)
            {
                Some(at) => at,
                None => {
                    let added = Added::new(folder, &paths);
                    folders.push(UiWatch {
                        added,
                        uis: Vec::new(),
                        revision: 0,
                        told: Vec::new(),
                    });
                    folders.len() - 1
                }
            };
            uis.watch = Some((at, folders[at].uis.len()));
        }
        Ok(uis)
    }

    /// Adds each audio file and sound file in `folder` and the folders inside it as a sound, and
    /// returns them in the order of their names.
    ///
    /// An audio file is a file whose extension is `wav`, `ogg`, `flac` or `mp3`, and a sound file's
    /// is `sound`, in any case. Each is named by its path within `folder`, without the extension,
    /// `/` between parts: `sounds/coin.wav` is `coin`. Scripts' `gg.play_sound` plays it by that
    /// name. Each is added like [`add_sound`](Self::add_sound) adds it, and they decode at once, on
    /// the job system's threads. A folder not there holds none.
    ///
    /// A development build adds the files saved to the folder later, as a frame starts:
    ///
    /// - it looks at most every 200 ms;
    /// - a file that doesn't decode warns with its code, and is added once it's saved and decodes;
    /// - a file removed keeps its sound until the game restarts.
    ///
    /// It doesn't watch a folder read from a package.
    ///
    /// # Errors
    ///
    /// - `asset.bad_sound` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_sound`](Self::add_sound), at the first sound that fails.
    pub fn add_sounds(&mut self, folder: impl AsRef<Path>) -> Result<Vec<Sound>> {
        let folder = self.resolve_path(folder);
        let folder = folder.as_path();
        let paths = self.files_in(folder, is_sound).map_err(|error| {
            let message = format!("can't read the sounds in {}: {error}", folder.display());
            Error::new(codes::ASSET_BAD_SOUND, message)
        })?;
        let files = (paths.iter()).map(|path| (named_within(folder, path), path.clone()));
        let sounds = self.add_sound_files(files.collect())?;
        #[cfg(feature = "dev")]
        if self.project.files.packaged().is_none()
            && !(self.dev.sound_folders.iter()).any(|watch| watch.folder == folder)
        {
            self.dev.sound_folders.push(Added::new(folder, &paths));
        }
        Ok(sounds)
    }

    /// Adds each audio file in `folder` and the folders inside it as music, and returns it in the
    /// order of the names.
    ///
    /// Each file is named like [`add_sounds`](Self::add_sounds) names a sound: `music/boss.ogg` is
    /// `boss`. Scripts' `gg.play_music` plays it by that name. Each is added like
    /// [`add_music`](Self::add_music) adds it. A folder not there holds none. A development build
    /// doesn't add music saved to the folder later: the game's restart does.
    ///
    /// # Errors
    ///
    /// - `asset.bad_music` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_music`](Self::add_music), at the first piece that fails.
    pub fn add_music_folder(&mut self, folder: impl AsRef<Path>) -> Result<Vec<Music>> {
        let folder = self.resolve_path(folder);
        let folder = folder.as_path();
        let paths = self.files_in(folder, is_audio).map_err(|error| {
            let message = format!("can't read the music in {}: {error}", folder.display());
            Error::new(codes::ASSET_BAD_MUSIC, message)
        })?;
        let mut music = Vec::with_capacity(paths.len());
        for path in &paths {
            music.push(self.add_music(&named_within(folder, path), path)?);
        }
        Ok(music)
    }

    /// The directory the layers' assets are named from ([`App::root`](crate::App::root)), or the
    /// package's asset root for a run reading one. `None` without either.
    pub fn asset_root(&self) -> Option<&Path> {
        self.project.root.as_deref()
    }

    /// Adds each prefab file in `folder` and the folders inside it, and returns their prefabs in
    /// the order of their names.
    ///
    /// A prefab file is a file whose extension is `prefab`, in any case. Each is added like
    /// [`add_prefab`](Self::add_prefab) adds it, so scenes and scripts name it by its path from the
    /// asset root or its asset ID: a script's `gg.spawn({}, { prefab = "prefabs/bullet.prefab" })`
    /// spawns `prefabs/bullet.prefab`. A folder not there holds none.
    ///
    /// A development build adds the files saved to the folder later, as a frame starts, like
    /// [`add_sounds`](Self::add_sounds). A run that's recorded or in a lockstep session doesn't:
    /// a replay or the other peer wouldn't have them. It warns `asset.prefab_not_added` instead,
    /// and adds them when the run starts again.
    ///
    /// # Errors
    ///
    /// - `asset.bad_prefab` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_prefab`](Self::add_prefab), at the first prefab that fails.
    pub fn add_prefabs(&mut self, folder: impl AsRef<Path>) -> Result<Vec<Prefab>> {
        let folder = self.resolve_path(folder);
        let folder = folder.as_path();
        let paths = self.files_in(folder, is_prefab).map_err(|error| {
            let message = format!("can't read the prefabs in {}: {error}", folder.display());
            Error::new(codes::ASSET_BAD_PREFAB, message)
        })?;
        let mut prefabs = Vec::with_capacity(paths.len());
        for path in &paths {
            prefabs.push(self.add_prefab(&named_within(folder, path), path)?);
        }
        #[cfg(feature = "dev")]
        if self.project.files.packaged().is_none()
            && !(self.dev.prefab_folders.iter()).any(|watch| watch.folder == folder)
        {
            self.dev.prefab_folders.push(Added::new(folder, &paths));
        }
        Ok(prefabs)
    }

    /// Adds the files saved since the last look to the folders of UIs, sounds and prefabs the
    /// layers added, if 200 ms have passed since.
    ///
    /// A run does this as a frame starts, before its scripts load, so a script saved with a UI,
    /// sound or prefab it names finds it. `recorded` says whether a recording follows the run,
    /// which then adds no prefab ([`add_prefabs`](Self::add_prefabs)).
    #[cfg(feature = "dev")]
    pub(crate) fn look_folders(&mut self, recorded: bool) {
        let mut watches = std::mem::take(&mut self.dev.ui_folders);
        for watch in &mut watches {
            // What failed may be mended by a file it uses, or by the theme.
            if std::mem::replace(&mut watch.revision, self.ui.uis.revision()) != watch.revision {
                watch.added.retry();
            }
            let found = watch.added.added(is_ui);
            for path in own_uis(self.project.root.as_deref(), found) {
                let then = stamp(&path);
                let name = named_within(&watch.added.folder, &path);
                // By its path, as `ui.reloaded` names it, so `gg wait` lists both as one file's.
                let file = assets::name_of(self.project.root.as_deref(), &path);
                match self.add_ui(&name, &path) {
                    Ok(ui) => {
                        let key = assets::name_of(Some(&watch.added.folder), &path);
                        watch.uis.push((key, ui));
                        info!(
                            code = gg_api::events::UI_ADDED,
                            ui = &*file,
                            name,
                            "Added a UI saved to its folder"
                        );
                    }
                    Err(error) => {
                        let why = (path.clone(), format!("{error:#}"));
                        if !watch.told.contains(&why) {
                            gg_core::log_warn!(
                                error,
                                ui = &*file,
                                name,
                                "{error:#}; the UI is added once it's saved and reads"
                            );
                            watch.told.retain(|(told, _)| *told != path);
                            watch.told.push(why);
                        }
                        watch.added.failed(path, then);
                    }
                }
            }
        }
        self.dev.ui_folders = watches;
        let mut watches = std::mem::take(&mut self.dev.sound_folders);
        for watch in &mut watches {
            for path in watch.added(is_sound) {
                let then = stamp(&path);
                let name = named_within(&watch.folder, &path);
                let file = assets::name_of(self.project.root.as_deref(), &path);
                match self.add_sound(&name, &path) {
                    Ok(_) => info!(
                        code = gg_api::events::SOUND_ADDED,
                        sound = &*file,
                        name,
                        "Added a sound saved to its folder"
                    ),
                    Err(error) => {
                        gg_core::log_warn!(
                            error,
                            sound = &*file,
                            name,
                            "{error:#}; the sound is added once it's saved and decodes"
                        );
                        watch.failed(path, then);
                    }
                }
            }
        }
        self.dev.sound_folders = watches;
        let fixed = recorded || self.session.player.is_some() || self.session.follows;
        let mut watches = std::mem::take(&mut self.dev.prefab_folders);
        for watch in &mut watches {
            for path in watch.added(is_prefab) {
                let then = stamp(&path);
                let name = named_within(&watch.folder, &path);
                let file = assets::name_of(self.project.root.as_deref(), &path);
                if fixed {
                    warn!(
                        code = codes::ASSET_PREFAB_NOT_ADDED.as_str(),
                        prefab = &*file,
                        "Prefab `{file}` was saved to its folder, which adds it when the run starts \
                         again, as the run is recorded or in a lockstep session"
                    );
                    continue;
                }
                match self.add_prefab(&name, &path) {
                    Ok(_) => {
                        info!(
                            code = codes::PREFAB_ADDED.as_str(),
                            prefab = &*file,
                            name,
                            "Added a prefab saved to its folder"
                        );
                        self.dev.prefabs_came = true;
                    }
                    Err(error) => {
                        gg_core::log_warn!(
                            error,
                            prefab = &*file,
                            name,
                            "{error:#}; the prefab is added once it's saved and reads"
                        );
                        watch.failed(path, then);
                    }
                }
            }
        }
        self.dev.prefab_folders = watches;
    }

    /// When the looks began that found each file saved before to the layers' folders, or changed
    /// since it failed to load: the oldest of the folders' last looks and that at the files that
    /// text named.
    ///
    /// `None` before a look, and where nothing is watched.
    #[cfg(feature = "dev")]
    pub(crate) fn folders_looked(&self) -> Option<SystemTime> {
        let uis = self.dev.ui_folders.iter().map(|watch| &watch.added);
        let others = self
            .dev
            .sound_folders
            .iter()
            .chain(&self.dev.prefab_folders);
        let folders = uis.chain(others).filter_map(|watch| watch.looks.last());
        folders.chain(self.dev.unread.looked_at()).min()
    }

    /// The files in `folder` and the folders inside it that `keep` takes, in the order of their
    /// paths' bytes within `folder`, `/` between parts, on every OS.
    ///
    /// A run reading its game's package lists the package's files there. A folder not there holds
    /// none.
    pub(crate) fn files_in(
        &self,
        folder: &Path,
        keep: impl Fn(&Path) -> bool,
    ) -> std::io::Result<Vec<PathBuf>> {
        let mut files = match self.project.files.packaged() {
            Some(_) => {
                let paths = self.project.files.paths().into_iter();
                paths
                    .filter(|path| path.starts_with(folder) && keep(path))
                    .collect()
            }
            None => assets::files_in(folder, keep)?,
        };
        files.sort_by_cached_key(|path| assets::name_of(Some(folder), path));
        Ok(files)
    }
}

/// The name of the file at `path` within `folder`, without its extension, `/` between parts.
fn named_within(folder: &Path, path: &Path) -> String {
    without_extension(&assets::name_of(Some(folder), path)).to_owned()
}

/// A file's path without its extension.
fn without_extension(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() && !stem.ends_with('/') => stem,
        _ => path,
    }
}

/// A development build's watch of a folder of UI files.
#[cfg(feature = "dev")]
#[derive(Debug)]
pub(super) struct UiWatch {
    added: Added,
    /// The UIs added to the folder after it loaded, each with its file's path within the folder.
    /// Each [`UiFolder`] of the folder takes them up.
    uis: Vec<(Arc<str>, GameUi)>,
    /// The UIs' revision as it last looked ([`Uis::revision`](crate::game_ui::Uis::revision)).
    revision: u64,
    /// What was last warned of each file that failed, so the same isn't told again.
    told: Vec<(PathBuf, String)>,
}

/// When a watch last looked at its files. It looks at most every [`LOOK`].
#[cfg(feature = "dev")]
#[derive(Debug, Default)]
struct Looks(Option<(Instant, SystemTime)>);

#[cfg(feature = "dev")]
impl Looks {
    /// Whether a look is due. It then begins now.
    fn due(&mut self) -> bool {
        let now = Instant::now();
        let due = self.0.is_none_or(|(looked, _)| now - looked >= LOOK);
        if due {
            self.0 = Some((now, SystemTime::now()));
        }
        due
    }

    /// When the last look began.
    fn last(&self) -> Option<SystemTime> {
        self.0.map(|(_, at)| at)
    }
}

/// A development build's watch of a folder for files added to it.
#[cfg(feature = "dev")]
#[derive(Debug)]
pub(super) struct Added {
    folder: PathBuf,
    /// The files tried, each loaded or failing.
    tried: std::collections::HashSet<PathBuf>,
    /// The files that failed to load, with their modified time and length as each load began. Each
    /// is tried again once those change, so a file read while it was being written loads once it's
    /// done.
    failed: Vec<(PathBuf, Stamp)>,
    looks: Looks,
}

#[cfg(feature = "dev")]
impl Added {
    /// Watches `folder`, whose files `loaded` are loaded.
    fn new(folder: &Path, loaded: &[PathBuf]) -> Self {
        Self {
            folder: folder.to_owned(),
            tried: loaded.iter().cloned().collect(),
            failed: Vec::new(),
            looks: Looks::default(),
        }
    }

    /// The files `keep` takes that are new to the folder, or failed and changed since, in the
    /// order of their paths, if 200 ms have passed since the last look.
    ///
    /// Each counts as loaded unless [`failed`](Self::failed) says otherwise. A folder that can't
    /// be read gives none, and a later look reads it again.
    fn added(&mut self, keep: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
        if !self.looks.due() {
            return Vec::new();
        }
        let Ok(listed) = assets::files_in(&self.folder, keep) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for path in listed {
            if !self.tried.contains(&path) {
                found.push(path);
            } else if let Some(at) = self.failed.iter().position(|(failed, _)| *failed == path)
                && self.failed[at].1 != stamp(&path)
            {
                self.failed.swap_remove(at);
                found.push(path);
            }
        }
        found.sort_by_cached_key(|path| assets::name_of(Some(&self.folder), path));
        self.tried.extend(found.iter().cloned());
        found
    }

    /// Has the next look try what failed again, though it didn't change.
    fn retry(&mut self) {
        for (path, _) in self.failed.drain(..) {
            self.tried.remove(&path);
        }
    }

    /// Counts the file at `path` as failed, to be tried again once its stamp isn't `then`, from
    /// before its load read it.
    fn failed(&mut self, path: PathBuf, then: Stamp) {
        self.failed.push((path, then));
    }
}

/// The files of the assets that text named and that didn't load, in a development build.
///
/// Each has the name the text gives, and its modified time and length as its load began. The
/// refused scenes and prefabs that name it are offered again once those change, or the file comes.
/// An ID that no asset has yet leads to no file: the asset scan finds one.
#[cfg(feature = "dev")]
#[derive(Debug, Default)]
pub(super) struct Unread {
    files: Vec<(String, PathBuf, Stamp)>,
    looks: Looks,
}

#[cfg(feature = "dev")]
impl Unread {
    /// Watches the file at `path`, named `name`, which didn't load. Its stamp was `then` before the
    /// load read it.
    pub(super) fn failed(&mut self, name: &str, path: PathBuf, then: Stamp) {
        self.files.retain(|(failed, ..)| failed != name);
        self.files.push((name.to_owned(), path, then));
    }

    /// When the last look at the files began, or the epoch before one. `None` if none is watched.
    fn looked_at(&self) -> Option<SystemTime> {
        let last = || self.looks.last().unwrap_or(SystemTime::UNIX_EPOCH);
        (!self.files.is_empty()).then(last)
    }

    /// Whether the file named `name` didn't load, and no look has found it changed since.
    pub(super) fn holds(&self, name: &str) -> bool {
        self.files.iter().any(|(failed, ..)| failed == name)
    }

    /// The names of the files that changed since they failed, if 200 ms have passed since the last
    /// look. They're watched no longer.
    pub(super) fn changed(&mut self) -> Vec<String> {
        if self.files.is_empty() || !self.looks.due() {
            return Vec::new();
        }
        let changed = |(_, path, then): &mut (String, PathBuf, Stamp)| {
            let now = stamp(path);
            now.is_some() && now != *then
        };
        let changed = self.files.extract_if(.., changed);
        changed.map(|(name, ..)| name).collect()
    }
}

/// A file's modified time and length, or `None` while it can't be read.
#[cfg(feature = "dev")]
pub(super) type Stamp = Option<(SystemTime, u64)>;

#[cfg(feature = "dev")]
pub(super) fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[cfg(all(test, feature = "dev"))]
mod tests {
    use std::fs;

    use super::*;
    use crate::audio::{Place, WorldAudioInternal};

    const UI: &str = r#"text score "0""#;

    /// Looks at the folders now, however soon after the last look, in a run that isn't recorded.
    fn look(cx: &mut Context) {
        look_as(cx, false);
    }

    /// [`look`] in a run that's `recorded` or not.
    fn look_as(cx: &mut Context, recorded: bool) {
        let ui_folders = cx.dev.ui_folders.iter_mut().map(|watch| &mut watch.added);
        let others = cx.dev.sound_folders.iter_mut();
        for watch in ui_folders.chain(others.chain(&mut cx.dev.prefab_folders)) {
            watch.looks = Looks::default();
        }
        cx.look_folders(recorded);
    }

    /// A prefab saved to a prefabs folder is added as a frame starts, by its path from the asset
    /// root. A recorded run warns `asset.prefab_not_added` instead.
    #[test]
    fn a_prefab_saved_to_its_folder_is_added() {
        const SHOT: &str = "(entities: {\"0000000000000c01\": (Name: (\"Shot\"))})\n";
        let scratch = crate::dirs::tests::Scratch::new("prefab-folder-added");
        fs::create_dir_all(scratch.0.join("prefabs")).expect("a directory");
        let mut cx = Context::seeded(1).root(&scratch.0);
        assert!(cx.add_prefabs("prefabs").expect("added").is_empty());
        cx.add_prefabs(scratch.0.join("prefabs"))
            .expect("added again");
        assert_eq!(cx.dev.prefab_folders.len(), 1, "a folder is watched once");

        fs::write(scratch.0.join("prefabs/shot.prefab"), SHOT).expect("written");
        look(&mut cx);
        assert!(cx.world().assets().prefab("prefabs/shot.prefab").is_some());

        let logged = crate::testing::logged();
        fs::write(scratch.0.join("prefabs/foe.prefab"), SHOT).expect("written");
        look_as(&mut cx, true);
        assert!(cx.world().assets().prefab("prefabs/foe.prefab").is_none());
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(
            codes.iter().any(|code| code == "asset.prefab_not_added"),
            "{codes:?}"
        );
    }

    /// A file finished while its load fails is tried again: one saved to a folder, and one that
    /// text names.
    #[test]
    fn a_file_finished_as_its_load_fails_is_tried_again() {
        let scratch = crate::dirs::tests::Scratch::new("finished-as-it-fails");
        fs::create_dir_all(&scratch.0).expect("a directory");
        let file = scratch.0.join("a.prefab");
        fs::write(&file, "(ent").expect("written");
        let mut folder = Added::new(&scratch.0, &[]);
        let mut named = Unread::default();
        for path in folder.added(is_prefab) {
            let then = stamp(&path);
            fs::write(&path, "(entities: {})").expect("written");
            named.failed("a.prefab", path.clone(), then);
            folder.failed(path, then);
        }
        folder.looks = Looks::default();
        assert_eq!(folder.added(is_prefab), [file]);
        assert_eq!(named.changed(), ["a.prefab"]);
    }

    fn keys(uis: &UiFolder) -> Vec<&str> {
        uis.keys.iter().map(|key| &**key).collect()
    }

    /// A UI file saved to the folder is added as a frame starts, so scripts set it before a draw.
    /// A folder's UIs take it up in its place by its name. One that doesn't read warns and is
    /// added once it's saved and reads. Other files are left out.
    #[test]
    fn a_ui_saved_to_its_folder_is_added_by_its_name() {
        let scratch = crate::dirs::tests::Scratch::new("ui-folder-added");
        let folder = scratch.0.join("ui");
        fs::create_dir_all(folder.join("menus")).expect("a directory");
        fs::write(folder.join("hud.ui"), UI).expect("written");
        let mut cx = Context::seeded(1).root(&scratch.0);
        let mut uis = cx.add_uis(&folder).expect("added");
        assert_eq!(uis.len(), 1);
        look(&mut cx);
        uis.take_added(&cx);
        assert_eq!(uis.len(), 1, "no file was added");

        fs::write(folder.join("menus/pause.ui"), UI).expect("written");
        fs::write(folder.join("a.ui"), "use \"more/b.ui\"\nB").expect("written");
        fs::write(folder.join("notes.txt"), "not a UI").expect("written");
        look(&mut cx);
        assert_eq!(
            cx.ui.uis.names(),
            ["hud", "menus/pause"],
            "scripts set it before a draw"
        );
        assert_eq!(uis.len(), 1);
        assert_eq!(uis.named("menus/pause"), None, "not till it draws");
        uis.take_added(&cx);
        assert_eq!(keys(&uis), ["hud.ui", "menus/pause.ui"]);
        assert_eq!(uis.named("hud"), Some(uis[0]));
        assert_eq!(uis.named("menus/pause"), Some(uis[1]));
        assert_eq!(uis.named("pause"), None);

        look(&mut cx);
        uis.take_added(&cx);
        assert_eq!(
            uis.len(),
            2,
            "a file that failed is tried again only once it changes"
        );

        // A save of what it uses mends it, as one of its own would.
        fs::create_dir_all(scratch.0.join("more")).expect("a directory");
        fs::write(folder.join("a.ui"), "B\nuse \"more/b.ui\"").expect("written");
        look(&mut cx);
        assert_eq!(cx.ui.uis.names(), ["hud", "menus/pause"], "not there yet");
        fs::write(scratch.0.join("more/b.ui"), "component B() { text \"B\" }").expect("written");
        cx.add_ui("more", "more/b.ui").expect("the UIs know it now");
        look(&mut cx);
        assert_eq!(cx.ui.uis.names(), ["hud", "menus/pause", "more", "a"]);
        uis.take_added(&cx);
        assert_eq!(
            keys(&uis),
            ["a.ui", "hud.ui", "menus/pause.ui"],
            "by their names"
        );

        let mut again = cx.add_uis(&folder).expect("added again");
        assert_eq!(cx.dev.ui_folders.len(), 1, "a folder is watched once");
        again.take_added(&cx);
        assert_eq!(keys(&again), keys(&uis));
    }

    /// A sound saved to a sounds folder is added as a frame starts, and plays by its name. One that
    /// doesn't decode is added once it's saved and decodes.
    #[test]
    fn a_sound_saved_to_its_folder_plays_by_its_name() {
        let scratch = crate::dirs::tests::Scratch::new("sound-folder-added");
        let folder = scratch.0.join("sounds");
        fs::create_dir_all(&folder).expect("a directory");
        let wav = crate::audio::tests::wav(&[0; 480]);
        fs::write(folder.join("coin.wav"), &wav).expect("written");
        let mut cx = Context::seeded(1).root(&scratch.0);
        let first = cx.add_sounds(&folder).expect("added");
        cx.add_sounds(&folder).expect("added again");
        assert_eq!(cx.dev.sound_folders.len(), 1, "a folder is watched once");

        fs::write(folder.join("jump.wav"), &wav).expect("written");
        fs::write(folder.join("hit.wav"), "not a sound").expect("written");
        look(&mut cx);
        fs::write(folder.join("hit.wav"), &wav).expect("written");
        look(&mut cx);

        let world = cx.world_mut();
        for name in ["hit", "jump", "coin"] {
            world.play_named(name.into(), Place::Nowhere, crate::SoundOptions::default());
        }
        let mut played = Vec::new();
        cx.play_queued_again(&mut played);
        assert_eq!(played.len(), 3, "every name plays");
        assert_eq!(played[2], first[0]);
    }

    /// The audio and sound extensions match `gg_api::asset`'s lists.
    #[test]
    fn audio_and_sound_extensions_match_gg_api() {
        assert_eq!(AUDIO.as_slice(), gg_api::asset::AUDIO_EXTENSIONS);
        for ext in gg_api::asset::SOUND_EXTENSIONS {
            let path = PathBuf::from(format!("clip.{ext}"));
            assert!(is_sound(&path), "{ext}");
        }
    }
}
