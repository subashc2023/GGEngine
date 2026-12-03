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
use crate::assets;
use crate::audio::{self, Music, Sound};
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
/// input, the top first. It derefs to the [`GameUi`]s, for a layer that drives one itself.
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
    /// Draws the UIs this frame, in order, so the last is on top ([`GameUi::draw`]).
    ///
    /// In a development build, it first takes up the UIs added to the folder since.
    pub fn draw(&mut self, cx: &mut Context) {
        #[cfg(feature = "dev")]
        self.take_added(cx);
        for &ui in &self.uis {
            ui.draw(cx);
        }
    }

    /// Gives `event` to the UIs, the top first, until one acts on it ([`GameUi::event`]).
    ///
    /// Returns the UI that acted, and what it did. In a development build, it first takes up the
    /// UIs added to the folder since.
    pub fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> Option<(GameUi, UiEvent)> {
        #[cfg(feature = "dev")]
        self.take_added(cx);
        let mut uis = self.uis.iter().rev();
        uis.find_map(|&ui| ui.event(cx, event).map(|done| (ui, done)))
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
    /// # Errors
    ///
    /// - `engine.bad_ui` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_ui`](Self::add_ui), at the first UI that fails.
    pub fn add_uis(&mut self, folder: impl AsRef<Path>) -> Result<UiFolder> {
        let folder = self.resolve_path(folder);
        let folder = folder.as_path();
        let paths = self.files_in(folder, is_ui).map_err(|error| {
            let message = format!("can't read the UIs in {}: {error}", folder.display());
            Error::new("engine.bad_ui", message)
        })?;
        let mut uis = UiFolder::default();
        for path in &paths {
            uis.uis
                .push(self.add_ui(&named_within(folder, path), path)?);
            uis.keys.push(assets::name_of(Some(folder), path));
        }
        #[cfg(feature = "dev")]
        if self.files.packaged().is_none() {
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
    /// is `sound`, in any case. Each
    /// is named by its path within `folder`, without the extension, `/` between parts:
    /// `sounds/coin.wav` is `coin`. Scripts' `gg.play_sound` plays it by that name. Each is added
    /// like [`add_sound`](Self::add_sound) adds it. A folder not there holds none.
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
    /// - `engine.bad_sound` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_sound`](Self::add_sound), at the first sound that fails.
    pub fn add_sounds(&mut self, folder: impl AsRef<Path>) -> Result<Vec<Sound>> {
        let folder = self.resolve_path(folder);
        let folder = folder.as_path();
        let paths = self.files_in(folder, is_sound).map_err(|error| {
            let message = format!("can't read the sounds in {}: {error}", folder.display());
            Error::new("engine.bad_sound", message)
        })?;
        let mut sounds = Vec::with_capacity(paths.len());
        for path in &paths {
            sounds.push(self.add_sound(&named_within(folder, path), path)?);
        }
        #[cfg(feature = "dev")]
        if self.files.packaged().is_none()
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
    /// - `engine.bad_music` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_music`](Self::add_music), at the first piece that fails.
    pub fn add_music_folder(&mut self, folder: impl AsRef<Path>) -> Result<Vec<Music>> {
        let folder = self.resolve_path(folder);
        let folder = folder.as_path();
        let paths = self.files_in(folder, is_audio).map_err(|error| {
            let message = format!("can't read the music in {}: {error}", folder.display());
            Error::new("engine.bad_music", message)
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
        self.root.as_deref()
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
    /// - `engine.bad_prefab` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_prefab`](Self::add_prefab), at the first prefab that fails.
    pub fn add_prefabs(&mut self, folder: impl AsRef<Path>) -> Result<Vec<Prefab>> {
        let folder = self.resolve_path(folder);
        let folder = folder.as_path();
        let paths = self.files_in(folder, is_prefab).map_err(|error| {
            let message = format!("can't read the prefabs in {}: {error}", folder.display());
            Error::new("engine.bad_prefab", message)
        })?;
        let mut prefabs = Vec::with_capacity(paths.len());
        for path in &paths {
            prefabs.push(self.add_prefab(&named_within(folder, path), path)?);
        }
        #[cfg(feature = "dev")]
        if self.files.packaged().is_none()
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
            for path in watch.added.added(is_ui) {
                let name = named_within(&watch.added.folder, &path);
                // By its path, as `ui.reloaded` names it, so `gg wait` lists both as one file's.
                let file = assets::name_of(self.root.as_deref(), &path);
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
                        warn!(
                            code = error.code(),
                            ui = &*file,
                            name,
                            "{error:#}; the UI is added once it's saved and reads"
                        );
                        watch.added.failed(path);
                    }
                }
            }
        }
        self.dev.ui_folders = watches;
        let mut watches = std::mem::take(&mut self.dev.sound_folders);
        for watch in &mut watches {
            for path in watch.added(is_sound) {
                let name = named_within(&watch.folder, &path);
                let file = assets::name_of(self.root.as_deref(), &path);
                match self.add_sound(&name, &path) {
                    Ok(_) => info!(
                        code = gg_api::events::SOUND_ADDED,
                        sound = &*file,
                        name,
                        "Added a sound saved to its folder"
                    ),
                    Err(error) => {
                        warn!(
                            code = error.code(),
                            sound = &*file,
                            name,
                            "{error:#}; the sound is added once it's saved and decodes"
                        );
                        watch.failed(path);
                    }
                }
            }
        }
        self.dev.sound_folders = watches;
        let fixed = recorded || self.player.is_some() || self.follows;
        let mut watches = std::mem::take(&mut self.dev.prefab_folders);
        for watch in &mut watches {
            for path in watch.added(is_prefab) {
                let name = named_within(&watch.folder, &path);
                let file = assets::name_of(self.root.as_deref(), &path);
                if fixed {
                    warn!(
                        code = "asset.prefab_not_added",
                        prefab = &*file,
                        "Prefab `{file}` was saved to its folder, which adds it when the run starts \
                         again, as the run is recorded or in a lockstep session"
                    );
                    continue;
                }
                match self.add_prefab(&name, &path) {
                    Ok(_) => info!(
                        code = "prefab.added",
                        prefab = &*file,
                        name,
                        "Added a prefab saved to its folder"
                    ),
                    Err(error) => {
                        warn!(
                            code = error.code(),
                            prefab = &*file,
                            name,
                            "{error:#}; the prefab is added once it's saved and reads"
                        );
                        watch.failed(path);
                    }
                }
            }
        }
        self.dev.prefab_folders = watches;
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
        let mut files = match self.files.packaged() {
            Some(_) => {
                let paths = self.files.paths().into_iter();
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
    let name = assets::name_of(Some(folder), path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() && !stem.ends_with('/') => stem.to_owned(),
        _ => name.to_string(),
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
}

/// A development build's watch of a folder for files added to it.
#[cfg(feature = "dev")]
#[derive(Debug)]
pub(super) struct Added {
    folder: PathBuf,
    /// The files tried, each loaded or failing.
    tried: std::collections::HashSet<PathBuf>,
    /// The files that failed to load, with their modified time and length then. Each is tried
    /// again once those change, so a file read while it was being written loads once it's done.
    failed: Vec<(PathBuf, Option<(SystemTime, u64)>)>,
    looked: Option<Instant>,
}

#[cfg(feature = "dev")]
impl Added {
    /// Watches `folder`, whose files `loaded` are loaded.
    fn new(folder: &Path, loaded: &[PathBuf]) -> Self {
        Self {
            folder: folder.to_owned(),
            tried: loaded.iter().cloned().collect(),
            failed: Vec::new(),
            looked: None,
        }
    }

    /// The files `keep` takes that are new to the folder, or failed and changed since, in the
    /// order of their paths, if 200 ms have passed since the last look.
    ///
    /// Each counts as loaded unless [`failed`](Self::failed) says otherwise. A folder that can't
    /// be read gives none, and a later look reads it again.
    fn added(&mut self, keep: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
        let now = Instant::now();
        if self.looked.is_some_and(|looked| now - looked < LOOK) {
            return Vec::new();
        }
        self.looked = Some(now);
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

    /// Counts the file at `path` as failed, to be tried again once it changes.
    fn failed(&mut self, path: PathBuf) {
        let then = stamp(&path);
        self.failed.push((path, then));
    }
}

#[cfg(feature = "dev")]
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[cfg(all(test, feature = "dev"))]
mod tests {
    use std::fs;

    use super::*;
    use crate::audio::Place;

    const UI: &str = r#"(nodes: [Text(name: "score", text: "0")])"#;

    /// Looks at the folders now, however soon after the last look, in a run that isn't recorded.
    fn look(cx: &mut Context) {
        look_as(cx, false);
    }

    /// [`look`] in a run that's `recorded` or not.
    fn look_as(cx: &mut Context, recorded: bool) {
        let ui_folders = cx.dev.ui_folders.iter_mut().map(|watch| &mut watch.added);
        let others = cx.dev.sound_folders.iter_mut();
        for watch in ui_folders.chain(others.chain(&mut cx.dev.prefab_folders)) {
            watch.looked = None;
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
        fs::write(folder.join("a.ui"), "(nodes: [").expect("written");
        fs::write(folder.join("notes.txt"), "not a UI").expect("written");
        look(&mut cx);
        assert_eq!(
            cx.uis.names(),
            ["hud", "menus/pause"],
            "scripts set it before a draw"
        );
        assert_eq!(uis.len(), 1);
        uis.take_added(&cx);
        assert_eq!(keys(&uis), ["hud.ui", "menus/pause.ui"]);

        look(&mut cx);
        uis.take_added(&cx);
        assert_eq!(
            uis.len(),
            2,
            "a file that failed is tried again only once it changes"
        );

        fs::write(folder.join("a.ui"), UI).expect("written");
        look(&mut cx);
        assert_eq!(cx.uis.names(), ["hud", "menus/pause", "a"]);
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
}
