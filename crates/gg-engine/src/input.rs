//! Input state that layers poll: which keys and mouse buttons are held, and where the cursor is.

use crate::{Event, Key, MouseButton};

/// What's held and where the cursor is, as of the last event the layers were sent.
///
/// It follows those events: a press the UI kept doesn't count, and a key pressed and released
/// between two frames never shows as held. Layers needing every press take them from events.
/// Losing focus lets go of everything, since not every platform reports releases while
/// unfocused. A key already down as focus returns counts from its next press or first repeat, but
/// a modifier counts from the frame after the window says it's held (Alt after Alt+Tab too): on
/// the left where the platform doesn't say which, and on macOS from the next mouse or key event.
#[derive(Debug, Default)]
pub struct Input {
    /// Lists, not sets: few are held at once.
    keys: Vec<Key>,
    buttons: Vec<MouseButton>,
    cursor: Option<[f64; 2]>,
}

impl Input {
    /// Whether `key` is held.
    pub fn key_down(&self, key: Key) -> bool {
        self.keys.contains(&key)
    }

    /// Whether the shortcut modifier (copy, paste) is down: Cmd on macOS ([`Key::SuperLeft`] or
    /// [`Key::SuperRight`]), Ctrl elsewhere.
    pub fn command_down(&self) -> bool {
        let [left, right] = if cfg!(target_os = "macos") {
            [Key::SuperLeft, Key::SuperRight]
        } else {
            [Key::ControlLeft, Key::ControlRight]
        };
        self.key_down(left) || self.key_down(right)
    }

    /// Whether `button` is held.
    pub fn button_down(&self, button: MouseButton) -> bool {
        self.buttons.contains(&button)
    }

    /// The cursor in physical pixels from the window's top left; `None` outside the window and in
    /// headless runs. A drag leaving the window can keep reporting it beyond the edges.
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

/// The modifier keys, a bit each in [`Modifiers`]' sets, a family's left before its right.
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

/// The modifiers the window says are held, of which the layers get a press where they hold neither
/// key of its family: one pressed in another window, or while the UI had the keys.
#[derive(Debug, Default)]
pub(crate) struct Modifiers {
    /// The window's word, a bit per [`MODIFIERS`].
    held: u8,
    /// The presses given that the window sent no press of, each until its release.
    given: u8,
}

impl Modifiers {
    /// Takes the window's word on which modifier keys are held, a bit each as
    /// [`modifier_bit`] gives.
    pub(crate) fn set(&mut self, held: u8) {
        self.held = held;
    }

    /// The events that bring the layers' `input` in line with the window: if `presses`, a press
    /// of each key held of a family they hold neither key of; and a release of each key given
    /// them of a family no longer held. macOS sends no release of a modifier pressed in another
    /// window.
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

    /// Whether the layers take a key event the window sent: not a press of a key given them,
    /// which they hold, as where the window says it's held before it sends the press.
    pub(crate) fn takes(&mut self, key: Key, pressed: bool) -> bool {
        let Some(bit) = modifier_bit(key).filter(|&bit| self.given & bit != 0) else {
            return true;
        };
        if !pressed {
            self.given &= !bit;
        }
        !pressed
    }
}

/// Adds `item` to `held` on press, removes it on release. A held key's repeats are presses; a
/// release can come without its press.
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

    fn key(key: Key, pressed: bool, repeat: bool) -> Event<'static> {
        Event::Key {
            key,
            pressed,
            repeat,
        }
    }

    #[test]
    fn a_press_holds_until_its_release_however_often_it_repeats() {
        let mut input = Input::default();
        input.record(&key(Key::KeyW, false, false));
        assert!(!input.key_down(Key::KeyW));
        input.record(&key(Key::KeyW, true, false));
        input.record(&key(Key::KeyW, true, true));
        input.record(&key(Key::KeyW, true, true));
        input.record(&key(Key::ShiftLeft, true, false));
        assert!(input.key_down(Key::KeyW));
        input.record(&key(Key::KeyW, false, false));
        assert!(!input.key_down(Key::KeyW));
        assert!(input.key_down(Key::ShiftLeft));
    }

    #[test]
    fn losing_focus_lets_go_of_everything_but_the_cursor() {
        let mut input = Input::default();
        input.record(&key(Key::AltLeft, true, false));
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

    /// A modifier the window says is held of a family the layers hold neither key of is given
    /// them once, on its side, unless they're to get no presses; the window's own press of it
    /// after is dropped, and its release kept. One given whose family the window says is let go
    /// is released, as macOS sends no release; one the window pressed isn't.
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
        // Ctrl's left, which the window pressed, is held: neither of its keys is given.
        assert!(modifiers.takes(Key::ControlLeft, true));
        input.record(&key(Key::ControlLeft, true, false));
        assert_eq!(
            given(&mut modifiers, &mut input, true),
            [key(Key::ShiftRight, true, false)]
        );
        assert_eq!(given(&mut modifiers, &mut input, true), []);
        assert!(!modifiers.takes(Key::ShiftRight, true));
        assert!(modifiers.takes(Key::KeyA, true));
        assert!(modifiers.takes(Key::ShiftRight, false));
        input.record(&key(Key::ShiftRight, false, false));
        assert!(modifiers.takes(Key::ShiftRight, true));
        // Where the window doesn't say which, the left; let go unsaid, released, but not Ctrl.
        modifiers.set(bit(Key::ShiftLeft) | bit(Key::ControlLeft));
        assert_eq!(
            given(&mut modifiers, &mut input, true),
            [key(Key::ShiftLeft, true, false)]
        );
        modifiers.set(0);
        assert_eq!(
            given(&mut modifiers, &mut input, true),
            [key(Key::ShiftLeft, false, false)]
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
