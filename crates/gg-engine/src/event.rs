//! The engine's events, converted from winit's and gilrs's so apps and games never see their types.

use gg_core::math::Vec2;
use gg_ui::Way as UiWay;
use winit::event::{DeviceEvent, ElementState, Modifiers, MouseScrollDelta, WindowEvent};
use winit::keyboard::{KeyCode, ModifiersKeyState, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement as _;

/// Something that happened to the window, or came from the keyboard, mouse or a gamepad.
///
/// Positions and sizes are in physical pixels. [`Window::scale`](crate::Window::scale) converts
/// them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event<'a> {
    /// The user asked to close the window. Unless a layer handles it, the app exits.
    ///
    /// A layer that handles it, such as to ask whether to save, gets the window restored from
    /// minimized and brought to the front. What the layer shows runs in frames, which a minimized
    /// window doesn't draw.
    CloseRequested,
    /// The player chose the scene at this path, from the asset root, in the engine's
    /// [`FrontEnd`](crate::FrontEnd): a level, a level again, or the scene behind the menus.
    ///
    /// A game needs no code for it. Unless a layer handles it, the next tick changes to the scene,
    /// as [`World::change_scene`](crate::World::change_scene) does. The engine queues the change as
    /// input, so recordings and peers carry it.
    ///
    /// A layer that does more as a scene opens, such as setting a resource for it, handles the
    /// event with a command of its own, whose tick calls `change_scene`.
    OpenScene(&'a str),
    /// The drawable area changed size. A minimized window gets [`Event::Minimized`], not size 0.
    Resized { width: u32, height: u32 },
    /// The window has no area to draw into (minimized). Rendering pauses until
    /// [`Event::Restored`], and so does the game, except in a session
    /// ([`Context::networked`](crate::Context::networked)): there the layers' ticks and updates go
    /// on, and nothing they draw shows.
    Minimized,
    /// The window has an area again, after [`Event::Minimized`], and rendering resumes.
    Restored,
    /// The window gained or lost keyboard focus.
    Focused(bool),
    /// Physical pixels per logical pixel changed, as when the window moves to another display.
    ScaleChanged(f64),
    /// A key went down or up.
    ///
    /// `repeat` marks a held key's repeated presses. A layer can get a release without its press.
    /// That happens when the press went to the UI, or when the key was already down as the window
    /// gained focus.
    Key {
        key: Key,
        pressed: bool,
        repeat: bool,
    },
    /// Text a key press typed, after its [`Event::Key`]. Backspace, Enter and Tab type none, nor
    /// does a shortcut: Ctrl and a key, or Cmd and a key on macOS. Ctrl+Alt types outside macOS,
    /// as AltGr. IME composition isn't carried.
    Text(&'a str),
    /// Clipboard text pasted by Ctrl+V (Cmd+V on macOS), after the key's [`Event::Key`].
    ///
    /// It comes in a windowed run where the clipboard holds text. A focused game text field takes
    /// its first line at its caret, like it takes typing.
    Paste(&'a str),
    /// The cursor moved within the window, to `x` and `y` from its top left.
    CursorMoved { x: f64, y: f64 },
    /// The cursor came into the window.
    CursorEntered,
    /// The cursor went out of the window.
    CursorLeft,
    /// The mouse moved `x` and `y` in its own units, positive right and down.
    ///
    /// This is raw motion, for looking about with the cursor grabbed
    /// ([`Context::set_cursor_grabbed`](crate::Context::set_cursor_grabbed)). It has no OS
    /// acceleration where the platform reports it so (as on Windows), and it goes past the
    /// window's and screen's edges. It comes beside [`Event::CursorMoved`] while the window has
    /// focus, and in a dockspace while the view has the keys.
    MouseMotion { x: f64, y: f64 },
    /// A mouse button went down or up. As with keys, a release can come without its press.
    MouseButton { button: MouseButton, pressed: bool },
    /// The mouse wheel or a touchpad scrolled.
    Scroll(Scroll),
    /// A gamepad's button went down or up.
    ///
    /// A trigger is a button too: pressed at 0.75 of its travel, released at 0.65. These are about
    /// 0.81 and 0.69 after the dead zone that an [`Event::PadTrigger`]'s value goes through. As
    /// with keys, a release can come without its press.
    PadButton {
        pad: Pad,
        button: PadButton,
        pressed: bool,
    },
    /// A gamepad's stick moved: right and up positive, length at most 1, exactly zero within its
    /// dead zone.
    PadStick { pad: Pad, stick: Stick, value: Vec2 },
    /// A gamepad's trigger moved: 0 at rest and within its dead zone, 1 all the way.
    PadTrigger {
        pad: Pad,
        trigger: Trigger,
        value: f32,
    },
    /// A gamepad connected. One connected before the run started comes at its first frame.
    ///
    /// Unlike a pad's input, this and [`Event::PadDisconnected`] come out of focus too. They come
    /// only in a windowed run.
    PadConnected { pad: Pad },
    /// A gamepad disconnected, as when its battery ran out. What it held was let go first, as
    /// events of its buttons, sticks and triggers.
    PadDisconnected { pad: Pad },
    /// The way that a [`GameUi`](crate::GameUi) is held is due again, as while a key or a stick
    /// moves down a menu.
    ///
    /// The engine times it and sends it down the stack as a frame starts. A layer passes it to
    /// [`GameUi::event`](crate::GameUi::event) like any other event, and needs no code of its own
    /// for it.
    UiRepeat { way: UiWay },
    /// The pointer points at `at` in the world, on the plane z = 0, since the cursor or the camera
    /// moved: what an action bound to [`Binding::Pointer`](crate::Binding::Pointer) reads.
    ///
    /// - The engine sends it down the stack as a frame starts, before the frame's ticks, when the
    ///   point differs from the last it sent. A layer passes it to its `Actions` like any other
    ///   event, and needs no code of its own for it.
    /// - It's where the cursor ([`Input::cursor`](crate::Input::cursor)) meets the plane through
    ///   the view as last drawn ([`Context::ray`](crate::Context::ray)). A stick standing in for
    ///   the mouse moves the cursor too.
    /// - None comes while the cursor is grabbed, off the view or level with the plane, before a
    ///   frame has drawn, or in replays. The point stays where it last was.
    Pointed { at: Vec2 },
}

impl Event<'_> {
    /// What goes on past whatever handled the event, so that nothing below is left holding a press:
    /// a release as it is, a stick or a trigger as at rest, the focus's loss, and the pointer's
    /// point as it is.
    pub(crate) fn let_go(&self) -> Option<Self> {
        match *self {
            Self::Key { pressed, .. }
            | Self::MouseButton { pressed, .. }
            | Self::PadButton { pressed, .. } => (!pressed).then_some(*self),
            Self::PadStick { pad, stick, .. } => Some(Self::PadStick {
                pad,
                stick,
                value: Vec2::ZERO,
            }),
            Self::PadTrigger { pad, trigger, .. } => Some(Self::PadTrigger {
                pad,
                trigger,
                value: 0.0,
            }),
            Self::Focused(focused) => (!focused).then_some(*self),
            Self::Pointed { .. } => Some(*self),
            _ => None,
        }
    }
}

#[cfg(test)]
impl Event<'static> {
    /// An [`Event::Key`] of `key`, `pressed` or released, `repeat` marking a held key's repeat.
    pub(crate) fn key(key: Key, pressed: bool, repeat: bool) -> Self {
        Self::Key {
            key,
            pressed,
            repeat,
        }
    }
}

/// A gamepad, by its number for the run. One that reconnects may come back as another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pad(pub usize);

/// A gamepad's button, by position, like keys are.
///
/// `South` is Xbox's A and PlayStation's Cross. `Select` is View and Create, and `Start` is Menu
/// and Options. Shoulders are the bumpers above the triggers, and thumbs are the sticks pressed
/// in. Windows doesn't report `Mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PadButton {
    South,
    East,
    North,
    West,
    LeftShoulder,
    RightShoulder,
    LeftTrigger,
    RightTrigger,
    Select,
    Start,
    Mode,
    LeftThumb,
    RightThumb,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
}

impl PadButton {
    /// Every button, in order.
    pub(crate) const ALL: [Self; 17] = [
        Self::South,
        Self::East,
        Self::North,
        Self::West,
        Self::LeftShoulder,
        Self::RightShoulder,
        Self::LeftTrigger,
        Self::RightTrigger,
        Self::Select,
        Self::Start,
        Self::Mode,
        Self::LeftThumb,
        Self::RightThumb,
        Self::DPadUp,
        Self::DPadDown,
        Self::DPadLeft,
        Self::DPadRight,
    ];
}

/// A gamepad's stick, as [`Event::PadStick`] names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stick {
    Left,
    Right,
}

/// A gamepad's trigger, as [`Event::PadTrigger`] names it.
///
/// As a button, it is [`PadButton::LeftTrigger`] or [`PadButton::RightTrigger`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Trigger {
    Left,
    Right,
}

/// A mouse button.
///
/// `Back` and `Forward` are the side buttons. `Other` is one beyond them, by winit's number, which
/// differs by platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

/// A scroll's distance: lines from a mouse wheel, pixels from a touchpad.
///
/// Positive `y` scrolls up, and positive `x` scrolls left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scroll {
    Lines { x: f32, y: f32 },
    Pixels { x: f64, y: f64 },
}

impl Scroll {
    /// A wheel line in points, for touchpad pixel scrolls.
    ///
    /// It is 40, like egui counts it on the desktop (`InputOptions::line_scroll_speed`).
    pub const POINTS_PER_LINE: f64 = 40.0;

    /// Lines scrolled up. A touchpad's pixels convert through `scale` pixels a point and
    /// [`POINTS_PER_LINE`](Self::POINTS_PER_LINE).
    pub fn lines(self, scale: f64) -> f32 {
        match self {
            Self::Lines { y, .. } => y,
            Self::Pixels { y, .. } => (y / scale / Self::POINTS_PER_LINE) as f32,
        }
    }
}

/// The modifier keys `modifiers` holds, a bit each as
/// [`modifier_bit`](crate::input::modifier_bit) gives.
///
/// Where winit doesn't say which side of a family is held, the bit is the family's left one.
pub(crate) fn modifier_bits(modifiers: &Modifiers) -> u8 {
    let state = modifiers.state();
    let families = [
        (
            state.shift_key(),
            modifiers.lshift_state(),
            modifiers.rshift_state(),
        ),
        (
            state.control_key(),
            modifiers.lcontrol_state(),
            modifiers.rcontrol_state(),
        ),
        (
            state.alt_key(),
            modifiers.lalt_state(),
            modifiers.ralt_state(),
        ),
        (
            state.super_key(),
            modifiers.lsuper_state(),
            modifiers.rsuper_state(),
        ),
    ];
    let mut bits = 0;
    for (family, (held, left, right)) in families.into_iter().enumerate() {
        let [left, right] = [left, right].map(|side| side == ModifiersKeyState::Pressed);
        let sides = match (held, left, right) {
            (false, ..) => 0,
            (true, false, false) => 0b01,
            (true, left, right) => u8::from(left) | u8::from(right) << 1,
        };
        bits |= sides << (2 * family);
    }
    bits
}

/// Turns a winit event into the engine's events, calling `emit` for each.
///
/// A key press that types text gives two events. `modifiers` are those the window holds, a bit
/// each as [`modifier_bits`] gives, which keep a shortcut's text out. Unused events and
/// unidentified keys give none. The caller handles minimizing and restoring, because it tracks
/// the window's area.
pub(crate) fn convert<'a>(event: &'a WindowEvent, modifiers: u8, mut emit: impl FnMut(Event<'a>)) {
    match event {
        WindowEvent::CloseRequested => emit(Event::CloseRequested),
        WindowEvent::Focused(focused) => emit(Event::Focused(*focused)),
        WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
            emit(Event::ScaleChanged(*scale_factor));
        }
        WindowEvent::KeyboardInput {
            event,
            is_synthetic,
            ..
        } => {
            // winit makes up presses for keys held as the window gains focus (Alt after Alt+Tab).
            // Those keys weren't pressed in the window, and egui ignores the presses too. winit's
            // made-up releases on losing focus stay, so no key is left held.
            if *is_synthetic && event.state == ElementState::Pressed {
                return;
            }
            let PhysicalKey::Code(code) = event.physical_key else {
                return;
            };
            let Some(key) = Key::from_winit(code) else {
                return;
            };
            let pressed = event.state == ElementState::Pressed;
            // Only a press says what the layout types there, for the key's label.
            if pressed
                && !event.repeat
                && let winit::keyboard::Key::Character(text) = event.key_without_modifiers()
            {
                crate::actions::learn(key, &text);
            }
            emit(Event::Key {
                key,
                pressed,
                repeat: event.repeat,
            });
            if pressed
                && let Some(text) =
                    typed(event.text.as_deref(), modifiers, cfg!(target_os = "macos"))
            {
                emit(Event::Text(text));
            }
        }
        WindowEvent::CursorMoved { position, .. } => emit(Event::CursorMoved {
            x: position.x,
            y: position.y,
        }),
        WindowEvent::CursorEntered { .. } => emit(Event::CursorEntered),
        WindowEvent::CursorLeft { .. } => emit(Event::CursorLeft),
        WindowEvent::MouseInput { state, button, .. } => {
            use winit::event::MouseButton as Winit;
            let button = match *button {
                Winit::Left => MouseButton::Left,
                Winit::Right => MouseButton::Right,
                Winit::Middle => MouseButton::Middle,
                Winit::Back => MouseButton::Back,
                Winit::Forward => MouseButton::Forward,
                Winit::Other(other) => MouseButton::Other(other),
            };
            emit(Event::MouseButton {
                button,
                pressed: *state == ElementState::Pressed,
            });
        }
        WindowEvent::MouseWheel { delta, .. } => emit(Event::Scroll(match *delta {
            MouseScrollDelta::LineDelta(x, y) => Scroll::Lines { x, y },
            MouseScrollDelta::PixelDelta(position) => Scroll::Pixels {
                x: position.x,
                y: position.y,
            },
        })),
        _ => {}
    }
}

/// The text a key press types, of winit's `text` for the press, while the window holds
/// `modifiers`, a bit each as [`modifier_bits`] gives.
///
/// A shortcut types none: Ctrl's, and Cmd's on macOS. winit's text leaves those out, so Ctrl+A's
/// is `a`, as egui-winit filters too. Outside macOS, Ctrl with Alt still types, because Windows
/// and some Linux layouts take it as AltGr. macOS has no AltGr.
pub(crate) fn typed(text: Option<&str>, modifiers: u8, macos: bool) -> Option<&str> {
    let held = |keys: [Key; 2]| {
        (keys.into_iter())
            .filter_map(crate::input::modifier_bit)
            .any(|bit| modifiers & bit != 0)
    };
    let control = held([Key::ControlLeft, Key::ControlRight]);
    let shortcut = if macos {
        control || held([Key::SuperLeft, Key::SuperRight])
    } else {
        control && !held([Key::AltLeft, Key::AltRight])
    };
    if shortcut {
        return None;
    }
    // winit gives Backspace, Enter, Escape and Tab control characters as text.
    text.filter(|text| !text.chars().any(char::is_control))
}

/// The engine's event for a winit device event: the mouse's raw motion. The rest come as window
/// events.
pub(crate) fn device(event: &DeviceEvent) -> Option<Event<'static>> {
    match *event {
        DeviceEvent::MouseMotion { delta: (x, y) } => Some(Event::MouseMotion { x, y }),
        _ => None,
    }
}

/// Defines [`Key`] and its conversion from winit's `KeyCode` from one list, so they can't drift.
macro_rules! keys {
    ($($name:ident)*) => {
        /// A key by position, not label.
        ///
        /// The key labeled `Q` on a US keyboard is `KeyQ` on a French one too, where it types `A`.
        /// Names are the W3C UI Events `code` values. [`Event::Text`] carries what a key types.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Key {
            $($name,)*
        }

        impl Key {
            /// `None` for keys winit adds after this list was written.
            fn from_winit(code: KeyCode) -> Option<Self> {
                match code {
                    $(KeyCode::$name => Some(Self::$name),)*
                    _ => None,
                }
            }

            /// Its name as the tool API's `input` uses it.
            ///
            /// The name is the W3C `code` value, such as `KeyW`, except `SuperLeft` and
            /// `SuperRight` (winit's names for `MetaLeft` and `MetaRight`).
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$name => stringify!($name),)*
                }
            }

            /// The key named `name` by [`name`](Self::name) or by its W3C `code` value (`MetaLeft`
            /// and `MetaRight` included).
            ///
            /// Returns `None` if `name` is no key's name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    "MetaLeft" => Some(Self::SuperLeft),
                    "MetaRight" => Some(Self::SuperRight),
                    $(stringify!($name) => Some(Self::$name),)*
                    _ => None,
                }
            }
        }
    };
}

// winit 0.30's `KeyCode`, in its order.
keys! {
    Backquote Backslash BracketLeft BracketRight Comma
    Digit0 Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9
    Equal IntlBackslash IntlRo IntlYen
    KeyA KeyB KeyC KeyD KeyE KeyF KeyG KeyH KeyI KeyJ KeyK KeyL KeyM
    KeyN KeyO KeyP KeyQ KeyR KeyS KeyT KeyU KeyV KeyW KeyX KeyY KeyZ
    Minus Period Quote Semicolon Slash
    AltLeft AltRight Backspace CapsLock ContextMenu ControlLeft ControlRight Enter
    SuperLeft SuperRight ShiftLeft ShiftRight Space Tab
    Convert KanaMode Lang1 Lang2 Lang3 Lang4 Lang5 NonConvert
    Delete End Help Home Insert PageDown PageUp
    ArrowDown ArrowLeft ArrowRight ArrowUp
    NumLock Numpad0 Numpad1 Numpad2 Numpad3 Numpad4 Numpad5 Numpad6 Numpad7 Numpad8 Numpad9
    NumpadAdd NumpadBackspace NumpadClear NumpadClearEntry NumpadComma NumpadDecimal
    NumpadDivide NumpadEnter NumpadEqual NumpadHash NumpadMemoryAdd NumpadMemoryClear
    NumpadMemoryRecall NumpadMemoryStore NumpadMemorySubtract NumpadMultiply NumpadParenLeft
    NumpadParenRight NumpadStar NumpadSubtract
    Escape Fn FnLock PrintScreen ScrollLock Pause
    BrowserBack BrowserFavorites BrowserForward BrowserHome BrowserRefresh BrowserSearch
    BrowserStop Eject LaunchApp1 LaunchApp2 LaunchMail
    MediaPlayPause MediaSelect MediaStop MediaTrackNext MediaTrackPrevious
    Power Sleep AudioVolumeDown AudioVolumeMute AudioVolumeUp WakeUp
    Meta Hyper Turbo Abort Resume Suspend Again Copy Cut Find Open Paste Props Select Undo
    Hiragana Katakana
    F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 F13 F14 F15 F16 F17 F18 F19 F20
    F21 F22 F23 F24 F25 F26 F27 F28 F29 F30 F31 F32 F33 F34 F35
}

#[cfg(test)]
mod tests {
    use winit::keyboard::ModifiersState as Held;

    use super::*;

    /// Each press is as winit sends it: the modifiers of its last `ModifiersChanged`, and `text`
    /// without Ctrl or Cmd, so Ctrl+A's text is `a`.
    #[test]
    fn a_shortcut_types_nothing_but_altgr_does() {
        let presses = [
            // Ctrl+A, C, X and V outside macOS, and Ctrl+Shift+A.
            (Held::CONTROL, "a", false, None),
            (Held::CONTROL, "c", false, None),
            (Held::CONTROL, "x", false, None),
            (Held::CONTROL, "v", false, None),
            (Held::CONTROL | Held::SHIFT, "A", false, None),
            // Cmd+A and Cmd+V on macOS, and Ctrl+C there. Ctrl+Option isn't AltGr there.
            (Held::SUPER, "a", true, None),
            (Held::SUPER, "v", true, None),
            (Held::CONTROL, "c", true, None),
            (Held::CONTROL | Held::ALT, "å", true, None),
            // AltGr: Windows takes left Ctrl+Alt as it, and so do some Linux layouts.
            (Held::CONTROL | Held::ALT, "@", false, Some("@")),
            (
                Held::CONTROL | Held::ALT | Held::SHIFT,
                "|",
                false,
                Some("|"),
            ),
            // Right Alt as AltGr holds neither Ctrl nor Alt. winit on Windows leaves both out, and
            // Linux's xkb takes it as a level shift, not as Alt.
            (Held::empty(), "€", false, Some("€")),
            // Option types on macOS, and Super isn't Cmd elsewhere.
            (Held::ALT, "å", true, Some("å")),
            (Held::SUPER, "a", false, Some("a")),
            (Held::SHIFT, "A", false, Some("A")),
            (Held::empty(), "a", true, Some("a")),
            // Backspace and Enter type control characters.
            (Held::empty(), "\u{8}", false, None),
            (Held::CONTROL | Held::ALT, "\r", false, None),
        ];
        for (held, text, macos, types) in presses {
            let modifiers = modifier_bits(&Modifiers::from(held));
            assert_eq!(
                typed(Some(text), modifiers, macos),
                types,
                "{held:?} {text:?}, macOS {macos}"
            );
        }
    }
}
