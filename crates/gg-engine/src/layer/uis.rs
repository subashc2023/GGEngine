//! The layers' UIs: their files, the run's theme, and the fonts, images and sounds they name.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
#[cfg(feature = "dev")]
use std::time::SystemTime;

use gg_core::math::Vec2;
use gg_core::{Error, Result};
use gg_diag::About;
use gg_ui::{AssetKind, FileId};
use tracing::info;

use super::Context;
use crate::assets::{self, Asset};
use crate::audio::own::{self, Own};
use crate::audio::{self, Sound};
use crate::codes;
use crate::game_ui::{self, GameUi};
use crate::{SoundOptions, perf};

impl Context {
    /// Adds a UI of the `.ui` file at `path`, whose language is [gg-ui's](gg_ui).
    ///
    /// `path` is from the asset root ([`resolve_path`](Self::resolve_path)), or an asset ID, as
    /// text names a UI: the file under the asset root with that ID loads. The file is read once, by
    /// any form of its path, however many UIs are added from it. Each has its own data, focus and
    /// state. `name` names the UI to scripts, in the log and in the tool API's `ui`.
    ///
    /// The files it uses load with it, and so do the fonts and images they name. One of those that
    /// doesn't load warns `asset.no_font` or `asset.no_texture`, and the UI draws without it. A
    /// sound loads as it's first heard. The load logs `asset.ui_loaded` with its duration.
    ///
    /// The run's theme is the one set now, so [set it](Self::set_ui_theme) before adding UIs that
    /// read tokens of its own.
    ///
    /// In a development run that serves the tool API, the file is read again as it's saved, and so
    /// are those it uses. Every UI that uses it follows at its next draw, with its data, its focus
    /// and what moves kept by name, and the reload logs `UI reloaded`. A change that doesn't read
    /// warns with its place, and the UIs stay as they were until a save mends it.
    ///
    /// # Errors
    ///
    /// - `ui.unreadable` if the file can't be read, isn't a regular file or isn't UTF-8.
    /// - The code of the first fault in it or in a file it uses, such as `ui.syntax` or
    ///   `ui.no_token`, with the line and column of each. gg-ui's root lists them. A file in the
    ///   old form gives `ui.old_format`.
    /// - The error of finding an ID's file, such as `asset.unknown_id`, if that fails.
    pub fn add_ui(&mut self, name: &str, path: impl AsRef<Path>) -> Result<GameUi> {
        // `ping` says the game is loading, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = path.as_ref();
        let path = match path.to_str().filter(|given| assets::is_id(given)) {
            Some(id) => {
                // A run that follows another loads a UI of its own by its ID, as the run's own
                // database has it. The UI names no asset of the world's.
                let at = self.asset_path(id, "UI", true)?;
                self.named_file(id, &at)?
            }
            None => self.resolve_path(path),
        };
        let file = self.project.files.file_of(&path);
        let named = assets::name_of(self.project.root.as_deref(), &path);
        let asset = self.texture_name(&named, &path, file.as_deref(), None);
        let found = match self.ui.uis.file_of(&asset, file.as_deref()) {
            Some(found) => found,
            None => {
                let started = Instant::now();
                let text = game_ui::read(&path, &self.project.files)?;
                let loaded = self.load_ui(name, &named, &text, started);
                let added = loaded.map(|id| {
                    let index = self.ui.uis.add_file(asset, named, id, file);
                    self.ui.uis.names.record_file(index, id);
                    index
                });
                #[cfg(feature = "dev")]
                self.watch_uis(started);
                added?
            }
        };
        let ui = self.ui.uis.add(found, name);
        self.ui.uis.names.record_ui(ui, found);
        Ok(ui)
    }

    /// Adds a UI of `text`, a `.ui` file built into the executable, as with `include_str!`.
    ///
    /// The file goes by `path`, as if it were there under the asset root: another file's `use` and
    /// the log name it so. A game's file that is there replaces it, in its package too. So an
    /// engine or a library ships its own screens, and a game makes them its own.
    ///
    /// The rest is as for [`add_ui`](Self::add_ui). A game's file that's refused warns, and the UI
    /// draws from `text` until a save mends it. A development build watches for the game's file
    /// even before it's there.
    ///
    /// # Errors
    ///
    /// As `add_ui` does, if `text` is refused.
    pub fn add_ui_embedded(
        &mut self,
        name: &str,
        path: &str,
        text: &'static str,
    ) -> Result<GameUi> {
        self.start_uis();
        let started = Instant::now();
        let (files, root) = (&self.project.files, self.project.root.as_deref());
        let theirs = self.ui.uis.embed(path, text, files, root);
        let found = match self.ui.uis.file_at(path) {
            Some(found) => found,
            None => {
                let mut loaded = self.load_ui(name, path, &theirs, started);
                if let Err(error) = &loaded
                    && theirs != text
                {
                    gg_core::log_warn!(error, ui = path, "{error:#}; the one built in is drawn");
                    loaded = self.load_ui(name, path, text, started);
                    self.ui.uis.refuse_file(path, &theirs);
                }
                let path: Arc<str> = path.into();
                let added = loaded.map(|id| {
                    let index = self.ui.uis.add_file(path.clone(), path, id, None);
                    self.ui.uis.names.record_file(index, id);
                    index
                });
                #[cfg(feature = "dev")]
                self.watch_uis(started);
                added?
            }
        };
        let ui = self.ui.uis.add(found, name);
        self.ui.uis.names.record_ui(ui, found);
        Ok(ui)
    }

    /// Restyles every UI by the `.theme` file at `path`, from the asset root, over the engine's
    /// own theme.
    ///
    /// The run has one theme. It starts with the one that the project's manifest names
    /// ([`App::project`](crate::App::project)), before any layer loads a UI. This is for changing
    /// it as the game runs, such as by the season or the player's choice. Each UI takes it at its
    /// next draw and keeps its state, the front end's menus too. A development run reads it again
    /// as it's saved, like a UI's file.
    ///
    /// # Errors
    ///
    /// The theme before stays, and it fails with:
    ///
    /// - `ui.unreadable` if the file can't be read, isn't a regular file or isn't UTF-8.
    /// - The code of the first fault in it, or in a UI that can't be drawn with it, with the line
    ///   and column of each.
    pub fn set_ui_theme(&mut self, path: impl AsRef<Path>) -> Result<()> {
        self.start_uis();
        self.take_theme(path.as_ref(), false)
    }

    /// The path of the run's theme, from the asset root: the project's, or what
    /// [`set_ui_theme`](Self::set_ui_theme) set. `None` for the engine's own.
    ///
    /// ```no_run
    /// # fn toggle(cx: &mut gg_engine::Context) -> gg_engine::Result<()> {
    /// match cx.ui_theme() {
    ///     Some("ui/night.theme") => cx.clear_ui_theme(),
    ///     _ => cx.set_ui_theme("ui/night.theme")?,
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// A theme that was refused isn't the run's. The one before it is.
    pub fn ui_theme(&mut self) -> Option<&str> {
        self.start_uis();
        self.ui.uis.theme()
    }

    /// Goes back from the theme that [`set_ui_theme`](Self::set_ui_theme) set to the project's, or
    /// to the engine's own if the project's manifest names none.
    ///
    /// It warns, and the theme stays, if that one can't be read or a UI reads a token that it
    /// lacks.
    pub fn clear_ui_theme(&mut self) {
        self.start_uis();
        let cleared = match self.project.theme.clone() {
            Some(theme) => self.take_theme(Path::new(&theme), false),
            None => (self.ui.uis.set_theme(None))
                .map_err(|found| game_ui::refused("the engine's own theme", &found)),
        };
        if let Err(error) = cleared {
            gg_core::log_warn!(error, "{error:#}; the theme stays");
        }
    }

    /// Reads the theme at `path` and takes it, like [`set_ui_theme`](Self::set_ui_theme).
    ///
    /// With `retry`, one that's refused is tried again after the next save.
    fn take_theme(&mut self, path: &Path, retry: bool) -> Result<()> {
        let path = self.resolve_path(path);
        let named = assets::name_of(self.project.root.as_deref(), &path);
        let (text, set) = match game_ui::read(&path, &self.project.files) {
            Ok(text) => {
                let set = self.ui.uis.set_theme(Some((&named, &text)));
                let what = || format!("the theme at {named}");
                (
                    text,
                    set.map_err(|found| (game_ui::refused(&what(), &found), found)),
                )
            }
            Err(error) => (String::new(), Err((error, Vec::new()))),
        };
        let set = set.map_err(|(error, found)| {
            if retry {
                self.ui.uis.refuse_theme(&named, &text, found);
            }
            error
        });
        if set.is_ok() {
            self.check_theme_sounds();
        }
        #[cfg(feature = "dev")]
        self.watch_uis(Instant::now());
        set
    }

    /// Validates every sound asset referenced by the active theme and loaded UI files without
    /// opening audio output, warning once for each missing sound.
    fn check_theme_sounds(&mut self) {
        for sound in self.ui.uis.theme_sounds() {
            let checked = self.check_ui_sound(&sound);
            self.tell_unloaded(AssetKind::Sound, &sound, checked);
        }
    }

    /// Reads the engine's own UI files, the first time, and the theme the run starts with, the
    /// project's.
    ///
    /// Every way to a UI or a theme comes by here first. So the theme is there before any file that
    /// reads its tokens.
    fn start_uis(&mut self) {
        if self.ui.uis.started() {
            return;
        }
        #[cfg(feature = "dev")]
        let started = Instant::now();
        (self.ui.uis).start(&self.project.files, self.project.root.as_deref());
        if let Some(theme) = self.project.theme.clone()
            && let Err(error) = self.take_theme(Path::new(&theme), true)
        {
            gg_core::log_warn!(error, "{error:#}; the engine's own theme stays");
        }
        #[cfg(feature = "dev")]
        self.watch_uis(started);
    }

    /// Loads `text` as the file at `path` from the asset root, for the UI `name`, with the files it
    /// uses and what they name. Its load began at `started`.
    fn load_ui(&mut self, name: &str, path: &str, text: &str, started: Instant) -> Result<FileId> {
        self.start_uis();
        let (files, root) = (&self.project.files, self.project.root.as_deref());
        let loaded = self.ui.uis.load(path, text, files, root);
        let id = loaded.map_err(|found| {
            let what = format!("UI {name:?} at {path}");
            game_ui::refused(&what, &found)
        })?;
        for (kind, asset) in self.ui.uis.assets_of(id) {
            let loaded = match kind {
                AssetKind::Sound => self.check_ui_sound(&asset),
                kind => self.load_ui_asset(kind, &asset),
            };
            self.tell_unloaded(kind, &asset, loaded);
        }
        info!(
            code = codes::ASSET_UI_LOADED.as_str(),
            ui = path,
            ms = perf::millis(started.elapsed()),
            "UI loaded"
        );
        Ok(id)
    }

    /// Warns of `error`, why the asset `name` that a UI names didn't load, unless it did. Each name
    /// warns once, until it's tried again.
    fn tell_unloaded(&mut self, kind: AssetKind, name: &str, loaded: Result<()>) {
        if let Err(error) = loaded
            && self.ui.uis.names.fail(kind, name)
        {
            let what = match kind {
                AssetKind::Font => "the engine's font is drawn instead",
                AssetKind::Image => "nothing is drawn for it",
                AssetKind::Sound => "nothing is heard for it",
            };
            gg_core::log_warn!(
                error,
                asset = name,
                "{error:#}, which a UI or the theme names; {what}"
            );
        }
    }

    /// Loads what UIs asked for since the last time. Returns whether they're to ask again, as
    /// something of it loaded.
    pub(super) fn load_wanted(&mut self) -> bool {
        let wanted = self.ui.uis.names.take_wanted();
        let mut any = false;
        for (kind, name) in wanted {
            let loaded = self.load_ui_asset(kind, &name);
            any |= loaded.is_ok();
            self.tell_unloaded(kind, &name, loaded);
        }
        if any {
            self.ui.uis.refresh();
        }
        any
    }

    /// Loads the font or the image `name`, as a UI names it: by asset ID, by path from the asset
    /// root, or by a name of the engine's.
    ///
    /// They load like a scene's ([`load_named`](Self::load_named)).
    ///
    /// Fails with `asset.no_font` or `asset.no_texture`, saying why.
    fn load_ui_asset(&mut self, kind: AssetKind, name: &str) -> Result<()> {
        match kind {
            AssetKind::Font if name == "inter" => {}
            AssetKind::Font if name == "inter-bold" => {
                self.add_bold();
            }
            AssetKind::Font => {
                self.load_named([Asset::Font(name)], self.session.follows);
                if self.project.assets.font(name).is_none() {
                    let why = self.project.assets.not_found("font", name);
                    return Err(Error::new(gg_world::codes::ASSET_NO_FONT, why));
                }
            }
            AssetKind::Image if name.starts_with("gg:") => self.load_own_image(name)?,
            AssetKind::Image => {
                self.load_named([Asset::Texture(name)], self.session.follows);
                let Some(texture) = self.project.assets.live_texture(name) else {
                    let why = self.project.assets.not_found("texture", name);
                    return Err(Error::new(gg_world::codes::ASSET_NO_TEXTURE, why));
                };
                let mut loaded = self.project.loaded.textures.values();
                let size = loaded.find(|(loaded, _)| *loaded == texture);
                let size = size.map_or(Vec2::ZERO, |(_, [x, y])| Vec2::new(*x as f32, *y as f32));
                self.ui.uis.names.sized(texture, size);
            }
            AssetKind::Sound => {}
        }
        Ok(())
    }

    /// Loads the engine's own image `name`, which starts `gg:`, once a run.
    ///
    /// Fails with `asset.no_texture`, saying which there are, or as
    /// [`add_embedded_mask`](Self::add_embedded_mask) does.
    fn load_own_image(&mut self, name: &str) -> Result<()> {
        let own = game_ui::IMAGES.iter().find(|own| name[3..] == *own.name);
        let Some(&game_ui::OwnImage {
            name: own,
            png,
            max_width,
        }) = own
        else {
            let names = game_ui::IMAGES.map(|own| format!("`gg:{}`", own.name));
            let message = format!(
                "the engine has no image `{name}`: it has {}",
                names.join(", ")
            );
            return Err(Error::new(gg_world::codes::ASSET_NO_TEXTURE, message));
        };
        if self.ui.uis.names.own_image(own).is_none() {
            let (texture, [x, y]) = self.add_embedded_mask(name, png, max_width)?;
            let size = Vec2::new(x as f32, y as f32);
            self.ui.uis.names.own(own, texture, size);
        }
        Ok(())
    }

    /// Releases the engine's own image `name` (without the `gg:` prefix) unless another UI besides
    /// `except` references `gg:<name>`.
    pub(crate) fn release_own_image(&mut self, name: &str, except: GameUi) {
        let asset = format!("gg:{name}");
        if self.ui.uis.image_used_by_other(&asset, except) {
            return;
        }
        if let Some(texture) = self.ui.uis.names.remove_own(name) {
            self.gpu.textures.remove(texture);
        }
    }

    /// Cached pixel dimensions of the engine's own image `name` (without `gg:`), if loaded.
    #[cfg(test)]
    pub(crate) fn own_image_size(&self, name: &str) -> Option<Vec2> {
        self.ui.uis.names.own_image_size(name)
    }

    /// Where the sound `name` is that a style or a theme names by path.
    fn ui_sound_path(&self, name: &str) -> Result<PathBuf> {
        let path = self.resolve_path(name);
        let there = self
            .within_root(name, &path)
            .map(|()| self.project.files.file_of(&path));
        match there {
            Ok(Some(_)) => Ok(path),
            Ok(None) => {
                let message = format!("no file under the asset root is at `{name}`, a sound");
                let about = About::default().path(name);
                Err(Error::new(codes::ASSET_NO_SOUND, message).with_about(about))
            }
            Err(error) => Err(unheard(name, error)),
        }
    }

    /// Checks that the sound `name` is there, without loading it: a run that hears no UI opens no
    /// output for one.
    ///
    /// Fails with `asset.no_sound`.
    fn check_ui_sound(&self, name: &str) -> Result<()> {
        match name.strip_prefix("gg:") {
            Some(own) => own_sound(own).map(|_| ()),
            None => self.ui_sound_path(name).map(|_| ()),
        }
    }

    /// Loads the sound `name`, for the interface alone: no script can name it, so it never takes
    /// the place of a sound of the game's.
    ///
    /// Fails with `asset.no_sound`, saying why.
    fn load_ui_sound(&mut self, name: &str) -> Result<Sound> {
        if let Some(own) = name.strip_prefix("gg:") {
            return own_sound(own).map(|own| self.add_own_sound(own));
        }
        let path = self.ui_sound_path(name)?;
        let file = self.project.files.file_of(&path);
        if let Some(&sound) = file.and_then(|file| self.project.loaded.sounds.get(&file)) {
            return Ok(sound);
        }
        #[cfg(feature = "dev")]
        let read_at = SystemTime::now();
        let decoded = audio::decode(name, &path, &self.project.files)
            .map_err(|error| unheard(name, error))?;
        self.output.audio.open();
        let sound = (self.output.audio).add_engines(name, decoded.data, decoded.takes);
        #[cfg(feature = "dev")]
        self.watch_sound(sound, name, &path, decoded.files, read_at);
        Ok(sound)
    }

    /// Plays the sounds that input asked the UIs for since the last time. Each loads the first
    /// time.
    pub(crate) fn play_ui_sounds(&mut self) {
        if self.ui.uis.sounds.is_empty() {
            return;
        }
        let mut heard = std::mem::take(&mut self.ui.uis.sounds);
        for id in heard.drain(..) {
            let sound = match self.ui.uis.names.sound(id) {
                None => continue,
                Some(Ok(sound)) => sound,
                Some(Err(name)) => {
                    let name = name.to_owned();
                    let loaded = self.load_ui_sound(&name);
                    let sound = loaded.as_ref().ok().copied();
                    self.ui.uis.names.loaded(id, sound);
                    self.tell_unloaded(AssetKind::Sound, &name, loaded.map(|_| ()));
                    let Some(sound) = sound else { continue };
                    sound
                }
            };
            self.play_interface_sound(sound, SoundOptions::default());
        }
        // Kept for its room.
        self.ui.uis.sounds = heard;
    }

    /// Has the reload thread watch each UI file and theme read or looked for since the last time,
    /// by a read begun at `started`.
    #[cfg(feature = "dev")]
    fn watch_uis(&mut self, started: Instant) {
        let read_at = SystemTime::now() - started.elapsed();
        for (watch, key, path) in self.ui.uis.take_unwatched(self.project.root.as_deref()) {
            let file = self.project.files.file_of(&path);
            let named = self.texture_name(&key, &path, file.as_deref(), None);
            self.watch_ui(watch, &key, &path, read_at, &named);
        }
    }

    /// Takes `text`, which the UI file or theme of watch `watch` was saved as ([`Uis::reload`]).
    ///
    /// A UI's state belongs only to the run, so a recorded run or a lockstep peer takes it too.
    ///
    /// [`Uis::reload`]: game_ui::Uis::reload
    #[cfg(feature = "dev")]
    pub(crate) fn reload_ui(&mut self, watch: usize, text: &str) {
        let (files, root) = (&self.project.files, self.project.root.as_deref());
        if self.ui.uis.reload(watch, text, files, root) {
            self.check_theme_sounds();
        }
        self.watch_uis(Instant::now());
    }
}

/// `asset.no_sound` for the sound `name`, which can't load for `why`.
fn unheard(name: &str, why: Error) -> Error {
    let message = format!("the sound `{name}` can't be loaded");
    Error::new(codes::ASSET_NO_SOUND, message).with_source(why)
}

/// The engine's own sound that a theme names `gg:` and `name`.
///
/// Fails with `asset.no_sound`, saying which there are.
fn own_sound(name: &str) -> Result<&'static Own> {
    let found = own::ALL.into_iter().find(|own| own.name == name);
    found.ok_or_else(|| {
        let names: Vec<String> = (own::ALL.iter())
            .map(|own| format!("`gg:{}`", own.name))
            .collect();
        let message = format!(
            "the engine has no sound `gg:{name}`: it has {}",
            names.join(", ")
        );
        Error::new(codes::ASSET_NO_SOUND, message)
    })
}

/// The game's own UI files among `paths`, those under asset root `root` that replace the engine's
/// left out.
pub(super) fn own_uis(root: Option<&Path>, mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.retain(|path| {
        let named: Arc<str> = assets::name_of(root, path);
        !game_ui::is_engines(&named)
    });
    paths
}
