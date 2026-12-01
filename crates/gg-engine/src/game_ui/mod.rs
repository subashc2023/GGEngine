//! A game's UI from a `.ui` file under the asset root: a tree of named nodes.
//!
//! # The file
//!
//! The file is RON: `(focus: "play", nodes: [...])`. The optional `focus` names the node focused
//! when the UI is added. Each node is its kind with its fields in the kind's parentheses, like
//! `Button(name: "play", text: "PLAY")`. A left-out field takes its default. An optional field is
//! written as its value: `name: "play"` reads like `Some("play")`.
//!
//! The [`file`](mod@file) module holds the format's details:
//!
//! - `Fields` lists the fields.
//! - [`Kind::takes`] says which kinds take each field.
//! - [`parse`](file::parse) lists the refusals and their `ui.*` codes.
//! - Its constants are the limits and defaults.
//!
//! # Nodes
//!
//! - Leaves: panel, text, image.
//! - Focusable: button and the widgets (slider, toggle, drop-down, text field).
//! - Containers: row, column, stack, and list (a column that clips and scrolls).
//!
//! A text, or a button's text, breaks lines only at `\n`. It doesn't wrap to its node's width.
//!
//! # Use
//!
//! A layer adds a UI ([`Context::add_ui`]) and gets a [`GameUi`]. Each frame, the layer passes the
//! UI input ([`GameUi::event`] gives a [`UiEvent`]). The layer draws the UI on the view's canvas
//! ([`GameUi::draw`]), clipped where a list or clipping container says. The engine lays the UI out
//! again when its tree, texts or the view's size change.
//!
//! # Paint order and covering
//!
//! Nodes draw in file order, each over the ones before it. A node's children draw over it, and a
//! list's scroll bar draws over its children.
//!
//! A shown panel covers what drew before it:
//!
//! - The pointer doesn't reach a button or widget under the panel. The pointer means the cursor's
//!   hover, clicks and focus.
//! - A key or pad move of the focus skips a node the panel wholly covers.
//!
//! A panel drawn before a button, like its background or an earlier sibling, covers nothing of it.
//! Texts and images don't cover.
//!
//! # Hover and offsets
//!
//! [`GameUi::hovered`] names the button or widget under the cursor now. [`GameUi::focused`] keeps
//! the last one the cursor was over.
//!
//! [`GameUi::set_offset`] moves a node and its subtree from where layout put them, like a lifted
//! card or a shaken enemy. They draw and are found there, and nothing else moves.
//!
//! # State
//!
//! The focus, widgets' values and what code set of nodes belong to the run, not the world. Each
//! lockstep peer has its own, and none is hashed, snapshot or recorded. In development builds the
//! file is read again as it changes. Each node keeps, by name, what code and input set of it,
//! offsets included.
//!
//! What players press and change is input, though: the next tick reads it, and recordings and
//! peers carry it (the crate's `player_input` module).

mod draw;
mod file;
mod input;
mod layout;
mod scripted;
#[cfg(test)]
mod tests;
mod uis;
mod widgets;

use std::fmt::{self, Write as _};
use std::mem;
use std::sync::Arc;

use gg_core::math::{Vec2, Vec4};
use gg_core::{Error, Result};
use gg_renderer::{Shaders, Texture, Viewport};

use crate::canvas::{self, CANVAS_HEIGHT, Canvas};
use crate::font::Fonts;
use crate::player_input::PlayerInput;
use crate::{Align, Context, Event, Font, Input, TextStyle};

use draw::over;
pub(crate) use file::read;
use layout::{Laid, share};
pub(crate) use scripted::{Sets, UiSet};
pub(crate) use uis::Uis;

/// A UI that [`Context::add_ui`] added: its index among its context's UIs.
///
/// A layer drives it each frame with [`event`](Self::event) and [`draw`](Self::draw). The layer
/// sets its nodes' text, visibility and widgets' values by name. Its state belongs to the run (see
/// ARCHITECTURE.md's Events and layers).
///
/// Each method panics if the UI is another context's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GameUi(u32);

/// What input did to a UI, from [`GameUi::event`]. A choice that changes the game queues a command,
/// like other input does.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    /// The button of this name was pressed.
    ///
    /// A press is a click released over the button it went down on, or Enter, Space or a pad's
    /// South on the focused button. Enter or South on a text field also presses the field, so a
    /// game takes what's typed.
    Pressed(Arc<str>),
    /// The focus moved to the button or widget of this name.
    ///
    /// The focus moves by the arrows, a pad's D-pad or left stick, Tab or Shift+Tab, the cursor
    /// coming over the node, or a click on a text field. Meant for a move sound.
    Focused(Arc<str>),
    /// The widget of this name took this value from input: a slider stepped or dragged, a toggle
    /// pressed, a drop-down's choice stepped or chosen, or a text field typed into or cut.
    Changed(Arc<str>, UiValue),
    /// Back was asked for: Escape or a pad's East.
    Back,
}

/// What a widget holds. [`UiEvent::Changed`] gives it; [`GameUi::value`] and [`GameUi::set_value`]
/// read and set it.
#[derive(Clone, Debug, PartialEq)]
pub enum UiValue {
    /// A slider's value, from its `min` to its `max`.
    Number(f32),
    /// A toggle's value: whether it's on.
    On(bool),
    /// A drop-down's choice: its place among its options, from 0.
    Choice(usize),
    /// A text field's text.
    Text(String),
}

/// A UI's file as read: its nodes, each after its parent, and the node focused when added.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Document {
    pub(crate) nodes: Vec<Node>,
    pub(crate) focus: Option<u32>,
}

/// A node of a UI, as its file gives it and code and input change it. [`file`](mod@file) says
/// which kinds take which fields.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Node {
    pub(crate) name: Option<Arc<str>>,
    pub(crate) kind: Kind,
    /// The index just past its subtree among its UI's nodes. The nodes are in pre-order.
    pub(crate) end: u32,
    pub(crate) parent: Option<u32>,
    pub(crate) visible: bool,
    /// Whether it takes its room while hidden, drawing nothing, like a slot in a HUD's row does.
    pub(crate) keeps_room: bool,
    pub(crate) disabled: bool,
    /// Across, then down.
    pub(crate) size: [Size; 2],
    pub(crate) margin: Vec2,
    pub(crate) padding: Vec2,
    pub(crate) gap: f32,
    /// Where a container's children go, and a text's lines, across then down.
    pub(crate) align: [Align; 2],
    /// Where it goes in its parent instead of its parent's alignment, or where it goes in the view.
    pub(crate) anchor: Option<[Align; 2]>,
    /// What a text, button or toggle says, or what's typed in a text field.
    pub(crate) text: String,
    pub(crate) font: Option<Named<Font>>,
    /// Its text's em height, in canvas units.
    pub(crate) text_size: f32,
    /// Its rounded corners' reach, in canvas units, over a color without a texture.
    pub(crate) radius: f32,
    /// Its texture cut into nine, as `(fraction, units)`.
    ///
    /// Corners and edges are `fraction` of the texture in and drawn `units` wide. The rest
    /// stretches between them.
    pub(crate) slice: Option<(f32, f32)>,
    /// A button's or widget's looks: normal, focused, pressed, disabled. Other kinds use the first.
    pub(crate) looks: [Look; 4],
    /// An image's texture size in pixels, once known.
    pub(crate) natural: Option<Vec2>,
    /// What a slider, toggle, drop-down or text field holds.
    pub(crate) widget: Widget,
    /// The color of what's on, chosen or typed in a widget, and of a list's scroll bar.
    pub(crate) accent: Vec4,
    /// Whether it clips what's under it to its rectangle less its padding, like a list does.
    pub(crate) clips: bool,
    /// How far a list's children are scrolled up, in canvas units.
    ///
    /// The scroll belongs to the run. It's kept by name when the file is read again.
    pub(crate) scroll: f32,
    /// How far it and its subtree are moved from where layout put them, in canvas units (+Y down).
    ///
    /// They draw and are found there. Only code sets it, so a file's nodes have none. It's kept by
    /// name when the file is read again.
    pub(crate) offset: Vec2,
}

impl Node {
    /// Whether it takes room in its parent's layout: visible, or hidden keeping its room.
    fn takes_room(&self) -> bool {
        self.visible || self.keeps_room
    }

    /// How its text is drawn, in `color`.
    fn style(&self, color: Vec4) -> TextStyle {
        TextStyle {
            font: self.font.as_ref().and_then(|font| font.handle),
            size: self.text_size,
            color,
            align: self.align,
        }
    }
}

/// An asset a UI's file names, by asset ID or path from the asset root, and its handle once
/// loaded.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Named<T> {
    pub(crate) name: Arc<str>,
    pub(crate) handle: Option<T>,
}

/// How a panel, image, text or one state of a button or widget draws.
///
/// It holds the node's color, which tints its texture, and its text's color. Both are linear RGBA,
/// alpha not multiplied in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Look {
    pub(crate) color: Vec4,
    pub(crate) text: Vec4,
    pub(crate) texture: Option<Named<Texture>>,
}

/// A node's size along an axis, in canvas units: fixed, fit to its content, or its share of its
/// parent's room.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Size {
    Fixed(f32),
    Fit,
    Fill(f32),
}

/// What a node is.
///
/// A panel is a background behind its stacked children. A button is a panel holding its text.
/// Buttons and widgets (slider, toggle, drop-down, text field) take the focus. Widgets hold a
/// value. A list is a column that clips and scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Panel,
    Text,
    Image,
    Button,
    Slider,
    Toggle,
    Dropdown,
    Field,
    Row,
    Column,
    Stack,
    List,
}

impl Kind {
    /// Its name with an article, like refusals say it.
    fn called(self) -> &'static str {
        match self {
            Self::Panel => "a panel",
            Self::Text => "a text",
            Self::Image => "an image",
            Self::Button => "a button",
            Self::Slider => "a slider",
            Self::Toggle => "a toggle",
            Self::Dropdown => "a drop-down",
            Self::Field => "a text field",
            Self::Row => "a row",
            Self::Column => "a column",
            Self::Stack => "a stack",
            Self::List => "a list",
        }
    }

    /// Whether it has text: a text, button, toggle, or text field (what's typed).
    fn says(self) -> bool {
        matches!(self, Self::Text | Self::Button | Self::Toggle | Self::Field)
    }

    /// Whether it takes the focus: a button or a widget.
    fn focuses(self) -> bool {
        matches!(
            self,
            Self::Button | Self::Slider | Self::Toggle | Self::Dropdown | Self::Field
        )
    }
}

/// What a widget holds, except a text field's text, which is its node's.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Widget {
    /// For a node that isn't a widget.
    None,
    /// Its value, from `min` to `max`, and its step, 0 for none.
    Slider {
        min: f32,
        max: f32,
        step: f32,
        value: f32,
    },
    Toggle {
        on: bool,
    },
    /// Its options, the chosen one, and the color behind the open options.
    Dropdown {
        options: Vec<String>,
        choice: usize,
        backing: Vec4,
    },
    /// What it says while empty, and the most characters it holds.
    Field {
        hint: String,
        most: usize,
    },
}

/// How many texels across [`disc`] is.
const DISC: u32 = 64;

/// The texture each rounded corner shows a quarter of.
///
/// It is a white disc [`DISC`] texels across, its edge smoothed over a texel. Returns its size and
/// RGBA8 rows, top first.
pub(crate) fn disc() -> ([u32; 2], Vec<u8>) {
    let radius = DISC as f32 / 2.0;
    let mut pixels = Vec::with_capacity((DISC * DISC * 4) as usize);
    for y in 0..DISC {
        for x in 0..DISC {
            let at = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
            let inside = (radius - at.distance(Vec2::splat(radius)) + 0.5).clamp(0.0, 1.0);
            pixels.extend([255, 255, 255, (inside * 255.0).round() as u8]);
        }
    }
    ([DISC, DISC], pixels)
}

/// What [`Context::ui_parts`] lends to lay out, draw and take input with.
pub(crate) struct Parts<'a> {
    pub(crate) uis: &'a mut Uis,
    pub(crate) fonts: &'a mut Fonts,
    pub(crate) drawn: &'a mut canvas::Drawn,
    pub(crate) shaders: &'a mut Shaders,
    /// The game's view as the last frame handed it off, while it had an area.
    pub(crate) view: Option<Viewport>,
    pub(crate) input: &'a Input,
}

/// How a node is held pressed.
///
/// The mouse presses a button on release over it. While down, the mouse drags a slider or a text
/// field's selection. A key or pad button presses the node as the key or button goes down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    Mouse,
    Key,
    Pad,
}

/// Indices into a node's looks.
const FOCUSED: usize = 1;
const PRESSED: usize = 2;
const DISABLED: usize = 3;

/// What code set of a node, kept when its file is read again. Input setting a widget's value
/// counts too.
#[derive(Clone, Copy, Debug, Default)]
struct Set {
    text: bool,
    visible: bool,
    disabled: bool,
    value: bool,
    offset: bool,
}

/// The focused text field's caret and selection.
///
/// - The caret and the other end of its selection, as byte offsets at character boundaries. They
///   are equal when nothing is selected.
/// - How far its text is scrolled left so the caret shows.
/// - Where the caret and selection end lie along its text, in canvas units, as last drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Caret {
    at: usize,
    from: usize,
    scroll: f32,
    xs: [f32; 2],
}

/// The open drop-down: its node, the lit option, and whether the mouse went down on an option.
///
/// If the mouse went down on an option, a release over an option chooses that option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Open {
    node: usize,
    lit: usize,
    held: bool,
}

/// A UI a layer added: its nodes as code and input changed them, their layout, its focus and what
/// input holds.
#[cfg_attr(
    not(feature = "dev"),
    allow(dead_code, reason = "only development builds reload or list a UI")
)]
struct State {
    file: usize,
    /// What its layer named it.
    name: String,
    nodes: Vec<Node>,
    /// What code set of each node.
    set: Vec<Set>,
    laid: Laid,
    /// The view's size in canvas units at the last layout. `None` once its tree, texts, a list's
    /// scroll, or a font or texture it names, changed or reloaded since.
    laid_for: Option<Vec2>,
    /// Whether the nodes' offsets or layout changed since [`Laid::settle`] put the rectangles
    /// where they draw.
    unsettled: bool,
    /// The focused node, and the one its file names.
    focus: Option<usize>,
    file_focus: Option<usize>,
    pressed: Option<(usize, Press)>,
    /// The focusable node under the cursor at its last move, press or release.
    hovered: Option<usize>,
    caret: Caret,
    open: Option<Open>,
    input: bool,
    /// Whether the left stick is pushed far enough to step, until it's back near rest.
    ///
    /// A push steps once, however it wavers.
    pushed: bool,
    /// The frame that last drew it, as the number of frames handed off before it.
    drawn: Option<u64>,
    /// What Ctrl+C or Ctrl+X took from a text field, for the event to put on the OS's clipboard
    /// with [`Context::copy`].
    copied: Option<String>,
}

impl State {
    fn new(file: usize, name: &str, document: &Document) -> Self {
        let mut state = Self {
            file,
            name: name.to_owned(),
            nodes: document.nodes.clone(),
            set: vec![Set::default(); document.nodes.len()],
            laid: Laid::default(),
            laid_for: None,
            unsettled: true,
            focus: document.focus.map(|focus| focus as usize),
            file_focus: document.focus.map(|focus| focus as usize),
            pressed: None,
            hovered: None,
            caret: Caret::default(),
            open: None,
            input: true,
            pushed: false,
            drawn: None,
            copied: None,
        };
        state.reset_caret();
        state
    }

    /// Puts the caret at the end of the focused text field's text, if one has the focus.
    fn reset_caret(&mut self) {
        self.caret = Caret::default();
        if let Some(focus) = self.focus.filter(|&i| self.nodes[i].kind == Kind::Field) {
            let end = self.nodes[focus].text.len();
            (self.caret.at, self.caret.from) = (end, end);
        }
    }

    /// Takes the nodes of `document`, the UI's file read again.
    ///
    /// A node of the same name keeps these, where it still takes them:
    ///
    /// - What code set of its text, visibility or disabling.
    /// - A widget's value set by code or input.
    /// - The offset code set.
    /// - A list's scroll.
    ///
    /// The focus stays on the node of its name, else goes to the one the file names. The layout
    /// waits for the next frame.
    #[cfg(any(feature = "dev", test))]
    fn refit(&mut self, document: &Document) {
        let mut nodes = document.nodes.clone();
        let mut set = vec![Set::default(); nodes.len()];
        for (node, kept) in nodes.iter_mut().zip(&mut set) {
            let Some(was) = node.name.as_deref().and_then(|name| self.named(name)) else {
                continue;
            };
            let (old, had) = (&self.nodes[was], self.set[was]);
            if had.text && node.kind.says() && old.kind.says() {
                widgets::put_text(node, &old.text);
                kept.text = true;
            }
            if had.visible {
                node.visible = old.visible;
                kept.visible = true;
            }
            if had.disabled && node.kind.focuses() && old.kind.focuses() {
                node.disabled = old.disabled;
                kept.disabled = true;
            }
            if had.value {
                kept.value = widgets::keep_value(&mut node.widget, &old.widget);
            }
            if had.offset {
                node.offset = old.offset;
                kept.offset = true;
            }
            if node.kind == Kind::List && old.kind == Kind::List {
                node.scroll = old.scroll;
            }
        }
        let focused = self.focus.and_then(|focus| self.nodes[focus].name.clone());
        let focus = focused.and_then(|name| {
            (nodes.iter())
                .position(|node| node.kind.focuses() && node.name.as_deref() == Some(&*name))
        });
        self.file_focus = document.focus.map(|focus| focus as usize);
        self.focus = focus.or(self.file_focus);
        self.nodes = nodes;
        self.set = set;
        self.pressed = None;
        self.hovered = None;
        self.open = None;
        self.laid_for = None;
        self.unsettled = true;
        self.reset_caret();
    }

    /// The node named `name`, by linear scan.
    ///
    /// Ceiling: a UI of thousands of nodes with many set per frame. A name map would lift it.
    fn named(&self, name: &str) -> Option<usize> {
        (self.nodes.iter()).position(|node| node.name.as_deref() == Some(name))
    }

    /// The node named `name`, if `takes` accepts its kind. `what` is the thing set, for messages.
    ///
    /// Fails with `ui.no_node` for a name no node has, and `ui.wrong_kind` for another kind.
    fn settable(&self, name: &str, what: &str, takes: impl Fn(Kind) -> bool) -> Result<usize> {
        let ui = &self.name;
        let Some(found) = self.named(name) else {
            let message = format!("UI `{ui}` has no node named `{name}`");
            return Err(Error::new("ui.no_node", message));
        };
        let kind = self.nodes[found].kind;
        if !takes(kind) {
            let message = format!(
                "node `{name}` of UI `{ui}` is {}, which takes no {what}",
                kind.called()
            );
            return Err(Error::new("ui.wrong_kind", message));
        }
        Ok(found)
    }

    /// Lays the UI out for a view `view` units across and down ([`layout::lay_out`]).
    ///
    /// It skips the layout if the UI is already laid out for that view. Each shown list's scroll is
    /// kept within what it can scroll. A hidden list keeps its scroll for when it shows again.
    fn lay_out(&mut self, fonts: &mut Fonts, view: Vec2) {
        if self.laid_for != Some(view) {
            let _zone = gg_core::zone!("lay out a UI");
            layout::lay_out(&self.nodes, fonts, view, &mut self.laid);
            for i in 0..self.nodes.len() {
                if self.nodes[i].kind == Kind::List && self.laid.shown[i] {
                    let most = self.laid.most_scroll(&self.nodes, i);
                    self.nodes[i].scroll = self.nodes[i].scroll.min(most);
                }
            }
            self.laid_for = Some(view);
            self.unsettled = true;
        }
        // An offset moves what draws and is found, not the layout, so a layer may set one each
        // frame without laying out again.
        if self.unsettled {
            self.laid.settle(&self.nodes);
            self.unsettled = false;
        }
    }

    /// Whether node `i` shows: it and each node above it are visible.
    fn shows(&self, i: usize) -> bool {
        let mut at = Some(i);
        while let Some(node) = at {
            if !self.nodes[node].visible {
                return false;
            }
            at = self.nodes[node].parent.map(|parent| parent as usize);
        }
        true
    }

    /// Whether node `i` takes the focus: a button or a widget that shows and isn't disabled.
    fn focusable(&self, i: usize) -> bool {
        let node = &self.nodes[i];
        node.kind.focuses() && !node.disabled && self.shows(i)
    }

    /// The node with the focus, while it takes it.
    fn focused(&self) -> Option<usize> {
        self.focus.filter(|&focus| self.focusable(focus))
    }

    /// The text field with the focus, if one has it.
    fn typing(&self) -> Option<usize> {
        self.focused()
            .filter(|&focus| self.nodes[focus].kind == Kind::Field)
    }

    /// The name of node `i`. Every focusable node has one.
    fn name_of(&self, i: usize) -> Arc<str> {
        let name = self.nodes[i].name.clone();
        name.expect("a node that takes the focus has a name, as its file is checked")
    }

    /// Which of node `i`'s looks it shows: disabled, pressed (a drop-down while open), focused or
    /// normal. Non-focusable kinds show the first.
    fn look(&self, i: usize) -> usize {
        let node = &self.nodes[i];
        if !node.kind.focuses() {
            return 0;
        }
        let held = match self.pressed {
            Some((at, Press::Mouse)) => {
                at == i && (self.hovered == Some(i) || node.kind == Kind::Slider)
            }
            Some((at, Press::Key | Press::Pad)) => at == i,
            None => false,
        };
        if node.disabled {
            DISABLED
        } else if held || self.open.is_some_and(|open| open.node == i) {
            PRESSED
        } else if self.focus == Some(i) {
            FOCUSED
        } else {
            0
        }
    }
}

/// A view's size in canvas units: 1,080 down, and across by its aspect.
///
/// Before the first frame is handed off, the size is 1,920 by 1,080.
fn units(view: Option<Viewport>) -> Vec2 {
    view.map_or(Vec2::new(1920.0, CANVAS_HEIGHT), |view| {
        let [width, height] = view.size.map(|side| side as f32);
        Vec2::new(width / height * CANVAS_HEIGHT, CANVAS_HEIGHT)
    })
}

/// The cursor on `view`, in canvas units from the view's top left, +Y down.
///
/// The cursor is given in the main window's pixels. `None` outside the view, or without a view or
/// a cursor.
fn cursor_on(view: Option<Viewport>, cursor: Option<[f64; 2]>) -> Option<Vec2> {
    let view = view?;
    let [x, y] = cursor?;
    let [left, top] = view.origin.map(f64::from);
    let [width, height] = view.size.map(f64::from);
    let [x, y] = [x - left, y - top];
    if !((0.0..width).contains(&x) && (0.0..height).contains(&y)) {
        return None;
    }
    let scale = f64::from(CANVAS_HEIGHT) / height;
    Some(Vec2::new((x * scale) as f32, (y * scale) as f32))
}

impl GameUi {
    /// Applies `event` to the UI while the UI takes input.
    ///
    /// Each event does at most one thing and gives it back (`None` for nothing). The layer can then
    /// play a sound, queue a command or let the event go on down the stack.
    ///
    /// - Focus: the arrows, a pad's D-pad and left stick go to the nearest button or widget that
    ///   way. The stick moves once per push: the way it leans most past 0.6, until it's back under
    ///   0.3. Tab and Shift+Tab go to the next and previous node in file order, coming round, and
    ///   scroll it into view in its lists. The cursor over a button or widget focuses it, except
    ///   while a text field has the focus. With no focus, a move focuses the node the file names,
    ///   else the first.
    /// - A hidden node, a node under a hidden node, or a disabled node takes no focus or press.
    ///   What a list or clipping container hides takes no click.
    /// - A node that a panel drawn after it covers takes no cursor focus, click or wheel turn. A
    ///   key or pad move skips a node a panel wholly covers.
    /// - Enter, Space and a pad's South press the focused button, shown pressed until released.
    ///   With no focus, they focus a node. A click presses a button on release over the button it
    ///   went down on.
    /// - Escape and a pad's East are back.
    /// - Slider: left and right step to the next point of the grid of its steps from `min`.
    ///   Without a step, the grid is twentieths of its range. Past the grid's last point, they step
    ///   to `max`. Home and End set `min` and `max`. A click or drag sets the point nearest the
    ///   cursor, or `max`. A drag ends if the slider is hidden or disabled.
    /// - Drop-down: left and right step the choice. Enter, Space, South or a click open its options
    ///   over the rest. The open options take every event until closed. Up and down light an
    ///   option. Enter, Space, South or a click released over an option chooses it. Escape, East, a
    ///   click outside or Tab close the options unchanged.
    /// - Toggle: Enter, Space, South or a click flip it.
    /// - Text field: a click focuses it and puts the caret, and a drag selects. It takes typing at
    ///   the caret, replacing the selection, up to the characters it holds. The arrows move the
    ///   caret and Shift selects. Home, End, Ctrl+A, Backspace and Delete work. Enter or South
    ///   presses it.
    /// - The mouse's wheel scrolls the list under the cursor.
    ///
    /// A UI that takes input and drew in the last frame takes some events from the layers below
    /// the layer that sent the event. It takes them like that layer handling them:
    ///
    /// - The mouse's buttons and wheel over a button, widget or list
    ///   ([`pointer_over`](Self::pointer_over)), or anywhere while a drop-down is open. So a click
    ///   on a button isn't a click on the world behind it.
    /// - A button's release after a press the UI holds.
    /// - The keys and typed text, while a text field has the focus. So typing a name doesn't walk
    ///   the player.
    ///
    /// A layer that handles the event itself also sees it, and asks `pointer_over` on its own.
    ///
    /// The engine also queues each press and change as input for the next tick, naming the run's
    /// player. Scripts read it in that tick (docs/LUAU.md's A game's UI).
    pub fn event(self, cx: &mut Context, event: &Event<'_>) -> Option<UiEvent> {
        let player = cx.player().unwrap_or(0);
        let Parts {
            uis,
            fonts,
            view,
            input,
            ..
        } = cx.ui_parts();
        let frames = uis.frames;
        let state = uis.state(self);
        if !state.input {
            return None;
        }
        state.lay_out(fonts, units(view));
        let cursor = cursor_on(view, input.cursor());
        let takes = state.takes(event, cursor, frames);
        let done = state.event(event, cursor, input, fonts);
        let copied = state.copied.take();
        let input = (done.as_ref()).and_then(|done| as_player_input(&state.name, player, done));
        uis.consumed |= takes;
        #[cfg(feature = "dev")]
        if let (Some(heard), Some(done)) = (&mut uis.heard, &done) {
            heard.push((self, done.clone()));
        }
        if let Some(input) = input {
            cx.queue_input(input);
        }
        if let Some(copied) = copied {
            cx.copy(&copied);
        }
        done
    }

    /// Whether the cursor is over a shown button, widget or list, within what clips it, or
    /// anywhere while a drop-down's options are open.
    ///
    /// The layers below don't get the mouse's buttons and wheel there, so a game keeps its own
    /// clicks and aiming off it.
    ///
    /// `false` while the UI takes no input ([`set_input`](Self::set_input)), didn't draw in the
    /// last frame, or the cursor is outside the view. A panel, text or image isn't pointed at, so
    /// a HUD of them doesn't take the game's clicks. But a panel over a button, widget or list
    /// still has the pointer there. So a click on the node it covers isn't a click on the world
    /// behind. The UI is laid out for the view as the last frame handed it off.
    pub fn pointer_over(self, cx: &mut Context) -> bool {
        let Parts {
            uis,
            fonts,
            view,
            input,
            ..
        } = cx.ui_parts();
        let frames = uis.frames;
        let state = uis.state(self);
        if !state.takes_input(frames) {
            return false;
        }
        let Some(at) = cursor_on(view, input.cursor()) else {
            return false;
        };
        state.lay_out(fonts, units(view));
        state.pointer_over(at)
    }

    /// Draws the UI on the game's view's canvas this frame.
    ///
    /// The UI is laid out for the view as the last frame handed it off. It lays out again only
    /// when its tree, texts, a list's scroll, the view's size, or a font or texture it names
    /// changed or reloaded.
    ///
    /// Each top node is placed from the point of the view its anchor names, the middle by default.
    /// So a resize keeps the node there in the frame the resize comes in. Nodes under it draw in
    /// order over what's before, within what clips them. A button or widget draws in the look its
    /// state shows. Each node is moved by its [offset](Self::set_offset).
    /// An open drop-down's options draw over it all. The UI belongs to no entity, so a pick where
    /// it's on top finds none.
    pub fn draw(self, cx: &mut Context) {
        let _zone = gg_core::zone!("draw a UI");
        let Parts {
            uis,
            fonts,
            drawn,
            shaders,
            view,
            input,
        } = cx.ui_parts();
        let (disc, frames) = (uis.disc, uis.frames);
        let state = uis.state(self);
        let units = units(view);
        state.lay_out(fonts, units);
        state.fit_caret(fonts);
        state.drawn = Some(frames);
        let cursor = input.cursor();
        let origin_of = |state: &State, top: usize| {
            let anchor = state.nodes[top].anchor.unwrap_or([Align::Center; 2]);
            (
                anchor,
                units * Vec2::new(share(anchor[0]), share(anchor[1])),
            )
        };
        let mut top = 0;
        while top < state.nodes.len() {
            let end = state.nodes[top].end as usize;
            if state.laid.shown[top] {
                let (anchor, origin) = origin_of(state, top);
                let mut canvas = Canvas::new(drawn, fonts, shaders, anchor, view, cursor);
                for i in top..end {
                    if state.laid.shown[i] {
                        state.draw_node(i, &mut canvas, origin, disc);
                    }
                    state.draw_bars(i, &mut canvas, origin, disc);
                }
            }
            top = end;
        }
        if let Some(open) = state.open.filter(|open| state.focusable(open.node)) {
            let mut top = open.node;
            while let Some(parent) = state.nodes[top].parent {
                top = parent as usize;
            }
            let (anchor, origin) = origin_of(state, top);
            let mut canvas = Canvas::new(drawn, fonts, shaders, anchor, view, cursor);
            state.draw_options(open, &mut canvas, origin, disc);
        }
    }

    /// Has the text, button, toggle or text field named `name` say `text` from now on.
    ///
    /// The text is kept when the file is read again. The UI is laid out again at the next draw if
    /// the text changed. A text field takes the first line, up to the characters it holds, with its
    /// caret at the end. Setting what the node already says changes nothing, so a layer may set it
    /// each frame.
    ///
    /// Fails with `ui.no_node` for a name no node has, and `ui.wrong_kind` for a node that says
    /// nothing.
    pub fn set_text(self, cx: &mut Context, name: &str, text: &str) -> Result<()> {
        let state = cx.ui_parts().uis.state(self);
        let found = state.settable(name, "text", Kind::says)?;
        if widgets::put_text(&mut state.nodes[found], text) {
            state.laid_for = None;
            if state.focus == Some(found) {
                let end = state.nodes[found].text.len();
                (state.caret.at, state.caret.from) = (end, end);
            }
        }
        state.set[found].text = true;
        Ok(())
    }

    /// Like [`set_text`](Self::set_text), formatting `text`: `ui.set_text_fmt(cx, "score", score)`.
    ///
    /// It formats into a string the UIs keep, so setting a number each frame allocates nothing.
    ///
    /// Fails as `set_text` does.
    pub fn set_text_fmt(self, cx: &mut Context, name: &str, text: impl fmt::Display) -> Result<()> {
        let mut written = mem::take(&mut cx.ui_parts().uis.written);
        written.clear();
        write!(written, "{text}").expect("a string takes any text");
        let set = self.set_text(cx, name, &written);
        cx.ui_parts().uis.written = written;
        set
    }

    /// Shows or hides the node named `name` and what's under it from now on.
    ///
    /// The visibility is kept when the file is read again. A hidden node takes no room, unless its
    /// file gives it `keep_room: true`, like a HUD's slot does. A button or widget under it takes
    /// no focus or press.
    ///
    /// Fails with `ui.no_node` for a name no node has.
    pub fn set_visible(self, cx: &mut Context, name: &str, visible: bool) -> Result<()> {
        let state = cx.ui_parts().uis.state(self);
        let found = state.settable(name, "visibility", |_| true)?;
        if state.nodes[found].visible != visible {
            state.nodes[found].visible = visible;
            state.laid_for = None;
        }
        state.set[found].visible = true;
        Ok(())
    }

    /// Disables or enables the button or widget named `name` from now on.
    ///
    /// The setting is kept when the file is read again. A disabled node shows its disabled look and
    /// takes no focus or press.
    ///
    /// Fails with `ui.no_node` for a name no node has, and `ui.wrong_kind` for a node that takes no
    /// focus.
    pub fn set_disabled(self, cx: &mut Context, name: &str, disabled: bool) -> Result<()> {
        let state = cx.ui_parts().uis.state(self);
        let found = state.settable(name, "disabling", Kind::focuses)?;
        state.nodes[found].disabled = disabled;
        state.set[found].disabled = true;
        Ok(())
    }

    /// The name of the button or widget under the cursor now, enabled or not.
    ///
    /// `None` while the cursor is over none, or outside the view. Unlike
    /// [`focused`](Self::focused), which stays where the cursor was, it goes with the cursor.
    ///
    /// A shown node isn't under the cursor if a panel drawn after it covers it. Neither is what a
    /// list or clipping container hides. The cursor is where the last event left it. The node is
    /// where its [offset](Self::set_offset) puts it, so lifting a node by its hover moves the
    /// ground it's hovered on. A UI that takes no input ([`set_input`](Self::set_input)) still
    /// answers. The UI is laid out for the view as the last frame handed it off.
    pub fn hovered(self, cx: &mut Context) -> Option<Arc<str>> {
        let Parts {
            uis,
            fonts,
            view,
            input,
            ..
        } = cx.ui_parts();
        let state = uis.state(self);
        let at = cursor_on(view, input.cursor())?;
        state.lay_out(fonts, units(view));
        state.pointed_at(at).map(|hovered| state.name_of(hovered))
    }

    /// Moves the node named `name` and its subtree `offset` canvas units from where layout put
    /// them (+X right, +Y down).
    ///
    /// The offset holds from now on and is kept when the file is read again. The nodes draw there
    /// and the pointer finds them there. A clipping node's clip moves with it. Nothing else moves
    /// and nothing is laid out again, so a layer may set it each frame. Offsets add down the tree.
    /// Zero puts the node back.
    ///
    /// A node lifted by its hover moves out from under the cursor where the cursor no longer
    /// reaches it. So a game keeps its hit area apart from what it moves.
    ///
    /// Fails with `ui.no_node` for a name no node has, and `ui.bad_value` for an offset that isn't
    /// finite.
    pub fn set_offset(self, cx: &mut Context, name: &str, offset: Vec2) -> Result<()> {
        let state = cx.ui_parts().uis.state(self);
        let found = state.settable(name, "offset", |_| true)?;
        if !offset.is_finite() {
            let ui = &state.name;
            let message = format!("node `{name}` of UI `{ui}` can't take the offset {offset}");
            return Err(Error::new("ui.bad_value", message));
        }
        if state.nodes[found].offset != offset {
            state.nodes[found].offset = offset;
            state.unsettled = true;
        }
        state.set[found].offset = true;
        Ok(())
    }

    /// Has the UI take input or not ([`event`](Self::event)).
    ///
    /// A menu, for example, takes none while the game plays under it. The UI takes input when
    /// added. Turned off, it lets go of what it held pressed, closes a drop-down's options, and
    /// keeps its focus.
    pub fn set_input(self, cx: &mut Context, input: bool) {
        let state = cx.ui_parts().uis.state(self);
        state.input = input;
        if !input {
            (state.pressed, state.hovered, state.pushed) = (None, None, false);
            state.open = None;
        }
    }

    /// The name of the focused button or widget. `None` with no focus, or if the node was hidden or
    /// disabled since.
    pub fn focused(self, cx: &mut Context) -> Option<Arc<str>> {
        let state = cx.ui_parts().uis.state(self);
        state.focused().map(|focused| state.name_of(focused))
    }

    /// Moves the focus to the button or widget named `name`, like a game does when it shows a page
    /// of its menu.
    ///
    /// It scrolls the node into view in its lists, like a move by keys, and puts a text field's
    /// caret at the end. A hidden or disabled node takes the focus once shown and enabled. It gives
    /// no [`UiEvent::Focused`]; only input does.
    ///
    /// Fails with `ui.no_node` for a name no node has, and `ui.wrong_kind` for a node that takes no
    /// focus.
    pub fn set_focus(self, cx: &mut Context, name: &str) -> Result<()> {
        let Parts {
            uis, fonts, view, ..
        } = cx.ui_parts();
        let state = uis.state(self);
        let found = state.settable(name, "focus", Kind::focuses)?;
        state.lay_out(fonts, units(view));
        state.open = None;
        state.focus_to(found);
        Ok(())
    }

    /// What the widget named `name` holds.
    ///
    /// Fails with `ui.no_node` for a name no node has, and `ui.wrong_kind` for a node that's no
    /// widget.
    pub fn value(self, cx: &mut Context, name: &str) -> Result<UiValue> {
        let state = cx.ui_parts().uis.state(self);
        let found = state.settable(name, "value", widgets::holds)?;
        Ok(widgets::value_of(&state.nodes[found]).expect("a widget holds a value"))
    }

    /// Has the widget named `name` hold `value` from now on.
    ///
    /// The value is kept when the file is read again. A slider's number stays within its bounds. A
    /// text field's text is set like [`set_text`](Self::set_text) sets it. It gives no
    /// [`UiEvent::Changed`]; only input does, so a layer may set it each frame.
    ///
    /// Fails with `ui.no_node` for a name no node has, `ui.wrong_kind` for a node that's no widget,
    /// and `ui.bad_value` for another widget's kind of value, a number that isn't finite or a
    /// choice past its options.
    pub fn set_value(self, cx: &mut Context, name: &str, value: UiValue) -> Result<()> {
        let state = cx.ui_parts().uis.state(self);
        let found = state.settable(name, "value", widgets::holds)?;
        let text = match value {
            UiValue::Text(text) if matches!(state.nodes[found].widget, Widget::Field { .. }) => {
                text
            }
            value => {
                widgets::put_value(&mut state.nodes[found], &state.name, value)?;
                state.set[found].value = true;
                return Ok(());
            }
        };
        self.set_text(cx, name, &text)
    }
}

/// What `event`, which UI `ui` gave its layer, did for player `player` as input for the next
/// tick, if it pressed or changed a node.
///
/// A move of the focus and Back aren't input a tick reads.
fn as_player_input(ui: &str, player: u8, event: &UiEvent) -> Option<PlayerInput> {
    let (node, value) = match event {
        UiEvent::Pressed(node) => (node, None),
        UiEvent::Changed(node, value) => (node, Some(value)),
        UiEvent::Focused(_) | UiEvent::Back => return None,
    };
    let (ui, node) = (ui.to_owned(), node.to_string());
    Some(match value {
        None => PlayerInput::Pressed { player, ui, node },
        Some(&UiValue::Number(value)) => PlayerInput::Number {
            player,
            ui,
            node,
            value,
        },
        Some(&UiValue::On(value)) => PlayerInput::On {
            player,
            ui,
            node,
            value,
        },
        Some(&UiValue::Choice(value)) => PlayerInput::Choice {
            player,
            ui,
            node,
            value: u32::try_from(value).expect("fewer than 2³² options"),
        },
        Some(UiValue::Text(value)) => PlayerInput::Text {
            player,
            ui,
            node,
            value: value.clone(),
        },
    })
}
