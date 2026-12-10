//! Input state that layers poll: which keys and mouse buttons are held, and where the cursor is.

use crate::{Event, Key, MouseButton};

/// What's held and where the cursor is, as of the last event the layers were sent.
///
/// It follows those events, so a press the UI kept doesn't count. A key pressed and released
/// between two frames never shows as held. Layers needing every press take them from events.
///
/// Losing focus lets go of everything, because not every platform reports releases while
/// unfocused. A key already down as focus returns counts from its next press or first repeat.
/// A modifier counts from the frame after the window says it's held, Alt after Alt+Tab too:
///
/// - on the left, where the platform doesn't say which side;
/// - on macOS, from the next mouse or key event.
#[derive(Debug, Default)]
pub struct Input {
    /// Lists, not sets, because few are held at once.
    keys: Vec<Key>,
    buttons: Vec<MouseButton>,
    cursor: Option<[f64; 2]>,
}

impl Input {
    /// Whether `key` is held.
    pub fn key_down(&self, key: Key) -> bool {
        self.keys.contains(&key)
    }

    /// Whether the platform's command modifier is down: Cmd on macOS ([`Key::SuperLeft`] or
    /// [`Key::SuperRight`]), and Ctrl elsewhere.
    ///
    /// Outside macOS it counts Ctrl with Alt too, which Windows and some Linux layouts take as
    /// AltGr to type a character. The engine's paste and text fields leave Ctrl with Alt out.
    pub fn command_down(&self) -> bool {
        let [left, right] = if cfg!(target_os = "macos") {
            [Key::SuperLeft, Key::SuperRight]
        } else {
            [Key::ControlLeft, Key::ControlRight]
        };
        self.key_down(left) || self.key_down(right)
    }

    /// Whether the keys held make a text field's shortcut, such as select-all or copy, rather than
    /// a character.
    ///
    /// It is [`command_down`](Self::command_down), except Ctrl with Alt outside macOS. Windows and
    /// some Linux layouts take that as AltGr, which types.
    pub(crate) fn shortcut_down(&self) -> bool {
        self.shortcut(cfg!(target_os = "macos"))
    }

    fn shortcut(&self, macos: bool) -> bool {
        let held = |keys: [Key; 2]| keys.into_iter().any(|key| self.key_down(key));
        if macos {
            held([Key::SuperLeft, Key::SuperRight])
        } else {
            held([Key::ControlLeft, Key::ControlRight]) && !held([Key::AltLeft, Key::AltRight])
        }
    }

    /// Whether `button` is held.
    pub fn button_down(&self, button: MouseButton) -> bool {
        self.buttons.contains(&button)
    }

    /// The cursor in physical pixels from the window's top left.
    ///
    /// It is `None` outside the window and in headless runs. A drag leaving the window can keep
    /// reporting the cursor beyond the edges.
    pub fn cursor(&self) -> Option<[f64; 2]> {
        self.cursor
    }

    /// The keys held, in no order, for the debug overlays.
    #[cfg(feature = "dev")]
    pub(crate) fn keys_down(&self) -> impl Iterator<Item = Key> + '_ {
        self.keys.iter().copied()
    }

    /// The mouse buttons held, in no order, for the debug overlays.
    #[cfg(feature = "dev")]
    pub(crate) fn buttons_down(&self) -> impl Iterator<Item = MouseButton> + '_ {
        self.buttons.iter().copied()
    }

    pub(crate) fn record(&mut self, event: &Event<'_>) {
        match *event {
            Event::Key { key, pressed, .. } => hold(&mut self.keys, key, pressed),
            Event::MouseButton { button, pressed } => hold(&mut self.buttons, button, pressed),
            Event::CursorMoved { x, y } => self.cursor = Some([x, y]),
            Event::CursorLeft => self.cursor = None,
            Event::Focused(false) => {
                self.keys.clear();
                self.buttons.clear();
            }
            _ => {}
        }
    }
}

/// The modifier keys, a bit each in [`Modifiers`]' sets.
///
/// A family's left key comes before its right.
const MODIFIERS: [Key; 8] = [
    Key::ShiftLeft,
    Key::ShiftRight,
    Key::ControlLeft,
    Key::ControlRight,
    Key::AltLeft,
    Key::AltRight,
    Key::SuperLeft,
    Key::SuperRight,
];

/// `key`'s bit in [`Modifiers`]' sets; `None` for a key that isn't a modifier.
pub(crate) fn modifier_bit(key: Key) -> Option<u8> {
    let at = MODIFIERS.iter().position(|&modifier| modifier == key)?;
    Some(1 << at)
}

/// The modifiers the window says are held.
///
/// The layers get a press of such a modifier when they hold neither key of its family. That
/// happens for one pressed in another window, or while the UI had the keys.
#[derive(Debug, Default)]
pub(crate) struct Modifiers {
    /// The window's word, a bit per [`MODIFIERS`].
    held: u8,
    /// The presses given without a press from the window, each kept until its release.
    given: u8,
}

impl Modifiers {
    /// Takes the window's word on which modifier keys are held, a bit each as [`modifier_bit`]
    /// gives.
    pub(crate) fn set(&mut self, held: u8) {
        self.held = held;
    }

    /// The window's word on which modifier keys are held, a bit each as [`modifier_bit`] gives.
    pub(crate) fn held(&self) -> u8 {
        self.held
    }

    /// The events that bring the layers' `input` in line with the window.
    ///
    /// - If `presses`: a press of each held key whose family the layers hold neither key of.
    /// - A release of each key given the layers whose family is no longer held. macOS sends no
    ///   release of a modifier pressed in another window.
    pub(crate) fn missing(
        &mut self,
        input: &Input,
        presses: bool,
    ) -> impl Iterator<Item = Event<'static>> + use<> {
        let event = |key, pressed| Event::Key {
            key,
            pressed,
            repeat: false,
        };
        let mut events = [None; MODIFIERS.len()];
        for (family, keys) in MODIFIERS.chunks(2).enumerate() {
            let bits = 0b11 << (2 * family);
            let held = keys.iter().any(|&key| input.key_down(key));
            for (side, &key) in keys.iter().enumerate() {
                let bit = 1 << (2 * family + side);
                events[2 * family + side] = if self.held & bits != 0 {
                    let press = presses && !held && self.held & bit != 0;
                    if press {
                        self.given |= bit;
                    }
                    press.then(|| event(key, true))
                } else {
                    let given = self.given & bit != 0;
                    self.given &= !bit;
                    (given && input.key_down(key)).then(|| event(key, false))
                };
            }
        }
        events.into_iter().flatten()
    }

    /// Whether the layers take a key event the window sent.
    ///
    /// They don't take a press of a key given them, because they already hold it. This happens
    /// where the window says the key is held before it sends the press.
    pub(crate) fn takes(&mut self, key: Key, pressed: bool) -> bool {
        let Some(bit) = modifier_bit(key).filter(|&bit| self.given & bit != 0) else {
            return true;
        };
        if !pressed {
            self.given &= !bit;
        }
        !pressed
    }

    /// Whether the layers get `event` from the window, which also keeps the modifiers' state.
    ///
    /// A key event they don't take ([`takes`](Self::takes)) stops here. Losing focus forgets every
    /// modifier, because no release comes for one let go in another window.
    pub(crate) fn admits(&mut self, event: &Event<'_>) -> bool {
        match *event {
            Event::Key { key, pressed, .. } => self.takes(key, pressed),
            Event::Focused(false) => {
                *self = Self::default();
                true
            }
            _ => true,
        }
    }
}

/// Adds `item` to `held` on press, and removes it on release.
///
/// A held key's repeats are presses. A release can come without its press.
fn hold<T: PartialEq>(held: &mut Vec<T>, item: T, pressed: bool) {
    let at = held.iter().position(|held| *held == item);
    match (pressed, at) {
        (true, None) => held.push(item),
        (false, Some(at)) => {
            held.swap_remove(at);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_holds_until_its_release_however_often_it_repeats() {
        let mut input = Input::default();
        input.record(&Event::key(Key::KeyW, false, false));
        assert!(!input.key_down(Key::KeyW));
        input.record(&Event::key(Key::KeyW, true, false));
        input.record(&Event::key(Key::KeyW, true, true));
        input.record(&Event::key(Key::KeyW, true, true));
        input.record(&Event::key(Key::ShiftLeft, true, false));
        assert!(input.key_down(Key::KeyW));
        input.record(&Event::key(Key::KeyW, false, false));
        assert!(!input.key_down(Key::KeyW));
        assert!(input.key_down(Key::ShiftLeft));
    }

    #[test]
    fn losing_focus_lets_go_of_everything_but_the_cursor() {
        let mut input = Input::default();
        input.record(&Event::key(Key::AltLeft, true, false));
        for button in [MouseButton::Left, MouseButton::Other(9)] {
            input.record(&Event::MouseButton {
                button,
                pressed: true,
            });
        }
        input.record(&Event::CursorMoved { x: 3.0, y: 4.0 });
        assert!(input.button_down(MouseButton::Other(9)));
        input.record(&Event::Focused(false));
        assert!(!input.key_down(Key::AltLeft));
        assert!(!input.button_down(MouseButton::Left));
        assert!(!input.button_down(MouseButton::Other(9)));
        assert_eq!(input.cursor(), Some([3.0, 4.0]));
    }

    /// Ctrl makes a shortcut outside macOS, unless Alt makes it AltGr. Cmd makes one on macOS, and
    /// Option with it doesn't stop it.
    #[test]
    fn a_shortcut_is_cmd_on_macos_and_ctrl_without_alt_elsewhere() {
        let held = [
            (&[Key::ControlLeft][..], [true, false]),
            (&[Key::ControlRight, Key::ShiftLeft], [true, false]),
            (&[Key::ControlLeft, Key::AltLeft], [false, false]),
            (&[Key::ControlLeft, Key::AltRight], [false, false]),
            (&[Key::AltRight], [false, false]),
            (&[Key::SuperLeft], [false, true]),
            (&[Key::SuperRight, Key::AltLeft], [false, true]),
            (&[Key::ShiftLeft], [false, false]),
        ];
        for (keys, shortcut) in held {
            let mut input = Input::default();
            for &key in keys {
                input.record(&Event::key(key, true, false));
            }
            let made = [false, true].map(|macos| input.shortcut(macos));
            assert_eq!(made, shortcut, "{keys:?}: outside macOS, then on it");
        }
    }

    /// Alt-Tab sends no release of Alt, so losing focus must clear what the window said was held
    /// and what the layers were given. Else the layers' Alt stays down.
    #[test]
    fn losing_focus_forgets_the_modifiers() {
        let mut modifiers = Modifiers::default();
        let mut input = Input::default();
        modifiers.set(modifier_bit(Key::AltLeft).expect("a modifier"));
        for event in modifiers.missing(&input, true).collect::<Vec<_>>() {
            input.record(&event);
        }
        assert!(input.key_down(Key::AltLeft));
        assert!(!modifiers.takes(Key::AltLeft, true), "given, so taken");

        assert!(modifiers.admits(&Event::Focused(false)));
        assert_eq!(modifiers.held(), 0);
        assert!(modifiers.takes(Key::AltLeft, true), "no longer given");
        assert!(modifiers.admits(&Event::Focused(true)));
    }

    /// The layers are given a held modifier once, on its side, if they hold neither key of its
    /// family.
    ///
    /// They aren't given it when they're to get no presses. The window's own press of it after is
    /// dropped, and its release kept. A given modifier is released when the window says its family
    /// is let go, because macOS sends no release. A modifier the window pressed isn't released.
    #[test]
    fn the_layers_are_given_the_modifiers_they_missed() {
        let mut input = Input::default();
        let mut modifiers = Modifiers::default();
        let bit = |key| modifier_bit(key).expect("a modifier");
        let given = |modifiers: &mut Modifiers, input: &mut Input, presses| {
            let events: Vec<Event> = modifiers.missing(input, presses).collect();
            for event in &events {
                input.record(event);
            }
            events
        };
        modifiers.set(bit(Key::ShiftRight) | bit(Key::ControlLeft) | bit(Key::ControlRight));
        assert_eq!(given(&mut modifiers, &mut input, false), []);
        // Ctrl's left key, which the window pressed, is held, so neither Ctrl key is given.
        assert!(modifiers.takes(Key::ControlLeft, true));
        input.record(&Event::key(Key::ControlLeft, true, false));
        assert_eq!(
            given(&mut modifiers, &mut input, true),
            [Event::key(Key::ShiftRight, true, false)]
        );
        assert_eq!(given(&mut modifiers, &mut input, true), []);
        assert!(!modifiers.takes(Key::ShiftRight, true));
        assert!(modifiers.takes(Key::KeyA, true));
        assert!(modifiers.takes(Key::ShiftRight, false));
        input.record(&Event::key(Key::ShiftRight, false, false));
        assert!(modifiers.takes(Key::ShiftRight, true));
        // The left key is given where the window doesn't say which. Let go without a release, it's
        // released, but Ctrl isn't.
        modifiers.set(bit(Key::ShiftLeft) | bit(Key::ControlLeft));
        assert_eq!(
            given(&mut modifiers, &mut input, true),
            [Event::key(Key::ShiftLeft, true, false)]
        );
        modifiers.set(0);
        assert_eq!(
            given(&mut modifiers, &mut input, true),
            [Event::key(Key::ShiftLeft, false, false)]
        );
        assert!(input.key_down(Key::ControlLeft));
        assert!(modifiers.takes(Key::ShiftLeft, true));
    }

    #[test]
    fn the_cursor_is_where_it_last_moved_until_it_leaves() {
        let mut input = Input::default();
        assert_eq!(input.cursor(), None);
        input.record(&Event::CursorMoved { x: 10.5, y: 20.0 });
        assert_eq!(input.cursor(), Some([10.5, 20.0]));
        input.record(&Event::CursorLeft);
        assert_eq!(input.cursor(), None);
    }
}
