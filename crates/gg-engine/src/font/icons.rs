//! Icons: pictures of what a player presses, which the engine's own fonts draw as characters.
//!
//! An icon is a character of Unicode's private use area, so a text holds one like a letter, and
//! it's drawn from the font's field, as sharp as the letters at any size. `Source::icon` gives a
//! button's. The engine's fonts have them all, and a game's own font has none.
//!
//! The fonts' fields ship with them. So only the test that writes those fields draws them
//! (`draw`), and no game links it.

#[cfg(test)]
mod draw;

use gg_core::math::DVec2;

#[cfg(test)]
pub(in crate::font) use draw::outlines;

use crate::{Direction, Stick};

/// The first icon's character. Inter has characters of its own from U+E000 to U+EEE1.
const FIRST: u32 = 0xf000;

/// The glyph ID of the first icon, past every ID a font file can give.
const GLYPHS: u32 = 0x1_0000;

/// What's left free on both sides of an icon.
const BEARING: f64 = 0.07;

/// A picture. `left` says which side of a gamepad it's on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Icon {
    /// A round button with a letter on it.
    Button(&'static str),
    /// A round button with a mark on it.
    Marked(Mark),
    /// A shoulder button, above a trigger.
    Shoulder {
        left: bool,
        says: &'static str,
    },
    Trigger {
        left: bool,
        says: &'static str,
    },
    /// A stick, pushed one way, or any way.
    Stick {
        says: &'static str,
        pushed: Option<Direction>,
    },
    /// A stick pressed in.
    Thumb(&'static str),
    /// The D-pad, with the ways that are meant: right, up, left and down.
    DPad([bool; 4]),
    /// The mouse, with one of its buttons meant.
    Mouse(Held),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Mark {
    Cross,
    Circle,
    Square,
    Triangle,
    /// Three lines: a menu.
    Lines,
    /// Two windows, one over the other.
    Windows,
    Plus,
    Minus,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Held {
    Left,
    Right,
    Middle,
}

/// Every icon. Its place here is its character's after [`FIRST`], so a new one goes last.
const ICONS: [Icon; 48] = {
    use Direction::{Down, Left, Right, Up};
    const fn stick(says: &'static str, pushed: Option<Direction>) -> Icon {
        Icon::Stick { says, pushed }
    }
    const fn shoulder(left: bool, says: &'static str) -> Icon {
        Icon::Shoulder { left, says }
    }
    const fn trigger(left: bool, says: &'static str) -> Icon {
        Icon::Trigger { left, says }
    }
    [
        Icon::Button("A"),
        Icon::Button("B"),
        Icon::Button("X"),
        Icon::Button("Y"),
        Icon::Marked(Mark::Cross),
        Icon::Marked(Mark::Circle),
        Icon::Marked(Mark::Square),
        Icon::Marked(Mark::Triangle),
        Icon::Marked(Mark::Lines),
        Icon::Marked(Mark::Windows),
        Icon::Marked(Mark::Plus),
        Icon::Marked(Mark::Minus),
        shoulder(true, "LB"),
        shoulder(false, "RB"),
        shoulder(true, "L1"),
        shoulder(false, "R1"),
        shoulder(true, "L"),
        shoulder(false, "R"),
        trigger(true, "LT"),
        trigger(false, "RT"),
        trigger(true, "L2"),
        trigger(false, "R2"),
        trigger(true, "ZL"),
        trigger(false, "ZR"),
        stick("L", None),
        stick("R", None),
        stick("L", Some(Right)),
        stick("L", Some(Up)),
        stick("L", Some(Left)),
        stick("L", Some(Down)),
        stick("R", Some(Right)),
        stick("R", Some(Up)),
        stick("R", Some(Left)),
        stick("R", Some(Down)),
        Icon::Thumb("LS"),
        Icon::Thumb("RS"),
        Icon::Thumb("L3"),
        Icon::Thumb("R3"),
        Icon::DPad([true; 4]),
        Icon::DPad([true, false, false, false]),
        Icon::DPad([false, true, false, false]),
        Icon::DPad([false, false, true, false]),
        Icon::DPad([false, false, false, true]),
        Icon::DPad([true, false, true, false]),
        Icon::DPad([false, true, false, true]),
        Icon::Mouse(Held::Left),
        Icon::Mouse(Held::Right),
        Icon::Mouse(Held::Middle),
    ]
};

impl Icon {
    /// `stick`, pushed one way, or any way.
    pub(crate) fn stick(stick: Stick, pushed: Option<Direction>) -> Self {
        let says = match stick {
            Stick::Left => "L",
            Stick::Right => "R",
        };
        Self::Stick { says, pushed }
    }

    /// Its character, if it's drawn.
    pub(crate) fn character(self) -> Option<char> {
        let at = ICONS.iter().position(|&icon| icon == self)?;
        char::from_u32(FIRST + at as u32)
    }

    /// Half as wide as it's drawn, and half as tall, in ems.
    fn half(self) -> DVec2 {
        match self {
            Self::Button(_) | Self::Marked(_) | Self::Thumb(_) => DVec2::splat(0.6),
            Self::Shoulder { .. } => DVec2::new(0.74, 0.43),
            Self::Trigger { .. } => DVec2::new(0.64, 0.58),
            Self::Stick { pushed: None, .. } | Self::DPad(_) => DVec2::splat(0.6),
            Self::Stick { .. } => DVec2::splat(0.66),
            Self::Mouse(_) => DVec2::new(0.43, 0.62),
        }
    }

    fn advance(self) -> f64 {
        2.0 * (self.half().x + BEARING)
    }
}

/// The glyph of `character`, if it's an icon's, and how far on the next one is, in ems.
pub(super) fn glyph_of(character: char) -> Option<(u32, f32)> {
    let at = (character as u32).checked_sub(FIRST)?;
    let icon = ICONS.get(at as usize)?;
    Some((GLYPHS + at, icon.advance() as f32))
}

/// `text` with each icon by its name, for who reads it without seeing it, such as an agent: `[A]`,
/// `[Left Stick]`.
#[cfg(any(feature = "dev", test))]
pub(crate) fn spelled(text: &str) -> String {
    let icon = |character: char| ICONS.get((character as usize).checked_sub(FIRST as usize)?);
    let mut spelled = String::with_capacity(text.len());
    for character in text.chars() {
        match icon(character) {
            Some(icon) => spelled.extend(["[", &icon.name(), "]"]),
            None => spelled.push(character),
        }
    }
    spelled
}

#[cfg(any(feature = "dev", test))]
impl Icon {
    /// Its name, as a button's label has it.
    fn name(self) -> String {
        let side = |says: &str| if says == "L" { "Left" } else { "Right" };
        match self {
            Self::Button(says) | Self::Thumb(says) => says.to_owned(),
            Self::Shoulder { says, .. } | Self::Trigger { says, .. } => says.to_owned(),
            Self::Marked(Mark::Lines) => "Menu".to_owned(),
            Self::Marked(Mark::Windows) => "View".to_owned(),
            Self::Marked(mark) => format!("{mark:?}"),
            Self::Stick { says, pushed } => match pushed {
                Some(way) => format!("{} Stick {way:?}", side(says)),
                None => format!("{} Stick", side(says)),
            },
            Self::DPad(ways) if ways == [true; 4] => "D-Pad".to_owned(),
            Self::DPad(ways) => {
                let names = ["Right", "Up", "Left", "Down"].into_iter().zip(ways);
                let names = names.filter_map(|(name, meant)| meant.then_some(name));
                names.fold("D-Pad".to_owned(), |all, name| all + " " + name)
            }
            Self::Mouse(held) => format!("{held:?} Mouse"),
        }
    }
}
