//! What a UI and its host pass each other: what the host lends, the input it gives, the events it
//! gets back, and the pieces it draws.

use std::ops::Range;
use std::sync::Arc;

use gg_core::math::{Vec2, Vec4};

use crate::library::Library;

/// A font of the host's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontId(pub u32);

impl FontId {
    /// The host's own font, for a name that doesn't load.
    pub const DEFAULT: Self = Self(0);
}

/// A texture of the host's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ImageId(pub u32);

/// A sound of the host's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SoundId(pub u32);

/// What the host gives: text's sizes.
///
/// `size` is the em in canvas units, the player's text size applied. `tracking` and `line` are in
/// ems, as [`TextLook`] has them. Bytes of a text are at characters' starts. A character isn't
/// always a glyph, and a line doesn't always run left to right: only the host knows.
pub trait Measure {
    /// The size of `text`'s box in canvas units, its lines broken only at `\n`.
    fn measure(&mut self, text: &str, font: FontId, size: f32, tracking: f32, line: f32) -> Vec2;

    /// The size of `text`'s box in canvas units, where byte offsets in `soft_breaks` are soft
    /// line wraps (replacing spaces with `\n`) rather than hard paragraph breaks.
    fn measure_wrapped(
        &mut self,
        text: &str,
        soft_breaks: &[u32],
        font: FontId,
        size: f32,
        tracking: f32,
        line: f32,
    ) -> Vec2 {
        let _ = soft_breaks;
        self.measure(text, font, size, tracking, line)
    }

    /// Appends `text` to `into` with spaces made `\n` so no line is wider than `width`.
    ///
    /// It keeps every byte's place, so a byte of `text` is the same byte of what it appends.
    fn wrap(
        &mut self,
        text: &str,
        font: FontId,
        size: f32,
        tracking: f32,
        width: f32,
        into: &mut String,
    );

    /// How far across a line of text the caret before byte `at` is, in canvas units.
    fn caret(&mut self, text: &str, font: FontId, size: f32, tracking: f32, at: usize) -> f32;

    /// The byte of a line of text whose caret is nearest `x` canvas units across.
    fn byte_at(&mut self, text: &str, font: FontId, size: f32, tracking: f32, x: f32) -> usize;

    /// Appends the horizontal `(start, end)` visual highlight spans in canvas units for byte range
    /// `range` of a single-line `text`.
    ///
    /// Clears `into` first. Bidirectional text can split one logical range into multiple disjoint
    /// visual spans.
    fn selection(
        &mut self,
        text: &str,
        font: FontId,
        size: f32,
        tracking: f32,
        range: Range<usize>,
        into: &mut Vec<(f32, f32)>,
    ) {
        into.clear();
        if range.start >= range.end {
            return;
        }
        let a = self.caret(text, font, size, tracking, range.start);
        let b = self.caret(text, font, size, tracking, range.end);
        let (lo, hi) = (a.min(b), a.max(b));
        if hi > lo {
            into.push((lo, hi));
        }
    }

    /// Whether `text` runs right to left, by its first strong character.
    ///
    /// Its `text.align` start is then its box's right, and a field's Left and Right keys swap.
    fn right_to_left(&mut self, text: &str) -> bool {
        let _ = text;
        false
    }
}

/// What the host gives: names to handles, and what's written on keys and buttons.
///
/// A name is as a file or a theme writes it: an asset ID, a path from the asset root, or a name of
/// the engine's, such as `inter`, `gg:mark` or `gg:move`. The host warns of one that gives `None`.
pub trait Assets {
    fn font(&mut self, name: &str) -> Option<FontId>;

    /// The image and its size in pixels.
    fn image(&mut self, name: &str) -> Option<(ImageId, Vec2)>;

    fn sound(&mut self, name: &str) -> Option<SoundId>;

    /// Appends what's on the key or pad button for `prompt` on `device`: `Space`, `A`, `Cross`.
    ///
    /// Returns how it's written, which says what part of the prompt shows it. It appends nothing for
    /// an action that has no binding there.
    fn prompt(&mut self, prompt: Prompt<'_>, device: Device, into: &mut String) -> Legend;
}

/// How [`Assets::prompt`] writes what's on a prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Legend {
    /// In words, on the prompt's one `cap`: `Space`.
    Words,
    /// In pictures, on its `icon`: characters that a font of the host's draws as buttons.
    Pictures,
    /// On a `key` each, for keys that go together as W, A, S and D do.
    ///
    /// They're the up, left, down and right ones, with [`NEXT`](Self::NEXT) between them, and lie as
    /// on a keyboard. One that isn't there is empty, so two keys that go left and right are side by
    /// side. A key's second line is under its first, such as an arrow under a letter.
    Keys,
}

impl Legend {
    /// What's between two keys of [`Keys`](Self::Keys).
    pub const NEXT: char = '\t';
}

/// What a `prompt` node is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt<'a> {
    /// A discrete control of every UI: `confirm`, `back`, `next`, `previous` or `alt`.
    Control(Control),
    /// Focus navigation (`move`), with whether the UI's file also accepts W, A, S and D.
    Move { wasd: bool },
    /// A game's action, by its name.
    Action(&'a str),
}

impl Prompt<'_> {
    /// Every control name a `prompt`'s `control` property accepts.
    pub const CONTROLS: [&'static str; 6] = ["confirm", "back", "next", "previous", "alt", "move"];

    /// The prompt a `control` property names in a file whose `wasd` flag is `wasd`.
    pub fn control(name: &str, wasd: bool) -> Option<Self> {
        match name {
            "move" => Some(Self::Move { wasd }),
            name => Control::named(name).map(Self::Control),
        }
    }
}

/// A discrete control of every UI, as the `control` of a prompt or a button names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Confirm,
    Back,
    Next,
    Previous,
    Alt,
}

impl Control {
    /// Every discrete control by its name in a file.
    pub const NAMED: [(&'static str, Self); 5] = [
        ("confirm", Self::Confirm),
        ("back", Self::Back),
        ("next", Self::Next),
        ("previous", Self::Previous),
        ("alt", Self::Alt),
    ];

    /// The control a file calls `name`.
    pub fn named(name: &str) -> Option<Self> {
        let named = Self::NAMED.into_iter().find(|(named, _)| *named == name);
        named.map(|(_, control)| control)
    }
}

/// Reads the files that `use` names.
pub trait Source {
    /// The text of the file at `path` from the asset root, or why it can't be read.
    fn read(&mut self, path: &str) -> std::result::Result<String, String>;
}

/// What an asset a file names is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AssetKind {
    Font,
    Image,
    Sound,
}

/// A value code sets: [`UiInstance::set`](crate::UiInstance::set).
///
/// Numbers are `f64`s, so a whole number is exact up to 2^53.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Data<'a> {
    Number(f64),
    Flag(bool),
    Text(&'a str),
    /// Linear RGBA, alpha not multiplied in.
    Color(Vec4),
    /// An image's name. Text given to a slot that holds an image names one too.
    Asset(&'a str),
}

macro_rules! numbers {
    ($($number:ty),*) => {$(
        impl From<$number> for Data<'_> {
            fn from(number: $number) -> Self {
                Self::Number(number as f64)
            }
        }
    )*};
}
numbers!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize, f32, f64);

impl From<bool> for Data<'_> {
    fn from(flag: bool) -> Self {
        Self::Flag(flag)
    }
}

impl<'a> From<&'a str> for Data<'a> {
    fn from(text: &'a str) -> Self {
        Self::Text(text)
    }
}

impl<'a> From<&'a String> for Data<'a> {
    fn from(text: &'a String) -> Self {
        Self::Text(text)
    }
}

impl From<Vec4> for Data<'_> {
    fn from(color: Vec4) -> Self {
        Self::Color(color)
    }
}

impl<'a> From<&'a UiValue> for Data<'a> {
    /// What a widget holds, to set a name to: a choice as its option's place.
    fn from(value: &'a UiValue) -> Self {
        match value {
            UiValue::Number(number) => Self::from(*number),
            UiValue::On(on) => Self::Flag(*on),
            UiValue::Choice(choice) => Self::from(*choice),
            UiValue::Text(text) => Self::Text(text),
        }
    }
}

/// What tells a list's item from the others. Its nodes keep their state by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key<'a> {
    Number(u64),
    Name(&'a str),
}

macro_rules! keys {
    ($($number:ty),*) => {$(
        impl From<$number> for Key<'_> {
            fn from(number: $number) -> Self {
                Self::Number(number as u64)
            }
        }
    )*};
}
keys!(u8, u16, u32, u64, usize);

impl<'a> From<&'a str> for Key<'a> {
    fn from(name: &'a str) -> Self {
        Self::Name(name)
    }
}

impl<'a> From<&'a String> for Key<'a> {
    fn from(name: &'a String) -> Self {
        Self::Name(name)
    }
}

/// The device the player used last, which prompts follow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    /// The keyboard and the mouse.
    #[default]
    Keys,
    Pad(PadLook),
}

/// Whose names a pad's buttons go by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PadLook {
    #[default]
    Xbox,
    PlayStation,
    Nintendo,
    Other,
}

/// What the player's settings and device ask of every UI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ambient {
    /// What every text's size is multiplied by: 1 to 1.4.
    pub text_scale: f32,
    /// Whether things fade in place instead of moving.
    pub reduce_motion: bool,
    pub device: Device,
    /// A number the host changes when [`Assets::prompt`] may answer otherwise, as after the player
    /// rebinds a key.
    pub bindings: u64,
    /// What an HDR display shows the UI's white at, in nits, which `light` is measured against. 0
    /// on an SDR display, where `light` does nothing.
    pub paper_white: f32,
}

impl Default for Ambient {
    fn default() -> Self {
        Self {
            text_scale: 1.0,
            reduce_motion: false,
            device: Device::Keys,
            bindings: 0,
            paper_white: 0.0,
        }
    }
}

/// What a frame lends a UI.
pub struct Frame<'a> {
    pub library: &'a Library,
    pub measure: &'a mut dyn Measure,
    pub assets: &'a mut dyn Assets,
    pub ambient: Ambient,
    /// The view in canvas units, 1,080 down.
    pub view: Vec2,
    /// The view's pixels in a canvas unit.
    pub pixel: f32,
}

/// Where a text or a node goes along an axis: `start`, `center` or `end`.
///
/// `start` across is the left, except for a text that runs right to left, whose `text.align`
/// starts on its box's right. Nodes lay out from the left in any language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

impl Align {
    /// The share of the spare room before what's aligned: none, half or all.
    pub fn share(self) -> f32 {
        match self {
            Self::Start => 0.0,
            Self::Center => 0.5,
            Self::End => 1.0,
        }
    }
}

/// A direction the focus moves in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Way {
    Left,
    Right,
    Up,
    Down,
}

/// What pressed confirm. Each has its own release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum By {
    Key,
    Pad,
}

/// What a key does to the text field with the focus. Home and End also take a slider to its ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edit {
    Left,
    Right,
    Home,
    End,
    Backspace,
    Delete,
    /// Selects everything.
    All,
    Copy,
    Cut,
}

/// What's held beside an [`Edit`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    /// Moves the caret and leaves the selection's other end.
    pub shift: bool,
}

/// What the player did, as the host tells a UI. Places are in canvas units from the view's top
/// left, +Y down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input<'a> {
    /// A direction went down, or is due again while held
    /// ([`UiInstance::repeat`](crate::UiInstance::repeat)).
    Move {
        way: Way,
        repeat: bool,
    },
    /// The direction was let go, so it repeats no more.
    Stop(Way),
    Confirm {
        down: bool,
        by: By,
    },
    Back,
    /// The tab after, 1, or before, -1.
    Next(i8),
    Alt,
    /// To the next control in the file's order, or the one before.
    Tab {
        back: bool,
    },
    /// Scrolls what's under the focus or the pointer by this much, + down.
    Page(f32),
    /// Where the pointer is now, or `None` as it leaves the view.
    Pointer(Option<Vec2>),
    /// The main button, where the pointer last was.
    Click {
        down: bool,
    },
    /// Canvas units the wheel scrolls by, + down and to the right.
    Wheel(Vec2),
    Typed(&'a str),
    Paste(&'a str),
    Edit(Edit, Mods),
    /// The window lost the focus: everything held is let go.
    Released,
}

/// What input did to a UI. Names are nodes', with the item's key after a colon where a `for` made
/// the node ([`key_of`], [`number_of`]).
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    /// The button was pressed, or Enter or South was pressed on the text field.
    Pressed(Arc<str>),
    /// Input moved the focus to this control.
    Focused(Arc<str>),
    /// Input gave the widget this value. If it's bound to a name, the data has it already.
    Changed(Arc<str>, UiValue),
    /// Left or right on a widget whose value is code's: a stepper without `options`, or a slider
    /// with `adjust: code`. `by` is -1 or 1. `repeat` says the direction is held.
    Stepped {
        name: Arc<str>,
        by: i32,
        repeat: bool,
    },
    /// The next tab was asked for, 1, or the previous, -1.
    Next(i8),
    /// Alt was pressed, and no button has it as its `shortcut`. Or a button whose `control` it is
    /// was clicked.
    Alt,
    /// Back, like [`Alt`](Self::Alt).
    Back,
}

/// What a widget holds.
#[derive(Clone, Debug, PartialEq)]
pub enum UiValue {
    /// A slider's, from its `min` to its `max`.
    Number(f32),
    /// Whether a toggle is on.
    On(bool),
    /// A stepper's or a drop-down's option, from 0.
    /// [`UiInstance::option`](crate::UiInstance::option) gives what it says.
    Choice(usize),
    /// What's typed in a text field.
    Text(String),
}

/// The key after the colon of an item's node: `key_of("row:vsync")` is `Some("vsync")`.
///
/// [`number_of`] gives a key that's a number as one.
pub fn key_of(name: &str) -> Option<&str> {
    name.split_once(':').map(|(_, key)| key)
}

/// The key of an item's node as the number that code gave the item: `number_of("slot:7")` is
/// `Some(7)`, of whichever integer type is wanted.
///
/// ```
/// # fn buy(_: u32) {}
/// # let name = "slot:7";
/// if let Some(slot) = gg_ui::number_of(name) {
///     buy(slot);
/// }
/// ```
///
/// `None` for a node of no item, a key that's a name, and a number that the type can't hold.
pub fn number_of<N: TryFrom<u64>>(name: &str) -> Option<N> {
    let key = key_of(name)?;
    let number = key.bytes().all(|byte| byte.is_ascii_digit());
    let key: u64 = key.parse().ok().filter(|_| number)?;
    key.try_into().ok()
}

/// A rectangle in canvas units from the view's top left, +Y down.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Its top left.
    pub at: Vec2,
    pub size: Vec2,
}

impl Rect {
    /// Its bottom right.
    pub fn end(&self) -> Vec2 {
        self.at + self.size
    }

    pub fn middle(&self) -> Vec2 {
        self.at + self.size / 2.0
    }

    /// Whether `point` is in it. Its top and left edges count and its others don't, so neighbors
    /// share no point.
    pub fn contains(&self, point: Vec2) -> bool {
        point.cmpge(self.at).all() && point.cmplt(self.end()).all()
    }

    /// It less `sides`: left, top, right, bottom. It has no size where they take it all.
    pub fn inside(&self, sides: [f32; 4]) -> Self {
        let [left, top, right, bottom] = sides;
        Self {
            at: self.at + Vec2::new(left, top),
            size: (self.size - Vec2::new(left + right, top + bottom)).max(Vec2::ZERO),
        }
    }

    /// The part of it that is in `other` too. It has no size where no part is.
    pub fn within(&self, other: Self) -> Self {
        let at = self.at.max(other.at);
        Self {
            at,
            size: (self.end().min(other.end()) - at).max(Vec2::ZERO),
        }
    }
}

/// What a UI draws, in order: canvas units from the view's top left, +Y down.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paint {
    pub pieces: Vec<Piece>,
    /// The pieces' texts, one after another.
    pub text: String,
    /// Soft-break byte offsets for wrapped [`Piece::Text`]s, each relative to its own text slice.
    pub soft_breaks: Vec<u32>,
    /// What the UIs painted into it since the last [`clear`](Self::clear) hold at most, added up.
    pub most: Most,
    /// Maximum soft-break entries across the painted UIs, so scrolling wrapped text allocates nothing.
    pub(crate) most_soft: usize,
}

impl Paint {
    /// Empties it and keeps its room, for the next frame.
    pub fn clear(&mut self) {
        self.pieces.clear();
        self.text.clear();
        self.soft_breaks.clear();
        self.most = Most::default();
        self.most_soft = 0;
    }
}

/// What a UI's paint holds at most, wherever its scrolls are and however their edges fade.
///
/// Paint counts it from each node's look. Room for it keeps paint, and what draws its pieces, from
/// allocating as the UI scrolls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Most {
    /// Clips included: each piece may follow one, and a paint may end with one.
    pub pieces: usize,
    /// Masks included.
    pub panels: usize,
    pub images: usize,
    pub texts: usize,
    /// The texts' bytes.
    pub text: usize,
    /// The glyphs the texts draw: a byte's worth each, again for a shadow, and again for an
    /// outline.
    pub glyphs: usize,
    /// The most glyphs one text draws.
    pub longest: usize,
}

/// One thing to draw. Colors are linear RGBA, alpha not multiplied in, with opacity in it.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    /// What follows draws only in here, until the next clip. `None` for the whole view.
    ///
    /// It's the whole clip: what clips a node and what clips its parents are one rectangle.
    Clip(Option<Rect>),
    /// A rectangle, as gg-renderer's `Panel` draws it.
    Panel {
        rect: Rect,
        /// Top left, top right, bottom left, bottom right.
        colors: [Vec4; 4],
        radius: f32,
        softness: f32,
        border: f32,
        border_color: Vec4,
        shine: Vec2,
        shine_color: Vec4,
        reveal: f32,
        mask: Option<ImageId>,
    },
    Image {
        rect: Rect,
        image: ImageId,
        tint: Vec4,
        /// The texture's corners: top left, then bottom right, from 0 to 1.
        uv: [Vec2; 2],
    },
    /// A text whole, as one piece: the host lays its glyphs out.
    Text {
        /// The point that `align` puts the text's box at.
        at: Vec2,
        /// Where `at` and `size` are going: the same, once nothing moves.
        ///
        /// Letters are crisp on whole pixels. So the host finds how far they'd move to be there at
        /// rest, and moves them by as much now. Text then glides with its panel, and lands crisp.
        rest: (Vec2, f32),
        /// Its bytes of [`Paint::text`].
        text: Range<u32>,
        /// Its soft-break offsets in [`Paint::soft_breaks`], each relative to `text`.
        soft_breaks: Range<u32>,
        font: FontId,
        size: f32,
        align: [Align; 2],
        color: Vec4,
        effects: TextLook,
        /// Alpha at the top and the bottom of the text's box, for a scroll's edge.
        fade: [f32; 2],
        /// How many of its bytes draw, at a character's start, each where the whole text puts it.
        /// `None` for all.
        shown: Option<u32>,
    },
}

/// What a text adds to its letters, in ems, +Y down.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextLook {
    /// How much more room is between letters.
    pub tracking: f32,
    /// How far apart baselines are, 0 for the font's own distance.
    pub line: f32,
    /// How far the outline reaches past the letters, 0 for none.
    pub outline: f32,
    pub outline_color: Vec4,
    /// How far the shadow is from the letters.
    pub shadow: Vec2,
    /// How far the shadow's edge fades.
    pub shadow_softness: f32,
    /// An alpha of 0 is no shadow.
    pub shadow_color: Vec4,
}
