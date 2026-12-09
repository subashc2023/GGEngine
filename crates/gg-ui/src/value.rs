//! Properties a style may set: their names, what each takes, and their values.

use std::collections::HashMap;
use std::sync::Arc;

use gg_core::math::{Vec2, Vec3, Vec4};
use gg_diag::Code;

use crate::codes;
use crate::diag::{Span, Text, brief};
use crate::elsewhere;
use crate::host::{Align, AssetKind, Data};
use crate::node::{Box_, Case, Look, Picture, Size};
use crate::style::Handles;
use crate::template::{ExprId, Type};

/// The most canvas units a length may be. It's far past any view, so sums of thousands are finite.
pub(crate) const MOST_UNITS: f32 = 1e6;

/// The most nits a `light` may be: the most an HDR display's signal holds.
const MOST_LIGHT: f32 = 10_000.0;

/// How far a font's field reaches past its letters, in ems: the most of an outline or a blur.
pub(crate) const MOST_REACH: f32 = 0.08;

/// The most parts a value has, its tokens' parts counted.
pub(crate) const MOST_PARTS: usize = 16;

macro_rules! props {
    ($($prop:ident $name:literal $takes:literal,)*) => {
        /// A property that a style or a node gives a look or a box.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub(crate) enum Prop {
            $($prop,)*
        }

        impl Prop {
            /// Every property, in the order of their discriminants.
            pub(crate) const ALL: &[Self] = &[$(Self::$prop,)*];

            /// Its name, as a file writes it.
            pub(crate) fn name(self) -> &'static str {
                match self {
                    $(Self::$prop => $name,)*
                }
            }

            /// What it takes, as a refusal says it.
            fn takes(self) -> &'static str {
                match self {
                    $(Self::$prop => $takes,)*
                }
            }
        }
    };
}

props! {
    Width "width" "a length, `fit`, `fill`, `fill 2` or `50%`",
    Height "height" "a length, `fit`, `fill`, `fill 2` or `50%`",
    MinWidth "min_width" "a length",
    MaxWidth "max_width" "a length",
    MinHeight "min_height" "a length",
    MaxHeight "max_height" "a length",
    Padding "padding" "one length for every side, two for across and down, or four for left, top, \
                       right and bottom",
    Margin "margin" "one length for every side, two for across and down, or four for left, top, \
                     right and bottom",
    Gap "gap" "a length",
    Align "align" "`start`, `center` or `end`, across then down",
    Anchor "anchor" "`start`, `center` or `end`, across then down",
    Clip "clip" "`true` or `false`",
    Fill "fill" "a color, `across A B`, `down A B`, `corners A B C D`, or \
                 `image \"ui/frame.png\" slice 0.3 24`",
    Radius "radius" "a length",
    Border "border" "a width and a color, such as `2 $color.line`",
    Softness "softness" "a length",
    Shadow "shadow" "x, y, a blur and a color, such as `0 8 24 #000000@0.5`",
    Opacity "opacity" "a number from 0 to 1",
    Scale "scale" "a number, 1 for its own size",
    Offset "offset" "two lengths, across then down",
    Tint "tint" "a color, such as `#ff0000` or `$color.accent`",
    Shine "shine" "where its middle is and its half width, in shares of the width, and a color",
    Reveal "reveal" "a number from 0 to 1",
    Light "light" "a number of nits up to 10000, such as `1000`, or 0 for the paper white",
    TextSize "text.size" "a length in canvas units, such as `$type.body`",
    TextColor "text.color" "a color, such as `#ff0000` or `$color.accent`",
    TextTracking "text.tracking" "a number of ems, such as `0.14`",
    TextOutline "text.outline" "a width in ems, at most 0.08, and a color, such as `0.05 #000000`",
    TextShadow "text.shadow" "x, y and a blur in ems, the blur at most 0.08, and a color, such as \
                              `0 0.04 0.06 #000000@0.6`",
    TextGlow "text.glow" "a blur in canvas units and a color, such as `24 $color.accent@0.4`",
    TextFont "text.font" "a font's name, path or ID, such as `$font.strong`",
    TextCase "text.case" "`upper`, `lower` or `as_written`",
    TextAlign "text.align" "`start`, `center` or `end`",
    TextLine "text.line" "a number of ems, or 0 for the font's own",
}

impl Prop {
    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|prop| prop.name() == name)
    }

    /// Whether a transition, an `enter`, a `leave`, a `pulse` or a `loop` may move it.
    pub(crate) fn animates(self) -> bool {
        (Self::Fill as u8..=Self::TextGlow as u8).contains(&(self as u8))
    }

    /// Whether it says how text looks, so a control's own text takes it.
    pub(crate) fn is_text(self) -> bool {
        self as u8 >= Self::TextSize as u8
    }

    /// Whether its plain numbers are lengths, which may be in ems.
    fn is_length(self) -> bool {
        match self {
            Self::Opacity
            | Self::Scale
            | Self::Shine
            | Self::Reveal
            | Self::Light
            | Self::TextTracking
            | Self::TextOutline
            | Self::TextShadow
            | Self::TextLine => false,
            // Its ems would be its own.
            Self::TextSize => false,
            _ => true,
        }
    }

    /// The least and the most that its number `lane` may be.
    fn range(self, lane: usize) -> (f32, f32) {
        match self {
            Self::Offset => (-MOST_UNITS, MOST_UNITS),
            Self::Shadow if lane < 2 => (-MOST_UNITS, MOST_UNITS),
            Self::Opacity | Self::Reveal => (0.0, 1.0),
            Self::Scale => (0.0, 100.0),
            Self::Light => (0.0, MOST_LIGHT),
            Self::Shine if lane == 0 => (-10.0, 10.0),
            Self::Shine | Self::TextLine => (0.0, 10.0),
            Self::TextSize => (1.0, 4096.0),
            Self::TextTracking => (-1.0, 10.0),
            Self::TextShadow if lane < 2 => (-1.0, 1.0),
            Self::TextOutline | Self::TextShadow => (0.0, MOST_REACH),
            _ => (0.0, MOST_UNITS),
        }
    }
}

/// A set of properties, as bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Props(u64);

impl Props {
    pub(crate) fn has(self, prop: Prop) -> bool {
        self.0 & (1 << prop as u8) != 0
    }

    /// Adds `prop`. False if it was there.
    pub(crate) fn add(&mut self, prop: Prop) -> bool {
        let new = !self.has(prop);
        self.0 |= 1 << prop as u8;
        new
    }

    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Those in it, in order.
    pub(crate) fn iter(self) -> impl Iterator<Item = Prop> {
        Prop::ALL
            .iter()
            .copied()
            .filter(move |&prop| self.has(prop))
    }
}

/// A font, image or sound a sheet names: its place in the sheet's
/// [`names`](crate::style::Sheet::names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NameId(pub(crate) u32);

/// The assets a file names, each once.
#[derive(Debug, Default)]
pub(crate) struct Names {
    pub(crate) list: Vec<(AssetKind, Arc<str>)>,
    ids: HashMap<(AssetKind, Arc<str>), NameId>,
}

impl Names {
    pub(crate) fn id(&mut self, kind: AssetKind, name: &Arc<str>) -> NameId {
        let next = NameId(self.list.len() as u32);
        let id = *self.ids.entry((kind, name.clone())).or_insert(next);
        if id == next {
            self.list.push((kind, name.clone()));
        }
        id
    }
}

/// A property and its value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Set {
    pub(crate) prop: Prop,
    pub(crate) value: Value,
}

/// A property's value as written, its tokens resolved. Nothing in it is on the heap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Value {
    /// As many as the property has. Bit `i` of `ems` says that number `i` is in ems.
    Numbers {
        n: [f32; 4],
        ems: u8,
    },
    /// Numbers and a color: a border, a shadow, a shine.
    Colored {
        n: [f32; 3],
        ems: u8,
        color: Vec4,
    },
    /// A fill's corners, or four times a lone color.
    Colors([Vec4; 4]),
    Size {
        size: Size,
        ems: bool,
    },
    Aligns([Align; 2]),
    Flag(bool),
    Font(NameId),
    Case(Case),
    Picture {
        image: NameId,
        slice: f32,
        width: f32,
    },
}

/// A place in a value that data fills.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Hole {
    pub(crate) expr: ExprId,
    /// What a color's alpha is multiplied by.
    alpha: f32,
    /// The numbers it fills, or the corners, as bits.
    lanes: u8,
    color: bool,
}

impl Value {
    /// Fills `hole` of this, `prop`'s value, with `given`, held to what the property may be.
    ///
    /// The template's check gives each hole data of its own type, so other data changes nothing.
    /// Neither does a number that isn't finite.
    pub(crate) fn fill(&mut self, prop: Prop, hole: &Hole, given: Data<'_>) {
        match given {
            Data::Number(number) if !hole.color && number.is_finite() => {
                let lanes = (0..4).filter(|lane| hole.lanes & 1 << lane != 0);
                for lane in lanes {
                    let (least, most) = prop.range(lane);
                    let number = (number as f32).clamp(least, most);
                    match self {
                        Self::Numbers { n, .. } => n[lane] = number,
                        Self::Colored { n, .. } if lane < 3 => n[lane] = number,
                        Self::Size { size, .. } => *size = Size::Fixed(number),
                        _ => {}
                    }
                }
            }
            Data::Color(given) if hole.color && given.is_finite() => {
                let given = given.with_w(given.w * hole.alpha);
                match self {
                    Self::Colored { color, .. } => *color = given,
                    Self::Colors(colors) => {
                        for (lane, color) in colors.iter_mut().enumerate() {
                            if hole.lanes & 1 << lane != 0 {
                                *color = given;
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Puts `set` in `look` or `boxed`. `em` is the node's text size in canvas units.
///
/// A font or an image that didn't load leaves the host's font, or no image. `text.size` isn't put:
/// [`resolve`](crate::style::Styling::resolve) has it first, because ems read it.
pub(crate) fn put(set: &Set, em: f32, handles: &Handles, look: &mut Look, boxed: &mut Box_) {
    match set.value {
        Value::Numbers { n, ems } => {
            let n: [f32; 4] = std::array::from_fn(|lane| match ems & 1 << lane {
                0 => n[lane],
                _ => n[lane] * em,
            });
            match set.prop {
                Prop::MinWidth => boxed.min[0] = n[0],
                Prop::MinHeight => boxed.min[1] = n[0],
                Prop::MaxWidth => boxed.max[0] = n[0],
                Prop::MaxHeight => boxed.max[1] = n[0],
                Prop::Padding => boxed.padding = n,
                Prop::Margin => boxed.margin = n,
                Prop::Gap => boxed.gap = n[0],
                Prop::Radius => look.radius = n[0],
                Prop::Softness => look.softness = n[0],
                Prop::Opacity => look.opacity = n[0],
                Prop::Scale => look.scale = n[0],
                Prop::Offset => look.offset = Vec2::new(n[0], n[1]),
                Prop::Reveal => look.reveal = n[0],
                Prop::Light => look.light = n[0],
                Prop::TextTracking => look.text.tracking = n[0],
                Prop::TextLine => look.text.line = n[0],
                _ => {}
            }
        }
        Value::Colored { n, ems, color } => {
            let n: [f32; 3] = std::array::from_fn(|lane| match ems & 1 << lane {
                0 => n[lane],
                _ => n[lane] * em,
            });
            match set.prop {
                Prop::Border => (look.border, look.border_color) = (n[0], color),
                Prop::Shadow => (look.shadow, look.shadow_color) = (Vec3::from(n), color),
                Prop::Shine => (look.shine, look.shine_color) = (Vec2::new(n[0], n[1]), color),
                Prop::TextOutline => {
                    (look.text.outline, look.text.outline_color) = (n[0], color);
                }
                Prop::TextShadow => {
                    look.text.shadow = Vec2::new(n[0], n[1]);
                    (look.text.shadow_softness, look.text.shadow_color) = (n[2], color);
                }
                Prop::TextGlow => (look.glow, look.glow_color) = (n[0], color),
                _ => {}
            }
        }
        Value::Colors(colors) => match set.prop {
            Prop::Fill => (look.fill, boxed.picture) = (colors, None),
            Prop::Tint => look.tint = colors[0],
            Prop::TextColor => look.text_color = colors[0],
            _ => {}
        },
        Value::Size { size, ems } => {
            let size = match size {
                Size::Fixed(units) if ems => Size::Fixed(units * em),
                size => size,
            };
            boxed.size[usize::from(set.prop == Prop::Height)] = size;
        }
        Value::Aligns(aligns) => match set.prop {
            Prop::Align => boxed.align = aligns,
            Prop::Anchor => boxed.anchor = Some(aligns),
            Prop::TextAlign => boxed.text_align = aligns[0],
            _ => {}
        },
        Value::Flag(flag) => boxed.clips = flag,
        Value::Font(name) => boxed.font = handles.font(name),
        Value::Case(case) => boxed.case = case,
        Value::Picture {
            image,
            slice,
            width,
        } => {
            look.fill = [Vec4::ZERO; 4];
            boxed.picture = handles.image(image).map(|(image, _)| Picture {
                image,
                slice,
                width,
            });
        }
    }
}

/// The most numbers a property has in a [`Look`]: a fill's four colors.
pub(crate) const LANES: usize = 16;

impl Look {
    /// The numbers of `prop` and how many there are, so motion moves every property one way.
    ///
    /// None for a property that doesn't animate.
    pub(crate) fn lanes(&self, prop: Prop) -> ([f32; LANES], usize) {
        let mut look = *self;
        let mut lanes = [0.0; LANES];
        let mut count = 0;
        look.each_lane(prop, &mut |lane| {
            lanes[count] = *lane;
            count += 1;
        });
        (lanes, count)
    }

    /// Puts `lanes`, as [`lanes`](Self::lanes) gives them, in `prop`.
    pub(crate) fn set_lanes(&mut self, prop: Prop, lanes: &[f32; LANES]) {
        let mut at = 0;
        self.each_lane(prop, &mut |lane| {
            *lane = lanes[at];
            at += 1;
        });
    }

    fn each_lane(&mut self, prop: Prop, visit: &mut dyn FnMut(&mut f32)) {
        fn color(color: &mut Vec4, visit: &mut dyn FnMut(&mut f32)) {
            AsMut::<[f32; 4]>::as_mut(color).iter_mut().for_each(visit);
        }
        fn pair(pair: &mut Vec2, visit: &mut dyn FnMut(&mut f32)) {
            AsMut::<[f32; 2]>::as_mut(pair).iter_mut().for_each(visit);
        }
        match prop {
            Prop::Fill => {
                for corner in &mut self.fill {
                    color(corner, visit);
                }
            }
            Prop::Radius => visit(&mut self.radius),
            Prop::Border => {
                visit(&mut self.border);
                color(&mut self.border_color, visit);
            }
            Prop::Softness => visit(&mut self.softness),
            Prop::Shadow => {
                AsMut::<[f32; 3]>::as_mut(&mut self.shadow)
                    .iter_mut()
                    .for_each(&mut *visit);
                color(&mut self.shadow_color, visit);
            }
            Prop::Opacity => visit(&mut self.opacity),
            Prop::Scale => visit(&mut self.scale),
            Prop::Offset => pair(&mut self.offset, visit),
            Prop::Tint => color(&mut self.tint, visit),
            Prop::Shine => {
                pair(&mut self.shine, visit);
                color(&mut self.shine_color, visit);
            }
            Prop::Reveal => visit(&mut self.reveal),
            Prop::Light => visit(&mut self.light),
            Prop::TextSize => visit(&mut self.text_size),
            Prop::TextColor => color(&mut self.text_color, visit),
            Prop::TextTracking => visit(&mut self.text.tracking),
            Prop::TextOutline => {
                visit(&mut self.text.outline);
                color(&mut self.text.outline_color, visit);
            }
            Prop::TextShadow => {
                pair(&mut self.text.shadow, visit);
                visit(&mut self.text.shadow_softness);
                color(&mut self.text.shadow_color, visit);
            }
            Prop::TextGlow => {
                visit(&mut self.glow);
                color(&mut self.glow_color, visit);
            }
            _ => {}
        }
    }
}

/// How a value moves to another.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Motion {
    /// At once.
    #[default]
    None,
    Ease {
        seconds: f32,
        curve: Curve,
    },
    /// A critically damped spring, most of the way in 3 / `rate` seconds.
    Spring {
        rate: f32,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Curve {
    /// Starts and ends gently.
    #[default]
    Smooth,
    /// Starts at once and settles slowly.
    Arrive,
    Linear,
}

/// A part of a value with its tokens resolved.
#[derive(Clone, Debug)]
pub(crate) struct Flat {
    /// Where it's written: the token's place, for a token's parts.
    pub(crate) span: Span,
    pub(crate) lit: Lit,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Lit {
    Number(f64),
    Ems(f64),
    Percent(f64),
    Word(Arc<str>),
    /// Text that reads nothing.
    Text(Arc<str>),
    Color(Vec4),
    /// What data gives, and what its `@` multiplies a color's alpha by.
    Read {
        expr: ExprId,
        ty: Type,
        alpha: f32,
    },
}

impl Lit {
    /// What it is, as a message says of a token, whose value isn't in view.
    fn said(&self) -> String {
        match self {
            Self::Word(word) => format!("the word `{}`", brief(word)),
            Self::Number(number) => format!("the number {number}"),
            _ => self.called().to_owned(),
        }
    }

    /// What it is, as a message says it.
    pub(crate) fn called(&self) -> &'static str {
        match self {
            Self::Number(_) => "a number",
            Self::Ems(_) => "a length in ems",
            Self::Percent(_) => "a percentage",
            Self::Word(_) => "a word",
            Self::Text(_) => "text",
            Self::Color(_) => "a color",
            Self::Read { ty, .. } => ty.called(),
        }
    }

    /// The number it is, whatever it's in.
    fn number(&self) -> Option<f64> {
        match self {
            Self::Number(number) | Self::Ems(number) | Self::Percent(number) => Some(*number),
            _ => None,
        }
    }

    /// What's written for nothing of it, in a property that has several parts: `0` or `#00000000`.
    pub(crate) fn nothing(&self) -> Option<&'static str> {
        match self {
            Self::Number(_) | Self::Ems(_) => Some("0"),
            Self::Color(_) => Some("#00000000"),
            _ => None,
        }
    }

    /// Whether `other` can stand for it in a theme: a number for a number, a word for a word.
    pub(crate) fn like(&self, other: &Self) -> bool {
        let form = |lit: &Self| match lit {
            Self::Number(_) | Self::Ems(_) => 0,
            Self::Percent(_) => 1,
            Self::Word(_) | Self::Text(_) => 2,
            Self::Color(_) => 3,
            Self::Read { .. } => 4,
        };
        form(self) == form(other)
    }
}

/// Why a value can't be what it's given to.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) span: Span,
    pub(crate) code: Code,
    pub(crate) message: String,
}

/// A value's parts as they're read, for the property `name`, which takes `takes`.
pub(crate) struct Parts<'a> {
    name: &'a str,
    takes: &'a str,
    source: &'a Text,
    parts: &'a [Flat],
    at: usize,
    holes: Vec<Hole>,
}

impl<'a> Parts<'a> {
    pub(crate) fn new(name: &'a str, takes: &'a str, source: &'a Text, parts: &'a [Flat]) -> Self {
        Self {
            name,
            takes,
            source,
            parts,
            at: 0,
            holes: Vec::new(),
        }
    }

    fn peek(&self) -> Option<&'a Flat> {
        self.parts.get(self.at)
    }

    fn next(&mut self) -> Option<&'a Flat> {
        let part = self.peek();
        self.at += 1;
        part
    }

    /// Refuses `part`, or the value's end where a part is missing.
    pub(crate) fn refuse(&self, part: Option<&Flat>) -> Refusal {
        let Self {
            name,
            takes,
            source,
            parts,
            ..
        } = self;
        let Some(part) = part else {
            let span = parts.first().zip(parts.last());
            let span = span.map_or_else(Span::default, |(a, b)| a.span.to(b.span));
            let given = brief(source.slice(span));
            return Refusal {
                span,
                code: codes::UI_BAD_VALUE,
                message: format!("`{name}` takes {takes}: `{given}` leaves a part out"),
            };
        };
        let given = brief(source.slice(part.span));
        // What's behind a token or a name isn't in view.
        let called = match (&part.lit, given.as_bytes().first()) {
            (
                Lit::Read {
                    ty: Type::List(_), ..
                },
                _,
            ) => ", a list: its `count` is how many items it has".to_owned(),
            (Lit::Read { .. }, _) | (_, Some(b'$')) => format!(", {}", part.lit.said()),
            (Lit::Word(word), _) if takes.contains("`start`") => match &**word {
                "left" | "top" => ", which is `start` here".to_owned(),
                "right" | "bottom" => ", which is `end` here".to_owned(),
                "middle" => ", which is `center` here".to_owned(),
                "stretch" | "fill" => {
                    ": a child takes all the room by its own `width: fill` or `height: fill`"
                        .to_owned()
                }
                "space-between" | "space_between" | "space-around" | "between" => {
                    ": a `spacer` between two children takes what's spare".to_owned()
                }
                _ => String::new(),
            },
            (Lit::Word(word), _) if takes.contains("color") => match elsewhere::color(word) {
                Some(hex) => format!(", which is `{hex}` here"),
                None => String::new(),
            },
            _ => String::new(),
        };
        let code = match part.lit {
            Lit::Read { .. } => codes::UI_WRONG_TYPE,
            _ => codes::UI_BAD_VALUE,
        };
        Refusal {
            span: part.span,
            code,
            message: format!("`{name}` takes {takes}, not `{given}`{called}"),
        }
    }

    /// Refuses `part`, a number out of range.
    fn out_of_range(&self, part: &Flat, least: f32, most: f32) -> Refusal {
        let name = self.name;
        let given = brief(self.source.slice(part.span));
        let back = match (name, part.lit.number()) {
            ("margin" | "padding" | "gap", Some(number)) if number < 0.0 => {
                ". `offset` moves a node any way, and a `stack` has nodes over one another"
            }
            _ => "",
        };
        Refusal {
            span: part.span,
            code: codes::UI_BAD_VALUE,
            message: format!("`{name}` is from {least} to {most} here, and `{given}` isn't{back}"),
        }
    }

    /// Checks that every part was read, and gives what data fills.
    pub(crate) fn end(self) -> Result<Vec<Hole>, Refusal> {
        match self.peek() {
            Some(part) => {
                let given = brief(self.source.slice(part.span));
                let (name, takes) = (self.name, self.takes);
                Err(Refusal {
                    span: part.span,
                    code: codes::UI_BAD_VALUE,
                    message: format!("`{name}` takes {takes}, so `{given}` is a part too many"),
                })
            }
            None => Ok(self.holes),
        }
    }

    /// The next part as `prop`'s number `lanes`, and whether it's in ems. Data may fill it.
    fn lane(&mut self, prop: Prop, lanes: u8) -> Result<(f32, bool), Refusal> {
        let part = self.next();
        let first = lanes.trailing_zeros() as usize;
        let (number, ems) = match part.map(|part| &part.lit) {
            Some(Lit::Number(number)) => (*number as f32, false),
            Some(Lit::Ems(number)) if prop.is_length() => (*number as f32, true),
            Some(&Lit::Read {
                expr,
                ty: Type::Number | Type::Any,
                alpha: 1.0,
            }) => {
                self.holes.push(Hole {
                    expr,
                    alpha: 1.0,
                    lanes,
                    color: false,
                });
                return Ok((prop.range(first).0.max(0.0), false));
            }
            _ => return Err(self.refuse(part)),
        };
        let (least, most) = prop.range(first);
        match part {
            Some(part) if !(least..=most).contains(&number) => {
                Err(self.out_of_range(part, least, most))
            }
            _ => Ok((number, ems)),
        }
    }

    /// The next part as a color, for corners `lanes`. Data may fill it.
    fn color(&mut self, lanes: u8) -> Result<Vec4, Refusal> {
        let part = self.next();
        match part.map(|part| &part.lit) {
            Some(Lit::Color(color)) => Ok(*color),
            Some(&Lit::Read {
                expr,
                ty: Type::Color | Type::Any,
                alpha,
            }) => {
                self.holes.push(Hole {
                    expr,
                    alpha,
                    lanes,
                    color: true,
                });
                Ok(Vec4::ZERO)
            }
            _ => Err(self.refuse(part)),
        }
    }

    /// The next part as a plain number from `least` to `most`.
    pub(crate) fn number(&mut self, least: f32, most: f32) -> Result<f32, Refusal> {
        let part = self.next();
        match part.map(|part| (part, &part.lit)) {
            Some((part, Lit::Number(number))) => {
                let number = *number as f32;
                match (least..=most).contains(&number) {
                    true => Ok(number),
                    false => Err(self.out_of_range(part, least, most)),
                }
            }
            _ => Err(self.refuse(part)),
        }
    }

    /// Whether a number is next, for one that may be left out.
    fn number_next(&self) -> bool {
        matches!(self.peek().map(|part| &part.lit), Some(Lit::Number(_)))
    }

    /// The next part, if it's a word.
    fn word(&mut self) -> Option<&'a str> {
        match self.peek().map(|part| &part.lit) {
            Some(Lit::Word(word)) => {
                self.at += 1;
                Some(word)
            }
            _ => None,
        }
    }

    /// Passes `word` if it's next.
    pub(crate) fn eat(&mut self, word: &str) -> bool {
        let next = self.peek().map(|part| &part.lit);
        let found = matches!(next, Some(Lit::Word(next)) if **next == *word);
        self.at += usize::from(found);
        found
    }

    /// The next part as one of `choices`, each a word and what it means.
    pub(crate) fn choice<T: Copy>(&mut self, choices: &[(&str, T)]) -> Result<T, Refusal> {
        let part = self.next();
        if let Some(Lit::Word(word)) = part.map(|part| &part.lit)
            && let Some((_, choice)) = choices.iter().find(|(name, _)| **name == **word)
        {
            return Ok(*choice);
        }
        Err(self.refuse(part))
    }

    /// The next part as the name of an asset.
    pub(crate) fn asset(&mut self) -> Result<&'a Arc<str>, Refusal> {
        let part = self.next();
        match part.map(|part| &part.lit) {
            Some(Lit::Word(name) | Lit::Text(name)) if !name.is_empty() => Ok(name),
            _ => Err(self.refuse(part)),
        }
    }

    /// The next part, or what's missing, refused.
    pub(crate) fn any(&mut self) -> Result<&'a Flat, Refusal> {
        self.next().ok_or_else(|| self.refuse(None))
    }
}

pub(crate) const FLAGS: [(&str, bool); 2] = [("true", true), ("false", false)];

const SIDES: [(&str, Align); 3] = [
    ("start", Align::Start),
    ("center", Align::Center),
    ("end", Align::End),
];

/// Reads `parts` as the value of `prop`, and what data fills of it.
pub(crate) fn read(
    prop: Prop,
    parts: &[Flat],
    source: &Text,
    names: &mut Names,
) -> Result<(Value, Vec<Hole>), Refusal> {
    let mut parts = Parts::new(prop.name(), prop.takes(), source, parts);
    let value = match prop {
        Prop::Width | Prop::Height => size(prop, &mut parts)?,
        Prop::Padding | Prop::Margin => sides(prop, &mut parts)?,
        Prop::Offset => {
            let (x, x_ems) = parts.lane(prop, 1)?;
            let (y, y_ems) = parts.lane(prop, 2)?;
            Value::Numbers {
                n: [x, y, 0.0, 0.0],
                ems: u8::from(x_ems) | u8::from(y_ems) << 1,
            }
        }
        Prop::Align | Prop::Anchor => {
            let across = parts.choice(&SIDES)?;
            let down = match parts.peek() {
                Some(_) => parts.choice(&SIDES)?,
                None => across,
            };
            Value::Aligns([across, down])
        }
        Prop::TextAlign => Value::Aligns([parts.choice(&SIDES)?; 2]),
        Prop::Clip => Value::Flag(parts.choice(&FLAGS)?),
        Prop::Fill => fill(&mut parts, names)?,
        Prop::Tint | Prop::TextColor => Value::Colors([parts.color(0b1111)?; 4]),
        Prop::Border
        | Prop::Shadow
        | Prop::Shine
        | Prop::TextOutline
        | Prop::TextShadow
        | Prop::TextGlow => {
            let count = match prop {
                Prop::Shadow | Prop::TextShadow => 3,
                Prop::Shine => 2,
                _ => 1,
            };
            let (mut n, mut ems) = ([0.0; 3], 0);
            for (lane, n) in n.iter_mut().enumerate().take(count) {
                let (number, in_ems) = parts.lane(prop, 1 << lane)?;
                *n = number;
                ems |= u8::from(in_ems) << lane;
            }
            let color = parts.color(1)?;
            Value::Colored { n, ems, color }
        }
        Prop::TextFont => {
            let name = parts.asset()?;
            Value::Font(names.id(AssetKind::Font, name))
        }
        Prop::TextCase => Value::Case(parts.choice(&[
            ("upper", Case::Upper),
            ("lower", Case::Lower),
            ("as_written", Case::AsWritten),
        ])?),
        _ => {
            let (number, ems) = parts.lane(prop, 1)?;
            Value::Numbers {
                n: [number, 0.0, 0.0, 0.0],
                ems: ems.into(),
            }
        }
    };
    Ok((value, parts.end()?))
}

fn size(prop: Prop, parts: &mut Parts<'_>) -> Result<Value, Refusal> {
    let mut ems = false;
    let size = if parts.eat("fit") {
        Size::Fit
    } else if parts.eat("fill") {
        match parts.number_next() {
            true => Size::Fill(parts.number(0.001, MOST_UNITS)?),
            false => Size::Fill(1.0),
        }
    } else if let Some(&Lit::Percent(percent)) = parts.peek().map(|part| &part.lit) {
        let part = parts.any()?;
        if !(0.0..=100.0).contains(&percent) {
            return Err(parts.out_of_range(part, 0.0, 100.0));
        }
        Size::Of(percent as f32 / 100.0)
    } else {
        let (units, in_ems) = parts.lane(prop, 1)?;
        ems = in_ems;
        Size::Fixed(units)
    };
    Ok(Value::Size { size, ems })
}

/// One length, `x y`, or `left top right bottom`.
fn sides(prop: Prop, parts: &mut Parts<'_>) -> Result<Value, Refusal> {
    let lanes: &[u8] = match parts.parts.len() {
        1 => &[0b1111],
        2 => &[0b0101, 0b1010],
        3 => return Err(parts.refuse(None)),
        _ => &[0b0001, 0b0010, 0b0100, 0b1000],
    };
    let (mut n, mut ems) = ([0.0; 4], 0);
    for &lanes in lanes {
        let (number, in_ems) = parts.lane(prop, lanes)?;
        for (lane, n) in n.iter_mut().enumerate() {
            if lanes & 1 << lane != 0 {
                *n = number;
                ems |= u8::from(in_ems) << lane;
            }
        }
    }
    Ok(Value::Numbers { n, ems })
}

fn fill(parts: &mut Parts<'_>, names: &mut Names) -> Result<Value, Refusal> {
    let Some(form) = parts.word() else {
        return Ok(Value::Colors([parts.color(0b1111)?; 4]));
    };
    Ok(match form {
        "across" => {
            let (left, right) = (parts.color(0b0101)?, parts.color(0b1010)?);
            Value::Colors([left, right, left, right])
        }
        "down" => {
            let (top, bottom) = (parts.color(0b0011)?, parts.color(0b1100)?);
            Value::Colors([top, top, bottom, bottom])
        }
        "corners" => Value::Colors([
            parts.color(1)?,
            parts.color(2)?,
            parts.color(4)?,
            parts.color(8)?,
        ]),
        "image" => {
            let image = names.id(AssetKind::Image, parts.asset()?);
            let (slice, width) = match parts.eat("slice") {
                true => (parts.number(0.0, 0.5)?, parts.number(0.0, MOST_UNITS)?),
                false => (0.0, 0.0),
            };
            Value::Picture {
                image,
                slice,
                width,
            }
        }
        _ => {
            parts.at -= 1;
            return Err(parts.refuse(parts.peek()));
        }
    })
}

/// What a motion takes, as a refusal says it.
const MOTION: &str = "a motion: `none`, `ease 0.2`, `ease 0.2 arrive` (or `smooth` or `linear`), \
                      or `spring 22`";

/// Reads `parts` as the motion that `name` gives.
pub(crate) fn motion(name: &str, parts: &[Flat], source: &Text) -> Result<Motion, Refusal> {
    let mut parts = Parts::new(name, MOTION, source, parts);
    let motion = if parts.eat("none") {
        Motion::None
    } else if parts.eat("ease") {
        let seconds = parts.number(0.0, 60.0)?;
        let curve = match parts.peek() {
            Some(_) => parts.choice(&[
                ("smooth", Curve::Smooth),
                ("arrive", Curve::Arrive),
                ("linear", Curve::Linear),
            ])?,
            None => Curve::Smooth,
        };
        Motion::Ease { seconds, curve }
    } else if parts.eat("spring") {
        let rate = parts.number(0.1, 1000.0)?;
        Motion::Spring { rate }
    } else {
        return Err(parts.refuse(parts.peek()));
    };
    parts.end()?;
    Ok(motion)
}
