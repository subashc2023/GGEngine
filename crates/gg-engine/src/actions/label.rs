//! What a prompt writes for a source: the key's, button's or stick's name as players know it.
//!
//! A key goes by what the OS's layout types there, once the player has pressed it: winit says
//! that only as a key comes. Until then it goes by its name on a US keyboard.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, PoisonError, RwLock};

use super::{Direction, Source};
use crate::font::icons::{Held, Icon, Mark};
use crate::{Key, MouseButton, PadButton, PadKind, Stick, Trigger};

/// The labels the OS's layout gave the keys pressed so far, where they aren't the US names.
///
/// It's the process's, because the layout is the machine's and [`Source::label`] has no context.
/// Each label is kept till the process ends, so a prompt's text allocates nothing.
static LAYOUT: LazyLock<RwLock<HashMap<Key, &'static str>>> = LazyLock::new(RwLock::default);

/// How many times [`learn`] changed a label.
static LEARNED: AtomicU64 = AtomicU64::new(0);

/// How many times a key's label changed, so a prompt that shows one knows when to write it again.
pub(super) fn learned() -> u64 {
    LEARNED.load(Ordering::Relaxed)
}

impl Source {
    /// What a prompt writes for the source: `Space`, `A`, `Cross`, `Left Mouse`.
    ///
    /// - A pad's button goes by its name on pads of kind `pads`. [`PadButton::South`] is `A` on an
    ///   Xbox pad, `Cross` on a PlayStation's and `B` on a Nintendo's. Another pad's go by Xbox's
    ///   names, which most such pads print.
    /// - A letter or punctuation key goes by what the OS's layout types there, once the player has
    ///   pressed it: `KeyW` is `Z` on a French keyboard. Until then, and in a script the engine's
    ///   font lacks, it goes by its name on a US keyboard. A digit always goes by its digit.
    ///
    /// It allocates only for keys few keyboards have, and mouse buttons past the fifth.
    pub fn label(self, pads: PadKind) -> Cow<'static, str> {
        match self {
            Self::Key(key) => key_label(key),
            Self::Button(button) => match button {
                MouseButton::Left => "Left Mouse".into(),
                MouseButton::Right => "Right Mouse".into(),
                MouseButton::Middle => "Middle Mouse".into(),
                MouseButton::Back => "Mouse 4".into(),
                MouseButton::Forward => "Mouse 5".into(),
                MouseButton::Other(number) => format!("Mouse {number}").into(),
            },
            Self::PadButton(button) => pad_label(button, pads).into(),
            Self::PadTrigger(Trigger::Left) => pad_label(PadButton::LeftTrigger, pads).into(),
            Self::PadTrigger(Trigger::Right) => pad_label(PadButton::RightTrigger, pads).into(),
            Self::PadStick(stick, direction) => match (stick, direction) {
                (Stick::Left, Direction::Left) => "Left Stick Left",
                (Stick::Left, Direction::Right) => "Left Stick Right",
                (Stick::Left, Direction::Down) => "Left Stick Down",
                (Stick::Left, Direction::Up) => "Left Stick Up",
                (Stick::Right, Direction::Left) => "Right Stick Left",
                (Stick::Right, Direction::Right) => "Right Stick Right",
                (Stick::Right, Direction::Down) => "Right Stick Down",
                (Stick::Right, Direction::Up) => "Right Stick Up",
            }
            .into(),
        }
    }
}

impl Source {
    /// The character that draws the source as a picture, for a pad's buttons, sticks and D-pad and
    /// the mouse's first three buttons: `Press {icon} to jump`.
    ///
    /// It's as the source looks on pads of kind `pads`: [`PadButton::South`] is an A in a disc on
    /// an Xbox pad, and a cross in one on a PlayStation's. Another maker's look like Xbox's, as
    /// their [labels](Self::label) do.
    ///
    /// The engine's own fonts, Inter and Inter Bold, draw it, in a [`Text`](crate::Text), on a
    /// canvas and in UIs. Another font doesn't have it. A `prompt` in a UI file shows it by itself.
    /// `None` for a key, and for the few buttons that have only a name, such as PlayStation's
    /// Create.
    pub fn icon(self, pads: PadKind) -> Option<char> {
        use PadKind::{Nintendo, Other, PlayStation, Xbox};
        let icon = match self {
            Self::Key(_) => return None,
            Self::Button(MouseButton::Left) => Icon::Mouse(Held::Left),
            Self::Button(MouseButton::Right) => Icon::Mouse(Held::Right),
            Self::Button(MouseButton::Middle) => Icon::Mouse(Held::Middle),
            Self::Button(_) => return None,
            Self::PadTrigger(Trigger::Left) => {
                return Self::PadButton(PadButton::LeftTrigger).icon(pads);
            }
            Self::PadTrigger(Trigger::Right) => {
                return Self::PadButton(PadButton::RightTrigger).icon(pads);
            }
            Self::PadStick(stick, pushed) => Icon::stick(stick, Some(pushed)),
            Self::PadButton(button) => match (button, pads) {
                (PadButton::South, PlayStation) => Icon::Marked(Mark::Cross),
                (PadButton::East, PlayStation) => Icon::Marked(Mark::Circle),
                (PadButton::West, PlayStation) => Icon::Marked(Mark::Square),
                (PadButton::North, PlayStation) => Icon::Marked(Mark::Triangle),
                (
                    PadButton::South | PadButton::East | PadButton::West | PadButton::North,
                    Xbox | Nintendo | Other,
                ) => Icon::Button(pad_label(button, pads)),
                (PadButton::LeftShoulder | PadButton::RightShoulder, _) => Icon::Shoulder {
                    left: button == PadButton::LeftShoulder,
                    says: pad_label(button, pads),
                },
                (PadButton::LeftTrigger | PadButton::RightTrigger, _) => Icon::Trigger {
                    left: button == PadButton::LeftTrigger,
                    says: pad_label(button, pads),
                },
                (PadButton::LeftThumb | PadButton::RightThumb, _) => {
                    Icon::Thumb(pad_label(button, pads))
                }
                (PadButton::Start, Nintendo) => Icon::Marked(Mark::Plus),
                (PadButton::Select, Nintendo) => Icon::Marked(Mark::Minus),
                (PadButton::Start, Xbox | PlayStation | Other) => Icon::Marked(Mark::Lines),
                (PadButton::Select, Xbox | Other) => Icon::Marked(Mark::Windows),
                (PadButton::Select, PlayStation) | (PadButton::Mode, _) => return None,
                (PadButton::DPadRight, _) => Icon::DPad([true, false, false, false]),
                (PadButton::DPadUp, _) => Icon::DPad([false, true, false, false]),
                (PadButton::DPadLeft, _) => Icon::DPad([false, false, true, false]),
                (PadButton::DPadDown, _) => Icon::DPad([false, false, false, true]),
            },
        };
        icon.character()
    }
}

/// A pad button's name on pads of kind `pads`.
fn pad_label(button: PadButton, pads: PadKind) -> &'static str {
    use PadKind::{Nintendo, Other, PlayStation, Xbox};
    match (button, pads) {
        (PadButton::South, Xbox | Other) => "A",
        (PadButton::South, PlayStation) => "Cross",
        (PadButton::South, Nintendo) => "B",
        (PadButton::East, Xbox | Other) => "B",
        (PadButton::East, PlayStation) => "Circle",
        (PadButton::East, Nintendo) => "A",
        (PadButton::North, Xbox | Other) => "Y",
        (PadButton::North, PlayStation) => "Triangle",
        (PadButton::North, Nintendo) => "X",
        (PadButton::West, Xbox | Other) => "X",
        (PadButton::West, PlayStation) => "Square",
        (PadButton::West, Nintendo) => "Y",
        (PadButton::LeftShoulder, Xbox | Other) => "LB",
        (PadButton::LeftShoulder, PlayStation) => "L1",
        (PadButton::LeftShoulder, Nintendo) => "L",
        (PadButton::RightShoulder, Xbox | Other) => "RB",
        (PadButton::RightShoulder, PlayStation) => "R1",
        (PadButton::RightShoulder, Nintendo) => "R",
        (PadButton::LeftTrigger, Xbox | Other) => "LT",
        (PadButton::LeftTrigger, PlayStation) => "L2",
        (PadButton::LeftTrigger, Nintendo) => "ZL",
        (PadButton::RightTrigger, Xbox | Other) => "RT",
        (PadButton::RightTrigger, PlayStation) => "R2",
        (PadButton::RightTrigger, Nintendo) => "ZR",
        (PadButton::Select, Xbox) => "View",
        (PadButton::Select, PlayStation) => "Create",
        (PadButton::Select, Nintendo) => "Minus",
        (PadButton::Select, Other) => "Select",
        (PadButton::Start, Xbox) => "Menu",
        (PadButton::Start, PlayStation) => "Options",
        (PadButton::Start, Nintendo) => "Plus",
        (PadButton::Start, Other) => "Start",
        (PadButton::Mode, Xbox) => "Xbox",
        (PadButton::Mode, PlayStation) => "PS",
        (PadButton::Mode, Nintendo | Other) => "Home",
        (PadButton::LeftThumb, PlayStation) => "L3",
        (PadButton::LeftThumb, Xbox | Nintendo | Other) => "LS",
        (PadButton::RightThumb, PlayStation) => "R3",
        (PadButton::RightThumb, Xbox | Nintendo | Other) => "RS",
        (PadButton::DPadUp, _) => "D-Pad Up",
        (PadButton::DPadDown, _) => "D-Pad Down",
        (PadButton::DPadLeft, _) => "D-Pad Left",
        (PadButton::DPadRight, _) => "D-Pad Right",
    }
}

/// `key`'s label, by the layout if a press of it has said.
fn key_label(key: Key) -> Cow<'static, str> {
    let layout = LAYOUT.read().unwrap_or_else(PoisonError::into_inner);
    if let Some(&label) = layout.get(&key) {
        return label.into();
    }
    let (mac, windows) = (cfg!(target_os = "macos"), cfg!(target_os = "windows"));
    let [alt, command] = match (mac, windows) {
        (true, _) => [["Left Option", "Right Option"], ["Left Cmd", "Right Cmd"]],
        (_, true) => [["Left Alt", "Right Alt"], ["Left Win", "Right Win"]],
        _ => [["Left Alt", "Right Alt"], ["Left Super", "Right Super"]],
    };
    let name = key.name();
    match key {
        Key::Backquote => "`",
        Key::Backslash => "\\",
        Key::BracketLeft => "[",
        Key::BracketRight => "]",
        Key::Comma => ",",
        Key::Equal => "=",
        Key::Minus => "-",
        Key::Period => ".",
        Key::Quote => "'",
        Key::Semicolon => ";",
        Key::Slash => "/",
        Key::AltLeft => alt[0],
        Key::AltRight => alt[1],
        Key::SuperLeft => command[0],
        Key::SuperRight => command[1],
        Key::ControlLeft => "Left Ctrl",
        Key::ControlRight => "Right Ctrl",
        Key::ShiftLeft => "Left Shift",
        Key::ShiftRight => "Right Shift",
        Key::Enter if mac => "Return",
        Key::Escape => "Esc",
        Key::CapsLock => "Caps Lock",
        Key::PageDown => "Page Down",
        Key::PageUp => "Page Up",
        Key::ArrowDown => "Down Arrow",
        Key::ArrowLeft => "Left Arrow",
        Key::ArrowRight => "Right Arrow",
        Key::ArrowUp => "Up Arrow",
        Key::NumLock => "Num Lock",
        Key::NumpadAdd => "Num +",
        Key::NumpadDecimal => "Num .",
        Key::NumpadDivide => "Num /",
        Key::NumpadEnter => "Num Enter",
        Key::NumpadMultiply => "Num *",
        Key::NumpadSubtract => "Num -",
        Key::Numpad0 => "Num 0",
        Key::Numpad1 => "Num 1",
        Key::Numpad2 => "Num 2",
        Key::Numpad3 => "Num 3",
        Key::Numpad4 => "Num 4",
        Key::Numpad5 => "Num 5",
        Key::Numpad6 => "Num 6",
        Key::Numpad7 => "Num 7",
        Key::Numpad8 => "Num 8",
        Key::Numpad9 => "Num 9",
        // `KeyW` is `W`, `Digit1` is `1`, and `Space`, `Tab` and `F5` are their names.
        _ => match name.strip_prefix("Key").or(name.strip_prefix("Digit")) {
            Some(rest) if rest.len() == 1 => rest,
            _ if name.len() > 2 && name[1..].contains(|c: char| c.is_ascii_uppercase()) => {
                return words(name).into();
            }
            _ => name,
        },
    }
    .into()
}

/// Learns that the OS's layout types `text` at `key`, with no modifier held, for `key`'s label.
///
/// Only a letter or punctuation key takes one, if `text` is a character the engine's font has:
/// Latin, Greek or Cyrillic. Once a key's label is known, it allocates nothing.
pub(crate) fn learn(key: Key, text: &str) {
    let mut chars = text.chars();
    let (Some(typed), None) = (chars.next(), chars.next()) else {
        return;
    };
    if !writes(key) || typed.is_control() || typed.is_whitespace() || typed >= '\u{530}' {
        return;
    }
    // A key's cap shows its capital, where that's one character: German's ß isn't `SS`.
    let mut capitals = typed.to_uppercase();
    let label = match (capitals.next(), capitals.next()) {
        (Some(capital), None) => capital,
        _ => typed,
    };
    let mut bytes = [0; 4];
    let label = &*label.encode_utf8(&mut bytes);
    if key_label(key) == label {
        return;
    }
    let mut layout = LAYOUT.write().unwrap_or_else(PoisonError::into_inner);
    layout.insert(key, super::file::kept(label));
    LEARNED.fetch_add(1, Ordering::Relaxed);
}

/// Whether `key` types a letter or punctuation, which differs by layout. A digit's key doesn't
/// count: French types `&` at `1`, but the key's cap shows the digit too.
pub(crate) fn writes(key: Key) -> bool {
    matches!(
        key,
        Key::Backquote
            | Key::Backslash
            | Key::BracketLeft
            | Key::BracketRight
            | Key::Comma
            | Key::Equal
            | Key::IntlBackslash
            | Key::IntlRo
            | Key::IntlYen
            | Key::Minus
            | Key::Period
            | Key::Quote
            | Key::Semicolon
            | Key::Slash
    ) || key.name().strip_prefix("Key").is_some_and(|k| k.len() == 1)
}

/// A name in code as words for people: `AimStick`, `aim_stick` and `Aim(Stick)` are `Aim Stick`.
///
/// A word starts at a capital after a small letter or digit, at a digit after a letter, at the last
/// of several capitals before a small letter, and after anything else. Each starts with a capital.
pub(super) fn words(name: &str) -> String {
    let mut words = String::with_capacity(name.len() + 4);
    let mut chars = name.chars().peekable();
    let mut before: Option<char> = None;
    while let Some(c) = chars.next() {
        if !c.is_alphanumeric() {
            before = None;
            continue;
        }
        let starts = match before {
            None => true,
            Some(before) if c.is_uppercase() => {
                !before.is_uppercase() || chars.peek().is_some_and(|next| next.is_lowercase())
            }
            Some(before) => c.is_numeric() && !before.is_numeric(),
        };
        if starts && !words.is_empty() {
            words.push(' ');
        }
        if starts {
            words.extend(c.to_uppercase());
        } else {
            words.push(c);
        }
        before = Some(c);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pad's buttons go by what its own kind prints. Nintendo's A and B trade places.
    #[test]
    fn a_pad_s_buttons_go_by_its_kind_s_names() {
        let kinds = [
            PadKind::Xbox,
            PadKind::PlayStation,
            PadKind::Nintendo,
            PadKind::Other,
        ];
        let named = [
            (PadButton::South, ["A", "Cross", "B", "A"]),
            (PadButton::East, ["B", "Circle", "A", "B"]),
            (PadButton::North, ["Y", "Triangle", "X", "Y"]),
            (PadButton::West, ["X", "Square", "Y", "X"]),
            (PadButton::LeftShoulder, ["LB", "L1", "L", "LB"]),
            (PadButton::RightTrigger, ["RT", "R2", "ZR", "RT"]),
            (PadButton::Start, ["Menu", "Options", "Plus", "Start"]),
            (PadButton::RightThumb, ["RS", "R3", "RS", "RS"]),
        ];
        for (button, names) in named {
            for (kind, name) in kinds.into_iter().zip(names) {
                assert_eq!(Source::PadButton(button).label(kind), name, "{kind:?}");
            }
        }
        // A trigger's travel goes by its trigger.
        let pull = Source::PadTrigger(Trigger::Left);
        assert_eq!(pull.label(PadKind::PlayStation), "L2");
        let up = Source::PadStick(Stick::Right, Direction::Up);
        assert_eq!(up.label(PadKind::Xbox), "Right Stick Up");
    }

    #[test]
    fn keys_and_mouse_buttons_go_by_the_names_players_know() {
        let named = [
            (Source::Key(Key::Space), "Space"),
            (Source::Key(Key::KeyW), "W"),
            (Source::Key(Key::Digit1), "1"),
            (Source::Key(Key::F5), "F5"),
            (Source::Key(Key::F12), "F12"),
            (Source::Key(Key::Slash), "/"),
            (Source::Key(Key::ShiftLeft), "Left Shift"),
            (Source::Key(Key::ArrowUp), "Up Arrow"),
            (Source::Key(Key::Numpad7), "Num 7"),
            (Source::Key(Key::Tab), "Tab"),
            (Source::Key(Key::MediaPlayPause), "Media Play Pause"),
            (Source::Button(MouseButton::Left), "Left Mouse"),
            (Source::Button(MouseButton::Back), "Mouse 4"),
            (Source::Button(MouseButton::Other(9)), "Mouse 9"),
        ];
        for (source, name) in named {
            assert_eq!(source.label(PadKind::Other), name);
        }
    }

    /// A pressed key goes by the layout's character, if the font has it. The keys here are ones no
    /// other test labels, because the process has one layout.
    #[test]
    fn a_key_goes_by_what_the_layout_types_there_once_pressed() {
        let label = |key| Source::Key(key).label(PadKind::Other);
        assert_eq!(label(Key::KeyQ), "Q");
        learn(Key::KeyQ, "a");
        assert_eq!(label(Key::KeyQ), "A", "French");
        learn(Key::KeyQ, "й");
        assert_eq!(label(Key::KeyQ), "Й", "Russian, after a change of layout");
        learn(Key::KeyQ, "q");
        assert_eq!(label(Key::KeyQ), "Q", "back to US");
        learn(Key::Minus, "ß");
        assert_eq!(label(Key::Minus), "ß");
        // The digits' caps show digits everywhere, and the font has no Arabic.
        learn(Key::Digit2, "é");
        assert_eq!(label(Key::Digit2), "2");
        learn(Key::KeyX, "ء");
        assert_eq!(label(Key::KeyX), "X");
        learn(Key::Tab, "t");
        assert_eq!(label(Key::Tab), "Tab");
    }

    #[test]
    fn a_name_in_code_is_words_to_a_player() {
        let named = [
            ("Walk", "Walk"),
            ("AimStick", "Aim Stick"),
            ("aim_stick", "Aim Stick"),
            ("jump", "Jump"),
            ("OpenHUDPanel", "Open HUD Panel"),
            ("Fire(2)", "Fire 2"),
            ("Slot12", "Slot 12"),
            ("Fire(Slot { n: 2 })", "Fire Slot N 2"),
            ("", ""),
        ];
        for (name, label) in named {
            assert_eq!(words(name), label, "{name}");
        }
    }
}
