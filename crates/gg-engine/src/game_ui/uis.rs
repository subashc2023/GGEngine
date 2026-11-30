//! The UIs a context's layers added: each file read once, and each UI's state.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(feature = "dev")]
use gg_core::math::Vec2;
use gg_renderer::{Texture, Viewport};

#[cfg(doc)]
use super::disc;
#[cfg(feature = "dev")]
use super::layout::Rect;
use super::{Document, GameUi, State, UiInput, cursor_on, units};
#[cfg(feature = "dev")]
use super::{Kind, Node, PRESSED, UiEvent, UiValue, Widget};
#[cfg(feature = "dev")]
use crate::Font;
#[cfg(feature = "dev")]
use crate::canvas::CANVAS_HEIGHT;
use crate::font::Fonts;
#[cfg(feature = "dev")]
use gg_core::{Error, Result};

/// The UIs a context's layers added: each file read once, and each UI with its state.
#[derive(Default)]
pub(crate) struct Uis {
    files: Vec<UiFile>,
    /// Each file's index, by the file its path resolves to.
    by_file: HashMap<PathBuf, usize>,
    states: Vec<State>,
    /// The texture of [`disc`], which rounded corners are cut from, once a UI is added.
    pub(crate) disc: Option<Texture>,
    /// Frames handed off, to tell whether a UI drew in the last frame.
    pub(super) frames: u64,
    /// Whether a UI took the event ([`GameUi::event`]).
    ///
    /// The layer stack reads it as the layer handling the event.
    pub(super) consumed: bool,
    /// What [`GameUi::set_text_fmt`] writes, kept for its room.
    pub(super) written: String,
    /// The scripts' sets warned of ([`Context::set_queued_ui`](crate::Context::set_queued_ui)).
    ///
    /// Kept so each warns once. An entry is a UI name no UI has, with no node, or a node of a UI
    /// of that name that refused a set.
    pub(super) warned: Vec<(Arc<str>, Option<Arc<str>>)>,
    /// What players did to the UIs since the last tick, for the next tick (`heard`'s module).
    ///
    /// The layer stack carries it like a layer's queue.
    pub(crate) inputs: Vec<UiInput>,
    /// What [`GameUi::event`] gave the layers since [`heed`](Self::heed), by UI.
    ///
    /// `None` while unheeded, so frames keep nothing.
    #[cfg(feature = "dev")]
    pub(super) heard: Option<Vec<(GameUi, UiEvent)>>,
}

/// A UI's file, shared by the UIs added from it.
///
/// - Its name: its asset ID, else its path, like for a texture.
/// - Its path from the asset root, with `/` between parts.
/// - Its document as last read.
#[cfg_attr(
    not(feature = "dev"),
    allow(dead_code, reason = "only development builds reload or list a UI")
)]
struct UiFile {
    asset: Arc<str>,
    path: Arc<str>,
    document: Arc<Document>,
}

impl Uis {
    /// The file a UI was added from that `asset` names, like for a texture, if any.
    ///
    /// An asset ID matches the file at any name it was renamed to. A path (a file without an ID
    /// file) matches by `file`, the file it resolves to. A path doesn't match a file named by ID
    /// that a rename left behind.
    pub(crate) fn file_of(&self, asset: &str, file: Option<&Path>) -> Option<usize> {
        let by_id = crate::assets::is_id(asset).then(|| self.file_named(asset));
        if let Some(found) = by_id.flatten() {
            return Some(found);
        }
        let found = *self.by_file.get(file?)?;
        (!crate::assets::is_id(&self.files[found].asset)).then_some(found)
    }

    /// Takes the file at `path` and returns its index.
    ///
    /// The file is named `asset` and read as `document`. It resolves to `file`, if it resolves.
    pub(crate) fn add_file(
        &mut self,
        asset: Arc<str>,
        path: Arc<str>,
        document: Document,
        file: Option<PathBuf>,
    ) -> usize {
        let index = self.files.len();
        self.files.push(UiFile {
            asset,
            path,
            document: Arc::new(document),
        });
        if let Some(file) = file {
            self.by_file.insert(file, index);
        }
        index
    }

    /// Adds a UI of file `file` and hands out its handle.
    ///
    /// The UI's layer named it `name`. It starts with the file's nodes and focus, taking input.
    pub(crate) fn add(&mut self, file: usize, name: &str) -> GameUi {
        let ui = GameUi(u32::try_from(self.states.len()).expect("fewer than 2^32 UIs"));
        self.states
            .push(State::new(file, name, &self.files[file].document));
        ui
    }

    /// The path of file `file`, from the asset root.
    #[cfg(feature = "dev")]
    pub(crate) fn path(&self, file: usize) -> &str {
        &self.files[file].path
    }

    /// Whether file `file` holds `document` already.
    #[cfg(feature = "dev")]
    pub(crate) fn holds(&self, file: usize, document: &Document) -> bool {
        *self.files[file].document == *document
    }

    /// Has file `file` hold `document`, read again, and has each UI of the file take its nodes
    /// ([`State::refit`]).
    #[cfg(any(feature = "dev", test))]
    pub(crate) fn reload(&mut self, file: usize, document: Document) {
        let document = Arc::new(document);
        self.files[file].document = Arc::clone(&document);
        for state in self.states.iter_mut().filter(|state| state.file == file) {
            state.refit(&document);
        }
    }

    /// Counts a frame handed off, after its layers drew.
    pub(crate) fn handed_off(&mut self) {
        self.frames += 1;
    }

    /// Forgets that a UI took the event, as a layer is about to be sent one.
    pub(crate) fn forget_consumed(&mut self) {
        self.consumed = false;
    }

    /// Whether a UI took the event since [`forget_consumed`](Self::forget_consumed).
    pub(crate) fn consumed(&self) -> bool {
        self.consumed
    }

    /// Whether the cursor is over what a UI draws ([`GameUi::pointer_over`]).
    ///
    /// Only a UI that takes input and drew in the last frame counts.
    pub(crate) fn pointer_over(
        &mut self,
        fonts: &mut Fonts,
        view: Option<Viewport>,
        cursor: Option<[f64; 2]>,
    ) -> bool {
        let Some(at) = cursor_on(view, cursor) else {
            return false;
        };
        let (units, frames) = (units(view), self.frames);
        self.states.iter_mut().any(|state| {
            state.takes_input(frames) && {
                state.lay_out(fonts, units);
                state.pointer_over(at)
            }
        })
    }

    /// The file named `asset` that a UI was added from, if one was.
    fn file_named(&self, asset: &str) -> Option<usize> {
        self.files.iter().position(|file| *file.asset == *asset)
    }

    /// Has each file named by asset ID take the path `path_of` now gives that ID, after a rename
    /// or move.
    #[cfg(feature = "dev")]
    pub(crate) fn follow(&mut self, path_of: impl Fn(&str) -> Option<Arc<str>>) {
        for file in &mut self.files {
            if let Some(path) = path_of(&file.asset) {
                file.path = path;
            }
        }
    }

    /// Has each UI that writes in `font` lay out again at its next draw, once the font is baked
    /// again.
    #[cfg(feature = "dev")]
    pub(crate) fn font_changed(&mut self, font: Font) {
        for state in &mut self.states {
            let writes = |node: &Node| node.font.as_ref().and_then(|font| font.handle);
            if state.nodes.iter().any(|node| writes(node) == Some(font)) {
                state.laid_for = None;
            }
        }
    }

    /// Has each image of `texture` fit `size`, the texture's pixels as read again.
    ///
    /// Each UI with such an image lays out again at its next draw.
    #[cfg(feature = "dev")]
    pub(crate) fn texture_resized(&mut self, texture: Texture, size: Vec2) {
        let shows = |node: &Node| {
            let shown = node.looks[0]
                .texture
                .as_ref()
                .and_then(|shown| shown.handle);
            node.kind == Kind::Image && shown == Some(texture)
        };
        for file in &mut self.files {
            if file.document.nodes.iter().any(shows) {
                let document = Arc::make_mut(&mut file.document);
                for node in document.nodes.iter_mut().filter(|node| shows(node)) {
                    node.natural = Some(size);
                }
            }
        }
        for state in &mut self.states {
            for node in state.nodes.iter_mut().filter(|node| shows(node)) {
                if node.natural != Some(size) {
                    node.natural = Some(size);
                    state.laid_for = None;
                }
            }
        }
    }

    /// How many files the UIs were added from.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn files(&self) -> usize {
        self.files.len()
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

    /// How many UIs the layers added.
    pub(super) fn count(&self) -> usize {
        self.states.len()
    }

    /// Whether `ui`'s layer added it as `name`.
    ///
    /// # Panics
    ///
    /// If `ui` is another context's.
    pub(super) fn is_named(&self, ui: GameUi, name: &str) -> bool {
        match self.states.get(ui.0 as usize) {
            Some(state) => state.name == name,
            None => panic!("{ui:?} is a UI of another context"),
        }
    }

    /// The names the layers added their UIs as, each once, in the order they came.
    pub(super) fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        for state in &self.states {
            if !names.contains(&&*state.name) {
                names.push(&state.name);
            }
        }
        names
    }

    /// Where the tool API's `press` clicks button or widget `node`, of the UI named `ui` if given.
    ///
    /// Returns the UI's name, and the middle of what shows of the node in `view`, in view pixels
    /// from its top left. The UI is laid out for `view` as the last frame handed it off, like
    /// [`GameUi::draw`].
    ///
    /// Fails, like gg-api's `press` says, with:
    ///
    /// - `ui.no_ui`: no UI named `ui`;
    /// - `ui.no_node`: no node named `node`; `ui.ambiguous_node`: several UIs have one;
    /// - `ui.wrong_kind`: a node that takes no focus;
    /// - `ui.no_input`: a UI that takes no input or didn't draw in the last frame;
    /// - `ui.hidden`: a node that doesn't show, or shows nothing within what clips it and the view;
    /// - `ui.disabled`: a disabled node.
    #[cfg(feature = "dev")]
    pub(crate) fn aim(
        &mut self,
        fonts: &mut Fonts,
        view: Option<Viewport>,
        ui: Option<&str>,
        node: &str,
    ) -> Result<(String, [f64; 2])> {
        if let Some(ui) = ui
            && !self.states.iter().any(|state| state.name == ui)
        {
            let message = format!("no UI is named `{ui}`; `ui` lists them");
            return Err(Error::new("ui.no_ui", message));
        }
        let mut having = (self.states.iter().enumerate())
            .filter(|(_, state)| ui.is_none_or(|ui| state.name == ui))
            .filter_map(|(at, state)| state.named(node).map(|i| (at, i)));
        let Some((at, i)) = having.next() else {
            let message = match ui {
                Some(ui) => format!("UI `{ui}` has no node named `{node}`"),
                None => format!("no UI has a node named `{node}`"),
            };
            return Err(Error::new("ui.no_node", message));
        };
        if let Some((also, _)) = having.next() {
            let (first, also) = (&self.states[at].name, &self.states[also].name);
            let message = format!(
                "UIs `{first}` and `{also}`, at least, have a node named `{node}`: give its UI"
            );
            return Err(Error::new("ui.ambiguous_node", message));
        }
        let frames = self.frames;
        let state = &mut self.states[at];
        let name = state.name.clone();
        let kind = state.nodes[i].kind;
        if !kind.focuses() {
            let message = format!(
                "node `{node}` of UI `{name}` is {}, which takes no click: press a button or a \
                 widget",
                kind.called()
            );
            return Err(Error::new("ui.wrong_kind", message));
        }
        let (Some(view), true) = (view, state.takes_input(frames)) else {
            let why = if state.input {
                "the last frame didn't draw it"
            } else {
                "its layer has it take none"
            };
            let message = format!("UI `{name}` takes no input: {why}");
            return Err(Error::new("ui.no_input", message));
        };
        let units = units(Some(view));
        state.lay_out(fonts, units);
        let rect = state.laid.rects[i];
        let clipped = state.laid.clips[i].map_or(rect, |clip| rect.within(clip));
        let shows = clipped.within(Rect {
            at: Vec2::ZERO,
            size: units,
        });
        if !state.laid.shown[i] || shows.size.cmple(Vec2::ZERO).any() {
            let message = format!(
                "node `{node}` of UI `{name}` doesn't show: it or a node above is hidden, or a \
                 list, a clipping container or the view's edge hides it"
            );
            return Err(Error::new("ui.hidden", message));
        }
        if state.nodes[i].disabled {
            let message = format!("node `{node}` of UI `{name}` is disabled");
            return Err(Error::new("ui.disabled", message));
        }
        let scale = f64::from(view.size[1]) / f64::from(CANVAS_HEIGHT);
        let middle = shows.middle();
        let at = [f64::from(middle.x) * scale, f64::from(middle.y) * scale];
        Ok((name, at))
    }

    /// Keeps what [`GameUi::event`] gives the layers from now until [`heard`](Self::heard), for
    /// the tool API's `press`.
    #[cfg(feature = "dev")]
    pub(crate) fn heed(&mut self) {
        self.heard = Some(Vec::new());
    }

    /// What [`GameUi::event`] gave the layers since [`heed`](Self::heed), as gg-api's
    /// `UiEvent`s. After this call it keeps no more.
    #[cfg(feature = "dev")]
    pub(crate) fn heard(&mut self) -> Vec<gg_api::UiEvent> {
        use gg_api::UiEventKind::{Back, Changed, Focused, Pressed};

        let heard = self.heard.take().unwrap_or_default();
        let events = heard.into_iter().map(|(ui, event)| {
            let (kind, node, value) = match event {
                UiEvent::Pressed(node) => (Pressed, Some(node), None),
                UiEvent::Focused(node) => (Focused, Some(node), None),
                UiEvent::Changed(node, value) => {
                    let value = match value {
                        UiValue::Number(number) => Some(gg_api::UiValue::Number(number)),
                        UiValue::On(on) => Some(gg_api::UiValue::On(on)),
                        UiValue::Choice(choice) => Some(gg_api::UiValue::Choice(choice)),
                        UiValue::Text(_) => None,
                    };
                    (Changed, Some(node), value)
                }
                UiEvent::Back => (Back, None, None),
            };
            gg_api::UiEvent {
                ui: self.states[ui.0 as usize].name.clone(),
                kind,
                node: node.as_deref().map(str::to_owned),
                value,
            }
        });
        events.collect()
    }

    /// Each UI as the tool API's `ui` lists it.
    ///
    /// Each UI is laid out for `view`, as the last frame handed it off, like [`GameUi::draw`].
    #[cfg(feature = "dev")]
    pub(crate) fn listed(&mut self, fonts: &mut Fonts, view: Option<Viewport>) -> gg_api::UiList {
        let units = units(view);
        let size = view.map_or([1920, 1080], |view| view.size);
        let scale = size[1] as f32 / CANVAS_HEIGHT;
        let Self {
            files,
            states,
            frames,
            ..
        } = self;
        let uis = states.iter_mut().map(|state| {
            state.lay_out(fonts, units);
            let file = &files[state.file];
            let nodes = (state.nodes.iter().enumerate()).map(|(i, node)| {
                // JSON can't carry a non-finite number. A file's numbers and node count are
                // bounded so none arises. If one did, the node would list as nothing at the
                // view's top left rather than break the answer.
                let finite = |units: f32| if units.is_finite() { units } else { 0.0 };
                let Rect { at, size } = state.laid.rects[i];
                let rect = [at.x, at.y, size.x, size.y].map(finite);
                let (text, value) = match &node.widget {
                    Widget::Slider { value, .. } => (None, Some(gg_api::UiValue::Number(*value))),
                    Widget::Toggle { on } => {
                        (Some(node.text.clone()), Some(gg_api::UiValue::On(*on)))
                    }
                    Widget::Dropdown {
                        options, choice, ..
                    } => (
                        Some(options[*choice].clone()),
                        Some(gg_api::UiValue::Choice(*choice)),
                    ),
                    Widget::Field { .. } | Widget::None => {
                        (node.kind.says().then(|| node.text.clone()), None)
                    }
                };
                gg_api::UiNode {
                    name: node.name.as_deref().map(str::to_owned),
                    kind: match node.kind {
                        Kind::Panel => gg_api::UiKind::Panel,
                        Kind::Text => gg_api::UiKind::Text,
                        Kind::Image => gg_api::UiKind::Image,
                        Kind::Button => gg_api::UiKind::Button,
                        Kind::Slider => gg_api::UiKind::Slider,
                        Kind::Toggle => gg_api::UiKind::Toggle,
                        Kind::Dropdown => gg_api::UiKind::Dropdown,
                        Kind::Field => gg_api::UiKind::Field,
                        Kind::Row => gg_api::UiKind::Row,
                        Kind::Column => gg_api::UiKind::Column,
                        Kind::Stack => gg_api::UiKind::Stack,
                        Kind::List => gg_api::UiKind::List,
                    },
                    parent: node.parent.map(|parent| parent as usize),
                    rect,
                    pixels: rect.map(|units| finite(units * scale)),
                    visible: state.laid.shown[i],
                    text,
                    value,
                    disabled: node.disabled,
                    focused: state.focused() == Some(i),
                    pressed: state.look(i) == PRESSED,
                    offset: node.offset.to_array().map(finite),
                }
            });
            gg_api::ListedUi {
                name: state.name.clone(),
                asset: file.asset.to_string(),
                path: file.path.to_string(),
                drawn: state.drawn.is_some_and(|drawn| drawn + 1 >= *frames),
                input: state.input,
                focus: (state.focused())
                    .and_then(|i| state.nodes[i].name.as_deref().map(str::to_owned)),
                nodes: nodes.collect(),
            }
        });
        gg_api::UiList {
            view: size,
            uis: uis.collect(),
        }
    }
}
