//! A file compiled into what a UI builds its tree from: components put in place, names looked up.
//!
//! Checking a file takes the same walk as compiling it, because a component's types are known only
//! where it's used. So [`compile()`] does both. A file that gives diagnostics gives no template.

use std::fmt::Write as _;
use std::ops::Range;
use std::sync::Arc;

use gg_core::math::Vec4;

use crate::ast::{Format, Op};
use crate::host::{Control, Data, Key};
use crate::node::{Case, Fit, Follows, Kind, States};
use crate::style::{Sheet, StyleId};
use crate::value::{Hole, Set};

mod compile;

pub(crate) use compile::{behaves, compile};

/// A file as a UI takes it up: its nodes and their styles.
///
/// A UI keeps the one its tree was built from, so an index into either is good until it rebuilds.
#[derive(Debug, Default)]
pub(crate) struct Compiled {
    pub(crate) template: Template,
    pub(crate) sheet: Sheet,
}

/// A step of a [`Template`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TemplateId(pub(crate) u32);

/// An expression of a [`Template`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ExprId(pub(crate) u32);

/// The most bytes one written string expression may append, matching `gg-engine`'s text cap.
const MOST_WRITTEN: usize = 64 * 1024;

/// A file's nodes with its components in place, in pre-order, and what they read.
#[derive(Debug, Default)]
pub(crate) struct Template {
    /// The names `data` declares, in order.
    pub(crate) slots: Vec<Slot>,
    pub(crate) steps: Vec<Step>,
    /// Slot `i`'s own value is expression `i`.
    exprs: Vec<Expr>,
    said: Vec<(ExprId, Format)>,
    pub(crate) flags: Vec<(States, ExprId)>,
    bound: Vec<BoundSet>,
    holes: Vec<Hole>,
    /// The options that steppers and drop-downs write out.
    pub(crate) options: Vec<ExprId>,
    /// The node focused first, by its whole name.
    pub(crate) focus: Option<Arc<str>>,
    /// Whether W, A, S and D move the focus.
    pub(crate) wasd: bool,
    /// Whether the file opts out of `ui.no_prompts` warnings (`prompts: none`).
    pub(crate) no_prompts: bool,
    /// Whether a container's group traps the focus.
    pub(crate) traps: bool,
    /// Whether a button has a shortcut.
    pub(crate) shortcuts: bool,
}

/// A name `data` declares.
#[derive(Debug)]
pub(crate) struct Slot {
    pub(crate) name: Arc<str>,
    pub(crate) holds: Holds,
}

/// What a slot holds, and what it holds before code sets it.
#[derive(Debug)]
pub(crate) enum Holds {
    One(Const),
    List(List),
}

/// A list's fields and sample items. Its first item is the pattern: it names every field and gives
/// each its type, and its value for an item that leaves it out.
#[derive(Debug, Default)]
pub(crate) struct List {
    /// Not its `key`.
    pub(crate) fields: Vec<(Arc<str>, Const)>,
    /// Whether keys are numbers. Otherwise they're names.
    pub(crate) numbered: bool,
    /// Each item's key, then its value of each field.
    pub(crate) items: Vec<(Const, Vec<Const>)>,
    /// Whether the items only say what the fields are: it has none until code gives some.
    pub(crate) empty: bool,
}

impl List {
    /// The items it has before code gives it any.
    pub(crate) fn starts(&self) -> &[(Const, Vec<Const>)] {
        match self.empty {
            true => &[],
            false => &self.items,
        }
    }
}

/// A value written in a file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Const {
    Number(f64),
    Flag(bool),
    Text(Arc<str>),
    Color(Vec4),
    Image(Arc<str>),
}

impl Const {
    pub(crate) fn ty(&self) -> Type {
        match self {
            Self::Number(_) => Type::Number,
            Self::Flag(_) => Type::Flag,
            Self::Text(_) => Type::Text,
            Self::Color(_) => Type::Color,
            Self::Image(_) => Type::Image,
        }
    }

    pub(crate) fn data(&self) -> Data<'_> {
        match self {
            Self::Number(number) => Data::Number(*number),
            Self::Flag(flag) => Data::Flag(*flag),
            Self::Text(text) => Data::Text(text),
            Self::Color(color) => Data::Color(*color),
            Self::Image(name) => Data::Asset(name),
        }
    }
}

/// What a name holds, or a value is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Type {
    Number,
    Flag,
    Text,
    Color,
    Image,
    /// The list that this slot holds.
    List(u16),
    /// A component's parameter as the component itself is checked: what its uses give it.
    Any,
}

impl Type {
    pub(crate) fn called(self) -> &'static str {
        match self {
            Self::Number => "a number",
            Self::Flag => "a flag",
            Self::Text => "text",
            Self::Color => "a color",
            Self::Image => "an image",
            Self::List(_) => "a list",
            Self::Any => "any value",
        }
    }

    /// Whether a value of this type can go where `wanted` does. Text names an image.
    fn fits(self, wanted: Self) -> bool {
        self == wanted
            || self == Self::Any
            || wanted == Self::Any
            || matches!(
                (self, wanted),
                (Self::List(_), Self::List(_))
                    | (Self::Text, Self::Image)
                    | (Self::Image, Self::Text)
            )
    }
}

/// What a property, a string or a test reads.
#[derive(Clone, Debug)]
pub(crate) enum Expr {
    Const(Const),
    Slot(u16),
    /// A field of the item that the node is made from, of the list in slot `list`.
    Field {
        list: u16,
        field: u16,
    },
    /// That item's key.
    Key {
        list: u16,
    },
    /// How many items the list in this slot has.
    Count(u16),
    /// Text in pieces: a range of the template's.
    Said(Range<u32>),
    Not(ExprId),
    Test(Op, ExprId, ExprId),
}

/// A node's property that reads data: its value, with places that data fills.
#[derive(Clone, Debug)]
struct BoundSet {
    set: Set,
    holes: Range<u32>,
}

/// A part of a file's tree. Each ends at the index past what it holds.
#[derive(Debug)]
pub(crate) enum Step {
    Node(TemplateNode),
    /// What it holds, once for each item of the list in slot `list`.
    For {
        list: u16,
        end: u32,
    },
    /// What follows, up to `other`, while `test` holds, and otherwise what's from there to `end`.
    If {
        test: ExprId,
        other: u32,
        end: u32,
    },
    /// A container's highlight, its first child: one node and what's in it.
    Highlight {
        follows: Follows,
        end: u32,
    },
}

impl Step {
    pub(crate) fn end(&self) -> u32 {
        match self {
            Self::Node(node) => node.end,
            Self::For { end, .. } | Self::If { end, .. } | Self::Highlight { end, .. } => *end,
        }
    }
}

/// A node as its file writes it.
#[derive(Debug)]
pub(crate) struct TemplateNode {
    pub(crate) kind: Kind,
    pub(crate) end: u32,
    /// Without an item's key.
    pub(crate) name: Option<Arc<str>>,
    /// What tells it from its siblings across reloads: its name, or its kind and its place among
    /// the unnamed ones of that kind, each with the instance it's in.
    pub(crate) mark: u64,
    /// With what the node writes itself over it.
    pub(crate) style: StyleId,
    /// The innermost component it's written in.
    pub(crate) component: Option<Arc<str>>,
    /// A text's own, or a control's.
    pub(crate) text: Option<ExprId>,
    pub(crate) show: Option<ExprId>,
    pub(crate) keeps_room: bool,
    pub(crate) disabled: Option<ExprId>,
    pub(crate) selected: Option<ExprId>,
    /// A range of [`Template::flags`].
    pub(crate) flags: Range<u32>,
    /// What data fills of its properties: [`Template::own`].
    bound: Range<u32>,
    pub(crate) group: Option<Group>,
    /// Seconds between its children's `enter`s.
    pub(crate) stagger: f32,
    /// What its `pulse change` answers to, instead of its own text or value.
    pub(crate) watch: Option<ExprId>,
    /// What presses it wherever the focus is: Alt, Back, Next or Previous.
    pub(crate) shortcut: Option<Control>,
    /// Whether it stands for its `shortcut`: code hears that control, and it never takes the focus.
    pub(crate) stands: bool,
    /// Whether its own parts go before its children.
    pub(crate) parts_first: bool,
    pub(crate) does: Does,
}

/// A container's focus group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Group {
    /// Whether a fresh press at its end goes round.
    pub(crate) wrap: bool,
    /// Whether moves never leave it.
    pub(crate) trap: bool,
    /// The node a move into it focuses first, by its whole name.
    pub(crate) first: Option<Arc<str>>,
}

/// Where the player's value of a widget goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Written {
    pub(crate) slot: u16,
    /// The field, if the slot holds a list.
    pub(crate) field: Option<u16>,
    /// Whether it's a flag that the widget shows turned round: `on: {!muted}`.
    pub(crate) not: bool,
}

/// What a kind's own properties say.
#[derive(Clone, Debug, Default)]
pub(crate) enum Does {
    #[default]
    Nothing,
    Text {
        wrap: bool,
        /// 0 for any number.
        lines: u32,
        reveal: Option<ExprId>,
    },
    Image {
        /// An image's name.
        source: ExprId,
        fit: Fit,
        mask: bool,
    },
    Bar {
        value: ExprId,
        /// 1 without one.
        max: Option<ExprId>,
    },
    Scroll {
        across: bool,
        /// In canvas units.
        fade: f32,
        at: Option<ExprId>,
    },
    Slider {
        value: Option<ExprId>,
        min: Option<ExprId>,
        max: Option<ExprId>,
        step: Option<ExprId>,
        by_code: bool,
    },
    Toggle {
        on: Option<ExprId>,
    },
    /// A stepper or a drop-down.
    Choice {
        options: Options,
        choice: Option<ExprId>,
        /// What it shows in place of the chosen option.
        text: Option<ExprId>,
    },
    Field {
        hint: Option<ExprId>,
        most: u32,
    },
    /// Text that names a [`Control`].
    Control(ExprId),
    /// Text that names a game's action.
    Action(ExprId),
}

/// Where a stepper's or a drop-down's options come from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Options {
    /// A stepper without any: code gives its text and takes its steps.
    #[default]
    None,
    /// A range of [`Template::options`].
    Texts(Range<u32>),
    /// Field `field`, `label`, of each item of the list in slot `list`.
    List { list: u16, field: u16 },
}

/// The data that a UI's expressions read.
pub(crate) trait Values {
    /// What `slot` holds. A list gives anything.
    fn slot(&self, slot: u16) -> Data<'_>;
    /// What item `item` of the list in slot `list` has for `field`.
    fn field(&self, list: u16, item: u32, field: u16) -> Data<'_>;
    fn key(&self, list: u16, item: u32) -> Key<'_>;
    /// How many items the list in slot `list` has.
    fn count(&self, list: u16) -> u32;
}

impl Template {
    /// The node at `at`, which is one: a tree's nodes name only nodes.
    pub(crate) fn node(&self, at: TemplateId) -> &TemplateNode {
        match &self.steps[at.0 as usize] {
            Step::Node(node) => node,
            step => unreachable!("step {} isn't a node: {step:?}", at.0),
        }
    }

    /// A node named `name`, preferring one that [`leads`](Self::leads) to a focusable control when
    /// multiple `if`/`else` branches share the same name.
    pub(crate) fn find_for_focus(&self, name: &str) -> Option<TemplateId> {
        let mut first = None;
        for (at, step) in self.steps.iter().enumerate() {
            if matches!(step, Step::Node(node) if node.name.as_deref() == Some(name)) {
                let id = TemplateId(at as u32);
                if self.leads(id) {
                    return Some(id);
                }
                first.get_or_insert(id);
            }
        }
        first
    }

    /// Whether the node at `at` can be given the focus: it's a control, or a container that a
    /// control is written in.
    pub(crate) fn leads(&self, at: TemplateId) -> bool {
        let node = self.node(at);
        let inside = at.0 as usize..node.end as usize;
        let control = |step: &Step| matches!(step, Step::Node(node) if node.kind.is_control());
        node.kind.is_control() || node.kind.is_container() && self.steps[inside].iter().any(control)
    }

    pub(crate) fn expr(&self, expr: ExprId) -> &Expr {
        &self.exprs[expr.0 as usize]
    }

    /// Whether `expr` reads data, so a widget that has it shows the data's value, not its own.
    pub(crate) fn reads(&self, expr: ExprId) -> bool {
        match self.expr(expr) {
            Expr::Const(_) => false,
            Expr::Slot(_) | Expr::Field { .. } | Expr::Key { .. } | Expr::Count(_) => true,
            Expr::Not(of) => self.reads(*of),
            Expr::Test(_, a, b) => self.reads(*a) || self.reads(*b),
            Expr::Said(pieces) => self.pieces(pieces).iter().any(|(of, _)| self.reads(*of)),
        }
    }

    /// The expression of the value that input changes of `node`, if it's bound.
    ///
    /// A field's is its string, if that's one name of text and nothing else.
    pub(crate) fn bound_value(&self, node: &TemplateNode) -> Option<ExprId> {
        let value = match &node.does {
            Does::Slider { value, .. } => *value,
            Does::Toggle { on } => *on,
            Does::Choice { choice, .. } => *choice,
            Does::Field { .. } => return node.text.and_then(|text| self.lone_name(text)),
            _ => None,
        };
        value.filter(|value| self.reads(*value))
    }

    /// The name of text that `text` is, with nothing around it and no format.
    fn lone_name(&self, text: ExprId) -> Option<ExprId> {
        let expr = match self.expr(text) {
            Expr::Said(pieces) => match self.pieces(pieces) {
                [(name, Format::Plain)] => *name,
                _ => return None,
            },
            _ => text,
        };
        let holds = |slot: u16| self.slots.get(slot as usize).map(|slot| &slot.holds);
        let ty = match self.expr(expr) {
            Expr::Slot(slot) => match holds(*slot)? {
                Holds::One(value) => value.ty(),
                Holds::List(_) => return None,
            },
            Expr::Field { list, field } => match holds(*list)? {
                Holds::List(list) => list.fields.get(*field as usize)?.1.ty(),
                Holds::One(_) => return None,
            },
            // A parameter that was given a string.
            Expr::Said(_) => return self.lone_name(expr),
            _ => return None,
        };
        (ty == Type::Text).then_some(expr)
    }

    /// Where the player's value of `node` goes. `None` for a widget that holds its own, whose value
    /// is code's to change, or that's bound to what can't be written, such as a test.
    pub(crate) fn written(&self, node: &TemplateNode) -> Option<Written> {
        if let Does::Slider { by_code: true, .. }
        | Does::Choice {
            options: Options::None,
            ..
        } = node.does
        {
            return None;
        }
        let (mut expr, mut not) = (self.bound_value(node)?, false);
        loop {
            let (slot, field) = match self.expr(expr) {
                Expr::Not(of) => {
                    (expr, not) = (*of, !not);
                    continue;
                }
                Expr::Slot(slot) => (*slot, None),
                Expr::Field { list, field } => (*list, Some(*field)),
                _ => return None,
            };
            return Some(Written { slot, field, not });
        }
    }

    /// The expressions of a text in pieces, and how each is written.
    pub(crate) fn pieces(&self, pieces: &Range<u32>) -> &[(ExprId, Format)] {
        &self.said[pieces.start as usize..pieces.end as usize]
    }

    /// What `expr` is now, for a node made from item `item`.
    ///
    /// A text in pieces has no value of its own: [`write`](Self::write) writes it. The compiler
    /// refuses a test of one.
    pub(crate) fn value<'a>(
        &'a self,
        expr: ExprId,
        values: &'a dyn Values,
        item: Option<u32>,
    ) -> Data<'a> {
        let item_at = item.unwrap_or_default();
        match self.expr(expr) {
            Expr::Const(value) => value.data(),
            Expr::Slot(slot) => values.slot(*slot),
            Expr::Field { list, field } => values.field(*list, item_at, *field),
            Expr::Key { list } => match values.key(*list, item_at) {
                Key::Number(number) => Data::Number(number as f64),
                Key::Name(name) => Data::Text(name),
            },
            Expr::Count(list) => Data::Number(values.count(*list).into()),
            Expr::Said(_) => Data::Text(""),
            Expr::Not(of) => Data::Flag(!self.flag(*of, values, item)),
            Expr::Test(op, a, b) => {
                let (a, b) = (self.value(*a, values, item), self.value(*b, values, item));
                Data::Flag(test(*op, a, b))
            }
        }
    }

    /// Whether `expr` holds.
    pub(crate) fn flag(&self, expr: ExprId, values: &dyn Values, item: Option<u32>) -> bool {
        self.value(expr, values, item) == Data::Flag(true)
    }

    /// The number `expr` is, or 0 for one that isn't finite.
    pub(crate) fn number(&self, expr: ExprId, values: &dyn Values, item: Option<u32>) -> f64 {
        match self.value(expr, values, item) {
            Data::Number(number) if number.is_finite() => number,
            _ => 0.0,
        }
    }

    /// Appends the text `expr` is to `into`, allocating nothing but its room.
    ///
    /// At most [`MOST_WRITTEN`] bytes are appended by a single call.
    pub(crate) fn write(
        &self,
        expr: ExprId,
        values: &dyn Values,
        item: Option<u32>,
        into: &mut String,
    ) {
        let limit = into.len().saturating_add(MOST_WRITTEN);
        self.write_as(expr, Format::Plain, values, item, into, limit);
    }

    fn write_as(
        &self,
        expr: ExprId,
        format: Format,
        values: &dyn Values,
        item: Option<u32>,
        into: &mut String,
        limit: usize,
    ) {
        if into.len() >= limit {
            return;
        }
        match self.expr(expr) {
            // A parameter given text in pieces. Its case is put on each piece.
            Expr::Said(pieces) => {
                for &(piece, own) in self.pieces(pieces) {
                    if into.len() >= limit {
                        break;
                    }
                    let format = match (own, format) {
                        (Format::Plain, format) => format,
                        (own, _) => own,
                    };
                    self.write_as(piece, format, values, item, into, limit);
                }
            }
            _ => write_data_capped(self.value(expr, values, item), format, into, limit),
        }
    }

    /// Puts into `into` the properties of node `node` that read data, as the data is now.
    ///
    /// They go over everything its style gives. `text` takes only those a control's own text has.
    /// Allocates nothing but `into`'s room.
    pub(crate) fn own(
        &self,
        node: &TemplateNode,
        text: bool,
        values: &dyn Values,
        item: Option<u32>,
        into: &mut Vec<Set>,
    ) {
        into.clear();
        for bound in &self.bound[node.bound.start as usize..node.bound.end as usize] {
            let mut set = bound.set;
            if text && !set.prop.is_text() {
                continue;
            }
            for hole in &self.holes[bound.holes.start as usize..bound.holes.end as usize] {
                let given = self.value(hole.expr, values, item);
                set.value.fill(set.prop, hole, given);
            }
            into.push(set);
        }
    }

    /// What the properties of `node` that read data read, so a change of it restyles the node.
    pub(crate) fn own_reads(&self, node: &TemplateNode) -> impl Iterator<Item = ExprId> {
        let bound = &self.bound[node.bound.start as usize..node.bound.end as usize];
        bound.iter().flat_map(|bound| {
            let holes = &self.holes[bound.holes.start as usize..bound.holes.end as usize];
            holes.iter().map(|hole| hole.expr)
        })
    }

    /// Evaluates `expr` if it depends only on constants, or `None` if it reads data.
    fn const_value(&self, expr: ExprId) -> Option<Data<'_>> {
        match self.expr(expr) {
            Expr::Const(value) => Some(value.data()),
            Expr::Not(inner) => match self.const_value(*inner)? {
                Data::Flag(flag) => Some(Data::Flag(!flag)),
                _ => None,
            },
            Expr::Test(op, a, b) => {
                let a = self.const_value(*a)?;
                let b = self.const_value(*b)?;
                Some(Data::Flag(test(*op, a, b)))
            }
            Expr::Slot(_)
            | Expr::Field { .. }
            | Expr::Key { .. }
            | Expr::Count(_)
            | Expr::Said(_) => None,
        }
    }

    fn const_flag(&self, expr: ExprId) -> Option<bool> {
        match self.const_value(expr)? {
            Data::Flag(flag) => Some(flag),
            _ => None,
        }
    }

    /// Summarizes reachable focusable controls and navigation/confirm prompts in the template.
    pub(crate) fn prompt_summary(&self) -> PromptSummary {
        let mut out = PromptSummary::default();
        self.summarize_steps(0..self.steps.len() as u32, false, &mut out);
        out
    }

    fn summarize_steps(&self, range: Range<u32>, in_for: bool, out: &mut PromptSummary) {
        let mut at = range.start;
        while at < range.end {
            match &self.steps[at as usize] {
                Step::Node(node) => {
                    if node
                        .show
                        .is_some_and(|expr| self.const_flag(expr) == Some(false))
                    {
                        at = node.end;
                        continue;
                    }
                    let always_disabled = node
                        .disabled
                        .is_some_and(|expr| self.const_flag(expr) == Some(true));
                    if node.kind.is_control() && !node.stands && !always_disabled {
                        out.focusables = out.focusables.saturating_add(if in_for { 2 } else { 1 });
                    }
                    if node.kind == Kind::Prompt
                        && let Does::Control(expr) = node.does
                    {
                        match self.expr(expr) {
                            Expr::Const(Const::Text(name)) => match &**name {
                                "confirm" => out.has_confirm = true,
                                "move" => out.has_move = true,
                                _ => {}
                            },
                            _ => {
                                out.has_confirm = true;
                                out.has_move = true;
                            }
                        }
                    }
                    self.summarize_steps(at + 1..node.end, in_for, out);
                    at = node.end;
                }
                Step::For { end, .. } => {
                    self.summarize_steps(at + 1..*end, true, out);
                    at = *end;
                }
                Step::If { test, other, end } => {
                    match self.const_flag(*test) {
                        Some(true) => self.summarize_steps(at + 1..*other, in_for, out),
                        Some(false) => self.summarize_steps(*other..*end, in_for, out),
                        None => {
                            self.summarize_steps(at + 1..*other, in_for, out);
                            self.summarize_steps(*other..*end, in_for, out);
                        }
                    }
                    at = *end;
                }
                Step::Highlight { end, .. } => {
                    self.summarize_steps(at + 1..*end, in_for, out);
                    at = *end;
                }
            }
        }
    }
}

/// Reachable focusable controls and navigation/confirm prompts in a compiled [`Template`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PromptSummary {
    /// Non-`control` focusable controls (a `for` loop containing one adds 2), capped at `u16::MAX`.
    pub(crate) focusables: u16,
    /// Whether any reachable `prompt` targets `confirm` (or a dynamic control expression).
    pub(crate) has_confirm: bool,
    /// Whether any reachable `prompt` targets `move` (or a dynamic control expression).
    pub(crate) has_move: bool,
}

/// Whether `a` `op` `b`. Values of two types are never equal, nor in order.
///
/// A fraction that code gave as an `f32` equals the same one written in a file.
fn test(op: Op, a: Data<'_>, b: Data<'_>) -> bool {
    let same = match (a, b) {
        (Data::Number(a), Data::Number(b)) => a == b || (a.fract() != 0.0 && a as f32 == b as f32),
        (Data::Text(a) | Data::Asset(a), Data::Text(b) | Data::Asset(b)) => a == b,
        (a, b) => a == b,
    };
    let ordered = |holds: fn(f64, f64) -> bool| match (a, b) {
        (Data::Number(a), Data::Number(b)) => holds(a, b),
        _ => false,
    };
    match op {
        Op::Is => same,
        Op::IsNot => !same,
        Op::Less => !same && ordered(|a, b| a < b),
        Op::LessOrIs => same || ordered(|a, b| a < b),
        Op::More => !same && ordered(|a, b| a > b),
        Op::MoreOrIs => same || ordered(|a, b| a > b),
    }
}

/// Appends `data` to `into` as a string writes it in `format`.
#[cfg(test)]
fn write_data(data: Data<'_>, format: Format, into: &mut String) {
    write_data_capped(data, format, into, usize::MAX);
}

/// Appends `data` to `into` in `format`, stopping before `into.len()` passes `limit`.
fn write_data_capped(data: Data<'_>, format: Format, into: &mut String, limit: usize) {
    if into.len() >= limit {
        return;
    }
    // Writing to a `String` never fails.
    let number = |number: f64, into: &mut String| match format {
        Format::Percent => {
            write!(into, "{}%", whole(number * 100.0)).expect("a string takes any text");
        }
        Format::Decimals(decimals) => {
            write!(into, "{number:.*}", usize::from(decimals)).expect("a string takes any text");
        }
        Format::Time => {
            let seconds = number.clamp(0.0, 1e9) as u64;
            let (minutes, seconds) = (seconds / 60, seconds % 60);
            match minutes / 60 {
                0 => write!(into, "{minutes:02}:{seconds:02}"),
                hours => write!(into, "{hours}:{:02}:{seconds:02}", minutes % 60),
            }
            .expect("a string takes any text");
        }
        // An integer is several times as fast to write, and most numbers are whole.
        Format::Plain | Format::Upper | Format::Lower
            if number.fract() == 0.0 && number.abs() < 1e15 =>
        {
            write!(into, "{}", whole(number)).expect("a string takes any text");
        }
        Format::Plain | Format::Upper | Format::Lower => {
            let start = into.len();
            write!(into, "{number:.3}").expect("a string takes any text");
            let kept = into[start..].trim_end_matches('0').trim_end_matches('.');
            let kept = if kept == "-0" { 0 } else { kept.len() };
            into.truncate(start + kept);
            if into.len() == start {
                into.push('0');
            }
        }
    };
    match data {
        Data::Number(given) => number(given, into),
        Data::Flag(flag) => into.push_str(if flag { "true" } else { "false" }),
        Data::Text(text) | Data::Asset(text) => match format {
            Format::Upper => {
                for ch in text.chars().flat_map(char::to_uppercase) {
                    if into.len().saturating_add(ch.len_utf8()) > limit {
                        break;
                    }
                    into.push(ch);
                }
            }
            Format::Lower => {
                for ch in text.chars().flat_map(char::to_lowercase) {
                    if into.len().saturating_add(ch.len_utf8()) > limit {
                        break;
                    }
                    into.push(ch);
                }
            }
            _ => {
                let cut = text.floor_char_boundary(limit - into.len());
                into.push_str(&text[..cut]);
            }
        },
        Data::Color(_) => {}
    }
    if into.len() > limit {
        into.truncate(into.floor_char_boundary(limit));
    }
}

/// `number` rounded, as an integer, so it's never `-0`.
fn whole(number: f64) -> i64 {
    number.round() as i64
}

/// Appends `text` to `into` in `case`.
pub(crate) fn cased(text: &str, case: Case, into: &mut String) {
    match case {
        Case::AsWritten => into.push_str(text),
        Case::Upper => into.extend(text.chars().flat_map(char::to_uppercase)),
        Case::Lower => into.extend(text.chars().flat_map(char::to_lowercase)),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod write_cap_tests {
    use super::*;
    use crate::testing::library;

    struct HugeText(String);

    impl Values for HugeText {
        fn slot(&self, _slot: u16) -> Data<'_> {
            Data::Text(&self.0)
        }

        fn field(&self, _list: u16, _item: u32, _field: u16) -> Data<'_> {
            unreachable!("no list")
        }

        fn key(&self, _list: u16, _item: u32) -> Key<'_> {
            unreachable!("no list")
        }

        fn count(&self, _list: u16) -> u32 {
            unreachable!("no list")
        }
    }

    /// Writing a huge dynamic string caps appended bytes at [`MOST_WRITTEN`] on a UTF-8 boundary
    /// while preserving existing prefix text in the destination buffer.
    #[test]
    fn write_caps_appended_bytes_on_utf8_boundary() {
        let lib = library("data { s: \"\" }\ntext \"{s}{s}\"\ntext \"{s:upper}{s:upper}\"");
        let file = lib.file("test.ui").expect("loaded");
        let template = &lib.compiled(file).template;
        let exprs: Vec<ExprId> = template
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Node(node) => node.text,
                _ => None,
            })
            .collect();
        assert_eq!(exprs.len(), 2);
        // Multibyte characters so the cap can fall inside a character.
        let huge = HugeText("é".repeat(MOST_WRITTEN));
        for expr in exprs {
            let mut out = String::from("prefix:");
            let start = out.len();
            template.write(expr, &huge, None, &mut out);
            assert!(out.starts_with("prefix:"));
            let added = out.len() - start;
            assert!(added <= MOST_WRITTEN, "added {added} > {MOST_WRITTEN}");
            assert!(added >= MOST_WRITTEN - 4, "added {added} too short");
        }
    }
}
