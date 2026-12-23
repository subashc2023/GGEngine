//! The UIs a context's layers added: the library of their files, and each UI with what the engine
//! keeps of it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "dev")]
use gg_core::math::Vec2;
#[cfg(feature = "dev")]
use gg_core::{Error, Result};
use gg_renderer::{Draws, Room, Shaders, Viewport};
use gg_ui::{
    AssetKind, DEFAULT_THEME, Diagnostic, FileId, Frame, LIBRARY, Library, Paint, SoundId, UiEvent,
    UiInstance, Way,
};
#[cfg(feature = "dev")]
use gg_ui::{Data, InspectedData, InspectedNode, Key, Kind, Rect, UiValue};
#[cfg(feature = "dev")]
use serde_json::Value;
use tracing::warn;

use super::draw;
use super::events::{Holds, Told, cursor_on, types};
use super::fields::Structs;
#[cfg(any(feature = "dev", test))]
use super::files::Reads;
use super::files::{Disk, MOST_TOLD, Part, give};
use super::host::{Found, Lent, Names, Texts, units};
use super::{GameUi, UiData, UiListWriter};
use crate::Event;
#[cfg(feature = "dev")]
use crate::canvas::CANVAS_HEIGHT;
use crate::canvas::{Canvas, Drawn};
#[cfg(feature = "dev")]
use crate::codes;
#[cfg(feature = "dev")]
use crate::font::icons;
use crate::package::Files;
use crate::reflect::Reflect;

/// The longest frame that moves a UI by its whole time, in seconds. A longer one, such as the one a
/// level loads in, would end what's arriving before it's seen.
const LONGEST: f32 = 0.1;

/// A contiguous segment of canvas draws recorded during a frame so UIs can re-layout on resize
/// without disturbing interleaved non-UI canvas draws.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CanvasEntry {
    /// Non-UI canvas draws (from [`crate::Context::canvas`] or minimaps) in canvas part `part`.
    Canvas(usize),
    /// Consecutive [`GameUi::draw`] calls `drawn_uis[start..end]` painted into canvas part `part`.
    Uis {
        part: usize,
        start: usize,
        end: usize,
    },
}

/// The UIs a context's layers added.
#[derive(Default)]
pub(crate) struct Uis {
    /// Every file and theme, parsed. Made as the first UI is added, so a run without UIs parses
    /// none.
    library: Option<Library>,
    /// The files the UIs were added from.
    files: Vec<UiFile>,
    /// Each file's index, by the file its path resolves to.
    by_file: HashMap<PathBuf, usize>,
    /// The files built into the executable, by their paths from the asset root.
    embedded: Vec<(Arc<str>, &'static str)>,
    states: Vec<State>,
    /// The structs that data was set from.
    structs: Structs,
    /// What the files and the data name.
    pub(crate) names: Names,
    /// Where each UI is painted, kept for its room.
    pub(crate) paint: Paint,
    /// Where texts are wrapped, kept for its room.
    wrapped: String,
    /// Reusable buffer for marking soft-wrapped line breaks before drawing text.
    text_scratch: String,
    /// Ordered non-UI and UI canvas segments recorded this frame.
    pub(crate) canvas_order: Vec<CanvasEntry>,
    /// UIs drawn this frame, indexed by [`CanvasEntry::Uis`].
    pub(crate) drawn_uis: Vec<GameUi>,
    /// Extra canvas parts for `part >= 1` (`part == 0` is `Frame::canvas`).
    pub(crate) extra_canvas: Vec<Drawn>,
    /// Number of canvas parts allocated so far this frame.
    used_parts: usize,
    /// Reusable scratch draws for clearing and compositing canvas parts.
    pub(crate) canvas_scratch: Draws,
    /// Total reserved room across UI parts this frame for multi-segment compositing.
    pub(crate) canvas_room: Room,
    /// The sounds that input asked for, until the context plays them.
    pub(crate) sounds: Vec<SoundId>,
    /// Frames handed off, to tell whether a UI drew in the last frame.
    pub(super) frames: u64,
    /// Frames started, and the last one's real time in seconds.
    turn: u64,
    dt: f32,
    /// Whether a UI took the event ([`GameUi::event`]).
    ///
    /// The layer stack reads it as the layer handling the event.
    consumed: bool,
    /// Whether the last UI that was sent an event keeps it from the UIs under it
    /// ([`kept`](Self::kept)).
    kept: bool,
    /// The run's own player, whose sets alone [`set`](Self::set) and the rest apply.
    pub(crate) player: u8,
    /// The scripts' sets and reads warned of
    /// ([`Context::set_queued_ui`](crate::Context::set_queued_ui)).
    ///
    /// Kept so each warns once. An entry is a UI name no UI has, with no node, or a node a script
    /// read that no UI of that name has.
    pub(super) warned: Vec<(Arc<str>, Option<Arc<str>>)>,
    /// What's read again as it changes.
    #[cfg(any(feature = "dev", test))]
    pub(super) reads: Reads,
    /// Whether a file or the theme changed since the frame last handed off, and what was told of
    /// the theme then ([`tell_misspelled`](Self::tell_misspelled)).
    #[cfg(any(feature = "dev", test))]
    misspelled: (bool, Vec<Diagnostic>),
    /// The files of `reads` that the reload thread watches, each by its place here.
    #[cfg(feature = "dev")]
    watches: Vec<Watch>,
    /// What `reads` has that isn't watched yet.
    #[cfg(feature = "dev")]
    unwatched: Vec<usize>,
    /// What [`GameUi::event`] gave the layers since [`heed`](Self::heed), by UI.
    ///
    /// `None` while unheeded, so frames keep nothing.
    #[cfg(feature = "dev")]
    heard: Option<Vec<(GameUi, UiEvent)>>,
}

/// A file that UIs were added from.
struct UiFile {
    /// Its asset ID, else its path, like for a texture.
    asset: Arc<str>,
    /// Its path from the asset root now, `/` between parts. The library keeps the one it was loaded
    /// by.
    #[cfg(feature = "dev")]
    path: Arc<str>,
    id: FileId,
}

/// A file that the reload thread watches.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug)]
struct Watch {
    /// Its place among the [`Reads`].
    read: usize,
    /// Whether it's the engine's source, which counts only while the game has no file in its place.
    engines: bool,
}

/// A UI, and what the engine keeps of it beside gg-ui.
pub(super) struct State {
    pub(super) ui: UiInstance,
    /// What its layer named it.
    pub(super) name: Arc<str>,
    #[cfg(any(feature = "dev", test))]
    file: usize,
    /// Whether it takes input. It does until told otherwise.
    pub(super) input: bool,
    /// The frame that last drew it, as the number of frames handed off before it.
    drawn: Option<u64>,
    /// The frame that last moved it on, so a second draw in a frame moves nothing.
    turn: Option<u64>,
    /// Whether it's hidden and everything in it has left, so it has nothing to draw.
    gone: bool,
    holds: Holds,
    /// Whether what's held was let go since it last drew.
    let_go: bool,
    /// The way that's due again in this frame.
    due: Option<Way>,
    /// Whether its tree was ever built.
    built: bool,
    /// Whether the last key went down while a text field of its had the focus, so the text the key
    /// types is the field's. `None` for text that no key typed, such as a tool's.
    types: Option<bool>,
    /// How many draws of the canvas its last frame took, one for each change of shader or clip.
    pub(super) runs: usize,
}

impl State {
    /// Whether it takes input and drew this frame or within the last `frames` frames handed off.
    ///
    /// A UI that didn't draw, like a menu no longer drawn, takes nothing from the layers below.
    fn takes_input(&self, frames: u64) -> bool {
        self.listens() && self.drawn.is_some_and(|drawn| drawn + 1 >= frames)
    }

    fn listens(&self) -> bool {
        self.input && self.ui.shown()
    }

    pub(super) fn show(&mut self, shown: bool) {
        if self.ui.shown() != shown {
            self.ui.show(shown);
            (self.gone, self.holds) = (false, Holds::default());
        }
    }

    pub(super) fn set_input(&mut self, input: bool) {
        self.input = input;
        self.ui.set_input(input);
        if !input {
            self.holds = Holds::default();
        }
    }

    /// Whether there's something to draw, or may be once it's drawn again.
    pub(super) fn showing(&self) -> bool {
        self.ui.shown() || !self.gone
    }
}

impl Uis {
    /// The file a UI was added from that `asset` names, like for a texture, if any.
    ///
    /// An asset ID matches the file at any name it was renamed to. A path (a file without an ID
    /// file) matches by `file`, the file it resolves to. A path doesn't match a file named by ID
    /// that a rename left behind.
    pub(crate) fn file_of(&self, asset: &str, file: Option<&Path>) -> Option<usize> {
        let by_id = crate::assets::is_id(asset).then(|| {
            let named = |known: &UiFile| *known.asset == *asset;
            self.files.iter().position(named)
        });
        if let Some(found) = by_id.flatten() {
            return Some(found);
        }
        let found = *self.by_file.get(file?)?;
        (!crate::assets::is_id(&self.files[found].asset)).then_some(found)
    }

    /// The file a UI was added from at `key`, if any.
    pub(crate) fn file_at(&self, key: &str) -> Option<usize> {
        let id = self.library.as_ref()?.file(key)?;
        self.files.iter().position(|file| file.id == id)
    }

    /// Whether the engine's own files are read.
    pub(crate) fn started(&self) -> bool {
        self.library.is_some()
    }

    /// Reads the engine's library and default theme, or what takes their places.
    ///
    /// One that's refused warns, and the one built in stays.
    pub(crate) fn start(&mut self, files: &Files, root: Option<&Path>) {
        let mut library = Library::new();
        let mut disk = Disk {
            files,
            root,
            embedded: &[],
            read: Vec::new(),
        };
        for key in [DEFAULT_THEME, LIBRARY] {
            let Ok(text) = disk.find(key) else {
                self.knows(Part::Engine, key);
                continue;
            };
            match give(&mut library, Part::Engine, key, &text, &mut disk) {
                Ok(()) => self.took(Part::Engine, key, &text),
                Err(found) => {
                    warn_refused(&found, "the engine's own stays");
                    self.refused(Part::Engine, key, &text, found);
                }
            }
        }
        self.library = Some(library);
    }

    /// Has the file at `key` be `text` wherever nothing on the disk or in the package takes its
    /// place. Returns the text to load.
    pub(crate) fn embed(
        &mut self,
        key: &str,
        text: &'static str,
        files: &Files,
        root: Option<&Path>,
    ) -> String {
        if self.embedded.iter().all(|(known, _)| **known != *key) {
            self.embedded.push((key.into(), text));
        }
        let disk = Disk {
            files,
            root,
            embedded: &self.embedded,
            read: Vec::new(),
        };
        disk.find(key).expect("it's built in")
    }

    /// Loads `text` as the file at `path`, with those it uses.
    ///
    /// Fails with every fault found. What it uses is then known all the same, so mending that is
    /// seen.
    pub(crate) fn load(
        &mut self,
        path: &str,
        text: &str,
        files: &Files,
        root: Option<&Path>,
    ) -> std::result::Result<FileId, Vec<Diagnostic>> {
        // A UI's file that was renamed as the run went keeps its key, so another that's now at its
        // old path takes a key of its own.
        let mut key = path.to_owned();
        while self.file_at(&key).is_some() {
            key.push('+');
        }
        let key = &*key;
        let mut disk = Disk {
            files,
            root,
            embedded: &self.embedded,
            read: Vec::new(),
        };
        let library = self.library.as_mut().expect("started");
        let loaded = library.load(key, text, &mut disk);
        let used = disk.read;
        if loaded.is_ok() {
            self.took(Part::File, key, text);
        }
        for tried in used {
            match &tried.text {
                Some(text) if loaded.is_ok() => self.took(Part::File, &tried.key, text),
                _ => self.knows(Part::File, &tried.key),
            }
        }
        loaded
    }

    /// Takes the file loaded as `id` from `path`, named `asset`, which resolves to `file`, if it
    /// resolves. Returns its index.
    pub(crate) fn add_file(
        &mut self,
        asset: Arc<str>,
        path: Arc<str>,
        id: FileId,
        file: Option<PathBuf>,
    ) -> usize {
        #[cfg(not(feature = "dev"))]
        let _ = path;
        let index = self.files.len();
        self.files.push(UiFile {
            asset,
            #[cfg(feature = "dev")]
            path,
            id,
        });
        if let Some(file) = file {
            self.by_file.insert(file, index);
        }
        index
    }

    /// Adds a UI of file `file` and hands out its handle. Its layer named it `name`.
    pub(crate) fn add(&mut self, file: usize, name: &str) -> GameUi {
        let library = self.library.as_ref().expect("a file of it is loaded");
        let ui = GameUi(u32::try_from(self.states.len()).expect("fewer than 2^32 UIs"));
        self.states.push(State {
            ui: UiInstance::new(library, self.files[file].id, name),
            name: name.into(),
            #[cfg(any(feature = "dev", test))]
            file,
            input: true,
            drawn: None,
            turn: None,
            gone: false,
            holds: Holds::default(),
            let_go: true,
            due: None,
            built: false,
            types: None,
            runs: 0,
        });
        ui
    }

    /// Sets the run's theme to `text`, the file at `key`, or with `None` to the engine's default.
    ///
    /// Fails with every fault found, the theme before staying.
    pub(crate) fn set_theme(
        &mut self,
        theme: Option<(&str, &str)>,
    ) -> std::result::Result<(), Vec<Diagnostic>> {
        let library = self.library.as_mut().expect("started");
        library.set_theme(theme)?;
        #[cfg(any(feature = "dev", test))]
        self.reads.forget_theme();
        if let Some((key, text)) = theme {
            self.took(Part::Theme, key, text);
        }
        Ok(())
    }

    /// What a file names: each font, image and sound once.
    pub(crate) fn assets_of(&self, id: FileId) -> Vec<(AssetKind, String)> {
        let library = self.library.as_ref().expect("a file of it is loaded");
        let named = library.assets(id);
        named.map(|(kind, name)| (kind, name.to_owned())).collect()
    }

    /// Every sound asset referenced by the active theme's `sound.*` tokens and all loaded UI
    /// files, sorted and deduplicated.
    pub(crate) fn theme_sounds(&self) -> Vec<String> {
        let Some(library) = &self.library else {
            return Vec::new();
        };
        library
            .theme_sounds()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Returns the canvas part for a non-UI canvas draw, reusing the active `Canvas` segment or
    /// opening a new part after a `Uis` segment.
    pub(crate) fn open_canvas_part(&mut self) -> usize {
        if let Some(&CanvasEntry::Canvas(part)) = self.canvas_order.last() {
            return part;
        }
        let part = self.alloc_canvas_part();
        self.canvas_order.push(CanvasEntry::Canvas(part));
        part
    }

    /// Records that `ui` is drawn this frame, returning the canvas part to paint into.
    pub(crate) fn record_ui_draw(&mut self, ui: GameUi) -> usize {
        let index = self.drawn_uis.len();
        self.drawn_uis.push(ui);
        if let Some(CanvasEntry::Uis { part, end, .. }) = self.canvas_order.last_mut() {
            *end = index + 1;
            return *part;
        }
        let part = self.alloc_canvas_part();
        self.canvas_order.push(CanvasEntry::Uis {
            part,
            start: index,
            end: index + 1,
        });
        part
    }

    fn alloc_canvas_part(&mut self) -> usize {
        let part = self.used_parts;
        self.used_parts += 1;
        if part > 0 && self.extra_canvas.len() < part {
            self.extra_canvas.resize_with(part, Drawn::default);
        }
        part
    }

    /// Paints `ui` into canvas part `part` (`0` = `part0`, `>= 1` = `self.extra_canvas[part - 1]`).
    pub(crate) fn paint_into(
        &mut self,
        ui: GameUi,
        part: usize,
        part0: &mut Drawn,
        lent: &mut Lent<'_>,
        shaders: &mut Shaders,
    ) {
        let Self {
            states,
            names,
            paint,
            extra_canvas,
            text_scratch,
            canvas_room,
            ..
        } = self;
        paint.clear();
        let state = states
            .get_mut(ui.0 as usize)
            .unwrap_or_else(|| panic!("{ui:?} is a UI of another context"));
        state.ui.paint(paint);
        let target = if part == 0 {
            part0
        } else {
            &mut extra_canvas[part - 1]
        };
        let (view, cursor) = (lent.view, lent.input.cursor());
        let mut canvas =
            Canvas::new(target, lent.fonts, shaders, draw::ANCHOR, view, cursor).of(lent.assets);
        let (runs, room) = draw::draw(paint, &mut canvas, lent.assets, names, text_scratch);
        state.runs = runs;
        canvas_room.glyphs += room.glyphs;
        canvas_room.texts += room.texts;
        canvas_room.panels += room.panels;
        canvas_room.sprites += room.sprites;
    }

    /// Sets the recorded canvas run count for `ui`.
    pub(crate) fn set_runs(&mut self, ui: GameUi, runs: usize) {
        self.state(ui).runs = runs;
    }

    /// Has every UI ask for its assets and its texts' sizes again at its next draw.
    pub(crate) fn refresh(&mut self) {
        if let Some(library) = &mut self.library {
            library.refresh();
        }
    }

    /// Starts a frame `dt` after the last. Finds the ways held that are due again in it.
    ///
    /// `dt` is real time, so menus move while the world holds or runs slowly.
    pub(crate) fn start_frame(&mut self, dt: Duration) -> [Option<Way>; 4] {
        self.turn += 1;
        self.dt = dt.as_secs_f32().min(LONGEST);
        let mut due = [None; 4];
        for state in &mut self.states {
            let held = state.takes_input(self.frames);
            state.due = if held { state.ui.repeat(self.dt) } else { None };
            // A key's text comes right after it.
            state.types = None;
            if let Some(way) = state.due {
                due[way as usize] = Some(way);
            }
        }
        due
    }

    /// Counts a frame handed off, after its layers drew, and warns of what code set wrongly in it.
    pub(crate) fn handed_off(&mut self) {
        self.frames += 1;
        self.canvas_order.clear();
        self.drawn_uis.clear();
        self.used_parts = 0;
        self.canvas_room = Room::default();
        for state in &mut self.states {
            let name = &*state.name;
            for found in state.ui.warnings() {
                let Diagnostic { code, message, .. } = found;
                warn!(code = code.as_str(), ui = name, "{message}");
            }
        }
        #[cfg(any(feature = "dev", test))]
        self.tell_misspelled();
    }

    /// Warns of the theme's tokens that look misspelled, once a file or the theme has changed. Each
    /// warns once for as long as it stays.
    ///
    /// It asks as a frame ends, by when the layers have loaded every file that may read a token.
    /// Only a development build asks: the cooker and `gg ui check` tell of a game's that ships.
    #[cfg(any(feature = "dev", test))]
    fn tell_misspelled(&mut self) {
        let (changed, told) = &mut self.misspelled;
        if !std::mem::take(changed) {
            return;
        }
        let found: Vec<Diagnostic> = self
            .library
            .as_ref()
            .map_or_else(Vec::new, Library::warnings)
            .into_iter()
            .filter(|one| one.code == gg_ui::codes::UI_NO_TOKEN)
            .collect();
        let known = |one: &Diagnostic| told.iter().any(|known| known.message == one.message);
        for one in found.iter().filter(|one| !known(one)) {
            warn_at(one, "the theme is taken as it is");
        }
        *told = found;
    }

    /// Notes `event`, before any layer gets it, if it's a key that types going down: whether its
    /// text is a UI's.
    ///
    /// A layer may open a chat as the key goes down. The key's own text comes next, and isn't meant
    /// for the chat.
    pub(crate) fn heed_key(&mut self, event: &Event<'_>) {
        if let Event::Key {
            key, pressed: true, ..
        } = *event
        {
            for state in &mut self.states {
                state.types = types(key).then(|| state.ui.typing());
            }
        }
    }

    /// Forgets that a UI took the event, as a layer is about to be sent one.
    pub(crate) fn forget_consumed(&mut self) {
        self.consumed = false;
    }

    /// Whether a UI took the event since [`forget_consumed`](Self::forget_consumed).
    pub(crate) fn consumed(&self) -> bool {
        self.consumed
    }

    /// Whether the UI last sent an event is to be the only one that hears it, of UIs over each
    /// other: the pointer is over it, or it has the focus that keys and a pad move.
    pub(crate) fn kept(&self) -> bool {
        self.kept
    }

    /// Whether the cursor is over what a UI draws ([`GameUi::pointer_over`]).
    ///
    /// Only a UI that takes input and drew in the last frame counts.
    pub(crate) fn pointer_over(&self, view: Option<Viewport>, cursor: Option<[f64; 2]>) -> bool {
        let Some(at) = cursor_on(view, cursor) else {
            return false;
        };
        let over = |state: &State| state.takes_input(self.frames) && state.ui.pointer_over(at);
        self.states.iter().any(over)
    }

    /// The UI `ui`.
    ///
    /// # Panics
    ///
    /// If `ui` is another context's.
    pub(super) fn state(&mut self, ui: GameUi) -> &mut State {
        match self.states.get_mut(ui.0 as usize) {
            Some(state) => state,
            None => panic!("{ui:?} is a UI of another context"),
        }
    }

    /// Sets `ui`'s data from `value`'s fields ([`GameUi::set_all`]).
    pub(super) fn set_all(&mut self, ui: GameUi, value: &impl Reflect) {
        // Panics for another context's.
        self.state(ui);
        self.structs.set(&mut self.states[ui.0 as usize].ui, value);
    }

    /// The path of the run's theme from the asset root. `None` for the engine's own.
    pub(crate) fn theme(&self) -> Option<&str> {
        self.library.as_ref()?.theme()
    }

    /// Whether the cursor, at `cursor` in the main window's pixels, is over something of `ui` that
    /// a pointer works on.
    pub(super) fn is_over(
        &mut self,
        ui: GameUi,
        view: Option<Viewport>,
        cursor: Option<[f64; 2]>,
    ) -> bool {
        let frames = self.frames;
        let state = self.state(ui);
        let at = cursor_on(view, cursor).filter(|_| state.takes_input(frames));
        at.is_some_and(|at| state.ui.pointer_over(at))
    }

    /// Has `run` work on `ui` with what a frame lends it.
    fn with<R>(
        &mut self,
        ui: GameUi,
        lent: &mut Lent<'_>,
        run: impl FnOnce(&mut State, &mut Frame<'_>) -> R,
    ) -> R {
        // Panics for another context's.
        self.state(ui);
        let Self {
            library,
            states,
            names,
            wrapped,
            ..
        } = self;
        let (view, pixel) = units(lent.view);
        let mut frame = Frame {
            library: library.as_ref().expect("a UI of it was added"),
            measure: &mut Texts {
                fonts: lent.fonts,
                wrapped,
            },
            assets: &mut Found {
                assets: lent.assets,
                names,
                bindings: lent.bindings,
            },
            ambient: lent.ambient,
            view,
            pixel,
        };
        run(&mut states[ui.0 as usize], &mut frame)
    }

    /// Tells `ui` of `event`. Gives what came of it.
    pub(super) fn event(
        &mut self,
        ui: GameUi,
        lent: &mut Lent<'_>,
        event: &Event<'_>,
    ) -> Option<UiEvent> {
        let frames = self.frames;
        let (view, input) = (lent.view, lent.input);
        let (done, takes, kept) = self.with(ui, lent, |state, frame| {
            if !state.listens() {
                state.holds = Holds::default();
                return (None, false, false);
            }
            // So an event before the first draw finds its nodes in their places.
            if !std::mem::replace(&mut state.built, true) {
                state.ui.update(frame, 0.0);
            }
            let there = state.takes_input(frames);
            let types = match event {
                Event::Text(_) => state.types.take().unwrap_or(true),
                _ => true,
            };
            let away = state.drawn.is_some() && !there && !state.let_go;
            let mut told = Told {
                ui: &mut state.ui,
                holds: &mut state.holds,
                frame,
                input,
                view,
                due: &mut state.due,
                types,
            };
            if away {
                told.let_go();
                state.let_go = true;
            }
            let (done, takes) = told.event(event);
            let kept = match event {
                Event::CursorMoved { .. } => {
                    let at = cursor_on(view, input.cursor());
                    at.is_some_and(|at| told.ui.pointer_over(at))
                }
                Event::Key { .. }
                | Event::PadButton { .. }
                | Event::PadStick { .. }
                | Event::UiRepeat { .. } => told.ui.focused().is_some(),
                _ => takes,
            };
            (done, takes && there, kept && there)
        });
        self.consumed |= takes;
        self.kept = kept;
        self.take_sounds(ui);
        #[cfg(feature = "dev")]
        if let (Some(heard), Some(done)) = (&mut self.heard, &done) {
            heard.push((ui, done.clone()));
        }
        done
    }

    /// Brings `ui` up to this frame. Returns whether it has anything to draw.
    ///
    /// The first time in a frame, it moves on by the frame's time. Again, as after what it asked
    /// for was loaded, by none.
    pub(crate) fn step(&mut self, ui: GameUi, lent: &mut Lent<'_>) -> bool {
        let (frames, turn, dt) = (self.frames, self.turn, self.dt);
        let (view, input) = (lent.view, lent.input);
        let draws = self.with(ui, lent, |state, frame| {
            let away = state.drawn.is_some_and(|drawn| drawn + 1 < frames);
            let dt = if state.turn == Some(turn) { 0.0 } else { dt };
            (state.turn, state.drawn) = (Some(turn), Some(frames));
            if state.gone && !state.ui.shown() {
                return false;
            }
            if state.listens() {
                let mut told = Told {
                    ui: &mut state.ui,
                    holds: &mut state.holds,
                    frame,
                    input,
                    view,
                    due: &mut state.due,
                    types: true,
                };
                if away && !state.let_go {
                    told.let_go();
                }
                told.scroll(dt);
            }
            (state.let_go, state.built) = (false, true);
            state.ui.update(frame, dt);
            state.gone = !state.ui.showing();
            !state.gone
        });
        self.take_sounds(ui);
        draws
    }

    /// Takes the sounds that `ui` asked for, for the context to play.
    fn take_sounds(&mut self, ui: GameUi) {
        self.sounds.extend(self.states[ui.0 as usize].ui.sounds());
    }
}

/// What ticks and scripts set of UIs, by the names their layers gave them.
///
/// Each applies to every UI of the name `ui`. Given a `player`, only that player's run applies it.
/// A name that no UI has sets nothing. Each says whether a UI has the name, for the caller to warn.
impl Uis {
    fn named<'a>(
        &'a mut self,
        ui: &'a str,
        player: Option<u8>,
    ) -> impl Iterator<Item = &'a mut State> {
        let ours = player.is_none_or(|player| player == self.player);
        let states = self.states.iter_mut().filter(move |_| ours);
        states.filter(move |state| *state.name == *ui)
    }

    /// The names the layers added their UIs as, each once, in the order they came.
    pub(crate) fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        for state in &self.states {
            if !names.contains(&&*state.name) {
                names.push(&state.name);
            }
        }
        names
    }

    /// Whether a layer named a UI `ui`.
    pub(crate) fn has(&self, ui: &str) -> bool {
        self.states.iter().any(|state| *state.name == *ui)
    }

    /// Sets `name` of their data, like [`GameUi::set`].
    pub(crate) fn set(&mut self, ui: &str, player: Option<u8>, name: &str, value: UiData<'_>) {
        for state in self.named(ui, player) {
            state.ui.set(name, value);
        }
    }

    /// A writer of list `name` for each, like [`GameUi::list`].
    pub(crate) fn list_writer<'a>(
        &'a mut self,
        ui: &'a str,
        player: Option<u8>,
        name: &'a str,
    ) -> impl Iterator<Item = UiListWriter<'a>> {
        self.named(ui, player).map(move |state| state.ui.list(name))
    }

    /// Moves their focus to `node`, like [`GameUi::focus`]. Gives each refusal.
    pub(crate) fn focus(
        &mut self,
        ui: &str,
        player: Option<u8>,
        node: &str,
    ) -> Vec<gg_core::Error> {
        let moved = self.named(ui, player).map(|state| state.ui.focus(node));
        moved.filter_map(gg_core::Result::err).collect()
    }

    /// Shows or hides them, like [`GameUi::show`].
    pub(crate) fn show(&mut self, ui: &str, player: Option<u8>, shown: bool) {
        for state in self.named(ui, player) {
            state.show(shown);
        }
    }

    /// Whether a UI named `ui` has a node `node`, or may make one of its file's.
    ///
    /// gg-ui says only what its tree has now, not what an `if` or an item would make. So a name
    /// that's nowhere in the tree counts if it's a word of the UI's files. A build without `dev`
    /// keeps no text, and says yes.
    pub(crate) fn has_node(&self, ui: &str, node: &str) -> bool {
        #[cfg(any(feature = "dev", test))]
        {
            let has = |state: &State| {
                let found = state.ui.value(node).map_err(|error| error.code());
                !matches!(found, Err(code) if code == gg_ui::codes::UI_NO_NODE)
                    || self.writes(state.file, node)
            };
            (self.states.iter()).any(|state| *state.name == *ui && has(state))
        }
        #[cfg(not(any(feature = "dev", test)))]
        {
            let _ = node;
            self.has(ui)
        }
    }

    /// Whether a file that file `file` reaches has the word that the name `node` starts with.
    #[cfg(any(feature = "dev", test))]
    fn writes(&self, file: usize, node: &str) -> bool {
        let Some(library) = &self.library else {
            return false;
        };
        let base = node.split([':', '.']).next().unwrap_or(node);
        let within = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
        library.reaches(self.files[file].id).any(|key| {
            let text = self.reads.text(key).unwrap_or_default();
            text.split(|c| !within(c)).any(|word| word == base)
        })
    }
}

/// What a development build does with the files: it reads them again as they change.
///
/// The methods that note a file do nothing in a build without `dev`, so loads are written once.
impl Uis {
    /// Notes that the library holds `text` as the file at `key`.
    fn took(&mut self, part: Part, key: &str, text: &str) {
        #[cfg(any(feature = "dev", test))]
        {
            let (read, new) = self.reads.took(part, key, text);
            self.noted(read, new);
            self.misspelled.0 = true;
        }
        let _ = (part, key, text);
    }

    /// Notes that the file at `key` was asked for, and isn't there or doesn't read.
    fn knows(&mut self, part: Part, key: &str) {
        #[cfg(any(feature = "dev", test))]
        {
            let (read, new) = self.reads.known(part, key);
            self.noted(read, new);
        }
        let _ = (part, key);
    }

    /// Notes that `text` was refused as the run's theme, the file at `key`, to try again after the
    /// next save. With no text, the file isn't there.
    pub(crate) fn refuse_theme(&mut self, key: &str, text: &str, found: Vec<Diagnostic>) {
        self.refused(Part::Theme, key, text, found);
    }

    /// Notes that `text`, a game's file at `key`, was refused in place of the engine's, to try
    /// again after the next save.
    pub(crate) fn refuse_file(&mut self, key: &str, text: &str) {
        self.refused(Part::File, key, text, Vec::new());
    }

    /// Notes that `text` was refused as the file at `key`, to try again after the next save.
    fn refused(&mut self, part: Part, key: &str, text: &str, found: Vec<Diagnostic>) {
        #[cfg(any(feature = "dev", test))]
        {
            let (read, new) = self.reads.keep(part, key, text, found);
            self.noted(read, new);
        }
        #[cfg(not(any(feature = "dev", test)))]
        let _ = (part, key, text, found);
    }

    #[cfg(any(feature = "dev", test))]
    fn noted(&mut self, read: usize, new: bool) {
        #[cfg(feature = "dev")]
        if new {
            self.unwatched.push(read);
        }
        let _ = (read, new);
    }

    /// The texts of the UI last drawn, one after another.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn paint_text(&self) -> &str {
        &self.paint.text
    }

    /// How many files the UIs were added from.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn files(&self) -> usize {
        self.files.len()
    }

    /// The watch index for `key`, if watched.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn watch_of(&self, key: &str) -> Option<usize> {
        self.watches
            .iter()
            .position(|watch| !watch.engines && self.reads.key(watch.read).as_ref() == key)
    }

    /// The library's revision, which moves with each file and theme it takes.
    #[cfg(feature = "dev")]
    pub(crate) fn revision(&self) -> u64 {
        self.library.as_ref().map_or(0, Library::revision)
    }

    /// The files that aren't watched yet, taking them: each watch's number, the file's path from
    /// the asset root, and where it is.
    ///
    /// One of the engine's is watched in its source, and where a game's own would be.
    #[cfg(feature = "dev")]
    pub(crate) fn take_unwatched(
        &mut self,
        root: Option<&Path>,
    ) -> Vec<(usize, Arc<str>, PathBuf)> {
        let mut found = Vec::new();
        for read in std::mem::take(&mut self.unwatched) {
            let key = self.reads.key(read);
            let own = super::files::own(self.path_now(key)).map(|own| match root {
                Some(root) => root.join(own),
                None => PathBuf::from(own),
            });
            let source = super::files::engine_source(key);
            let key: Arc<str> = self.path_now(key).into();
            for (path, engines) in [(own, false), (source, true)] {
                if let Some(path) = path {
                    found.push((self.watches.len(), key.clone(), path));
                    self.watches.push(Watch { read, engines });
                }
            }
        }
        found
    }

    /// Takes `text`, which the file of watch `watch` was saved as, and tells the log what came of
    /// it: `UI reloaded` for each file that took its saved text's place, and what's wrong with each
    /// that didn't.
    ///
    /// Returns whether any file or theme reload succeeded. Every UI that uses a file taken follows
    /// it at its next draw, and keeps its state.
    #[cfg(feature = "dev")]
    pub(crate) fn reload(
        &mut self,
        watch: usize,
        text: &str,
        files: &Files,
        root: Option<&Path>,
    ) -> bool {
        let Self {
            library,
            embedded,
            reads,
            watches,
            ..
        } = self;
        let (Some(library), Watch { read, engines }) = (library.as_mut(), watches[watch]) else {
            return false;
        };
        let mut disk = Disk {
            files,
            root,
            embedded,
            read: Vec::new(),
        };
        if engines && disk.replaces(reads.key(read)) {
            return false;
        }
        let saved = reads.saved(read, text, library, &mut disk);
        for tried in disk.read {
            // It's in the library if what uses it is.
            match (
                &tried.text,
                self.library.as_ref().and_then(|l| l.file(&tried.key)),
            ) {
                (Some(text), Some(_)) => self.took(Part::File, &tried.key, text),
                _ => self.knows(Part::File, &tried.key),
            }
        }
        for key in &saved.took {
            tracing::info!(
                code = gg_api::events::UI_RELOADED,
                ui = self.path_now(key),
                "UI reloaded"
            );
        }
        let found = saved.refused.into_iter().map(|one| Diagnostic {
            file: self.path_now(&one.file).into(),
            ..one
        });
        let found: Vec<Diagnostic> = found.collect();
        warn_refused(&found, "the UIs stay as they were");
        let took = !saved.took.is_empty();
        if took {
            self.names.retry();
            self.misspelled.0 = true;
        }
        took
    }

    /// Where the file that the library has at `key` is now, from the asset root.
    #[cfg(feature = "dev")]
    fn path_now<'a>(&'a self, key: &'a str) -> &'a str {
        let file = self.file_at(key);
        file.map_or(key, |file| &self.files[file].path)
    }

    /// Has each file named by asset ID take the path `path_of` now gives that ID, after a rename
    /// or move. An asset that didn't load is tried again, as its file may be there now.
    #[cfg(feature = "dev")]
    pub(crate) fn follow(&mut self, path_of: impl Fn(&str) -> Option<Arc<str>>) {
        for file in &mut self.files {
            if let Some(path) = path_of(&file.asset) {
                file.path = path;
            }
        }
        if self.names.retry() {
            self.refresh();
        }
    }

    /// Has each image of `texture` fit `size`, the texture's pixels as read again.
    #[cfg(feature = "dev")]
    pub(crate) fn texture_resized(&mut self, texture: gg_renderer::Texture, size: Vec2) {
        if self.names.resized(texture, size) {
            self.refresh();
        }
    }
}

/// Warns of each of `found`, up to [`MOST_TOLD`]. `stays` says what stays as it was.
fn warn_refused(found: &[Diagnostic], stays: &str) {
    for one in found.iter().take(MOST_TOLD) {
        warn_at(one, stays);
    }
}

/// Warns of `found` at its place, and of what comes of it, `so`.
fn warn_at(found: &Diagnostic, so: &str) {
    let Diagnostic {
        code,
        file,
        line,
        column,
        message,
    } = found;
    let file = &**file;
    warn!(
        code = code.as_str(),
        ui = file,
        line,
        column,
        "{file}:{line}:{column}: {message}; {so}"
    );
}

/// What the tool API reads and does.
#[cfg(feature = "dev")]
impl Uis {
    /// Brings every UI's tree and layout up to now, for `lent`'s view, without moving any on.
    ///
    /// A hidden one that has gone stays as it was.
    fn bring_up(&mut self, lent: &mut Lent<'_>) {
        for at in 0..self.states.len() as u32 {
            self.with(GameUi(at), lent, |state, frame| {
                if !state.gone || state.ui.shown() {
                    state.built = true;
                    state.ui.update(frame, 0.0);
                }
            });
        }
    }

    /// Where the tool API's `press` clicks button or widget `node`, of the UI named `ui` if given.
    ///
    /// Returns the UI's name, and the middle of what shows of the node in `lent`'s view, in view
    /// pixels from its top left. Of several UIs with such a node, it's the one that takes input:
    /// every page of a menu may have a `back`, and one of them shows.
    ///
    /// Fails, like gg-api's `press` says, with:
    ///
    /// - `ui.no_ui`: no UI named `ui`;
    /// - `ui.no_node`: no node named `node`; `ui.ambiguous_node`: several UIs that take input have
    ///   one;
    /// - `ui.wrong_kind`: a node that takes no focus;
    /// - `ui.no_input`: a UI that takes no input or didn't draw in the last frame;
    /// - `ui.covered`: the click would reach a different control or a panel blocks it;
    /// - `ui.hidden`: a node that doesn't show, or shows nothing within what clips it and the view;
    /// - `ui.disabled`: a disabled node.
    pub(crate) fn aim(
        &mut self,
        lent: &mut Lent<'_>,
        ui: Option<&str>,
        node: &str,
    ) -> Result<(String, [f64; 2])> {
        let fail = |code, message: String| Err(Error::new(code, message));
        if let Some(ui) = ui
            && !self.has(ui)
        {
            let message = format!("no UI is named `{ui}`; `ui` lists them");
            return fail(codes::UI_NO_UI, message);
        }
        self.bring_up(lent);
        let asked = (self.states.iter()).filter(|state| ui.is_none_or(|ui| *state.name == *ui));
        let having = asked.filter_map(|state| {
            let nodes = state.ui.inspect().nodes;
            let at = nodes.iter().position(|found| found.name == Some(node))?;
            Some((state, nodes, at))
        });
        let (live, rest): (Vec<_>, Vec<_>) =
            having.partition(|(state, ..)| state.takes_input(self.frames));
        let also = live.get(1).map(|(also, ..)| &also.name);
        let Some((state, nodes, at)) = live.first().or(rest.first()) else {
            let message = match ui {
                Some(ui) => format!("UI `{ui}` has no node named `{node}`"),
                None => format!("no UI has a node named `{node}`"),
            };
            return fail(gg_ui::codes::UI_NO_NODE, message);
        };
        if let Some(also) = also {
            let message = format!(
                "UIs `{}` and `{also}`, at least, have a node named `{node}`: give its UI",
                state.name
            );
            return fail(codes::UI_AMBIGUOUS_NODE, message);
        }
        let (name, found) = (&state.name, &nodes[*at]);
        if !found.kind.is_control() {
            let message = format!(
                "node `{node}` of UI `{name}` is a `{}`, which takes no click: press a button or a \
                 widget",
                found.kind.name()
            );
            return fail(gg_ui::codes::UI_WRONG_KIND, message);
        }
        let (Some(view), true) = (lent.view, state.takes_input(self.frames)) else {
            let why = match (state.input, state.ui.shown()) {
                (false, _) => "its layer has it take none",
                (true, false) => "it's hidden",
                (true, true) => "the last frame didn't draw it",
            };
            return fail(
                codes::UI_NO_INPUT,
                format!("UI `{name}` takes no input: {why}"),
            );
        };
        let open = |of: &&InspectedNode<'_>| {
            of.kind == Kind::Dropdown && of.states.contains(&"press") && of.name != Some(node)
        };
        if let Some(open) = nodes.iter().find(open).and_then(|open| open.name) {
            let message = format!(
                "the options of `{open}` in UI `{name}` are open, and take the click: press \
                 `{open}` again to close them, or choose one by the arrow keys and Enter"
            );
            return fail(codes::UI_COVERED, message);
        }
        let shows = shown_of(nodes, *at, units(Some(view)).0);
        let middle = shows.middle();
        // gg-ui knows every clip, and this only the scrolls'.
        let seen =
            found.visible && shows.size.cmpgt(Vec2::ZERO).all() && state.ui.pointer_over(middle);
        if !seen {
            let why = match found.visible {
                false => "it or a node above is hidden",
                true => {
                    "a scroll, a clipping container or the view's edge hides it. Scroll to it by \
                     `input`: the arrow keys, or the wheel over the list it's in"
                }
            };
            let message = format!("node `{node}` of UI `{name}` doesn't show: {why}");
            return fail(codes::UI_HIDDEN, message);
        }
        if found.states.contains(&"disabled") {
            let message = format!("node `{node}` of UI `{name}` is disabled");
            return fail(codes::UI_DISABLED, message);
        }
        match state.ui.click_target(middle) {
            Some(target) if target == node => {}
            target => {
                let why = target.map_or_else(
                    || "a panel or scroll bar blocks the click".to_owned(),
                    |target| format!("the click would reach `{target}`"),
                );
                let message = format!("can't press `{node}` in UI `{name}` because {why}");
                return fail(codes::UI_COVERED, message);
            }
        }
        let scale = f64::from(view.size[1]) / f64::from(CANVAS_HEIGHT);
        let at = [f64::from(middle.x) * scale, f64::from(middle.y) * scale];
        Ok((name.to_string(), at))
    }

    /// Whether `node` is a stepper of a UI named `ui` and has the focus, so Enter steps it.
    pub(crate) fn steps(&self, ui: &str, node: &str) -> bool {
        let of_ui = self.states.iter().filter(|state| *state.name == *ui);
        let mut focused = of_ui.filter(|state| state.ui.focused().is_some_and(|on| **on == *node));
        focused.any(|state| {
            let nodes = state.ui.inspect().nodes;
            let stepper = |found: &InspectedNode<'_>| found.kind == Kind::Stepper;
            (nodes.iter()).any(|found| found.name == Some(node) && stepper(found))
        })
    }

    /// Keeps what [`GameUi::event`] gives the layers from now until [`heard`](Self::heard), for
    /// the tool API's `press`.
    pub(crate) fn heed(&mut self) {
        self.heard = Some(Vec::new());
    }

    /// What [`GameUi::event`] gave the layers since [`heed`](Self::heed), as gg-api's
    /// `UiEvent`s. After this call it keeps no more.
    pub(crate) fn heard(&mut self) -> Vec<gg_api::UiEvent> {
        use gg_api::UiEventKind::{Alt, Back, Changed, Focused, Next, Pressed, Stepped};

        let heard = self.heard.take().unwrap_or_default();
        let events = heard.into_iter().map(|(ui, event)| {
            let (mut value, mut by) = (None, None);
            let (kind, node) = match event {
                UiEvent::Pressed(node) => (Pressed, Some(node)),
                UiEvent::Focused(node) => (Focused, Some(node)),
                UiEvent::Changed(node, to) => {
                    value = listed_value(&to);
                    (Changed, Some(node))
                }
                UiEvent::Stepped { name, by: way, .. } => {
                    by = Some(way);
                    (Stepped, Some(name))
                }
                UiEvent::Next(way) => {
                    by = Some(way.into());
                    (Next, None)
                }
                UiEvent::Alt => (Alt, None),
                UiEvent::Back => (Back, None),
            };
            gg_api::UiEvent {
                ui: self.states[ui.0 as usize].name.to_string(),
                kind,
                node: node.as_deref().map(str::to_owned),
                value,
                by,
            }
        });
        events.collect()
    }

    /// Each UI as the tool API's `ui` lists it, laid out for `lent`'s view.
    pub(crate) fn listed(&mut self, lent: &mut Lent<'_>) -> gg_api::UiList {
        self.bring_up(lent);
        let size = lent.view.map_or([1920, 1080], |view| view.size);
        let scale = size[1] as f32 / CANVAS_HEIGHT;
        let theme = self.library.as_ref().and_then(Library::theme);
        let uis = self.states.iter().map(|state| {
            let file = &self.files[state.file];
            let inspected = state.ui.inspect();
            let data = inspected.data.iter();
            let showing = state.showing();
            // A front end has a dozen UIs, and shows one or two.
            let nodes = inspected.nodes.iter().filter(|_| showing);
            let drawn = showing && state.drawn.is_some_and(|drawn| drawn + 1 >= self.frames);
            gg_api::ListedUi {
                name: state.name.to_string(),
                asset: file.asset.to_string(),
                path: file.path.to_string(),
                theme: theme.map(str::to_owned),
                drawn,
                showing,
                runs: if drawn { state.runs } else { 0 },
                input: state.input,
                focus: state.ui.focused().map(|focus| focus.to_string()),
                data: (data.map(|(name, held)| ((*name).to_owned(), listed_data(held)))).collect(),
                nodes: nodes.map(|node| listed_node(node, scale)).collect(),
            }
        });
        gg_api::UiList {
            view: size,
            uis: uis.collect(),
        }
    }
}

/// What shows of node `at` of `nodes` in a view of `view` units, within the scrolls it's in.
#[cfg(feature = "dev")]
fn shown_of(nodes: &[InspectedNode<'_>], at: usize, view: Vec2) -> Rect {
    let mut shows = nodes[at].rect.within(Rect {
        at: Vec2::ZERO,
        size: view,
    });
    let mut above = nodes[at].parent;
    while let Some(node) = above.and_then(|above| nodes.get(above)) {
        if node.kind == Kind::Scroll {
            shows = shows.within(node.rect);
        }
        above = node.parent;
    }
    shows
}

#[cfg(feature = "dev")]
fn listed_value(value: &UiValue) -> Option<gg_api::UiValue> {
    match value {
        UiValue::Number(number) => Some(gg_api::UiValue::Number(*number)),
        UiValue::On(on) => Some(gg_api::UiValue::On(*on)),
        UiValue::Choice(choice) => Some(gg_api::UiValue::Choice(*choice)),
        UiValue::Text(_) => None,
    }
}

/// What a name of a UI's data holds, as gg-api has it.
#[cfg(feature = "dev")]
fn listed_data(held: &InspectedData<'_>) -> Value {
    match held {
        InspectedData::One(value) => listed_one(value),
        InspectedData::List(items) => {
            let items = items.iter().map(|(key, fields)| {
                let fields = fields.iter();
                let fields = fields.map(|(name, value)| ((*name).to_owned(), listed_one(value)));
                let key = match *key {
                    Key::Number(number) => number.into(),
                    Key::Name(name) => name.into(),
                };
                let item = [("key".to_owned(), key)].into_iter().chain(fields);
                Value::Object(item.collect())
            });
            Value::Array(items.collect())
        }
    }
}

#[cfg(feature = "dev")]
fn listed_one(value: &Data<'_>) -> Value {
    // Below 2^53, a whole number is exact, and reads better without its `.0`.
    const EXACT: f64 = 9_007_199_254_740_992.0;
    match *value {
        Data::Number(number) if number.fract() == 0.0 && number.abs() < EXACT => {
            (number as i64).into()
        }
        // Null for one that isn't finite, which JSON can't carry.
        Data::Number(number) => number.into(),
        Data::Flag(flag) => flag.into(),
        Data::Text(text) | Data::Asset(text) => text.into(),
        Data::Color(color) => color.to_array().to_vec().into(),
    }
}

/// `node` as gg-api has it, at `scale` pixels a unit.
#[cfg(feature = "dev")]
fn listed_node(node: &InspectedNode<'_>, scale: f32) -> gg_api::UiNode {
    // JSON can't carry a non-finite number. None arises, and if one did, the node would list as
    // nothing at the view's top left rather than break the answer.
    let finite = |units: f32| if units.is_finite() { units } else { 0.0 };
    let Rect { at, size } = node.rect;
    let rect = [at.x, at.y, size.x, size.y].map(finite);
    // A node in a control has the control's states too.
    let is = |state: &str| node.kind.is_control() && node.states.contains(&state);
    gg_api::UiNode {
        name: node.name.map(str::to_owned),
        kind: match node.kind {
            Kind::Row => gg_api::UiKind::Row,
            Kind::Column => gg_api::UiKind::Column,
            Kind::Stack => gg_api::UiKind::Stack,
            Kind::Scroll => gg_api::UiKind::Scroll,
            Kind::Text => gg_api::UiKind::Text,
            Kind::Image => gg_api::UiKind::Image,
            Kind::Bar => gg_api::UiKind::Bar,
            Kind::Spacer => gg_api::UiKind::Spacer,
            Kind::Area => gg_api::UiKind::Area,
            Kind::Prompt => gg_api::UiKind::Prompt,
            Kind::Button => gg_api::UiKind::Button,
            Kind::Toggle => gg_api::UiKind::Toggle,
            Kind::Slider => gg_api::UiKind::Slider,
            Kind::Stepper => gg_api::UiKind::Stepper,
            Kind::Dropdown => gg_api::UiKind::Dropdown,
            Kind::Field => gg_api::UiKind::Field,
        },
        parent: node.parent,
        key: node.key.map(|key| match key {
            Key::Number(number) => number.to_string(),
            Key::Name(name) => name.to_owned(),
        }),
        style: (!node.style.is_empty()).then(|| node.style.to_owned()),
        component: node.component.map(str::to_owned),
        rect,
        pixels: rect.map(|units| finite(units * scale)),
        visible: node.visible,
        text: node.text.map(icons::spelled),
        value: node.value.as_ref().and_then(listed_value),
        disabled: is("disabled"),
        focused: is("focus"),
        pressed: is("press"),
        states: node.states.iter().map(|&state| state.to_owned()).collect(),
        opacity: finite(node.opacity),
        offset: node.offset.to_array().map(finite),
    }
}
