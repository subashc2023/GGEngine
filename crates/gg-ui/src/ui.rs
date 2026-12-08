//! One UI: its file's tree, its data and its state, and the order of a frame's steps.

use std::sync::Arc;

use gg_core::math::Vec2;
use gg_core::{Error, Result};

use crate::data::{ListWriter, Model};
use crate::diag::{Diagnostic, Warnings};
use crate::host::{Ambient, By, Data, Frame, Input, Paint, Rect, SoundId, UiEvent, UiValue, Way};
use crate::input::{self, InputState};
use crate::inspect::{self, Inspected};
use crate::layout;
use crate::library::{FileId, Library};
use crate::motion::{self, MotionState};
use crate::node::{
    Dirty, Going, Kind, Leaving, Life, Measured, Node, Part, Role, Tree, Widget, hash,
};
use crate::paint;
use crate::style::{Event, Handles, Styling};
use crate::template::{Compiled, Values};
use crate::tree;
use crate::value::Set;

/// One UI: a file's tree, its data and its state.
///
/// Each frame, code sets the data, the host gives it input, then calls [`update`](Self::update) and
/// [`paint`](Self::paint).
#[derive(Debug)]
pub struct Ui(pub(crate) UiState);

/// A [`Ui`]'s body, which the steps of a frame share.
///
/// Indices of nodes here are into `tree`. A rebuild finds each node again by its identity.
#[derive(Debug)]
pub(crate) struct UiState {
    pub(crate) file: FileId,
    /// What `tree` was built from. The library may hold a later one, which the next rebuild takes.
    pub(crate) compiled: Arc<Compiled>,
    /// The library's revision as `compiled` was taken.
    pub(crate) revision: u64,
    /// The host's handles for `compiled`'s names.
    pub(crate) handles: Handles,

    pub(crate) tree: Tree,
    /// Where the next rebuild writes, keeping its room.
    pub(crate) spare: Tree,
    /// Each node's index in the tree before the last rebuild, `None` for one it made. `spare` is
    /// that tree until the next, so [`motion::rebuilt`] moves what it keeps by index.
    pub(crate) came: Vec<Option<u32>>,
    /// Copies of nodes gone from `tree`, until their `leave`s end. Its nodes keep the `base` they
    /// left from, and `target` is the look each left with. `going` has an entry for each, and
    /// `departures` says which are a subtree.
    pub(crate) leaving: Tree,
    pub(crate) going: Vec<Going>,
    pub(crate) departures: Vec<Leaving>,

    /// The data, as code set it.
    pub(crate) model: Model,
    pub(crate) motions: MotionState,
    pub(crate) input: InputState,

    pub(crate) focus: Option<u32>,
    /// The node that code gave the focus before the tree had it.
    pub(crate) wanted: Option<Arc<str>>,
    /// The control under the pointer.
    pub(crate) hover: Option<u32>,
    pub(crate) held: Option<Held>,
    pub(crate) open: Option<Open>,
    /// Where the pointer is, in canvas units from the view's top left.
    pub(crate) pointer: Option<Vec2>,
    /// What happened to nodes since motion last ran, for their pulses: a control, or a node
    /// outside every control whose text or value changed.
    pub(crate) pulses: Vec<(u32, Event)>,

    /// As the last update had them. `ambient` is the frame's from step 3 on, so step 2 sees what
    /// changed.
    pub(crate) ambient: Ambient,
    pub(crate) view: Vec2,
    pub(crate) pixel: f32,

    /// Set when a list's keys change, an `if` turns, or a drop-down opens or closes: the tree is
    /// built again.
    pub(crate) stale: bool,
    /// What of the whole tree is to be worked out again. A node's own is its `dirty`.
    pub(crate) dirty: Dirty,
    /// The last [`text_version`](crate::node::Node::text_version) given. A new text takes the next.
    pub(crate) texts: u32,

    /// Whether code shows it. A hidden UI keeps its focus.
    pub(crate) shown: bool,
    pub(crate) takes_input: bool,

    /// What the node being styled reads from data, kept for its room.
    pub(crate) own: Vec<Set>,
    /// The sounds that input asked for and the host hasn't taken.
    pub(crate) sounds: Vec<SoundId>,
    /// What a text field cut or copied and the host hasn't taken.
    pub(crate) copied: Option<String>,
    pub(crate) warnings: Warnings,
}

/// The control held pressed, and by what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) node: u32,
    pub(crate) by: HeldBy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeldBy {
    Pointer,
    Confirm(By),
}

/// The drop-down whose options are open. They take every input until they close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Open {
    pub(crate) node: u32,
    /// The option that confirm would choose.
    pub(crate) lit: u32,
    /// Whether the pointer went down on an option, so letting go over one chooses it.
    pub(crate) held: bool,
}

impl Ui {
    /// A UI of `file`, showing its data's defaults until code sets others.
    ///
    /// `name` is what warnings call it.
    pub fn new(library: &Library, file: FileId, name: &str) -> Self {
        let compiled = library.compiled(file).clone();
        Self(UiState {
            file,
            model: Model::new(&compiled.template),
            compiled,
            revision: library.revision(),
            handles: Handles::default(),
            tree: Tree::default(),
            spare: Tree::default(),
            came: Vec::new(),
            leaving: Tree::default(),
            going: Vec::new(),
            departures: Vec::new(),
            motions: MotionState::default(),
            input: InputState::default(),
            focus: None,
            wanted: None,
            hover: None,
            held: None,
            open: None,
            pointer: None,
            pulses: Vec::new(),
            ambient: Ambient::default(),
            view: Vec2::ZERO,
            pixel: 1.0,
            stale: true,
            dirty: Dirty::ALL,
            texts: 0,
            shown: true,
            takes_input: true,
            own: Vec::new(),
            sounds: Vec::new(),
            copied: None,
            warnings: Warnings::new(name, library.path(file)),
        })
    }

    /// Sets `name` of the file's `data`. The same value again changes nothing.
    ///
    /// A name the file doesn't declare warns `ui.unbound`, and a value of another type than its
    /// default warns `ui.wrong_type`, each once per name ([`warnings`](Self::warnings)).
    pub fn set<'a>(&mut self, name: &str, value: impl Into<Data<'a>>) {
        self.0.model.set(name, value.into(), &mut self.0.warnings);
    }

    /// [`set`](Self::set) with text written from `value`, which allocates nothing once its room has
    /// grown: `ui.set_fmt("clock", format_args!("{minutes}:{seconds:02}"))`.
    pub fn set_fmt(&mut self, name: &str, value: std::fmt::Arguments<'_>) {
        self.0.model.set_fmt(name, value, &mut self.0.warnings);
    }

    /// Writes the list `name` whole: give each item in order, then drop the writer.
    ///
    /// ```no_run
    /// # fn show(ui: &mut gg_ui::Ui, slots: &[(u32, String, u32)]) {
    /// let mut list = ui.list("slots");
    /// for (id, icon, count) in slots {
    ///     list.item(*id).set("icon", icon).set("count", *count);
    /// }
    /// # }
    /// ```
    ///
    /// The same keys in the same order change only values. Any other change builds the tree again,
    /// and each item's nodes keep their state by its key.
    pub fn list(&mut self, name: &str) -> ListWriter<'_> {
        self.0.model.list(name, &mut self.0.warnings)
    }

    /// Applies `input`. At most one event comes of it.
    ///
    /// A UI that's hidden or told to take no input takes none.
    pub fn input(&mut self, frame: &mut Frame<'_>, input: Input<'_>) -> Option<UiEvent> {
        if !self.0.listens() {
            return None;
        }
        self.0.catch_up(frame);
        input::apply(&mut self.0, frame, input)
    }

    /// The way that's held, if it's due again after `dt` more seconds: pass it to
    /// [`input`](Self::input) as a [`Move`](Input::Move) that repeats.
    pub fn repeat(&mut self, dt: f32) -> Option<Way> {
        input::repeat(&mut self.0, dt)
    }

    /// Brings everything up to now, `dt` seconds after the last time: the tree, its values, styles,
    /// motion and layout.
    ///
    /// It allocates nothing while only values change.
    pub fn update(&mut self, frame: &mut Frame<'_>, dt: f32) {
        let ui = &mut self.0;
        ui.catch_up(frame);
        {
            let _zone = gg_core::zone!("ui rebind");
            tree::rebind(ui, frame);
        }
        if ui.stale {
            ui.rebuild(frame);
        }
        if let Some(name) = ui.wanted.take()
            && let Ok(node) = ui.find(&name)
        {
            input::focus(ui, node);
        }
        let grown = ui.ambient.text_scale != frame.ambient.text_scale;
        ui.ambient = frame.ambient;
        input::states(ui);
        if grown {
            for node in &mut ui.tree.nodes {
                node.dirty |= Dirty::STYLE;
            }
        }
        ui.restyle();
        {
            let _zone = gg_core::zone!("ui motion");
            let moved = motion::step(ui, dt);
            ui.dirty |= moved;
            tree::sweep(ui);
        }
        if ui.view != frame.view || ui.dirty.has(Dirty::LAYOUT) {
            let _zone = gg_core::zone!("ui layout");
            layout::lay_out(&mut ui.tree, frame.measure, frame.view);
            (ui.view, ui.dirty) = (frame.view, ui.dirty | Dirty::PLACE);
        }
        ui.pixel = frame.pixel;
        motion::travel(ui, dt);
        layout::settle(&mut ui.tree, frame.pixel);
        layout::settle(&mut ui.leaving, frame.pixel);
        ui.dirty = Dirty::NONE;
    }

    /// Appends what the UI draws to `into`, as the last [`update`](Self::update) left it.
    pub fn paint(&self, into: &mut Paint) {
        let _zone = gg_core::zone!("ui paint");
        paint::paint(&self.0, into);
    }

    /// The sounds that input asked for since the last call.
    pub fn sounds(&mut self) -> impl Iterator<Item = SoundId> + '_ {
        self.0.sounds.drain(..)
    }

    /// What a text field cut or copied since the last call, for the clipboard.
    pub fn copied(&mut self) -> Option<String> {
        self.0.copied.take()
    }

    /// Shows the UI, its nodes entering, or hides it, its nodes leaving. It keeps its focus.
    pub fn show(&mut self, shown: bool) {
        self.0.shown = shown;
        if !shown {
            input::let_go(&mut self.0);
        }
    }

    /// What [`show`](Self::show) last said. A UI shows at first.
    pub fn shown(&self) -> bool {
        self.0.shown
    }

    /// Whether there's anything to draw: false once hidden and every `leave` has ended.
    pub fn showing(&self) -> bool {
        let ui = &self.0;
        let leaves = |life| matches!(life, Life::Leaving { .. });
        ui.shown || ui.tree.nodes.iter().any(|node| leaves(node.life)) || !ui.departures.is_empty()
    }

    /// Whether the UI takes input. It does until told otherwise.
    pub fn set_input(&mut self, input: bool) {
        self.0.takes_input = input;
        if !input {
            input::let_go(&mut self.0);
        }
    }

    /// Moves the focus to the button or widget `name`, scrolled into view, with no sound or event.
    ///
    /// Before the first update, or after a list was given new items, the focus moves at the next
    /// update, if the node is there then.
    ///
    /// # Errors
    ///
    /// - `ui.no_node`: no node has the name.
    /// - `ui.wrong_kind`: the node takes no focus.
    pub fn focus(&mut self, name: &str) -> Result<()> {
        let ui = &mut self.0;
        let found = ui.find(name);
        let behind = ui.stale || ui.model.stale();
        let base = name.split_once(':').map_or(name, |(base, _)| base);
        let kind = match &found {
            Ok(node) => Some(ui.tree.nodes[*node as usize].kind),
            Err(_) if behind => ui.compiled.template.kind_of(base),
            Err(_) => None,
        };
        if let Some(kind) = kind.filter(|kind| !kind.is_control()) {
            return Err(ui.wrong_kind(name, kind, "takes no focus"));
        }
        if behind && kind.is_some() {
            ui.wanted = Some(name.into());
            return Ok(());
        }
        let node = found?;
        input::focus(ui, node);
        Ok(())
    }

    /// The focused button's or widget's name.
    pub fn focused(&self) -> Option<&Arc<str>> {
        self.0.name_of(self.0.focus?)
    }

    /// The name of the button or widget under the pointer, disabled or not.
    pub fn hovered(&self) -> Option<&Arc<str>> {
        self.0.name_of(self.0.hover?)
    }

    /// Whether a text field has the focus, so keys type.
    pub fn typing(&self) -> bool {
        let ui = &self.0;
        let focus = ui.focus.and_then(|node| ui.tree.nodes.get(node as usize));
        focus.is_some_and(|node| node.kind == Kind::Field)
    }

    /// Whether the file has W, A, S and D move the focus.
    pub fn wasd(&self) -> bool {
        self.0.compiled.template.wasd
    }

    /// Whether `at` is over something a pointer works on: a button, a widget or a scroll, or
    /// anywhere while a drop-down is open.
    pub fn pointer_over(&self, at: Vec2) -> bool {
        input::pointer_over(&self.0, at)
    }

    /// Whether the UI takes `input` from what's below it.
    ///
    /// - Clicks and the wheel, over what [`pointer_over`](Self::pointer_over) says, and the release
    ///   of a click it holds.
    /// - Keys and text while a text field has the focus.
    pub fn takes(&self, input: &Input<'_>) -> bool {
        self.0.listens() && input::takes(&self.0, input)
    }

    /// What the widget `name` holds, as of the last update.
    ///
    /// # Errors
    ///
    /// - `ui.no_node`: no node has the name.
    /// - `ui.wrong_kind`: the node is no widget.
    pub fn value(&self, name: &str) -> Result<UiValue> {
        let node = self.0.find(name)?;
        let kind = self.0.tree.nodes[node as usize].kind;
        let value = self.0.value_of(node);
        value.ok_or_else(|| self.0.wrong_kind(name, kind, "holds no value"))
    }

    /// Where the node `name` is, in canvas units from the view's top left, if it shows.
    pub fn rect(&self, name: &str) -> Option<Rect> {
        let node = self.0.find(name).ok()? as usize;
        let shows = self.0.tree.nodes[node].shows;
        shows.then(|| self.0.tree.rects[node])
    }

    /// The tree and its data, for tools.
    pub fn inspect(&self) -> Inspected<'_> {
        inspect::inspect(&self.0)
    }

    /// What code set wrongly since the last call: `ui.unbound`, `ui.wrong_type`,
    /// `ui.duplicate_key` and `ui.too_many_nodes`. Each comes once.
    pub fn warnings(&mut self) -> impl Iterator<Item = Diagnostic> + '_ {
        self.0.warnings.take()
    }
}

impl UiState {
    /// Whether input reaches it.
    fn listens(&self) -> bool {
        self.shown && self.takes_input
    }

    /// Builds the tree if it's the first time, or if the library or a list changed since.
    fn catch_up(&mut self, frame: &mut Frame<'_>) {
        let changed = self.revision != frame.library.revision();
        if self.stale || changed || self.model.stale() {
            self.rebuild(frame);
        }
    }

    fn rebuild(&mut self, frame: &mut Frame<'_>) {
        let _zone = gg_core::zone!("ui rebuild");
        tree::rebuild(self, frame);
        if self.revision < frame.library.refreshed() {
            self.tree.measured.fill(Measured::default());
        }
        motion::rebuilt(self);
        self.revision = frame.library.revision();
        self.stale = false;
        self.dirty = Dirty::ALL;
    }

    /// Step 4: finds again what the styles of nodes whose states or bound properties changed give
    /// them.
    fn restyle(&mut self) {
        let _zone = gg_core::zone!("ui style");
        let model = std::mem::take(&mut self.model);
        self.style_all(&model);
        self.model = model;
    }

    /// Styles each node marked for it, with `values` for what they read.
    pub(crate) fn style_all(&mut self, values: &dyn Values) {
        let Self {
            compiled,
            handles,
            ambient,
            tree,
            own,
            dirty,
            ..
        } = self;
        let styling = Styling {
            sheet: &compiled.sheet,
            handles,
            ambient,
        };
        for (at, node) in tree.nodes.iter_mut().enumerate() {
            if !node.dirty.has(Dirty::STYLE) {
                continue;
            }
            node.dirty.clear(Dirty::STYLE);
            own.clear();
            let from = compiled.template.node(node.from);
            match node.role {
                Role::Written | Role::Highlight(_) => {
                    compiled.template.own(from, false, values, node.item, own);
                }
                Role::Part(Part::Label, _) => {
                    compiled.template.own(from, true, values, node.item, own);
                }
                Role::Part(..) => {}
            }
            let (look, boxed) = styling.resolve(node.kind, node.style, own, node.states);
            if boxed.case != tree.boxes[at].case {
                node.dirty |= Dirty::TEXT;
            }
            if boxed != tree.boxes[at] {
                *dirty |= Dirty::LAYOUT;
            }
            (tree.target[at], tree.boxes[at]) = (look, boxed);
        }
    }

    /// The node whose whole name is `name`.
    pub(crate) fn find(&self, name: &str) -> Result<u32> {
        let found = self.tree.by_name.get(&hash(name)).copied();
        let found = found.filter(|&at| self.name_of(at).is_some_and(|known| **known == *name));
        found.ok_or_else(|| {
            let message = format!("UI `{}` has no node named `{name}`", self.warnings.ui);
            Error::new("ui.no_node", message)
        })
    }

    pub(crate) fn name_of(&self, node: u32) -> Option<&Arc<str>> {
        self.tree.nodes.get(node as usize)?.name.as_ref()
    }

    fn wrong_kind(&self, name: &str, kind: Kind, why: &str) -> Error {
        let (kind, ui) = (kind.name(), &self.warnings.ui);
        let message = format!("node `{name}` of UI `{ui}` is a `{kind}`, which {why}");
        Error::new("ui.wrong_kind", message)
    }

    /// What widget `node` holds. `None` for what's no widget.
    pub(crate) fn value_of(&self, node: u32) -> Option<UiValue> {
        let tree = &self.tree;
        let at = node as usize;
        Some(match &tree.nodes[at].widget {
            Widget::Slider { value, .. } => UiValue::Number(*value),
            Widget::Toggle { on } => UiValue::On(*on),
            Widget::Choice { choice, .. } => UiValue::Choice(*choice as usize),
            Widget::Field { .. } => {
                let inside = at + 1..tree.nodes[at].end as usize;
                let label = |node: &&Node| {
                    node.role == Role::Part(Part::Label, 0) && node.control == Some(at as u32)
                };
                let typed = tree.nodes[inside].iter().find(label);
                let range = typed.map_or(0..0, |typed| typed.text.clone());
                let typed = &tree.text[range.start as usize..range.end as usize];
                UiValue::Text(typed.to_owned())
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests;
