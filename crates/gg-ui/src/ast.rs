//! A UI file as parsed: names as written, each with its place, nothing looked up.

use std::sync::Arc;

use gg_core::math::Vec4;

use crate::diag::{Span, Text};

/// A name or a word, and where it's written.
#[derive(Clone, Debug)]
pub(crate) struct Word {
    pub(crate) text: Arc<str>,
    pub(crate) span: Span,
}

/// A `.ui` file.
#[derive(Debug)]
pub(crate) struct File {
    pub(crate) source: Text,
    pub(crate) uses: Vec<Word>,
    pub(crate) data: Vec<Datum>,
    /// `focus`, `wasd` and `prompts`.
    pub(crate) props: Vec<Assign>,
    pub(crate) styles: Vec<Style>,
    pub(crate) components: Vec<Component>,
    pub(crate) items: Vec<Item>,
}

/// `name: value`.
#[derive(Debug)]
pub(crate) struct Assign {
    pub(crate) name: Word,
    /// Empty if it couldn't be read, as was reported, so the name isn't missed too.
    pub(crate) value: Vec<Part>,
}

impl Assign {
    /// Where its value is, or its name without one.
    pub(crate) fn place(&self) -> Span {
        self.value.first().map_or(self.name.span, |part| part.span)
    }
}

/// A part of a value. Parts are separated by spaces.
#[derive(Clone, Debug)]
pub(crate) struct Part {
    pub(crate) span: Span,
    pub(crate) what: What,
}

#[derive(Clone, Debug)]
pub(crate) enum What {
    Number(f64, Unit),
    /// A literal, such as `fill` or `ui/clack.sound`.
    Word(Arc<str>),
    Said(Vec<Said>),
    /// Linear RGBA, its `@` multiplied in.
    Color(Vec4),
    /// `$name`, and what its `@` multiplies its alpha by.
    Token(Arc<str>, f32),
    /// `{name}` or `{name == 3}`, and what its `@` multiplies its alpha by.
    Bound(Bound, f32),
    /// `["Low", "High"]`.
    List(Vec<Part>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Canvas,
    Em,
    Percent,
}

/// A piece of a string: text, or a name it reads.
#[derive(Clone, Debug)]
pub(crate) enum Said {
    Text(Arc<str>),
    Read(Word, Format),
}

/// How a string writes a value it reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Format {
    /// Text as it is. A number with up to three decimals, trailing zeros dropped.
    #[default]
    Plain,
    /// `:%`: 0.5 as `50%`.
    Percent,
    /// `:.1`: this many decimals.
    Decimals(u8),
    /// `:time`: seconds as `02:05`, or `1:02:05` from an hour.
    Time,
    /// `:upper`.
    Upper,
    /// `:lower`.
    Lower,
}

/// A name's value, `!` of it, or one test of it.
#[derive(Clone, Debug)]
pub(crate) struct Bound {
    /// Set for `{!name}`. Such a binding has no `test`.
    pub(crate) not: bool,
    pub(crate) left: Operand,
    pub(crate) test: Option<(Op, Operand)>,
}

#[derive(Clone, Debug)]
pub(crate) struct Operand {
    pub(crate) span: Span,
    pub(crate) what: OperandWhat,
}

#[derive(Clone, Debug)]
pub(crate) enum OperandWhat {
    Name(Arc<str>),
    Number(f64),
    Flag(bool),
    Text(Arc<str>),
    Color(Vec4),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Is,
    IsNot,
    Less,
    LessOrIs,
    More,
    MoreOrIs,
}

/// A name `data` declares, with its default.
#[derive(Debug)]
pub(crate) struct Datum {
    pub(crate) name: Word,
    pub(crate) value: DatumValue,
}

#[derive(Debug)]
pub(crate) enum DatumValue {
    One(Vec<Part>),
    /// A list's sample items, and whether it starts with none of them: `empty [ … ]`.
    List(Vec<Sample>, bool),
}

/// An item of a list in `data`, and its place.
#[derive(Debug)]
pub(crate) struct Sample {
    pub(crate) span: Span,
    pub(crate) fields: Vec<Assign>,
}

#[derive(Debug)]
pub(crate) struct Style {
    pub(crate) name: Word,
    pub(crate) parent: Option<Word>,
    pub(crate) body: StyleBody,
}

/// What a style's braces hold, or a block's.
#[derive(Debug, Default)]
pub(crate) struct StyleBody {
    pub(crate) props: Vec<Assign>,
    pub(crate) blocks: Vec<Block>,
}

#[derive(Debug)]
pub(crate) struct Block {
    pub(crate) kind: BlockKind,
    /// The state, the pulse's event or the part. The keyword itself for the others.
    pub(crate) name: Word,
    /// Extra state or flag names for a multi-state `BlockKind::State` header.
    pub(crate) more: Vec<Word>,
    /// Only a `part` holds blocks.
    pub(crate) body: StyleBody,
}

impl Block {
    /// Every name in the block's header: `name` followed by any `more`.
    pub(crate) fn names(&self) -> impl Iterator<Item = &Word> {
        std::iter::once(&self.name).chain(&self.more)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockKind {
    /// A state's name or a flag's.
    State,
    Enter,
    Leave,
    Loop,
    Pulse,
    Part,
}

#[derive(Debug)]
pub(crate) struct Component {
    pub(crate) name: Word,
    pub(crate) params: Vec<Param>,
    pub(crate) items: Vec<Item>,
}

#[derive(Debug)]
pub(crate) struct Param {
    pub(crate) name: Word,
    /// Empty for a parameter that must be given.
    pub(crate) default: Vec<Part>,
}

/// What nodes' braces hold besides properties.
#[derive(Debug)]
pub(crate) enum Item {
    Node(Box<Node>),
    For(For),
    If(If),
    Slot(Span),
}

impl Item {
    /// Where it's told of: its first word, or an `if`'s test.
    pub(crate) fn span(&self) -> Span {
        match self {
            Self::Node(node) => node.kind.span,
            Self::For(each) => each.span,
            Self::If(branch) => branch.test.span,
            Self::Slot(span) => *span,
        }
    }
}

/// A node of a kind, or an instance of a component.
#[derive(Debug)]
pub(crate) struct Node {
    /// The kind, or the component's name, which starts with a capital.
    pub(crate) kind: Word,
    pub(crate) name: Option<Word>,
    /// The string after the name.
    pub(crate) text: Option<Part>,
    /// A spacer's size, after the name.
    pub(crate) room: Option<Part>,
    /// Its properties, or an instance's arguments.
    pub(crate) props: Vec<Assign>,
    pub(crate) flags: Vec<Flag>,
    /// The items `..item` passes to an instance.
    pub(crate) spreads: Vec<Word>,
    pub(crate) items: Vec<Item>,
}

/// `flag low: {health < 0.25}`.
#[derive(Debug)]
pub(crate) struct Flag {
    pub(crate) name: Word,
    pub(crate) value: Vec<Part>,
}

#[derive(Debug)]
pub(crate) struct For {
    pub(crate) span: Span,
    pub(crate) item: Word,
    pub(crate) list: Word,
    pub(crate) items: Vec<Item>,
}

#[derive(Debug)]
pub(crate) struct If {
    pub(crate) test: Part,
    pub(crate) then: Vec<Item>,
    pub(crate) other: Vec<Item>,
}
