//! What the player holds as the menus give the input back, so that the game plays on by it.
//!
//! Someone who holds W as they resume walks at once, like they would if no menu had taken the key.
//! The mouse's buttons aren't among it, because the one that's down chose an entry.

use gg_core::math::Vec2;

use crate::{Event, Key, Pad, PadButton, Stick, Trigger};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Key(Key),
    Button(Pad, PadButton),
    Stick(Pad, Stick),
    Trigger(Pad, Trigger),
}

/// What the menus kept from the game and is still held, oldest first. A key, a button and a trigger
/// have their value across.
#[derive(Debug, Default)]
pub(super) struct HeldInput(Vec<(Control, Vec2)>);

impl HeldInput {
    /// Notes what `event` lets go, and what it holds if the menus `took` it.
    ///
    /// The game has what was held before they showed, and hears as it's let go.
    pub(super) fn note(&mut self, event: &Event<'_>, took: bool) {
        // Out of focus, everything is let go, and a key counts from its next press.
        if matches!(event, Event::Focused(false)) {
            self.0.clear();
        }
        self.forget(event);
        self.0
            .extend(read(event).filter(|&(_, value)| took && value != Vec2::ZERO));
    }

    /// Forgets the control of `event`, because a menu did something by it.
    pub(super) fn forget(&mut self, event: &Event<'_>) {
        if let Some((control, _)) = read(event) {
            self.0.retain(|&(held, _)| held != control);
        }
    }

    /// Takes what's held, as the events that hold it.
    pub(super) fn take(&mut self) -> Vec<Event<'static>> {
        self.0.drain(..).map(event_of).collect()
    }
}

/// The control that `event` is of, and where it leaves that: zero is at rest.
fn read(event: &Event<'_>) -> Option<(Control, Vec2)> {
    let down = |pressed| Vec2::new(f32::from(u8::from(pressed)), 0.0);
    match *event {
        Event::Key {
            key,
            pressed,
            repeat: false,
        } => Some((Control::Key(key), down(pressed))),
        Event::PadButton {
            pad,
            button,
            pressed,
        } => Some((Control::Button(pad, button), down(pressed))),
        Event::PadStick { pad, stick, value } => Some((Control::Stick(pad, stick), value)),
        Event::PadTrigger {
            pad,
            trigger,
            value,
        } => Some((Control::Trigger(pad, trigger), Vec2::new(value, 0.0))),
        _ => None,
    }
}

fn event_of((control, value): (Control, Vec2)) -> Event<'static> {
    match control {
        Control::Key(key) => Event::Key {
            key,
            pressed: true,
            repeat: false,
        },
        Control::Button(pad, button) => Event::PadButton {
            pad,
            button,
            pressed: true,
        },
        Control::Stick(pad, stick) => Event::PadStick { pad, stick, value },
        Control::Trigger(pad, trigger) => Event::PadTrigger {
            pad,
            trigger,
            value: value.x,
        },
    }
}
