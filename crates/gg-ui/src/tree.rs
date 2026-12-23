//! Builds a UI's tree from its template and data, and keeps it in step with the data.
//!
//! - A **rebuild** ([`rebuild`]) makes every node again, into the spare tree, and carries each
//!   one's state by its identity. It runs when the file, a list's keys or an `if` changed.
//! - A **rebind** ([`rebind`]) works out again only what reads a value that moved. It allocates
//!   nothing once its buffers have grown.
//!
//! # Whose value a widget shows
//!
//! A widget whose value is written out, or left out, holds its own across rebuilds and reloads. One
//! whose value is bound shows the data's, by these rules:
//!
//! 1. What input gives it goes into the data ([`Template::written`]), as if code had set it there.
//!    So all that reads the name follows with the widget, and code that sets the old value puts it
//!    back. A list is set whole, so writing it again with the old value does too.
//! 2. What's bound to a test can't be written, and a slider whose steps are code's isn't. After
//!    input ([`touched`]) it shows the player's value until code sets a slot it reads, the same
//!    value as before or another. A slot set before the input, though in the same frame, puts
//!    nothing back.
//! 3. While the pointer holds the widget, nothing puts it back. Let go, it shows what rules 1 and 2
//!    say.
//!
//! The third keeps a dragged slider from jumping between the pointer and the data: whether code
//! sets the old value each frame, the player's a frame late, or one that moves by itself, such as
//! how far a song has played.

mod build;
mod edit;
mod leave;

use std::mem;
use std::ops::Range;
use std::sync::Arc;

use gg_core::math::Vec2;

use crate::data::{Model, crowded, reserve};
use crate::host::{Assets, Data, Device, Frame, Legend, Prompt};
use crate::layout::said;
use crate::node::{Dirty, IdentMap, Kind, Node, Part, Role, States, Tree, Widget, hash, mix};
use crate::template::{Does, Expr, ExprId, Template, TemplateNode};
use crate::ui::{HeldBy, UiState};
use crate::widgets::{self, PartNode};

use edit::Editor;

/// The most nodes a tree has, and the most that leave at once.
const MOST_NODES: usize = 65_536;

/// Defense-in-depth step cap when walking a compiled expression tree.
const MOST_EXPR_STEPS: usize = 8192;

/// What binding keeps of a tree: which nodes read what.
#[derive(Debug, Default)]
pub(crate) struct Binds {
    /// What reads data: those of the first slot, then of the second, and so on.
    reads: Vec<Read>,
    /// Where each slot's start in `reads`, then where the last's end.
    starts: Vec<u32>,
    /// What reads data, in the tree's order, before a rebuild sorts it into `reads`.
    found: Vec<Read>,
    /// The `if`s reached, and how each turned.
    branches: Vec<Branch>,
    /// What each of [`Tree::options`] says.
    options: Vec<OptionFrom>,
    /// Where the options are that several widgets have in common, by what they say.
    shared: IdentMap,
    /// The parts of prompts, by node, each with its range of `prompted`: what the host says, for
    /// those that it's for.
    prompts: Vec<(u32, Range<u32>)>,
    prompted: String,
    /// The bound widgets that show the player's value, by node.
    touched: Vec<Touched>,
    /// The nodes that watch data, each with the [`mark`](Reader::mark) of what it last was.
    watched: Vec<(u32, u64)>,
    /// The model's clock when the tree last followed it.
    pub(crate) seen: u64,
    /// Whether the UI was shown then.
    shown: bool,
    /// The bytes of [`Tree::text`] that are no node's and no option's.
    dead: usize,
    /// Where the text is written whole again, and swapped.
    spare: String,
    /// A text being worked out, before and after its case. Kept for their room.
    raw: String,
    cased: String,
    /// Whether the tree has been laid out since it was built.
    drawn: bool,
    /// Of the leaving tree: what each departure is in, by identity, `None` for the view.
    homes: Vec<Option<u64>>,
    /// Of the leaving tree, kept for their room: departures being placed, and where nodes go as
    /// others are swept.
    placed: Vec<leave::Placed>,
    swept: Vec<u32>,
}

/// Something that reads a slot, or a field of an item of the slot's list.
#[derive(Clone, Copy, Debug)]
struct Read {
    slot: u16,
    /// The field and the item, for a list.
    of: Option<(u16, u32)>,
    what: What,
    /// The node, or for an option or a branch its place among those.
    at: u32,
}

/// What of a node a value changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    /// Properties of its style.
    Style,
    Text,
    Show,
    /// Its flags, `disabled` or `selected`.
    States,
    /// What its [`Widget`] holds.
    Widget,
    Option,
    Prompt,
    Branch,
    /// What its `pulse change` answers to.
    Watch,
}

#[derive(Clone, Copy, Debug)]
struct Branch {
    test: ExprId,
    item: Option<u32>,
    held: bool,
}

#[derive(Clone, Copy, Debug)]
enum OptionFrom {
    Text(ExprId, Option<u32>),
    Field { list: u16, item: u32, field: u16 },
}

/// A bound widget that the player changed, and code hasn't answered yet.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Touched {
    node: u32,
    /// The model's clock then. The data's value comes back once its slot is set later than this.
    since: u64,
}

impl Binds {
    /// Empties it for a rebuild, and keeps its room.
    fn clear(&mut self) {
        self.reads.clear();
        self.starts.clear();
        self.found.clear();
        self.branches.clear();
        self.options.clear();
        self.shared.clear();
        self.prompts.clear();
        self.prompted.clear();
        self.touched.clear();
        self.watched.clear();
        self.dead = 0;
        self.drawn = false;
        self.homes.clear();
    }

    /// What the host says for `node`, a part of a prompt.
    pub(crate) fn legend(&self, node: u32) -> &str {
        match self.prompts.binary_search_by_key(&node, |(at, _)| *at) {
            Ok(found) => {
                let said = &self.prompts[found].1;
                &self.prompted[said.start as usize..said.end as usize]
            }
            Err(_) => "",
        }
    }

    fn touched(&self, node: u32) -> Option<Touched> {
        let at = self.touched.binary_search_by_key(&node, |known| known.node);
        at.ok().map(|at| self.touched[at])
    }

    /// What the data that `node` watches was, if it watches any.
    fn watched(&self, node: u32) -> Option<u64> {
        let at = self.watched.binary_search_by_key(&node, |(node, _)| *node);
        at.ok().map(|at| self.watched[at].1)
    }

    /// Puts the reads in order of their slots. Each slot's stay in the tree's order.
    fn sort(&mut self, slots: usize) {
        self.starts.clear();
        self.starts.resize(slots + 1, 0);
        for read in &self.found {
            self.starts[read.slot as usize] += 1;
        }
        let mut past = 0;
        for start in &mut self.starts {
            past += *start;
            *start = past;
        }
        self.reads.clone_from(&self.found);
        for read in self.found.iter().rev() {
            let start = &mut self.starts[read.slot as usize];
            *start -= 1;
            self.reads[*start as usize] = *read;
        }
        self.found.clear();
    }
}

/// Empties `tree` for a rebuild, and keeps its room.
fn clear(tree: &mut Tree) {
    tree.nodes.clear();
    tree.target.clear();
    tree.shown.clear();
    tree.boxes.clear();
    tree.base.clear();
    tree.was.clear();
    tree.glide.clear();
    tree.rects.clear();
    tree.clips.clear();
    tree.scales.clear();
    tree.opacities.clear();
    tree.text.clear();
    tree.wrapped.clear();
    tree.lines.clear();
    tree.soft_breaks.clear();
    tree.line_soft.clear();
    tree.measured.clear();
    tree.options.clear();
    tree.highlights.clear();
    tree.by_ident.clear();
    tree.by_name.clear();
    tree.binds.clear();
}

/// Where the node at `at` of `old` is in `new`, the tree built after it.
fn now(old: &Tree, new: &Tree, at: u32) -> Option<u32> {
    let ident = old.nodes.get(at as usize)?.ident;
    new.by_ident.get(&ident).copied()
}

/// Step 1: builds the tree again into the spare one, carries state by identity, and swaps them.
///
/// - If the library's revision moved, it takes the file's compiled template from it, with the
///   data's values by name, and finds the host's handles
///   ([`Handles::find`](crate::style::Handles::find)).
/// - A kept node keeps its `life`, its looks, its text's measure and what it holds. A new one is
///   [`Gone`](crate::node::Life::Gone), which motion has enter.
/// - A node kept with another kind keeps all of that but what it holds.
/// - An open drop-down's options are the tree's last nodes, under no other
///   ([`widgets::OPTIONS`]).
/// - An old node with no match is copied to [`UiState::leaving`] with everything under it, if
///   anything there has a `leave` to run.
/// - Indices that [`UiState`] holds are found again, and [`UiState::came`] says where each node
///   was. The focus, the hover, what's held and what's open end with their node.
/// - A second node of one name isn't made, nor what's in it, and warns `ui.duplicate_name`. Items
///   past what a tree holds aren't either, and warn `ui.too_many_nodes`.
/// - Every node is marked for its style.
pub(crate) fn rebuild(ui: &mut UiState, frame: &mut Frame<'_>) {
    let latest = frame.library.compiled(ui.file);
    let before = ui.compiled.clone();
    let reloaded = !Arc::ptr_eq(latest, &before);
    if reloaded {
        ui.compiled = latest.clone();
        ui.model.adopt(&ui.compiled.template);
        ui.warnings.forget();
    }
    // A UI not built yet has no handles.
    let first = ui.tree.nodes.is_empty();
    let handles = (first || ui.revision != frame.library.revision()).then(|| {
        let before = mem::take(&mut ui.handles);
        ui.handles.find(&ui.compiled.sheet, frame.assets);
        before
    });
    build::build(ui, frame, reloaded);
    // What leaves goes by the styles it had.
    let compiled = mem::replace(&mut ui.compiled, before);
    let found = handles.map(|before| mem::replace(&mut ui.handles, before));
    leave::depart(ui);
    // Layout goes by a node's place, so it's right of those that didn't move until it runs again.
    mem::swap(&mut ui.spare.laid, &mut ui.tree.laid);
    ui.compiled = compiled;
    if let Some(found) = found {
        ui.handles = found;
    }
    let (old, new) = (&ui.tree, &ui.spare);
    let control = |at: u32| {
        let at = now(old, new, at)?;
        new.nodes[at as usize].kind.is_control().then_some(at)
    };
    ui.focus = ui.focus.and_then(control);
    ui.hover = ui.hover.and_then(control);
    ui.held = ui.held.and_then(|mut held| {
        let kind = |tree: &Tree, at: u32| tree.nodes.get(at as usize).map(|node| node.kind);
        let was = kind(old, held.node);
        // A control, or a scroll by its bar.
        held.node = now(old, new, held.node)?;
        (was == kind(new, held.node)).then_some(held)
    });
    mem::swap(&mut ui.tree, &mut ui.spare);
    ui.model.built();
}

/// Step 2: works out again what reads a slot that moved, and marks the nodes it changes.
///
/// - What code set that the file doesn't take is warned of now ([`Model::tell`]).
/// - An `if` that turned sets [`UiState::stale`], and the tree is built again before step 3.
/// - A text or a bar's value that changed outside every control adds a change to
///   [`UiState::pulses`]. So does a control's value that the data changed, for the control.
/// - What the player gave a widget is in the data by now, where [the
///   rules](self#whose-value-a-widget-shows) say.
/// - Prompts' texts follow the frame's device and bindings, which `UiState::ambient` doesn't have
///   yet.
/// - Each node's `shows` follows its `show`, those above it, and [`UiState::shown`].
/// - A change of a flag, `disabled`, `selected` or a toggle's value reaches the states of the node,
///   its parts and, for a control, the nodes in it. Those whose style heeds it are marked for it.
pub(crate) fn rebind(ui: &mut UiState, frame: &mut Frame<'_>) {
    ui.model.tell(&mut ui.warnings);
    let prompts =
        ui.ambient.device != frame.ambient.device || ui.ambient.bindings != frame.ambient.bindings;
    let binds = &ui.tree.binds;
    let still = binds.seen == ui.model.clock() && binds.shown == ui.shown;
    // A widget let go may take the data's value though nothing was set since the last time.
    if still && !prompts && binds.touched.is_empty() {
        return;
    }
    let compiled = ui.compiled.clone();
    ui.stale |= Editor::new(ui, &compiled).follow(frame, prompts);
    compact(&mut ui.tree);
}

/// Whether an `if` of the built tree turns another way under the model as it is now.
pub(crate) fn turned(ui: &UiState) -> bool {
    let binds = &ui.tree.binds;
    if binds.seen == ui.model.clock() {
        return false;
    }
    let template = &ui.compiled.template;
    binds
        .branches
        .iter()
        .any(|branch| template.flag(branch.test, &ui.model, branch.item) != branch.held)
}

/// Whether a slot that moved since the last rebind changes `show` or `disabled` on a built node.
pub(crate) fn reshown(ui: &UiState) -> bool {
    let binds = &ui.tree.binds;
    let since = binds.seen;
    let slots = ui.compiled.template.slots.len();
    if since == ui.model.clock() || binds.starts.len() <= slots {
        return false;
    }
    (0..slots as u16).any(|slot| {
        ui.model.moved(slot) > since
            && binds.reads
                [binds.starts[slot as usize] as usize..binds.starts[slot as usize + 1] as usize]
                .iter()
                .any(|read| matches!(read.what, What::Show | What::States))
    })
}

/// Called by input as it changes what widget `node` holds.
///
/// The parts that show the value in text take it: a stepper's, a drop-down's. If the value is bound
/// to a name, the data takes it too, and the next [`rebind`] works out again what reads that. See
/// [the rules](self#whose-value-a-widget-shows).
pub(crate) fn touched(ui: &mut UiState, node: u32) {
    let compiled = ui.compiled.clone();
    write_back(ui, &compiled.template, node);
    let since = ui.model.clock();
    let mut editor = Editor::new(ui, &compiled);
    editor.chosen(node);
    editor.states(node);
    if editor.bound(node) {
        let touched = &mut ui.tree.binds.touched;
        match touched.binary_search_by_key(&node, |known| known.node) {
            Ok(at) => touched[at].since = since,
            Err(at) => touched.insert(at, Touched { node, since }),
        }
    }
    compact(&mut ui.tree);
}

/// Puts what widget `node` holds in the data it's bound to, if that can be written.
fn write_back(ui: &mut UiState, template: &Template, node: u32) {
    let Node { from, item, .. } = ui.tree.nodes[node as usize];
    let Some(written) = template.written(template.node(from)) else {
        return;
    };
    let Some(value) = ui.value_of(node) else {
        return;
    };
    let of = written.field.zip(item);
    let value = match Data::from(&value) {
        Data::Flag(on) => Data::Flag(on != written.not),
        value => value,
    };
    if written.field.is_some() == of.is_some() {
        ui.model.write(written.slot, of, value);
    }
}

/// Gives `node` the text `text`, as it's to draw, and marks the tree for layout.
///
/// Input calls it for what's typed, on the field's [`Label`](crate::node::Part::Label). The same
/// text again changes nothing.
///
/// It's written where the old text was if it fits, else at the end. Once more of the tree's text is
/// nobody's than somebody's, it's all written again. So it stays within a few times what's shown.
pub(crate) fn put_text(ui: &mut UiState, node: u32, text: &str) {
    let compiled = ui.compiled.clone();
    Editor::new(ui, &compiled).put(node, text);
    compact(&mut ui.tree);
}

/// After step 4: writes again the texts whose case their style changed, before layout reads them.
pub(crate) fn recase(ui: &mut UiState) {
    let recased = |node: &Node| node.dirty.has(Dirty::TEXT);
    if !ui.tree.nodes.iter().any(recased) {
        return;
    }
    let compiled = ui.compiled.clone();
    let mut editor = Editor::new(ui, &compiled);
    for at in 0..editor.tree.nodes.len() {
        if recased(&editor.tree.nodes[at]) {
            editor.tree.nodes[at].dirty.clear(Dirty::TEXT);
            editor.text(at as u32);
        }
    }
    compact(&mut ui.tree);
}

/// Drops the subtrees whose `leave`s have ended ([`Leaving::done`](crate::node::Leaving)).
pub(crate) fn sweep(ui: &mut UiState) {
    // Layout and where things draw come next, every frame.
    ui.tree.binds.drawn = true;
    leave::sweep(ui);
}

/// Writes the tree's text whole again if too much of it is nobody's.
fn compact(tree: &mut Tree) {
    let Tree {
        nodes,
        text,
        options,
        binds,
        ..
    } = tree;
    if !crowded(text.len(), binds.dead) {
        return;
    }
    let live = text.len() - binds.dead;
    binds.spare.clear();
    reserve(&mut binds.spare, live);
    let texts = nodes.iter_mut().map(|node| &mut node.text);
    pack(text, &mut binds.spare, texts.chain(options));
    binds.dead = 0;
}

/// Leaves in `text` only what's at `ranges`, one after another, by way of `spare`.
fn pack<'a>(
    text: &mut String,
    spare: &mut String,
    ranges: impl Iterator<Item = &'a mut Range<u32>>,
) {
    spare.clear();
    for range in ranges {
        *range = append(spare, &text[range.start as usize..range.end as usize]);
    }
    mem::swap(text, spare);
}

/// Appends `text` to `into`, and gives where it is.
fn append(into: &mut String, text: &str) -> Range<u32> {
    let start = into.len() as u32;
    into.push_str(text);
    start..into.len() as u32
}

/// The top of an open drop-down's options: the tree's last node under no other, if that's what it
/// is.
fn popup(tree: &Tree) -> Option<u32> {
    let mut at = tree.nodes.len().checked_sub(1)?;
    while let Some(parent) = tree.nodes[at].parent {
        at = parent as usize;
    }
    matches!(tree.nodes[at].role, Role::Part(Part::Options, _)).then_some(at as u32)
}

/// Where the widget held by the pointer is. Nothing but input changes its value.
fn dragged(ui: &UiState) -> Option<u32> {
    let held = ui.held.filter(|held| held.by == HeldBy::Pointer);
    held.map(|held| held.node)
}

/// What a node's bound value was, for [`Reader::widget`].
struct Was<'a> {
    widget: &'a Widget,
    /// Whether the player's value shows, though the data's is another.
    players: bool,
    /// The model's clock when it last followed the data.
    since: u64,
}

/// Reads a file's expressions from the data.
#[derive(Clone, Copy)]
struct Reader<'a> {
    template: &'a Template,
    model: &'a Model,
}

impl Reader<'_> {
    /// Gives `visit` each slot that `expr` reads for a node of item `item`, and for a list's the
    /// field. An item's key has none: the tree is built again when one changes.
    fn each(
        &self,
        expr: ExprId,
        item: Option<u32>,
        visit: &mut dyn FnMut(u16, Option<(u16, u32)>),
    ) {
        let mut left = MOST_EXPR_STEPS;
        self.each_bounded(expr, item, &mut left, visit);
    }

    fn each_bounded(
        &self,
        expr: ExprId,
        item: Option<u32>,
        left: &mut usize,
        visit: &mut dyn FnMut(u16, Option<(u16, u32)>),
    ) {
        if *left == 0 {
            return;
        }
        *left -= 1;
        match self.template.expr(expr) {
            Expr::Const(_) | Expr::Key { .. } => {}
            Expr::Slot(slot) | Expr::Count(slot) => visit(*slot, None),
            Expr::Field { list, field } => {
                visit(*list, Some((*field, item.unwrap_or_default())));
            }
            Expr::Said(pieces) => {
                for (piece, _) in self.template.pieces(pieces) {
                    if *left == 0 {
                        break;
                    }
                    self.each_bounded(*piece, item, left, visit);
                }
            }
            Expr::Not(of) => self.each_bounded(*of, item, left, visit),
            Expr::Test(_, a, b) => {
                self.each_bounded(*a, item, left, visit);
                self.each_bounded(*b, item, left, visit);
            }
        }
    }

    /// Whether `expr` reads the item of the `for` around it.
    fn reads_item(&self, expr: ExprId) -> bool {
        let mut left = MOST_EXPR_STEPS;
        self.reads_item_bounded(expr, &mut left)
    }

    fn reads_item_bounded(&self, expr: ExprId, left: &mut usize) -> bool {
        if *left == 0 {
            return false;
        }
        *left -= 1;
        match self.template.expr(expr) {
            Expr::Const(_) | Expr::Slot(_) | Expr::Count(_) => false,
            Expr::Field { .. } | Expr::Key { .. } => true,
            Expr::Said(pieces) => {
                let mut pieces = self.template.pieces(pieces).iter();
                pieces.any(|(piece, _)| self.reads_item_bounded(*piece, left))
            }
            Expr::Not(of) => self.reads_item_bounded(*of, left),
            Expr::Test(_, a, b) => {
                self.reads_item_bounded(*a, left) || self.reads_item_bounded(*b, left)
            }
        }
    }

    /// Whether what `expr` reads moved since `since`.
    fn moved(&self, expr: ExprId, item: Option<u32>, since: u64) -> bool {
        let mut moved = false;
        self.each(expr, item, &mut |slot, of| {
            let at = match of {
                Some((field, item)) => self.model.field_moved(slot, item, field),
                None => self.model.moved(slot),
            };
            moved |= at > since;
        });
        moved
    }

    /// Whether code set a slot that `expr` reads since `since`, the same value or not.
    fn set_since(&self, expr: ExprId, since: u64) -> bool {
        let mut set = false;
        self.each(expr, None, &mut |slot, _| {
            set |= self.model.set_at(slot) > since;
        });
        set
    }

    /// Whether a widget of `from`, whose value the player changed at `since`, shows the data's
    /// again: at once if the data took the player's, else once code set it.
    fn answered(&self, from: &TemplateNode, since: u64) -> bool {
        let value = self.template.bound_value(from);
        self.template.written(from).is_some()
            || value.is_none_or(|value| self.set_since(value, since))
    }

    fn flag(&self, expr: Option<ExprId>, item: Option<u32>) -> Option<bool> {
        expr.map(|expr| self.template.flag(expr, self.model, item))
    }

    /// The number `expr` is, within what an `f32` holds.
    fn number(&self, expr: Option<ExprId>, item: Option<u32>) -> Option<f32> {
        let number = self.template.number(expr?, self.model, item);
        Some((number as f32).clamp(f32::MIN, f32::MAX))
    }

    /// The flags of `from`'s own, and for a control whether it's disabled and selected.
    fn states(&self, from: &TemplateNode, item: Option<u32>) -> States {
        let mut states = States::NONE;
        let flags = &self.template.flags[from.flags.start as usize..from.flags.end as usize];
        for (flag, expr) in flags {
            states = states.with(*flag, self.template.flag(*expr, self.model, item));
        }
        let holds = |expr| self.flag(expr, item).unwrap_or_default();
        states
            .with(States::DISABLED, holds(from.disabled))
            .with(States::SELECTED, holds(from.selected))
    }

    /// What `from` holds for item `item`: the data's values, and of what it `was` what's its own.
    ///
    /// `options` are a stepper's or a drop-down's. `name` is written over.
    fn widget(
        &self,
        from: &TemplateNode,
        item: Option<u32>,
        options: Range<u32>,
        was: Option<&Was<'_>>,
        assets: &mut dyn Assets,
        name: &mut String,
    ) -> Widget {
        let number = |expr, default| self.number(expr, item).unwrap_or(default);
        // Its own value stays if it isn't bound, or if the player's shows.
        let keeps = |value: Option<ExprId>| {
            let bound = value.is_some_and(|value| self.template.reads(value));
            was.is_some_and(|was| was.players || !bound)
        };
        let held = was.map(|was| was.widget);
        match &from.does {
            Does::Nothing => Widget::None,
            Does::Text {
                wrap,
                lines,
                reveal,
            } => Widget::Text {
                wrap: *wrap,
                most: *lines,
                reveal: self.number(*reveal, item).map(|reveal| reveal as u32),
            },
            Does::Image { source, fit, mask } => {
                name.clear();
                self.template.write(*source, self.model, item, name);
                // Without a name there's no image, and nothing for the host to warn of.
                let found = match name.is_empty() {
                    true => None,
                    false => assets.image(name),
                };
                Widget::Image {
                    image: found.map(|(image, _)| image),
                    natural: found.map_or(Vec2::ZERO, |(_, size)| size),
                    fit: *fit,
                    mask: *mask,
                }
            }
            Does::Bar { value, max } => {
                let max = number(*max, 1.0);
                let share = match max > 0.0 {
                    true => number(Some(*value), 0.0) / max,
                    false => 0.0,
                };
                Widget::Bar {
                    value: share.clamp(0.0, 1.0),
                }
            }
            Does::Scroll { across, fade, at } => {
                let axis = usize::from(!across);
                let given = number(*at, 0.0);
                let (at, to, most) = match (held, was) {
                    (
                        Some(Widget::Scroll {
                            axis: known,
                            at: now,
                            to,
                            most,
                            ..
                        }),
                        Some(was),
                    ) if *known == axis => {
                        // The player scrolls too, so only another place moves it.
                        let sent = at.is_some_and(|at| self.moved(at, item, was.since));
                        (*now, if sent { given } else { *to }, *most)
                    }
                    _ => (given, given, 0.0),
                };
                Widget::Scroll {
                    axis,
                    at,
                    to,
                    most,
                    fade: *fade,
                }
            }
            Does::Slider {
                value,
                min,
                max,
                step,
                by_code,
            } => {
                let min = number(*min, 0.0);
                let max = number(*max, 1.0).max(min);
                let own = match held {
                    Some(Widget::Slider { value: own, .. }) if keeps(*value) => Some(*own),
                    _ => None,
                };
                Widget::Slider {
                    min,
                    max,
                    step: number(*step, 0.0).max(0.0),
                    value: own.unwrap_or_else(|| number(*value, min)).clamp(min, max),
                    by_code: *by_code,
                }
            }
            Does::Toggle { on } => Widget::Toggle {
                on: match held {
                    Some(Widget::Toggle { on: own }) if keeps(*on) => *own,
                    _ => self.flag(*on, item).unwrap_or_default(),
                },
            },
            Does::Choice { choice, .. } => {
                let own = match held {
                    Some(Widget::Choice { choice: own, .. }) if keeps(*choice) => *own,
                    _ => number(*choice, 0.0) as u32,
                };
                let most = match options.len() as u32 {
                    0 => u32::MAX,
                    count => count - 1,
                };
                Widget::Choice {
                    options,
                    choice: own.min(most),
                }
            }
            Does::Field { most, .. } => match held {
                Some(Widget::Field {
                    caret,
                    from,
                    scroll,
                    ..
                }) => Widget::Field {
                    most: *most,
                    caret: *caret,
                    from: *from,
                    scroll: *scroll,
                },
                _ => Widget::Field {
                    most: *most,
                    caret: 0,
                    from: 0,
                    scroll: 0.0,
                },
            },
            Does::Control(_) | Does::Action(_) => Widget::Prompt,
        }
    }

    /// A number for what `expr` is now, for one that's watched. `text` is written over.
    fn mark(&self, expr: ExprId, item: Option<u32>, text: &mut String) -> u64 {
        match (
            self.template.expr(expr),
            self.template.value(expr, self.model, item),
        ) {
            (Expr::Said(_), _) => {
                text.clear();
                self.template.write(expr, self.model, item, text);
                hash(text)
            }
            (_, Data::Number(number)) => number.to_bits(),
            (_, Data::Flag(flag)) => u64::from(flag),
            (_, Data::Text(text) | Data::Asset(text)) => hash(text),
            (_, Data::Color(color)) => {
                let lanes = color.to_array().into_iter();
                lanes.fold(0, |mark, lane| mix(mark, u64::from(lane.to_bits())))
            }
        }
    }

    /// Appends what the node at `at` says to `into`, before its case. False for a node without
    /// text.
    ///
    /// A field says the data it's bound to. Otherwise what was typed is its own, and was put in its
    /// case as it was typed.
    fn says(&self, tree: &Tree, at: u32, into: &mut String) -> bool {
        let node = &tree.nodes[at as usize];
        if node.kind != Kind::Text {
            return false;
        }
        let from = self.template.node(node.from);
        let expr = match (node.role, &from.does) {
            (Role::Written | Role::Highlight(_), _) => from.text,
            (Role::Part(Part::Label, _), Does::Field { .. }) => {
                let bound = self.template.bound_value(from);
                if bound.is_none() {
                    into.push_str(said(tree, at as usize));
                }
                bound
            }
            (Role::Part(Part::Label, _), _) => from.text,
            (Role::Part(Part::Hint, _), Does::Field { hint, .. }) => *hint,
            (Role::Part(Part::Value, _), Does::Choice { text, .. }) => {
                if text.is_none() {
                    into.push_str(option(tree, node.control, None));
                }
                *text
            }
            (Role::Part(Part::Option, nth), _) => {
                into.push_str(option(tree, node.control, Some(nth)));
                None
            }
            (Role::Part(Part::Cap | Part::Icon | Part::Key, _), _) => {
                into.push_str(tree.binds.legend(at));
                None
            }
            (Role::Part(part, nth), _) => {
                into.push_str(always(widgets::parts(from.kind), part, nth).unwrap_or_default());
                None
            }
        };
        if let Some(expr) = expr {
            self.template.write(expr, self.model, node.item, into);
        }
        true
    }

    /// Appends what the host says is on the key or button of the prompt `from` to `into`, if it's
    /// for `part`, the `nth` of its name: see [`Legend`]. The box of a prompt's keys has what's on
    /// all of them, on one line, for who inspects it: `W/↑ A/← S/↓ D/→`.
    ///
    /// `name` is written over.
    fn prompt(
        &self,
        (part, nth, from): (Part, u16, &TemplateNode),
        item: Option<u32>,
        device: Device,
        assets: &mut dyn Assets,
        name: &mut String,
        into: &mut String,
    ) {
        let (Does::Control(expr) | Does::Action(expr)) = &from.does else {
            return;
        };
        name.clear();
        self.template.write(*expr, self.model, item, name);
        let prompt = match from.does {
            Does::Control(_) => Prompt::control(name, self.template.wasd),
            _ => (!name.is_empty()).then_some(Prompt::Action(name)),
        };
        if let Some(prompt) = prompt {
            let start = into.len();
            match (assets.prompt(prompt, device, into), part) {
                (Legend::Words, Part::Cap) | (Legend::Pictures, Part::Icon) => {}
                (Legend::Keys, Part::Key) => {
                    let mut keys = into[start..].split(Legend::NEXT);
                    let before: usize = (keys.by_ref().take(nth.into()))
                        .map(|key| key.len() + Legend::NEXT.len_utf8())
                        .sum();
                    let long = keys.next().unwrap_or_default().len();
                    into.truncate(start + before + long);
                    into.drain(start..start + before);
                }
                (Legend::Keys, Part::Keys) => {
                    name.clear();
                    let keys = into[start..].split(Legend::NEXT);
                    for key in keys.filter(|key| !key.is_empty()) {
                        name.push_str(if name.is_empty() { "" } else { " " });
                        name.extend(key.chars().map(|c| if c == '\n' { '/' } else { c }));
                    }
                    into.truncate(start);
                    into.push_str(name);
                }
                _ => into.truncate(start),
            }
        }
    }
}

/// What the stepper or drop-down `control` has as its option `nth`, or as the chosen one.
fn option(tree: &Tree, control: Option<u32>, nth: Option<u16>) -> &str {
    let control = control.and_then(|at| tree.nodes.get(at as usize));
    let Some(Widget::Choice { options, choice }) = control.map(|control| &control.widget) else {
        return "";
    };
    let at = options.start as usize + nth.map_or(*choice as usize, usize::from);
    match tree.options.get(at).filter(|_| at < options.end as usize) {
        Some(text) => &tree.text[text.start as usize..text.end as usize],
        None => "",
    }
}

/// What part `nth` named `part` always says, among `parts` and those in them.
fn always(parts: &'static [PartNode], part: Part, nth: u16) -> Option<&'static str> {
    parts
        .iter()
        .find_map(|known| match known.part == part && known.nth == nth {
            true => Some(known.says),
            false => always(known.inside, part, nth),
        })
}

/// Whether `part` of widget `control` is a text that shows its value: a choice's, or a field's own.
fn shows_value(tree: &Tree, part: Part, control: u32) -> bool {
    let field = || tree.nodes[control as usize].kind == Kind::Field;
    part == Part::Value || part == Part::Label && field()
}

/// Whether a change of its own text or value runs the `pulse change` of `node`, a node outside
/// every control: not if it watches data instead.
fn tells(template: &Template, node: &Node) -> bool {
    template.node(node.from).watch.is_none()
}

#[cfg(test)]
mod tests;
