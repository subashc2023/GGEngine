//! Which device the player last used, so prompts name its buttons and menus show the pointer, and
//! which kind each gamepad is.

use crate::{Context, Event, Pad};

/// How far the cursor goes, in logical pixels, before the mouse counts as used.
const CURSOR: f64 = 8.0;

/// How far the mouse's raw motion goes, in its own units, before the mouse counts as used.
///
/// Only a grabbed cursor, which doesn't move, leaves the mouse to this. It's more than [`CURSOR`]
/// because a mouse gives up to thousands of units an inch.
const MOTION: f64 = 24.0;

/// How far a stick or trigger goes, after its dead zone, before its pad counts as used: well past
/// where a worn stick drifts.
const STICK: f32 = 0.5;

/// What the player last used, from [`Context::input_device`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InputDevice {
    #[default]
    KeyboardMouse,
    Pad(PadKind),
}

/// Whose names a gamepad's buttons print, which [`Source::label`](crate::Source::label) writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PadKind {
    Xbox,
    PlayStation,
    Nintendo,
    /// Another maker's, or one the OS doesn't name.
    #[default]
    Other,
}

impl PadKind {
    /// The kind of the pad of USB vendor `vendor`, if known, that the OS or gilrs's mappings call
    /// any of `names`.
    ///
    /// A pad of another vendor's may say whose layout it has in its name, as `HORIPAD for Nintendo
    /// Switch` does. XInput's pads have no vendor, and are Xbox's by name. Valve's are the Steam
    /// Deck's and Steam Input's, which print Xbox's letters.
    pub(crate) fn of(vendor: Option<u16>, names: [&str; 2]) -> Self {
        const MICROSOFT: u16 = 0x045e;
        const SONY: u16 = 0x054c;
        const NINTENDO: u16 = 0x057e;
        const VALVE: u16 = 0x28de;
        match vendor {
            Some(MICROSOFT | VALVE) => return Self::Xbox,
            Some(SONY) => return Self::PlayStation,
            Some(NINTENDO) => return Self::Nintendo,
            _ => {}
        }
        let names = names.map(str::to_ascii_lowercase);
        let says = |words: &[&str]| {
            (words.iter()).any(|word| names.iter().any(|name| name.contains(word)))
        };
        if says(&["xbox", "x-box", "xinput", "x360"]) {
            Self::Xbox
        } else if says(&[
            "playstation",
            "dualshock",
            "dualsense",
            "sony",
            "ps3",
            "ps4",
            "ps5",
        ]) {
            Self::PlayStation
        } else if says(&["nintendo", "switch", "joy-con", "joycon"]) {
            Self::Nintendo
        } else {
            Self::Other
        }
    }
}

/// Follows which device the player last used, through the events the layers are sent.
///
/// A switch takes intent, so a drifting stick or a nudged desk doesn't flip the prompts. These
/// count as use:
///
/// - a press of a key, a mouse button or a pad's button, but not a held key's repeats;
/// - a stick or trigger at [`STICK`] or past;
/// - the mouse's wheel;
/// - the mouse, [`CURSOR`] pixels or [`MOTION`] units from where it was as another was last used.
#[derive(Debug, Default)]
pub(crate) struct Devices {
    /// The pad last used. `None` while the keyboard or mouse was.
    pad: Option<Pad>,
    /// Whether the mouse was used last, and not keys or a pad.
    pointing: bool,
    /// Each pad's kind, by its number.
    kinds: Vec<PadKind>,
    /// Where the cursor was last seen, since it came into the window and the window last changed
    /// size under it.
    cursor: Option<[f64; 2]>,
    /// Where it was as another device was last used, or when first seen since.
    from: Option<[f64; 2]>,
    /// The mouse's raw motion since a pad was last used.
    motion: [f64; 2],
}

impl Devices {
    /// Takes each pad's kind, by its number. Allocates only as a pad first connects.
    pub(crate) fn know(&mut self, kinds: &[PadKind]) {
        if self.kinds != kinds {
            self.kinds.clear();
            self.kinds.extend_from_slice(kinds);
        }
    }

    /// Whether the player last used a pad.
    pub(crate) fn on_pad(&self) -> bool {
        self.pad.is_some()
    }

    /// The pad last used, connected or not. `None` while the keyboard or mouse was.
    pub(crate) fn pad(&self) -> Option<Pad> {
        self.pad
    }

    /// Whether the player last used the mouse, and not keys or a pad.
    pub(crate) fn pointing(&self) -> bool {
        self.pointing
    }

    /// Notes that the next move of the cursor brings it in from outside, as a tool's does that puts
    /// it straight where it's to be. All of that way counts.
    #[cfg(feature = "dev")]
    pub(crate) fn comes_in(&mut self) {
        self.from = Some([f64::NEG_INFINITY; 2]);
    }

    fn device(&self) -> InputDevice {
        match self.pad {
            None => InputDevice::KeyboardMouse,
            Some(Pad(pad)) => InputDevice::Pad(self.kinds.get(pad).copied().unwrap_or_default()),
        }
    }

    /// Takes `event`, in a window of `scale` physical pixels per logical pixel.
    pub(crate) fn record(&mut self, event: &Event<'_>, scale: f64) {
        /// What the player used.
        enum Used {
            Keys,
            Mouse,
            Pad(Pad),
        }
        let far = |[x, y]: [f64; 2], least: f64| x * x + y * y >= least * least;
        let used = match *event {
            Event::Key {
                pressed: true,
                repeat: false,
                ..
            } => Some(Used::Keys),
            Event::MouseButton { pressed: true, .. } | Event::Scroll(_) => Some(Used::Mouse),
            Event::CursorMoved { x, y } => {
                self.cursor = Some([x, y]);
                let [from_x, from_y] = *self.from.get_or_insert([x, y]);
                let moved = !self.pointing && far([x - from_x, y - from_y], CURSOR * scale);
                moved.then_some(Used::Mouse)
            }
            // What was under the cursor isn't any more, though the mouse lies still.
            Event::CursorLeft | Event::Resized { .. } | Event::ScaleChanged(_) => {
                (self.cursor, self.from) = (None, None);
                None
            }
            Event::MouseMotion { x, y } if self.on_pad() => {
                self.motion = [self.motion[0] + x, self.motion[1] + y];
                far(self.motion, MOTION).then_some(Used::Mouse)
            }
            Event::PadButton {
                pad, pressed: true, ..
            } => Some(Used::Pad(pad)),
            Event::PadStick { pad, value, .. } if value.length() >= STICK => Some(Used::Pad(pad)),
            Event::PadTrigger { pad, value, .. } if value >= STICK => Some(Used::Pad(pad)),
            _ => None,
        };
        let Some(used) = used else {
            return;
        };
        (self.pad, self.pointing) = match used {
            Used::Keys => (None, false),
            Used::Mouse => (None, true),
            Used::Pad(pad) => (Some(pad), false),
        };
        self.from = self.cursor;
        self.motion = [0.0; 2];
    }
}

impl Context {
    /// What the player last used, for prompts to name its buttons
    /// ([`Source::label`](crate::Source::label)).
    ///
    /// It switches as the player means to use another device: at a key's or a button's press, a
    /// stick or trigger half of the way, the wheel, or the mouse moved several pixels. A drifting
    /// stick or a nudged desk doesn't switch it. It's the keyboard and mouse until a gamepad is
    /// used. A pad that disconnects stays the last used until another device is.
    ///
    /// A pad's kind is the player's choice of prompts, if they made one
    /// ([`PlayerSettings::prompts`](crate::PlayerSettings::prompts)).
    pub fn input_device(&self) -> InputDevice {
        match self.player.devices.device() {
            InputDevice::Pad(kind) => {
                InputDevice::Pad(self.player_settings().prompts.unwrap_or(kind))
            }
            InputDevice::KeyboardMouse => InputDevice::KeyboardMouse,
        }
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec2;

    use super::*;
    use crate::{Key, MouseButton, PadButton, Stick, Trigger};

    const KEYBOARD: InputDevice = InputDevice::KeyboardMouse;
    const XBOX: InputDevice = InputDevice::Pad(PadKind::Xbox);
    const PLAYSTATION: InputDevice = InputDevice::Pad(PadKind::PlayStation);

    fn cursor(x: f64, y: f64) -> Event<'static> {
        Event::CursorMoved { x, y }
    }

    fn motion(x: f64, y: f64) -> Event<'static> {
        Event::MouseMotion { x, y }
    }

    fn stick(x: f32) -> Event<'static> {
        Event::PadStick {
            pad: Pad(0),
            stick: Stick::Left,
            value: Vec2::new(x, 0.0),
        }
    }

    fn button(pad: usize, pressed: bool) -> Event<'static> {
        Event::PadButton {
            pad: Pad(pad),
            button: PadButton::South,
            pressed,
        }
    }

    fn devices() -> Devices {
        let mut devices = Devices::default();
        devices.know(&[PadKind::Xbox, PadKind::PlayStation]);
        devices
    }

    /// The device after each of `events` at a scale of 1.
    fn fed(devices: &mut Devices, events: &[Event<'_>]) -> Vec<InputDevice> {
        let each = events.iter().map(|event| {
            devices.record(event, 1.0);
            devices.device()
        });
        each.collect()
    }

    #[test]
    fn a_press_switches_to_its_device_and_a_release_or_repeat_doesn_t() {
        let mut devices = devices();
        assert_eq!(devices.device(), KEYBOARD, "at first");
        let click = |pressed| Event::MouseButton {
            button: MouseButton::Left,
            pressed,
        };
        let steps = [
            (button(0, true), XBOX),
            (Event::key(Key::KeyW, false, false), XBOX),
            (Event::key(Key::KeyW, true, true), XBOX),
            (click(false), XBOX),
            (Event::key(Key::KeyW, true, false), KEYBOARD),
            (button(0, false), KEYBOARD),
            (button(1, true), PLAYSTATION),
            (click(true), KEYBOARD),
            // A pad whose kind no one told.
            (button(5, true), InputDevice::Pad(PadKind::Other)),
            (Event::PadDisconnected { pad: Pad(5) }, {
                InputDevice::Pad(PadKind::Other)
            }),
        ];
        for (event, device) in steps {
            assert_eq!(fed(&mut devices, &[event]), [device], "{event:?}");
        }
    }

    #[test]
    fn a_drifting_stick_doesn_t_switch_and_one_pushed_half_way_does() {
        let mut devices = devices();
        let trigger = |value| Event::PadTrigger {
            pad: Pad(1),
            trigger: Trigger::Right,
            value,
        };
        let drift = [stick(0.1), stick(-0.2), stick(0.49), trigger(0.4)];
        assert_eq!(fed(&mut devices, &drift), [KEYBOARD; 4]);
        assert_eq!(fed(&mut devices, &[stick(-0.5)]), [XBOX]);
        assert_eq!(fed(&mut devices, &[trigger(0.6)]), [PLAYSTATION]);
        // Back at rest isn't use, so it doesn't take the prompts from the keyboard.
        let key = Event::key(Key::Space, true, false);
        assert_eq!(fed(&mut devices, &[key, stick(0.0)]), [KEYBOARD; 2]);
    }

    /// The mouse switches once it's several pixels from where it was, not by jitter that adds up.
    #[test]
    fn a_nudged_mouse_doesn_t_switch_and_one_moved_several_pixels_does() {
        let mut devices = devices();
        // It's seen far from where it was before the pad, because the window changed under it.
        let (width, height) = (1280, 720);
        let resized = Event::Resized { width, height };
        fed(&mut devices, &[cursor(0.0, 0.0), button(0, true), resized]);
        let jitter: Vec<Event> = (0..100)
            .map(|i| cursor(500.0 + f64::from(i % 2) * 3.0, 300.0))
            .collect();
        assert!(fed(&mut devices, &jitter).iter().all(|&at| at == XBOX));
        let moved = [cursor(504.0, 304.0), cursor(506.0, 306.0)];
        assert_eq!(fed(&mut devices, &moved), [XBOX, KEYBOARD]);
        // A pad in use starts the count again.
        let mixed = [
            button(0, true),
            cursor(512.0, 306.0),
            stick(1.0),
            cursor(518.0, 306.0),
            Event::CursorLeft,
            cursor(0.0, 0.0),
        ];
        assert_eq!(fed(&mut devices, &mixed), [XBOX; 6]);
        // On a display of twice the pixels, it goes twice as many.
        devices.record(&cursor(10.0, 0.0), 2.0);
        assert_eq!(devices.device(), XBOX);
        devices.record(&cursor(16.0, 0.0), 2.0);
        assert_eq!(devices.device(), KEYBOARD);
    }

    /// The first move after a pad was used counts from where the cursor lay, however few events the
    /// mouse's way comes in.
    #[test]
    fn the_first_move_after_a_pad_counts() {
        let mut devices = devices();
        let steps = [cursor(500.0, 300.0), button(0, true), cursor(520.0, 300.0)];
        assert_eq!(fed(&mut devices, &steps), [KEYBOARD, XBOX, KEYBOARD]);
        let steps = [button(0, true), cursor(523.0, 300.0), cursor(530.0, 300.0)];
        assert_eq!(fed(&mut devices, &steps), [XBOX, XBOX, KEYBOARD]);
    }

    /// The mouse is in use from the same move, click or wheel that takes it from a pad or from the
    /// keyboard, until a key or a pad is.
    #[test]
    fn the_mouse_is_in_use_until_a_key_or_a_pad_is() {
        let mut devices = devices();
        let key = Event::key(Key::ArrowDown, true, false);
        let click = Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        let wheel = Event::Scroll(crate::Scroll::Lines { x: 0.0, y: 1.0 });
        let steps = [
            (cursor(10.0, 10.0), false),
            (cursor(30.0, 10.0), true),
            (key, false),
            (Event::key(Key::ArrowDown, false, false), false),
            (cursor(33.0, 10.0), false),
            (click, true),
            (button(0, true), false),
            (wheel, true),
        ];
        for (event, points) in steps {
            devices.record(&event, 1.0);
            assert_eq!(devices.pointing(), points, "{event:?}");
        }
    }

    /// A grabbed cursor doesn't move, so the mouse's raw motion switches there.
    #[test]
    fn raw_motion_switches_once_it_has_gone_far_enough() {
        let mut devices = devices();
        let nudges = [
            button(0, true),
            motion(10.0, 0.0),
            motion(-9.0, 0.0),
            motion(12.0, 0.0),
        ];
        assert_eq!(fed(&mut devices, &nudges), [XBOX; 4]);
        assert_eq!(fed(&mut devices, &[motion(12.0, 0.0)]), [KEYBOARD]);
    }

    #[test]
    fn a_pad_s_kind_is_its_vendor_s_or_its_name_s() {
        let kinds = [
            (Some(0x045e), ["Controller", ""], PadKind::Xbox),
            (Some(0x28de), ["Steam Virtual Gamepad", ""], PadKind::Xbox),
            (
                Some(0x054c),
                ["Wireless Controller", ""],
                PadKind::PlayStation,
            ),
            (Some(0x057e), ["Pro Controller", ""], PadKind::Nintendo),
            (None, ["Xbox Controller", ""], PadKind::Xbox),
            (
                Some(0x0f0d),
                ["HORIPAD for Nintendo Switch", ""],
                PadKind::Nintendo,
            ),
            (
                Some(0x1532),
                ["Generic", "Razer Raiju PS4"],
                PadKind::PlayStation,
            ),
            (Some(0x046d), ["Logitech Dual Action", ""], PadKind::Other),
            (None, ["", ""], PadKind::Other),
        ];
        for (vendor, names, kind) in kinds {
            assert_eq!(PadKind::of(vendor, names), kind, "{names:?}");
        }
    }
}
