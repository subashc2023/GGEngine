//! What the engine's events are to a UI: its moves, its confirms, its pointer and its typing.
//!
//! | Control | Keys | Pad |
//! |---|---|---|
//! | move | the arrows; W, A, S and D if the file has `wasd: true` | D-pad, left stick |
//! | confirm | Enter, Space | South |
//! | back | Escape | East |
//! | previous, next | Q, E | the shoulders |
//! | alt | R | North |
//! | scroll | Page Up, Page Down, the wheel | right stick |
//! | next focus | Tab, Shift+Tab | |
//!
//! - While a text field has the focus, the keys that type or edit do only that.
//! - The OS's repeats of a held key move and confirm nothing, because gg-ui times a held way itself
//!   ([`Event::UiRepeat`]). They do go on editing a text field and scrolling.
//! - A press that acted types nothing. The text that comes with a key goes only to a field that had
//!   the focus as the key went down, not to one that the press opened ([`Uis::heed_key`]).
//!
//! [`Uis::heed_key`]: super::Uis::heed_key

use gg_core::math::Vec2;
use gg_renderer::Viewport;
use gg_ui::{By, Edit, Frame, Mods, UiEvent, UiInstance, UiValue, Way};

use crate::canvas::CANVAS_HEIGHT;
use crate::player_input::PlayerInput;
use crate::{Event, Input, Key, MouseButton, Pad, PadButton, Scroll, Stick};

/// How far a stick goes to move the focus, and how near rest it comes back to before it's let go.
const STICK_MOVES: f32 = 0.6;
const STICK_RESTS: f32 = 0.3;

/// How much further a held stick leans one way than the other before it moves that way instead, so
/// a thumb near a diagonal doesn't go to and fro.
const STICK_TURNS: f32 = 2.0;

/// How far the right stick scrolls all the way over, in canvas units a second.
const STICK_SCROLLS: f32 = 1800.0;

/// A wheel's line, in canvas units.
const LINE: f32 = 60.0;

/// What Page Up and Page Down scroll by, in canvas units: most of a view, so a line or two stays to
/// read on from.
const PAGE: f32 = CANVAS_HEIGHT * 0.7;

/// What can hold a way down, a bit each in [`Holds::ways`].
const BY_ARROW: u8 = 1;
const BY_LETTER: u8 = 1 << 1;
const BY_D_PAD: u8 = 1 << 2;
const BY_STICK: u8 = 1 << 3;

/// What the player holds on a UI.
#[derive(Debug, Default)]
pub(super) struct Holds {
    /// What holds each [`Way`] down. A way stops once nothing does.
    ways: [u8; 4],
    /// The pad whose left stick is pushed, and the way it moved.
    stick: Option<(Pad, Way)>,
    /// The pad whose right stick is pushed, and how far down, -1 to 1.
    scrolls: Option<(Pad, f32)>,
    /// Whether the mouse's main button went down on the UI. It then follows the pointer past the
    /// view's edge, as a slider dragged to its end does.
    button: bool,
}

/// What a UI's event is told by: the UI, what a frame lends it, and where the player's hands are.
pub(super) struct Told<'a, 'f> {
    pub(super) ui: &'a mut UiInstance,
    pub(super) holds: &'a mut Holds,
    pub(super) frame: &'a mut Frame<'f>,
    pub(super) input: &'a Input,
    pub(super) view: Option<Viewport>,
    /// The way that's due again in this frame, taken as it's told.
    pub(super) due: &'a mut Option<Way>,
    /// Whether the text that the last key typed is the UI's.
    pub(super) types: bool,
}

impl Told<'_, '_> {
    /// Tells the UI of `event`. Gives what came of it, and whether the UI keeps it from the layers
    /// below.
    pub(super) fn event(&mut self, event: &Event<'_>) -> (Option<UiEvent>, bool) {
        match *event {
            Event::Key {
                key,
                pressed,
                repeat,
            } => {
                let takes = self.ui.takes(&gg_ui::Input::Typed(""));
                (self.key(key, pressed, repeat), takes)
            }
            Event::Text(text) => {
                let typed = gg_ui::Input::Typed(text);
                let takes = self.ui.takes(&typed);
                let done = if self.types { self.give(typed) } else { None };
                (done, takes)
            }
            Event::Paste(text) => {
                let pasted = gg_ui::Input::Paste(text);
                let takes = self.ui.takes(&pasted);
                (self.give(pasted), takes)
            }
            Event::PadButton {
                button, pressed, ..
            } => (self.pad_button(button, pressed), false),
            Event::PadStick { pad, stick, value } => match stick {
                Stick::Left => (self.left_stick(pad, value), false),
                Stick::Right => {
                    self.right_stick(pad, value);
                    (None, false)
                }
            },
            Event::CursorMoved { .. } => (self.point(), false),
            Event::CursorLeft => {
                if !self.holds.button {
                    self.give(gg_ui::Input::Pointer(None));
                }
                (None, false)
            }
            Event::MouseButton { button, pressed } => self.click(button, pressed),
            Event::Scroll(scroll) => {
                let pointed = self.point();
                let wheel = gg_ui::Input::Wheel(self.scrolled(scroll));
                let takes = self.ui.takes(&wheel);
                (self.give(wheel).or(pointed), takes)
            }
            Event::Focused(false) => {
                self.let_go();
                (None, false)
            }
            Event::UiRepeat { way } if *self.due == Some(way) => {
                *self.due = None;
                (self.give(gg_ui::Input::Move { way, repeat: true }), false)
            }
            _ => (None, false),
        }
    }

    fn give(&mut self, input: gg_ui::Input<'_>) -> Option<UiEvent> {
        self.ui.input(self.frame, input)
    }

    /// Lets go of everything, as what let it go may never be heard.
    pub(super) fn let_go(&mut self) {
        *self.holds = Holds::default();
        self.give(gg_ui::Input::Released);
        self.give(gg_ui::Input::Pointer(None));
    }

    /// Scrolls by the right stick, `dt` seconds after the last time.
    pub(super) fn scroll(&mut self, dt: f32) {
        if let Some((_, down)) = self.holds.scrolls {
            self.give(gg_ui::Input::Page(down * STICK_SCROLLS * dt));
        }
    }

    fn key(&mut self, key: Key, pressed: bool, repeat: bool) -> Option<UiEvent> {
        if !pressed {
            match (way_of(key), key) {
                (Some((way, by)), _) => self.lift(way, by),
                (None, Key::Enter | Key::NumpadEnter | Key::Space) => {
                    self.confirm(false, By::Key);
                }
                _ => {}
            }
            return None;
        }
        let held = |keys: [Key; 2]| keys.into_iter().any(|key| self.input.key_down(key));
        let shift = held([Key::ShiftLeft, Key::ShiftRight]);
        let alt = held([Key::AltLeft, Key::AltRight]);
        let shortcut = self.input.shortcut_down();
        let typing = self.ui.typing();
        let edit = match key {
            Key::Home => Some(Edit::Home),
            Key::End => Some(Edit::End),
            _ if !typing => None,
            Key::ArrowLeft => Some(Edit::Left),
            Key::ArrowRight => Some(Edit::Right),
            Key::Backspace | Key::NumpadBackspace => Some(Edit::Backspace),
            Key::Delete => Some(Edit::Delete),
            Key::KeyA if shortcut => Some(Edit::All),
            Key::KeyC if shortcut => Some(Edit::Copy),
            Key::KeyX if shortcut => Some(Edit::Cut),
            _ => None,
        };
        if let Some(edit) = edit {
            return self.give(gg_ui::Input::Edit(edit, Mods { shift }));
        }
        match key {
            Key::PageUp => return self.give(gg_ui::Input::Page(-PAGE)),
            Key::PageDown => return self.give(gg_ui::Input::Page(PAGE)),
            _ if repeat => return None,
            Key::Escape => return self.give(gg_ui::Input::Back),
            Key::Tab => return self.give(gg_ui::Input::Tab { back: shift }),
            // With Alt it's the window's, as for fullscreen.
            Key::Enter | Key::NumpadEnter if !alt => return self.confirm(true, By::Key),
            Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown => {
                let (way, by) = way_of(key)?;
                return self.press(way, by);
            }
            _ => {}
        }
        // What's left types in a field, or with Ctrl or Cmd is a shortcut of someone else's.
        if typing || shortcut {
            return None;
        }
        match key {
            Key::Space => self.confirm(true, By::Key),
            Key::KeyQ => self.give(gg_ui::Input::Next(-1)),
            Key::KeyE => self.give(gg_ui::Input::Next(1)),
            Key::KeyR => self.give(gg_ui::Input::Alt),
            _ if self.ui.wasd() => {
                let (way, by) = way_of(key)?;
                self.press(way, by)
            }
            _ => None,
        }
    }

    fn confirm(&mut self, down: bool, by: By) -> Option<UiEvent> {
        self.give(gg_ui::Input::Confirm { down, by })
    }

    fn pad_button(&mut self, button: PadButton, pressed: bool) -> Option<UiEvent> {
        let way = match button {
            PadButton::DPadLeft => Some(Way::Left),
            PadButton::DPadRight => Some(Way::Right),
            PadButton::DPadUp => Some(Way::Up),
            PadButton::DPadDown => Some(Way::Down),
            _ => None,
        };
        match (way, button, pressed) {
            (Some(way), _, true) => self.press(way, BY_D_PAD),
            (Some(way), _, false) => {
                self.lift(way, BY_D_PAD);
                None
            }
            (None, PadButton::South, down) => self.confirm(down, By::Pad),
            (None, PadButton::East, true) => self.give(gg_ui::Input::Back),
            (None, PadButton::LeftShoulder, true) => self.give(gg_ui::Input::Next(-1)),
            (None, PadButton::RightShoulder, true) => self.give(gg_ui::Input::Next(1)),
            (None, PadButton::North, true) => self.give(gg_ui::Input::Alt),
            _ => None,
        }
    }

    /// The left stick of `pad` is at `value`, up positive. A push moves once, the way it leans
    /// most, and holds that way until it's back near rest or leans well another way.
    fn left_stick(&mut self, pad: Pad, value: Vec2) -> Option<UiEvent> {
        let held = self.holds.stick;
        // One player's stick at rest lets go of nothing that another's holds.
        if held.is_some_and(|(by, _)| by != pad) && value.length() < STICK_MOVES {
            return None;
        }
        if value.length() < STICK_RESTS {
            self.lift_stick();
            return None;
        }
        if value.length() < STICK_MOVES {
            return None;
        }
        let way = match value.x.abs() > value.y.abs() {
            true if value.x < 0.0 => Way::Left,
            true => Way::Right,
            false if value.y < 0.0 => Way::Down,
            false => Way::Up,
        };
        if let Some((_, was)) = held {
            let [most, least] = [value.abs().max_element(), value.abs().min_element()];
            if was == way || most < least * STICK_TURNS {
                return None;
            }
            self.lift_stick();
        }
        self.holds.stick = Some((pad, way));
        self.press(way, BY_STICK)
    }

    fn lift_stick(&mut self) {
        if let Some((_, way)) = self.holds.stick.take() {
            self.lift(way, BY_STICK);
        }
    }

    fn right_stick(&mut self, pad: Pad, value: Vec2) {
        match self.holds.scrolls {
            Some((by, _)) if by != pad && value == Vec2::ZERO => {}
            _ => self.holds.scrolls = (value.y != 0.0).then_some((pad, -value.y)),
        }
    }

    fn press(&mut self, way: Way, by: u8) -> Option<UiEvent> {
        self.holds.ways[way as usize] |= by;
        self.give(gg_ui::Input::Move { way, repeat: false })
    }

    fn lift(&mut self, way: Way, by: u8) {
        let held = &mut self.holds.ways[way as usize];
        let was = *held;
        *held &= !by;
        if was != 0 && *held == 0 {
            self.give(gg_ui::Input::Stop(way));
        }
    }

    /// Tells the UI where the cursor is. gg-ui takes it as no move if it's where it was.
    fn point(&mut self) -> Option<UiEvent> {
        let at = match self.holds.button {
            true => on_view(self.view, self.input.cursor()),
            false => cursor_on(self.view, self.input.cursor()),
        };
        if at.is_none() && self.holds.button {
            return None;
        }
        self.give(gg_ui::Input::Pointer(at))
    }

    fn click(&mut self, button: MouseButton, pressed: bool) -> (Option<UiEvent>, bool) {
        // The UI may not have been sent the moves before. A release of what another holds isn't
        // the pointer coming to this one.
        let pointed = match pressed || self.holds.button {
            true => self.point(),
            false => None,
        };
        let click = gg_ui::Input::Click { down: pressed };
        let takes = self.ui.takes(&click);
        if button != MouseButton::Left {
            return (pointed, takes);
        }
        let held = std::mem::replace(&mut self.holds.button, pressed && takes);
        let done = self.give(click);
        if held && !pressed {
            // A drag may have left the view.
            self.point();
        }
        (done.or(pointed), takes)
    }

    /// How far `scroll` goes in canvas units, right and down positive. A touchpad's pixels go as
    /// far as they say, so what's scrolled stays under the fingers.
    fn scrolled(&self, scroll: Scroll) -> Vec2 {
        let by = match scroll {
            Scroll::Lines { x, y } => Vec2::new(x, y) * LINE,
            Scroll::Pixels { x, y } => {
                Vec2::new(x as f32, y as f32) / super::host::units(self.view).1
            }
        };
        -by
    }
}

/// Whether `key` types a character, whose text follows its press.
pub(super) fn types(key: Key) -> bool {
    let name = key.name();
    let apart = matches!(key, Key::NumpadEnter | Key::NumpadBackspace);
    crate::actions::writes(key)
        || key == Key::Space
        || name.starts_with("Digit")
        || name.starts_with("Numpad") && !apart
}

/// The way `key` moves the focus, and which of a way's holds it is.
fn way_of(key: Key) -> Option<(Way, u8)> {
    Some(match key {
        Key::ArrowLeft => (Way::Left, BY_ARROW),
        Key::ArrowRight => (Way::Right, BY_ARROW),
        Key::ArrowUp => (Way::Up, BY_ARROW),
        Key::ArrowDown => (Way::Down, BY_ARROW),
        Key::KeyA => (Way::Left, BY_LETTER),
        Key::KeyD => (Way::Right, BY_LETTER),
        Key::KeyW => (Way::Up, BY_LETTER),
        Key::KeyS => (Way::Down, BY_LETTER),
        _ => return None,
    })
}

/// Where `cursor`, in the main window's pixels, is in canvas units from `view`'s top left, past its
/// edges too.
fn on_view(view: Option<Viewport>, cursor: Option<[f64; 2]>) -> Option<Vec2> {
    let view = view?;
    let [x, y] = cursor?;
    let [left, top] = view.origin.map(f64::from);
    let scale = f64::from(CANVAS_HEIGHT) / f64::from(view.size[1]);
    Some(Vec2::new(
        ((x - left) * scale) as f32,
        ((y - top) * scale) as f32,
    ))
}

/// Like [`on_view`], and `None` outside the view.
pub(super) fn cursor_on(view: Option<Viewport>, cursor: Option<[f64; 2]>) -> Option<Vec2> {
    let (units, _) = super::host::units(view);
    let at = on_view(view, cursor)?;
    (at.cmpge(Vec2::ZERO).all() && at.cmplt(units).all()).then_some(at)
}

/// What `event`, which UI `ui` gave its layer, did for player `player` as input for the next tick,
/// if it pressed or changed a node.
///
/// The rest is the layer's: a move of the focus, a step of a value that code has, Back, and the
/// tabs.
pub(super) fn as_player_input(ui: &str, player: u8, event: &UiEvent) -> Option<PlayerInput> {
    let (node, value) = match event {
        UiEvent::Pressed(node) => (node, None),
        UiEvent::Changed(node, value) => (node, Some(value)),
        UiEvent::Focused(_)
        | UiEvent::Stepped { .. }
        | UiEvent::Next(_)
        | UiEvent::Alt
        | UiEvent::Back => return None,
    };
    let (ui, node) = (ui.to_owned(), node.to_string());
    Some(match value {
        None => PlayerInput::Pressed { player, ui, node },
        Some(&UiValue::Number(value)) => PlayerInput::Number {
            player,
            ui,
            node,
            value,
        },
        Some(&UiValue::On(value)) => PlayerInput::On {
            player,
            ui,
            node,
            value,
        },
        Some(&UiValue::Choice(value)) => PlayerInput::Choice {
            player,
            ui,
            node,
            value: u32::try_from(value).expect("fewer than 2³² options"),
        },
        Some(UiValue::Text(value)) => PlayerInput::Text {
            player,
            ui,
            node,
            value: value.clone(),
        },
    })
}
