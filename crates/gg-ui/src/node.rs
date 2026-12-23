//! A UI's tree of nodes, and what every step of a frame reads and writes of it.
//!
//! The tree's parts are parallel arrays, indexed by node. Nodes are in pre-order, so a node's
//! subtree is the indices from its own up to its `end`. These structs are shared by every module:
//! each module keeps what only it needs in a type of its own ([`Laid`], [`Binds`], and
//! [`UiState`](crate::ui::UiState)'s).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::{BitAnd, BitOr, BitOrAssign, Range};
use std::sync::Arc;

use gg_core::math::{Vec2, Vec3, Vec4};

use crate::host::{Align, FontId, ImageId, Key, Rect, TextLook};
use crate::layout::Laid;
use crate::style::StyleId;
use crate::template::TemplateId;
use crate::tree::Binds;
use crate::value::Motion;

/// A built UI. Every `Vec` but `wrapped`'s, `options` and `highlights` has an entry for each node.
///
/// A rebuild writes a second tree and swaps the two, so both keep their room.
#[derive(Debug, Default)]
pub(crate) struct Tree {
    /// In pre-order, so each follows its parent.
    pub(crate) nodes: Vec<Node>,
    /// What each node's style gives for the states that hold now.
    pub(crate) target: Vec<Look>,
    /// What each node draws this frame, on its way to `target`.
    pub(crate) shown: Vec<Look>,
    /// What each node's style gives that doesn't animate.
    pub(crate) boxes: Vec<Box_>,
    /// Where layout put each node, before scrolls, offsets, scales and motion.
    pub(crate) base: Vec<Rect>,
    /// Where layout had put each node before it last ran. `None` for a node made since, which
    /// nothing glides from. A rebuild carries it by identity from the old tree's `base`.
    pub(crate) was: Vec<Option<Rect>>,
    /// How far each node is from where layout put it, as `transition.place` glides it there. It
    /// moves the node's subtree too.
    pub(crate) glide: Vec<Vec2>,
    /// Where each node draws and is found: `base` with scrolls, glides, offsets and scales.
    pub(crate) rects: Vec<Rect>,
    /// What each node draws within: the padding box of each clipping node above it.
    pub(crate) clips: Vec<Option<Rect>>,
    /// Each node's scale times the scales above it. A text's size, a radius and a border take it.
    pub(crate) scales: Vec<f32>,
    /// Each node's opacity times the opacities above it.
    pub(crate) opacities: Vec<f32>,
    /// The nodes' texts, each a range of it: case applied, not wrapped.
    pub(crate) text: String,
    /// The texts that wrap or are cut, as they draw. Layout writes it.
    pub(crate) wrapped: String,
    /// What each node draws of its text: a range of `wrapped`, or `None` for its `text` as it is.
    pub(crate) lines: Vec<Option<Range<u32>>>,
    /// Soft-break byte offsets relative to each node's wrapped text slice. Layout writes it.
    pub(crate) soft_breaks: Vec<u32>,
    /// Each node's range of `soft_breaks`, empty when no soft breaks were inserted.
    pub(crate) line_soft: Vec<Range<u32>>,
    /// How large each node's text measured, and as what. A rebuild carries it by identity.
    pub(crate) measured: Vec<Measured>,
    /// Steppers' and drop-downs' options, each a range of `text`.
    pub(crate) options: Vec<Range<u32>>,
    pub(crate) highlights: Vec<Highlight>,
    /// Each node by its identity.
    pub(crate) by_ident: IdentMap,
    /// Each named node by [`hash`] of its whole name. Check the name: two may share a hash.
    pub(crate) by_name: IdentMap,
    /// Layout's own.
    pub(crate) laid: Laid,
    /// Binding's own.
    pub(crate) binds: Binds,
}

/// A text's size, and everything it depends on. While all of that stays, nothing measures it again.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Measured {
    /// The node's `text_version`, or 0 if it was never measured.
    pub(crate) version: u32,
    pub(crate) font: FontId,
    pub(crate) size: f32,
    pub(crate) tracking: f32,
    pub(crate) line: f32,
    /// The width it wrapped to. Infinite if it doesn't wrap.
    pub(crate) within: f32,
    /// What it came to, in canvas units.
    pub(crate) is: Vec2,
    /// Whether it breaks at spaces, and into how many lines at most, 0 for any number.
    pub(crate) broke: (bool, u32),
    /// What it comes to in any width, which it fits to.
    pub(crate) natural: Vec2,
    /// Whether it runs right to left, so it starts on its box's right.
    pub(crate) rtl: bool,
    /// How wide its longest word is, if it was asked: a text that wraps gets no narrower.
    pub(crate) word: Option<f32>,
    /// A stepper's or a drop-down's options, as a hash, and the widest one's width. 0 for none.
    pub(crate) options: (u64, f32),
}

/// Nodes by a 64-bit hash, which it doesn't hash again. Cleared and refilled, it keeps its room.
pub(crate) type IdentMap = HashMap<u64, u32, BuildHasherDefault<IdentHasher>>;

/// Hashes a hash as itself.
#[derive(Debug, Default)]
pub(crate) struct IdentHasher(u64);

impl Hasher for IdentHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = mix(self.0, u64::from(byte));
        }
    }

    fn write_u64(&mut self, hash: u64) {
        self.0 = hash;
    }
}

/// `text`'s 64-bit hash, the same in every run.
pub(crate) fn hash(text: &str) -> u64 {
    let start = 0xcbf2_9ce4_8422_2325_u64;
    let hashed = text.bytes().fold(start, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    mix(hashed, text.len() as u64)
}

/// `a` hashed with `b`, in that order, such as a parent's identity and its child's mark.
pub(crate) fn mix(a: u64, b: u64) -> u64 {
    let mut x = a.rotate_left(26) ^ b.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Appends `key` to `into` as a node's name has it after its colon. A node's identity takes its
/// [`hash`].
pub(crate) fn write_key(key: Key<'_>, into: &mut String) {
    // Writing to a `String` never fails.
    match key {
        Key::Number(number) => write!(into, "{number}"),
        Key::Name(name) => write!(into, "{name}"),
    }
    .expect("a string takes any text");
}

/// A node of the tree.
#[derive(Clone, Debug)]
pub(crate) struct Node {
    /// What it's known by across rebuilds and reloads: its parent's identity mixed with its
    /// template's `mark`, and with its item's key where a `for` made it.
    pub(crate) ident: u64,
    pub(crate) kind: Kind,
    pub(crate) role: Role,
    /// Its whole name, its item's key included: `row:vsync`. A part has none.
    pub(crate) name: Option<Arc<str>>,
    pub(crate) parent: Option<u32>,
    /// The index past its subtree.
    pub(crate) end: u32,
    /// The button or widget at or above it, whose states it has. A highlight's nodes have the
    /// child it's at, which input moves with the focus.
    pub(crate) control: Option<u32>,
    /// Its node in the file. A part has its widget's.
    pub(crate) from: TemplateId,
    /// The item it's made from: its place in the list its template's `for` names.
    pub(crate) item: Option<u32>,
    pub(crate) style: StyleId,
    pub(crate) states: States,
    /// What its `show` says. [`shows`](Self::shows) says whether it's seen.
    pub(crate) visible: bool,
    /// Whether it takes its room while hidden.
    pub(crate) keeps_room: bool,
    /// Whether it, every node above it and the UI itself are visible. What doesn't show takes no
    /// input, though it may draw while it leaves.
    pub(crate) shows: bool,
    /// What its control says: no input reaches it. Set on the control itself.
    pub(crate) disabled: bool,
    /// Whether it's a button that stands for a control of every UI, so it never has the focus.
    pub(crate) aside: bool,
    /// Its text, a range of [`Tree::text`].
    pub(crate) text: Range<u32>,
    /// Which text it is, from 1: a new number whenever the text changes, never used before in its
    /// UI ([`UiState::texts`](crate::ui::UiState::texts)). So each text is measured once.
    pub(crate) text_version: u32,
    pub(crate) dirty: Dirty,
    pub(crate) life: Life,
    pub(crate) widget: Widget,
}

/// What a node is, as a file names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Row,
    Column,
    Stack,
    Scroll,
    Text,
    Image,
    Bar,
    Spacer,
    Area,
    Prompt,
    Button,
    Toggle,
    Slider,
    Stepper,
    Dropdown,
    Field,
}

impl Kind {
    /// Every kind, as the reference lists them.
    pub const ALL: [Self; 16] = [
        Self::Row,
        Self::Column,
        Self::Stack,
        Self::Scroll,
        Self::Text,
        Self::Image,
        Self::Bar,
        Self::Spacer,
        Self::Area,
        Self::Prompt,
        Self::Button,
        Self::Toggle,
        Self::Slider,
        Self::Stepper,
        Self::Dropdown,
        Self::Field,
    ];

    /// Its name, as a file writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Row => "row",
            Self::Column => "column",
            Self::Stack => "stack",
            Self::Scroll => "scroll",
            Self::Text => "text",
            Self::Image => "image",
            Self::Bar => "bar",
            Self::Spacer => "spacer",
            Self::Area => "area",
            Self::Prompt => "prompt",
            Self::Button => "button",
            Self::Toggle => "toggle",
            Self::Slider => "slider",
            Self::Stepper => "stepper",
            Self::Dropdown => "dropdown",
            Self::Field => "field",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// Whether it takes the focus: a button or a widget. Such a node is a control.
    pub fn is_control(self) -> bool {
        matches!(
            self,
            Self::Button
                | Self::Toggle
                | Self::Slider
                | Self::Stepper
                | Self::Dropdown
                | Self::Field
        )
    }

    /// Whether it only holds nodes: a row, a column, a stack or a scroll.
    pub(crate) fn is_container(self) -> bool {
        matches!(self, Self::Row | Self::Column | Self::Stack | Self::Scroll)
    }

    /// Whether nodes go in its braces. A control lays them out as a row does.
    pub(crate) fn holds_nodes(self) -> bool {
        self.is_container() || self.is_control()
    }
}

/// Why a node is in the tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Role {
    /// Its file, or a component, wrote it.
    #[default]
    Written,
    /// A widget's own. The number tells apart parts of one name: a stepper's second arrow is 1, an
    /// option is its place among them.
    Part(Part, u16),
    /// The top node of a highlight: its place in [`Tree::highlights`].
    Highlight(u16),
}

/// A widget's own nodes. A style's `part` blocks name all but [`Own`](Self::Own) and
/// [`Label`](Self::Label).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Part {
    /// The box that a widget's parts are in, its last child, or its first with `parts: first`.
    Own,
    /// A control's own text, such as a button's string or what's typed in a field. It has the
    /// `text` properties of its control's style.
    Label,
    Track,
    Filled,
    Knob,
    Switch,
    Arrow,
    Value,
    Options,
    Option,
    Caret,
    Selection,
    Hint,
    Fill,
    Trail,
    Bar,
    Cap,
    Icon,
    /// What a prompt's keys lie in: a row, and in its middle a column of the upper and the lower.
    Keys,
    Key,
}

impl Part {
    /// Every part, in the order of their discriminants.
    pub(crate) const ALL: [Self; 20] = [
        Self::Own,
        Self::Label,
        Self::Track,
        Self::Filled,
        Self::Knob,
        Self::Switch,
        Self::Arrow,
        Self::Value,
        Self::Options,
        Self::Option,
        Self::Caret,
        Self::Selection,
        Self::Hint,
        Self::Fill,
        Self::Trail,
        Self::Bar,
        Self::Cap,
        Self::Icon,
        Self::Keys,
        Self::Key,
    ];

    /// The name a `part` block gives it. Empty for the two no block names.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Own | Self::Label => "",
            Self::Track => "track",
            Self::Filled => "filled",
            Self::Knob => "knob",
            Self::Switch => "switch",
            Self::Arrow => "arrow",
            Self::Value => "value",
            Self::Options => "options",
            Self::Option => "option",
            Self::Caret => "caret",
            Self::Selection => "selection",
            Self::Hint => "hint",
            Self::Fill => "fill",
            Self::Trail => "trail",
            Self::Bar => "bar",
            Self::Cap => "cap",
            Self::Icon => "icon",
            Self::Keys => "keys",
            Self::Key => "key",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        (Self::ALL.into_iter()).find(|part| !part.name().is_empty() && part.name() == name)
    }
}

/// The states that hold of a node, or that a style's block asks for, as bits.
///
/// - `DISABLED` to `SELECTED` are the node's control's. A part has its widget's, its flags too.
/// - Of an open drop-down's options, only the lit one has `FOCUS`, and only the chosen one
///   `SELECTED`. They have no other state of the drop-down's, but its flags.
/// - `PAD` and `KEYS` say which device was used last, on every node.
/// - The eight flags are the node's own, in the order its [`Sheet`](crate::style::Sheet) numbers
///   them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct States(pub(crate) u16);

impl States {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const DISABLED: Self = Self(1);
    pub(crate) const PRESS: Self = Self(1 << 1);
    pub(crate) const FOCUS: Self = Self(1 << 2);
    pub(crate) const HOVER: Self = Self(1 << 3);
    pub(crate) const ON: Self = Self(1 << 4);
    pub(crate) const SELECTED: Self = Self(1 << 5);
    pub(crate) const PAD: Self = Self(1 << 6);
    pub(crate) const KEYS: Self = Self(1 << 7);

    /// A node's most flags, and so a file's.
    pub(crate) const FLAGS: usize = 8;

    /// Every state by its name in a style. The first six are from the strongest to the weakest,
    /// and the last two rank among flags, as the style writes them.
    pub(crate) const NAMED: [(&'static str, Self); 8] = [
        ("disabled", Self::DISABLED),
        ("press", Self::PRESS),
        ("focus", Self::FOCUS),
        ("hover", Self::HOVER),
        ("on", Self::ON),
        ("selected", Self::SELECTED),
        ("pad", Self::PAD),
        ("keys", Self::KEYS),
    ];

    /// The state of flag `index`, below [`FLAGS`](Self::FLAGS).
    pub(crate) fn flag(index: usize) -> Self {
        debug_assert!(index < Self::FLAGS, "flag {index}");
        Self(1 << (8 + index))
    }

    /// The state a style calls `name`, unless it's a flag's.
    pub(crate) fn named(name: &str) -> Option<Self> {
        let named = Self::NAMED.into_iter().find(|(named, _)| *named == name);
        named.map(|(_, state)| state)
    }

    /// How strong the block of a style that asks for these states is, from 0 for what asks for
    /// none.
    ///
    /// More required states outrank fewer. Ties at the same state count break by control states in
    /// order (`disabled` > `press` > `focus` > `hover` > `on` > `selected`); `pad`, `keys` and
    /// flags contribute 0.
    pub(crate) fn strength(self) -> usize {
        let count = self.0.count_ones() as usize;
        let mut ctrl = 0usize;
        if self.has(Self::DISABLED) {
            ctrl |= 32;
        }
        if self.has(Self::PRESS) {
            ctrl |= 16;
        }
        if self.has(Self::FOCUS) {
            ctrl |= 8;
        }
        if self.has(Self::HOVER) {
            ctrl |= 4;
        }
        if self.has(Self::ON) {
            ctrl |= 2;
        }
        if self.has(Self::SELECTED) {
            ctrl |= 1;
        }
        (count << 6) | ctrl
    }

    /// Whether every state of `other` holds. True for [`NONE`](Self::NONE).
    pub(crate) fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// This with `state` holding or not, as `holds` says.
    pub(crate) fn with(self, state: Self, holds: bool) -> Self {
        match holds {
            true => Self(self.0 | state.0),
            false => Self(self.0 & !state.0),
        }
    }

    /// The states that hold in one of the two and not the other.
    pub(crate) fn changed(self, other: Self) -> Self {
        Self(self.0 ^ other.0)
    }
}

impl BitOr for States {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for States {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl BitAnd for States {
    type Output = Self;

    fn bitand(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// What of a node, or of the whole tree, is to be worked out again, as bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Dirty(pub(crate) u8);

impl Dirty {
    pub(crate) const NONE: Self = Self(0);
    /// Its `target` and box: its states or its bound properties changed.
    pub(crate) const STYLE: Self = Self(1);
    /// The tree's layout: a box, a text, a size or what's visible changed.
    pub(crate) const LAYOUT: Self = Self(1 << 1);
    /// Its text: what it reads or its case changed.
    pub(crate) const TEXT: Self = Self(1 << 2);
    /// Where things draw, with no new layout: a scroll, a glide, an offset, a scale, an opacity or
    /// a value that a part shows changed.
    pub(crate) const PLACE: Self = Self(1 << 3);
    pub(crate) const ALL: Self = Self(0b1111);

    pub(crate) fn has(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub(crate) fn clear(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl BitOr for Dirty {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for Dirty {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// Where a node is between coming and going. Times are in seconds.
///
/// Only motion changes it, from `shows`: a node that shows and is `Gone` or leaving enters, and one
/// that stopped showing leaves. So a rebuild gives a kept node its old life, and a new one `Gone`.
/// Every node of a subtree that comes or goes runs its own `enter` or `leave`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Life {
    /// Its `enter` runs: for `t` so far, once `delay`, its place in its parent's stagger, is over.
    Entering {
        t: f32,
        delay: f32,
    },
    Alive,
    /// Its `leave` runs. It draws where it last was, outside layout, and takes no input.
    Leaving {
        t: f32,
    },
    /// It draws nothing: it's hidden and its `leave` is over, or it hasn't entered.
    #[default]
    Gone,
}

/// What a node holds because of its kind.
///
/// A bound value is the data's, and what input gives it goes there
/// ([`tree::touched`](crate::tree::touched)).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Widget {
    #[default]
    None,
    /// A part that shows how far a value is: a bar's `fill` and `trail`, a slider's `filled`, and a
    /// slider's or a toggle's `knob`. From 0 to 1, where it is as its `transition` moves it to the
    /// value ([`widgets::share`](crate::widgets::share)).
    Share(f32),
    Text {
        wrap: bool,
        /// The most lines it draws, 0 for any number.
        most: u32,
        /// How many of its characters draw. `None` for all.
        reveal: Option<u32>,
    },
    Image {
        /// `None` for one that didn't load, which draws nothing.
        image: Option<ImageId>,
        /// Its size in pixels, which it fits to at a unit a pixel.
        natural: Vec2,
        fit: Fit,
        /// Whether only its alpha draws, in `tint`, so `shine` and `reveal` work on it.
        mask: bool,
    },
    Bar {
        /// How much of its `max` it's at, from 0 to 1.
        value: f32,
    },
    Scroll {
        /// 0 across, 1 down.
        axis: usize,
        /// How far it's scrolled, in canvas units, and where it's going.
        ///
        /// `at` is past `most` only on its way back, after what's in it shrank.
        at: f32,
        to: f32,
        /// How far it goes, as layout last had it: how far its children reach past its room.
        most: f32,
        /// How far in from each edge its children fade, in canvas units.
        fade: f32,
    },
    Slider {
        min: f32,
        max: f32,
        /// 0 for none.
        step: f32,
        value: f32,
        /// Whether code changes the value: left and right give `Stepped`.
        by_code: bool,
    },
    Toggle {
        on: bool,
    },
    /// A stepper or a drop-down.
    Choice {
        /// Its options: a range of [`Tree::options`]. Empty for a stepper whose value code gives.
        options: Range<u32>,
        choice: u32,
    },
    /// A text field. What's typed is its `Label` part's text.
    Field {
        /// The most characters it holds.
        most: u32,
        /// The caret and the other end of its selection, in bytes of its text, each at a
        /// character's start. Equal with nothing selected.
        caret: u32,
        from: u32,
        /// How far its text is scrolled so the caret shows, in canvas units.
        scroll: f32,
    },
    Prompt,
}

/// How an image fills its box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Fit {
    /// Whole, inside the box, in its own shape.
    #[default]
    Contain,
    /// Over all of the box, in its own shape, cut at the box's edges.
    Cover,
    /// Over all of the box, in the box's shape.
    Stretch,
}

/// A container's highlight, at one of its children.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Highlight {
    /// Its top node, whose rectangle and scale follow `rect`.
    pub(crate) node: u32,
    /// The container it's in.
    pub(crate) of: u32,
    pub(crate) follows: Follows,
    /// The control it's at or going to. It stays at the last one as it fades out.
    pub(crate) child: Option<u32>,
    /// Where it is, as its `transition.place` moves it: in `Tree::base`'s terms, so it scrolls with
    /// the child. Layout lays its nodes out in it.
    pub(crate) rect: Rect,
}

/// Which child a highlight is at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Follows {
    /// The focused one.
    #[default]
    Focus,
    /// The one whose `selected` holds.
    Selected,
}

/// A subtree gone from the tree, drawn until the `leave`s in it end.
///
/// Its nodes are copied into [`UiState::leaving`](crate::ui::UiState::leaving), a tree of their
/// own, each with a [`Going`]. So nothing it needs goes with a rebuild, or with its file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Leaving {
    /// Its nodes there: `first` is its top, with no parent, and `end` is past its last.
    pub(crate) first: u32,
    pub(crate) end: u32,
    /// The node of the tree it draws before, or the tree's length to draw last. A rebuild finds it
    /// again.
    pub(crate) before: u32,
    /// What was above it: how it multiplies into the opacity, as of when it left.
    pub(crate) opacity: f32,
    /// What was above it: how it multiplies into the scale, as of when it left.
    pub(crate) scale: f32,
    /// Set as its last `leave` ends. [`tree::sweep`](crate::tree::sweep) drops its nodes.
    pub(crate) done: bool,
}

/// How a node gone from the tree leaves. It goes from its `target`, the look it left with, to this.
///
/// It's worked out as the node leaves, because its style may be gone after
/// ([`Styling::going`](crate::style::Styling::going)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Going {
    pub(crate) to: Look,
    /// [`Motion::None`] for a node whose style has no `leave`, which waits for the rest.
    pub(crate) motion: Motion,
}

/// Everything paint reads and motion animates. All of it is numbers, and
/// [`lanes`](Self::lanes) gives a property's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Look {
    /// Top left, top right, bottom left, bottom right, as a [`Piece::Panel`](crate::Piece) has
    /// them.
    pub(crate) fill: [Vec4; 4],
    pub(crate) border_color: Vec4,
    pub(crate) text_color: Vec4,
    pub(crate) tint: Vec4,
    pub(crate) shine_color: Vec4,
    pub(crate) shadow_color: Vec4,
    /// Across, down and the blur.
    pub(crate) shadow: Vec3,
    pub(crate) radius: f32,
    pub(crate) border: f32,
    pub(crate) softness: f32,
    pub(crate) opacity: f32,
    pub(crate) scale: f32,
    pub(crate) offset: Vec2,
    /// Where the band of light's middle is and its half width, in shares of the panel's width.
    pub(crate) shine: Vec2,
    /// How much shows from the left, from 0 to 1.
    pub(crate) reveal: f32,
    /// `light`: what its white shows at on an HDR display, in nits. 0 is the paper white.
    pub(crate) light: f32,
    /// The em in canvas units, the player's text size multiplied in.
    pub(crate) text_size: f32,
    /// Tracking, outline and shadow. `line` doesn't animate.
    pub(crate) text: TextLook,
    /// `text.glow`: the soft panel's reach past the text, in canvas units, and its color.
    pub(crate) glow: f32,
    pub(crate) glow_color: Vec4,
}

impl Default for Look {
    /// Nothing painted, nothing moved, text in white at 28 units.
    fn default() -> Self {
        Self {
            fill: [Vec4::ZERO; 4],
            border_color: Vec4::ZERO,
            text_color: Vec4::ONE,
            tint: Vec4::ONE,
            shine_color: Vec4::ZERO,
            shadow_color: Vec4::ZERO,
            shadow: Vec3::ZERO,
            radius: 0.0,
            border: 0.0,
            softness: 0.0,
            opacity: 1.0,
            scale: 1.0,
            offset: Vec2::ZERO,
            shine: Vec2::ZERO,
            reveal: 1.0,
            light: 0.0,
            text_size: 28.0,
            text: TextLook::default(),
            glow: 0.0,
            glow_color: Vec4::ZERO,
        }
    }
}

/// What a node's style gives that doesn't animate: what layout reads, and how text is set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Box_ {
    /// Across, then down, as each pair here is.
    pub(crate) size: [Size; 2],
    pub(crate) min: [f32; 2],
    /// Infinite for none.
    pub(crate) max: [f32; 2],
    /// Left, top, right, bottom, as `margin` is.
    pub(crate) padding: [f32; 4],
    pub(crate) margin: [f32; 4],
    pub(crate) gap: f32,
    /// Where its children go.
    pub(crate) align: [Align; 2],
    /// Where it goes in its parent instead of its parent's `align`.
    pub(crate) anchor: Option<[Align; 2]>,
    pub(crate) clips: bool,
    pub(crate) font: FontId,
    pub(crate) case: Case,
    /// Where a text's lines go across its box.
    pub(crate) text_align: Align,
    /// `fill: image …`, which draws in `tint` where the fill's colors would.
    pub(crate) picture: Option<Picture>,
}

impl Box_ {
    /// The defaults of a node of `kind`.
    pub(crate) fn of(kind: Kind) -> Self {
        let align = match kind {
            Kind::Stack => Align::Center,
            _ => Align::Start,
        };
        Self {
            size: [Size::Fit; 2],
            min: [0.0; 2],
            max: [f32::INFINITY; 2],
            padding: [0.0; 4],
            margin: [0.0; 4],
            gap: 0.0,
            align: [align; 2],
            anchor: None,
            clips: kind == Kind::Scroll,
            font: FontId::DEFAULT,
            case: Case::AsWritten,
            text_align: Align::Start,
            picture: None,
        }
    }
}

/// A node's size along an axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Size {
    /// What it holds.
    #[default]
    Fit,
    /// Canvas units.
    Fixed(f32),
    /// Its share of the room its siblings leave.
    Fill(f32),
    /// A fraction of the parent's whole room: `62%` is 0.62.
    Of(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Case {
    #[default]
    AsWritten,
    Upper,
    Lower,
}

/// A texture as a fill, cut into nine unless `slice` is 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Picture {
    pub(crate) image: ImageId,
    /// How far in the corners and edges reach, as a fraction of the texture, at most a half.
    pub(crate) slice: f32,
    /// How wide they draw, in canvas units.
    pub(crate) width: f32,
}
