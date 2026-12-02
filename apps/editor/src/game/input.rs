//! The view's input: what each event does, and what of it goes to the game.

use std::mem;
use std::ops::ControlFlow;

use gg_api::InputEvent;
use gg_engine::{Event, Key, MouseButton, Scroll, Viewport};

use crate::handles::Reading;
use crate::shortcuts::{Does, INSPECTOR_KEYS, SHORTCUTS, Shortcut};

use super::{Game, Grab, PixelReading, along, picked};

impl Game {
    /// Does what `event`, an event the view got, does.
    ///
    /// `reading` is how the editor reads the window, and `view` is where the view is. Returns
    /// `Break` for what the tools took.
    ///
    /// - In Play, the event goes to the game, in the view's pixels. It goes to the view's tools
    ///   only if it lets go of what's held. So no click picks, and no wheel or button turns the
    ///   view to the editor's camera.
    /// - Otherwise the tools take the event, and the game gets nothing. A press off the handles
    ///   asks the game for a pick.
    /// - Neither gets the key of a File menu or Inspector shortcut, as [`shortcuts_key`] says,
    ///   except in Play while the view has the keys. Then the game gets them, and the editor's
    ///   shortcuts don't act ([`editor_keys`](Self::editor_keys)), so a game's Ctrl stays the
    ///   game's.
    /// - In Play, neither gets Shift+F1's key, which frees the cursor, nor Shift+F5's, which
    ///   stops.
    pub(super) fn route(
        &mut self,
        event: &Event<'_>,
        reading: &Reading,
        view: Option<Viewport>,
    ) -> ControlFlow<()> {
        let origin = view.map_or([0, 0], |view| view.origin);
        let through = self.through();
        // Shift+F1 lets go of the cursor, whatever the game does with it (a game may not let go
        // itself), as in Unreal. A press in the view grabs it again if the game asks. The game
        // never gets Shift+F1's press. Escape, which may open the game's menu, is the game's own.
        let frees = through && shifted(event, Key::F1, reading.shift);
        // Shift+F5 stops as the UI takes it from egui's input.
        let stops = through && stops(event, reading.shift);
        let press = matches!(*event, Event::MouseButton { pressed: true, .. });
        if frees {
            self.grab = Grab::Released;
        } else if through && press {
            self.grab = Grab::Asks;
        }
        let editors = self.editor_keys(self.view.keys) && shortcuts_key(event, reading.command);
        let shortcut = frees || stops || editors;
        let handled = if shortcut || (through && !lets_go(event)) {
            ControlFlow::Continue(())
        } else {
            let along = along(&self.view.link);
            self.view
                .take(event, reading, picked(&self.view.link), &along)
        };
        if through
            && !shortcut
            && self.talker.is_some()
            && let Some(input) = forwarded(event, origin)
        {
            self.queue(input);
        }
        if let Some((at, toggles)) = self.view.picking.take() {
            // Pick within the active pick's model, so a click on a picked model goes into it.
            self.view.asked = self.ask_pick(at, origin, self.view.link.picked());
            self.view.toggles = toggles;
        }
        // Escape closes the Pixel tool's numbers. A new reading shows its own instead.
        let escape = matches!(
            *event,
            Event::Key {
                key: Key::Escape,
                pressed: true,
                ..
            }
        );
        if escape {
            self.pixel_reading = None;
        }
        if let Some(at) = self.view.pixel_reading.take()
            && let Some(talker) = &self.talker
        {
            let ticket = self.tickets;
            self.tickets += 1;
            talker.read_pixel(ticket, in_view(at, origin));
            self.pixel_reading = Some(PixelReading {
                ticket,
                at,
                answer: None,
            });
        }
        self.tell(reading.cursor, view);
        handled
    }

    /// Whether the editor's shortcuts act, with the view having the keys or not (`view_keys`).
    ///
    /// They act except in Play while the view has the keys, which then go to the game. Stop's
    /// Shift+F5 acts either way.
    pub(super) fn editor_keys(&self, view_keys: bool) -> bool {
        !(self.through() && view_keys)
    }

    /// Tells the game the view's input started or stopped going to it, as
    /// [`through`](Self::through) says.
    ///
    /// It tells only if that changed since the game was last told. As the input stops, the game
    /// loses the focus and lets go of what's held. As the input starts, the game gets the cursor.
    /// The cursor is at `cursor` in the main window's pixels, and goes only if it's over the view,
    /// at `view`.
    pub(super) fn tell(&mut self, cursor: Option<[f64; 2]>, view: Option<Viewport>) {
        let through = self.through();
        if through == mem::replace(&mut self.told, through) || self.talker.is_none() {
            return;
        }
        if !through {
            self.queue(InputEvent::Focused(false));
            return;
        }
        if let (Some(at), Some(view)) = (cursor, view) {
            let [x, y] = in_view(at, view.origin);
            let [width, height] = view.size.map(f64::from);
            if (0.0..width).contains(&x) && (0.0..height).contains(&y) {
                self.queue(InputEvent::Cursor([x, y]));
            }
        }
    }

    /// Queues `input` for the game's next `input`.
    ///
    /// A cursor move replaces one queued just before. Raw motion adds to the motion just before. So
    /// while an `input` awaits its answer, for example while a script stopped the game, the queue
    /// grows only with presses. The game then gets the queue in one frame, like a window gets what
    /// its OS queued while its frames waited.
    fn queue(&mut self, input: InputEvent) {
        match (self.input.last_mut(), input) {
            (Some(InputEvent::Cursor(last)), InputEvent::Cursor(at)) => *last = at,
            (Some(InputEvent::Motion([x, y])), InputEvent::Motion([by_x, by_y])) => {
                *x += by_x;
                *y += by_y;
            }
            (_, input) => self.input.push(input),
        }
    }
}

/// Whether `event` is a press, or a repeat, of a key the editor takes from egui, with `command`
/// held.
///
/// `command` is Ctrl, or Cmd on macOS. The key is matched by position, whatever the layout calls
/// it. It is a File menu key in [`SHORTCUTS`], or one of [`INSPECTOR_KEYS`]. Neither the game nor
/// the view's tools get the press. They do get its release, which changes nothing without the
/// press.
fn shortcuts_key(event: &Event<'_>, command: bool) -> bool {
    let Event::Key {
        key, pressed: true, ..
    } = *event
    else {
        return false;
    };
    let file = |shortcut: &Shortcut| matches!(shortcut.does, Does::File(_)) && shortcut.key == key;
    command && (SHORTCUTS.iter().any(file) || INSPECTOR_KEYS.contains(&key))
}

/// Whether `event` is a press, or a repeat, of `key` with `shift` held.
///
/// Shift+F1 frees the cursor. Its release goes on, like a shortcut's release.
fn shifted(event: &Event<'_>, key: Key, shift: bool) -> bool {
    let pressed = matches!(*event, Event::Key { key: of, pressed: true, .. } if of == key);
    pressed && shift
}

/// Whether `event` is a press, or a repeat, of Stop's key ([`Does::Stop`]) with `shift` held.
fn stops(event: &Event<'_>, shift: bool) -> bool {
    let stop = SHORTCUTS
        .iter()
        .find(|shortcut| shortcut.does == Does::Stop);
    stop.is_some_and(|stop| shifted(event, stop.key, shift))
}

/// Whether `event` lets go of what's held: a key's or a button's release, or the loss of the
/// focus.
///
/// The engine hands each of these past a layer that takes it.
fn lets_go(event: &Event<'_>) -> bool {
    match *event {
        Event::Key { pressed, .. } | Event::MouseButton { pressed, .. } => !pressed,
        Event::Focused(focused) => !focused,
        _ => false,
    }
}

/// Converts `at` from the main window's pixels to the game's view's, whose top left is at `origin`.
pub(super) fn in_view(at: [f64; 2], origin: [u32; 2]) -> [f64; 2] {
    [at[0] - f64::from(origin[0]), at[1] - f64::from(origin[1])]
}

/// The event of the tool API's `input` that the game gets for `event`.
///
/// The cursor's position goes from the main window's pixels to the view's, whose top left is at
/// `origin`. Returns `None` for what the game reads itself, or doesn't get.
pub(super) fn forwarded(event: &Event<'_>, origin: [u32; 2]) -> Option<InputEvent> {
    let event = match *event {
        Event::Key {
            key,
            pressed,
            repeat,
        } => InputEvent::Key {
            key: key.name().to_owned(),
            pressed,
            repeat,
        },
        Event::Text(text) => InputEvent::Text(text.to_owned()),
        Event::CursorMoved { x, y } => InputEvent::Cursor(in_view([x, y], origin)),
        Event::CursorEntered => InputEvent::CursorEntered,
        Event::CursorLeft => InputEvent::CursorLeft,
        Event::MouseMotion { x, y } => InputEvent::Motion([x, y]),
        Event::MouseButton { button, pressed } => InputEvent::Button {
            button: match button {
                MouseButton::Left => gg_api::Button::Left,
                MouseButton::Right => gg_api::Button::Right,
                MouseButton::Middle => gg_api::Button::Middle,
                MouseButton::Back => gg_api::Button::Back,
                MouseButton::Forward => gg_api::Button::Forward,
                MouseButton::Other(number) => gg_api::Button::Other(number),
            },
            pressed,
        },
        Event::Scroll(Scroll::Lines { x, y }) => InputEvent::Scroll(gg_api::Scroll::Lines([x, y])),
        Event::Scroll(Scroll::Pixels { x, y }) => {
            InputEvent::Scroll(gg_api::Scroll::Pixels([x, y]))
        }
        Event::Focused(focused) => InputEvent::Focused(focused),
        _ => return None,
    };
    Some(event)
}
