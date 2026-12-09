//! Mouse look: a grab of the cursor that a click takes and Escape lets go. The yaw and pitch the
//! mouse's motion turns are gg-sim's ([`Look`](crate::Look)).

use gg_core::math::Vec2;

use crate::layer::Context;
use crate::{Event, Key, MouseButton};

/// A layer's grab of the cursor for mouse look.
///
/// A left click off the game's UI grabs the cursor, and that click is swallowed: it fires nothing.
/// Escape lets the cursor go. While the cursor is grabbed, the mouse's motion and buttons come
/// back from [`event`](Self::event) for the layer to queue as commands, so ticks apply them and
/// recordings keep them. [`update`](Self::update) has the window grab or free the cursor.
///
/// A run that opens its [front end](crate::FrontEnd) needs no click, and neither does a gamepad
/// ([`Context::set_stick_as_mouse`]). The cursor is grabbed whenever the game is played, unless
/// [`release`](Self::release) let it go. With a front end, Escape pauses instead, and the menus have
/// the pointer.
///
/// ```no_run
/// # use gg_engine::{Context, CursorGrab, Event, Grab, Layer};
/// # use std::ops::ControlFlow;
/// # struct Game { grab: CursorGrab }
/// impl Layer for Game {
///     fn update(&mut self, cx: &mut Context, _: std::time::Duration) {
///         self.grab.update(cx);
///     }
///
///     fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
///         match self.grab.event(cx, event) {
///             Grab::Motion(by) => { /* queue a look command of `by` */ }
///             Grab::Button { pressed: true, .. } => { /* queue a shot */ }
///             _ => {}
///         }
///         ControlFlow::Continue(())
///     }
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorGrab {
    grabbed: bool,
    /// Whether a click may grab. While it may not, the cursor stays free.
    allowed: bool,
    /// Whether the layer let it go, and no click has grabbed it since.
    released: bool,
}

impl Default for CursorGrab {
    /// Free, and a click may grab it.
    fn default() -> Self {
        Self {
            grabbed: false,
            allowed: true,
            released: false,
        }
    }
}

/// What an event meant to a [`CursorGrab`]: what [`CursorGrab::event`] returns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grab {
    /// Nothing to the grab: the layer handles the event as it would.
    Ignored,
    /// A left click grabbed the cursor. It's swallowed: it fires nothing.
    Grabbed,
    /// Escape let the cursor go.
    Released,
    /// A mouse button went down or up while the cursor was grabbed.
    Button { button: MouseButton, pressed: bool },
    /// The mouse moved while the cursor was grabbed, or a stick in its place
    /// ([`Context::set_stick_as_mouse`]): by this much, right and down, in the OS's raw units, as
    /// the player's settings scale and flip it. [`Look::turn`](crate::Look::turn) takes it.
    Motion(Vec2),
}

impl Context {
    /// The raw motion `x` and `y`, right and down, as the player has the mouse turn the view, or
    /// the stick that stands in for it ([`PlayerSettings`](crate::PlayerSettings)).
    fn turned(&self, x: f64, y: f64) -> Vec2 {
        let settings = self.player_settings();
        let (sensitivity, invert) = match self.player.pointers.by_stick {
            true => (settings.stick_sensitivity, settings.invert_stick),
            false => (settings.look_sensitivity, settings.invert_look),
        };
        let down = if invert { -y } else { y };
        Vec2::new(x as f32, down as f32) * sensitivity
    }
}

impl CursorGrab {
    /// Whether the cursor is grabbed.
    pub fn grabbed(&self) -> bool {
        self.grabbed
    }

    /// Lets the cursor go until a click grabs it, as Escape does.
    pub fn release(&mut self) {
        (self.grabbed, self.released) = (false, true);
    }

    /// Sets whether a click may grab the cursor, such as only while something looks.
    ///
    /// Disallowing lets the cursor go.
    pub fn set_allowed(&mut self, allowed: bool) {
        self.allowed = allowed;
        self.grabbed &= allowed;
    }

    /// Reads `event`, and says what it meant to the grab.
    ///
    /// A left click grabs the cursor if it's free, allowed and not over the game's UI
    /// ([`Context::pointer_over_ui`]). Escape lets it go, unless it pauses the game
    /// ([`FrontEnd`](crate::FrontEnd)). While it's grabbed, mouse buttons and
    /// motion come back as [`Grab::Button`] and [`Grab::Motion`], the motion as the player's
    /// settings have it.
    pub fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> Grab {
        match *event {
            Event::MouseButton {
                button: MouseButton::Left,
                pressed: true,
            } if !self.grabbed && self.allowed && !cx.pointer_over_ui() => {
                (self.grabbed, self.released) = (true, false);
                Grab::Grabbed
            }
            Event::MouseButton { button, pressed } if self.grabbed => {
                Grab::Button { button, pressed }
            }
            Event::Key {
                key: Key::Escape,
                pressed: true,
                ..
            } if self.grabbed && !cx.has_menus() => {
                self.grabbed = false;
                Grab::Released
            }
            Event::MouseMotion { x, y } if self.grabbed => Grab::Motion(cx.turned(x, y)),
            _ => Grab::Ignored,
        }
    }

    /// Has the window grab the cursor while this holds it, and free it otherwise
    /// ([`Context::set_cursor_grabbed`]). Call it in the layer's `update`.
    pub fn update(&mut self, cx: &mut Context) {
        let plays = cx.has_menus() && !cx.in_menus();
        self.grabbed |= self.allowed && !self.released && (plays || cx.player.devices.on_pad());
        cx.set_cursor_grabbed(self.grabbed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The player's sensitivity scales the motion, and inverting flips only its Y: the mouse's by
    /// its own settings, and a stick's by the stick's.
    #[test]
    fn the_player_s_settings_scale_and_flip_the_motion() {
        let mut cx = Context::seeded(1);
        let mut grab = CursorGrab::default();
        let click = Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        grab.event(&mut cx, &click);
        let motion = Event::MouseMotion { x: 3.0, y: -2.0 };
        for (sensitivity, invert, by) in [
            (1.0, false, Vec2::new(3.0, -2.0)),
            (1.0, true, Vec2::new(3.0, 2.0)),
            (0.5, false, Vec2::new(1.5, -1.0)),
            (2.0, true, Vec2::new(6.0, 4.0)),
        ] {
            let mouse = crate::PlayerSettings {
                look_sensitivity: sensitivity,
                invert_look: invert,
                ..Default::default()
            };
            let stick = crate::PlayerSettings {
                stick_sensitivity: sensitivity,
                invert_stick: invert,
                ..Default::default()
            };
            for (by_stick, settings) in [(false, mouse), (true, stick)] {
                cx.set_player_settings(settings);
                cx.player.pointers.by_stick = by_stick;
                assert_eq!(grab.event(&mut cx, &motion), Grab::Motion(by));
            }
        }
    }

    #[test]
    fn a_pad_needs_no_click() {
        let mut cx = Context::seeded(1);
        let mut grab = CursorGrab::default();
        grab.update(&mut cx);
        assert!(!grab.grabbed(), "a mouse does");
        let press = Event::PadButton {
            pad: crate::Pad(0),
            button: crate::PadButton::South,
            pressed: true,
        };
        cx.player.devices.record(&press, 1.0);
        grab.set_allowed(false);
        grab.update(&mut cx);
        assert!(!grab.grabbed());
        grab.set_allowed(true);
        grab.update(&mut cx);
        assert!(grab.grabbed() && cx.cursor_grabbed());
    }

    /// A click grabs and is swallowed, buttons and motion come back while grabbed, Escape lets
    /// go, and a grab that isn't allowed doesn't happen.
    #[test]
    fn a_click_grabs_and_escape_lets_go() {
        let mut cx = Context::seeded(1);
        let mut grab = CursorGrab::default();
        let click = Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        let motion = Event::MouseMotion { x: 3.0, y: -2.0 };
        let escape = Event::Key {
            key: Key::Escape,
            pressed: true,
            repeat: false,
        };
        assert_eq!(grab.event(&mut cx, &motion), Grab::Ignored);
        assert_eq!(grab.event(&mut cx, &click), Grab::Grabbed);
        assert!(grab.grabbed());
        let pressed = Grab::Button {
            button: MouseButton::Left,
            pressed: true,
        };
        assert_eq!(grab.event(&mut cx, &click), pressed);
        assert_eq!(
            grab.event(&mut cx, &motion),
            Grab::Motion(Vec2::new(3.0, -2.0))
        );
        assert_eq!(grab.event(&mut cx, &escape), Grab::Released);
        assert_eq!(grab.event(&mut cx, &escape), Grab::Ignored);
        assert!(!grab.grabbed());

        grab.set_allowed(false);
        assert_eq!(grab.event(&mut cx, &click), Grab::Ignored);
        grab.set_allowed(true);
        assert_eq!(grab.event(&mut cx, &click), Grab::Grabbed);
        grab.set_allowed(false);
        assert!(!grab.grabbed(), "disallowing lets go");
    }
}
