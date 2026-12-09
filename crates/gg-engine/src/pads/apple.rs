//! Apple's GameController: the pads macOS itself knows, by their layout and with their rumble.
//!
//! Buttons come through the pads' handlers, on a queue of the engine's own, so a press and release
//! between two frames both count. Sticks and triggers are read each frame, where only the last
//! value counts.

use std::mem;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNotificationName, NSString};
use objc2_game_controller::{
    GCController, GCControllerAxisInput, GCControllerButtonInput,
    GCControllerDidConnectNotification, GCControllerDidDisconnectNotification, GCDevice,
    GCPhysicalInputProfile, GCSystemGestureState,
};

use super::claims::Claims;
use super::haptics::{Actuators, Haptics, Shaker};
use super::{Numbers, Reading, Source};
use crate::rumble::Motor;
use crate::{Pad, PadButton, PadKind, Stick, Trigger};

/// How far a trigger goes to count as pressed, and back to count as released: gilrs's, so a trigger
/// presses alike on every system.
const PRESSED: f32 = 0.75;
const RELEASED: f32 = 0.65;

/// Apple's names for the buttons but the four on the face ([`face`]).
const BUTTONS: [(&str, PadButton); 13] = [
    ("Left Shoulder", PadButton::LeftShoulder),
    ("Right Shoulder", PadButton::RightShoulder),
    ("Left Trigger", PadButton::LeftTrigger),
    ("Right Trigger", PadButton::RightTrigger),
    ("Button Options", PadButton::Select),
    ("Button Menu", PadButton::Start),
    ("Button Home", PadButton::Mode),
    ("Left Thumbstick Button", PadButton::LeftThumb),
    ("Right Thumbstick Button", PadButton::RightThumb),
    ("Direction Pad Up", PadButton::DPadUp),
    ("Direction Pad Down", PadButton::DPadDown),
    ("Direction Pad Left", PadButton::DPadLeft),
    ("Direction Pad Right", PadButton::DPadRight),
];

/// Where the buttons Apple names A, B, X and Y are on a pad of `category`.
///
/// Apple names them by place, A at the bottom, but on Nintendo's pads by their letters, where A is
/// on the right. One Joy-Con is held sideways. Both are as SDL maps them.
fn face(category: &str) -> [(&'static str, PadButton); 4] {
    use PadButton::{East, North, South, West};
    let [a, b, x, y] = match category {
        "Switch Pro Controller" | "Nintendo Switch Joy-Con (L/R)" => [East, South, North, West],
        "Nintendo Switch Joy-Con (L)" | "Nintendo Switch Joy-Con (R)" => [South, West, East, North],
        _ => [South, East, West, North],
    };
    [
        ("Button A", a),
        ("Button B", b),
        ("Button X", x),
        ("Button Y", y),
    ]
}

/// The presses and releases the pads' handlers heard, oldest first, each with its pad's key.
type Heard = Vec<(u64, PadButton, bool)>;

pub(super) struct Apple {
    /// Whether pads came or went since the last poll.
    changed: Arc<AtomicBool>,
    /// What GameController's notifications set `changed` through, until this drops.
    observers: [Retained<ProtocolObject<dyn NSObjectProtocol>>; 2],
    /// Where the pads' handlers run.
    queue: DispatchRetained<DispatchQueue>,
    heard: Arc<Mutex<Heard>>,
    /// Swapped with `heard` at each poll, so both keep their memory.
    taken: Heard,
    pads: Vec<Read>,
    /// How many pads connected so far, which keys them.
    keys: u64,
    /// `None` until the first rumble.
    shaker: Option<Shaker>,
}

/// A pad that's read.
struct Read {
    key: u64,
    controller: Retained<GCController>,
    /// Those with a handler, to take it off again.
    buttons: Vec<Retained<GCControllerButtonInput>>,
    /// Each stick's axes, across then up.
    sticks: Vec<(Stick, [Retained<GCControllerAxisInput>; 2])>,
    triggers: Vec<(Trigger, Retained<GCControllerButtonInput>)>,
    /// `None` for a pad that can't shake.
    haptics: Option<Arc<dyn Haptics>>,
}

impl Apple {
    /// Has GameController look for pads. It gives those there now a little later, through the main
    /// thread's run loop.
    pub(super) fn open() -> Self {
        // SAFETY: it sets a flag of GameController's. Pads read out of focus too, as gilrs's do, so
        // one held as focus returns is known to be. `Pads` keeps that from the layers.
        unsafe { GCController::setShouldMonitorBackgroundEvents(true) };
        // True at first, for the pads there before the notifications were asked for.
        let changed = Arc::new(AtomicBool::new(true));
        let observe = |name: &NSNotificationName| {
            let changed = Arc::clone(&changed);
            let heard = RcBlock::new(move |_: NonNull<NSNotification>| {
                changed.store(true, Ordering::Relaxed);
            });
            // SAFETY: the block may run on any thread, because it only sets an atomic it owns. No
            // object or queue is named.
            unsafe {
                let center = NSNotificationCenter::defaultCenter();
                center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &heard)
            }
        };
        // SAFETY: the statics are GameController's constants, set as it loads.
        let names = unsafe {
            [
                GCControllerDidConnectNotification,
                GCControllerDidDisconnectNotification,
            ]
        };
        Self {
            observers: names.map(observe),
            changed,
            queue: DispatchQueue::new("gg.gamepads", None),
            heard: Arc::default(),
            taken: Vec::new(),
            pads: Vec::new(),
            keys: 0,
            shaker: None,
        }
    }

    /// Reads what its pads did into `read`, numbering those that came.
    ///
    /// A pad that gilrs reported until now gives way in `claims`, and disconnects first.
    pub(super) fn poll(
        &mut self,
        claims: &mut Claims,
        numbers: &mut Numbers,
        now: Instant,
        read: &mut impl FnMut(Reading),
    ) {
        if self.changed.swap(false, Ordering::Relaxed) {
            // SAFETY: it returns an array of the pads connected now.
            let there = unsafe { GCController::controllers() }.to_vec();
            let gone = |pad: &Read| !there.contains(&pad.controller);
            while let Some(at) = self.pads.iter().position(gone) {
                self.disconnect(at, claims, numbers, now, read);
            }
            for controller in there {
                if !self.pads.iter().any(|pad| pad.controller == controller) {
                    // SAFETY: it returns the pad's haptics or nil.
                    let haptics = unsafe { controller.haptics() };
                    let haptics =
                        haptics.map(|haptics| -> Arc<dyn Haptics> { Arc::new(Actuators(haptics)) });
                    self.connect(controller, haptics, claims, numbers, now, read);
                }
            }
        }
        for pad in &self.pads {
            if let Some(number) = numbers.of(Source::Apple(pad.key)) {
                pad.read_analog(number, read);
            }
        }
        {
            let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
            mem::swap(&mut *heard, &mut self.taken);
        }
        for (key, button, pressed) in self.taken.drain(..) {
            if let Some(pad) = numbers.of(Source::Apple(key)) {
                read(Reading::Button(pad, button, pressed));
            }
        }
    }

    /// Takes up `controller`, which shakes through `haptics`.
    fn connect(
        &mut self,
        controller: Retained<GCController>,
        haptics: Option<Arc<dyn Haptics>>,
        claims: &mut Claims,
        numbers: &mut Numbers,
        now: Instant,
        read: &mut impl FnMut(Reading),
    ) {
        // SAFETY: they return the pad's strings.
        let (name, category) = unsafe { (controller.vendorName(), controller.productCategory()) };
        let (name, category) = (name.map(|name| name.to_string()), category.to_string());
        let shown = name.as_deref().unwrap_or(&category);
        let kind = PadKind::of(None, [&category, shown]);
        // Steam's virtual pads, which GameController lists but gives no input of (SDL's
        // SDL_mfijoystick.m). gilrs reads them.
        if kind == PadKind::Xbox && shown.starts_with("GamePad-") {
            return;
        }
        self.keys += 1;
        let key = self.keys;
        for id in claims.apple_connected(key, name.as_deref(), kind, now) {
            if let Some(pad) = numbers.disconnect(Source::Gilrs(id)) {
                read(Reading::Disconnected(pad));
            }
        }
        // SAFETY: the handlers are safe on any queue ([`listen`]).
        unsafe { controller.setHandlerQueue(&self.queue) };
        // SAFETY: it returns the pad's elements.
        let profile = unsafe { controller.physicalInputProfile() };
        let mut buttons = Vec::new();
        for (name, button) in BUTTONS.into_iter().chain(face(&category)) {
            if let Some(input) = button_of(&profile, name) {
                listen(&input, key, button, &self.heard);
                buttons.push(input);
            }
        }
        let sticks = [
            (Stick::Left, "Left Thumbstick"),
            (Stick::Right, "Right Thumbstick"),
        ];
        let triggers = [
            (Trigger::Left, "Left Trigger"),
            (Trigger::Right, "Right Trigger"),
        ];
        self.pads.push(Read {
            key,
            controller,
            buttons,
            sticks: (sticks.into_iter())
                .filter_map(|(stick, name)| Some((stick, axes_of(&profile, name)?)))
                .collect(),
            triggers: (triggers.into_iter())
                .filter_map(|(trigger, name)| Some((trigger, button_of(&profile, name)?)))
                .collect(),
            haptics,
        });
        let pad = numbers.connect(Source::Apple(key), shown, kind);
        read(Reading::Connected(pad));
    }

    /// Lets go of the pad at `at`, which disconnected.
    fn disconnect(
        &mut self,
        at: usize,
        claims: &mut Claims,
        numbers: &mut Numbers,
        now: Instant,
        read: &mut impl FnMut(Reading),
    ) {
        let key = self.pads.remove(at).key;
        if let Some(shaker) = &self.shaker {
            shaker.forget(key);
        }
        claims.apple_gone(key, now);
        if let Some(pad) = numbers.disconnect(Source::Apple(key)) {
            read(Reading::Disconnected(pad));
        }
    }

    /// Runs `motor` of pad `key` at `strength` for `lasts` at most, or stops it at 0. A pad without
    /// haptics does nothing.
    pub(super) fn run(&mut self, key: u64, motor: Motor, strength: f32, lasts: Duration) {
        let pad = self.pads.iter().find(|pad| pad.key == key);
        let Some(haptics) = pad.and_then(|pad| pad.haptics.as_ref()) else {
            return;
        };
        if self.shaker.is_none() && strength > 0.0 {
            self.shaker = Shaker::start();
        }
        if let Some(shaker) = &self.shaker {
            shaker.run(key, haptics, motor, strength, lasts);
        }
    }
}

impl Drop for Apple {
    fn drop(&mut self) {
        for observer in &self.observers {
            // SAFETY: it's the observer the center gave for this one's block.
            unsafe { NSNotificationCenter::defaultCenter().removeObserver(observer.as_ref()) };
        }
    }
}

impl Read {
    /// Reads where its sticks and triggers are now into `read`, as pad `number`'s.
    fn read_analog(&self, number: Pad, read: &mut impl FnMut(Reading)) {
        for (stick, axes) in &self.sticks {
            for (at, axis) in axes.iter().enumerate() {
                // SAFETY: it reads the axis's value, from -1 to 1.
                let value = unsafe { axis.value() };
                read(Reading::Stick(number, *stick, at, value));
            }
        }
        for (trigger, input) in &self.triggers {
            // SAFETY: it reads the trigger's value, from 0 to 1.
            let value = unsafe { input.value() };
            read(Reading::Trigger(number, *trigger, value));
        }
    }
}

impl Drop for Read {
    /// Takes its handlers off, because the controller may outlive it.
    fn drop(&mut self) {
        for button in &self.buttons {
            // SAFETY: a null handler is none.
            unsafe { button.setValueChangedHandler(std::ptr::null_mut()) };
        }
    }
}

fn button_of(
    profile: &GCPhysicalInputProfile,
    name: &str,
) -> Option<Retained<GCControllerButtonInput>> {
    // SAFETY: it returns the pad's buttons by name.
    unsafe { profile.buttons() }.objectForKey(&NSString::from_str(name))
}

fn axes_of(
    profile: &GCPhysicalInputProfile,
    name: &str,
) -> Option<[Retained<GCControllerAxisInput>; 2]> {
    // SAFETY: it returns the pad's sticks by name.
    let stick = unsafe { profile.dpads() }.objectForKey(&NSString::from_str(name))?;
    // SAFETY: they return the stick's axes. Up is positive.
    Some(unsafe { [stick.xAxis(), stick.yAxis()] })
}

/// Has `input`'s presses and releases pushed into `heard`, as `button`'s of pad `key`.
fn listen(input: &GCControllerButtonInput, key: u64, button: PadButton, heard: &Arc<Mutex<Heard>>) {
    // SAFETY: both are the element's own properties. The system's gestures, such as a long press of
    // Options for a screenshot, would hold a press back until they're ruled out. Home is left to
    // the system, whose overlay it opens.
    unsafe {
        if button != PadButton::Mode && input.isBoundToSystemGesture() {
            input.setPreferredSystemGestureState(GCSystemGestureState::Disabled);
        }
    }
    let heard = Arc::clone(heard);
    let down = AtomicBool::new(false);
    let trigger = matches!(button, PadButton::LeftTrigger | PadButton::RightTrigger);
    let changed = move |_: NonNull<GCControllerButtonInput>, value: f32, pressed: Bool| {
        let was = down.load(Ordering::Relaxed);
        // Apple counts a trigger as pressed from its first travel.
        let pressed = match trigger {
            true if was => value > RELEASED,
            true => value >= PRESSED,
            false => pressed.as_bool(),
        };
        if pressed != was {
            down.store(pressed, Ordering::Relaxed);
            let mut heard = heard.lock().unwrap_or_else(PoisonError::into_inner);
            heard.push((key, button, pressed));
        }
    };
    let handler = RcBlock::new(changed);
    // SAFETY: the element copies the block, which is of the type it calls. The block may run on any
    // thread, because what it holds is its own or behind a lock.
    unsafe { input.setValueChangedHandler(RcBlock::as_ptr(&handler)) };
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use gg_core::math::Vec2;
    use objc2_game_controller::GCControllerDirectionPad;

    use super::super::haptics::tests::{Did, Fake, next_did};
    use super::super::{Backends, Gamepads, Pads, SETTLE, dead_zone};
    use super::*;
    use crate::{Context, Event, Key, Rumble, WorldRumble};

    const A: Pad = Pad(0);

    /// The gamepads of a focused run, with Apple's alone.
    fn gamepads() -> Gamepads {
        let apple = Apple::open();
        // The pads of the machine the test runs on stay out of it.
        apple.changed.store(false, Ordering::Relaxed);
        Gamepads {
            backends: Backends {
                apple: Some(apple),
                gil: None,
            },
            pads: Pads {
                counts_from: Some(Instant::now()),
                counting: true,
                pads: Vec::new(),
            },
            ..Gamepads::default()
        }
    }

    /// A pad made in code, whose elements take values.
    fn made() -> Retained<GCController> {
        // SAFETY: it returns a new controller, of no device.
        unsafe { GCController::controllerWithExtendedGamepad() }
    }

    /// Connects `controller`, as the next poll would one of GameController's list.
    fn connect(
        gamepads: &mut Gamepads,
        controller: &Retained<GCController>,
        haptics: Option<Arc<dyn Haptics>>,
    ) -> Vec<Event<'static>> {
        let mut events = Vec::new();
        let Gamepads {
            backends,
            claims,
            numbers,
            pads,
            ..
        } = gamepads;
        let apple = backends.apple.as_mut().expect("it's open");
        let mut read = |reading| pads.read(reading, &mut |event| events.push(event));
        let now = Instant::now();
        apple.connect(controller.clone(), haptics, claims, numbers, now, &mut read);
        events
    }

    /// Disconnects the only pad, like [`connect`].
    fn disconnect(gamepads: &mut Gamepads) -> Vec<Event<'static>> {
        let mut events = Vec::new();
        let Gamepads {
            backends,
            claims,
            numbers,
            pads,
            ..
        } = gamepads;
        let apple = backends.apple.as_mut().expect("it's open");
        let mut read = |reading| pads.read(reading, &mut |event| events.push(event));
        apple.disconnect(0, claims, numbers, Instant::now(), &mut read);
        events
    }

    /// What a frame's poll gives, once the handlers have heard what was set.
    fn poll(gamepads: &mut Gamepads) -> Vec<Event<'static>> {
        let apple = gamepads.backends.apple.as_ref().expect("it's open");
        apple.queue.exec_sync(|| {});
        let mut events = Vec::new();
        gamepads.poll(|event| events.push(event));
        events
    }

    fn set(controller: &GCController, name: &str, value: f32) {
        // SAFETY: they return the pad's elements, and set one's value on a pad made in code.
        unsafe {
            let button = button_of(&controller.physicalInputProfile(), name);
            button.expect("a button").setValue(value);
        }
    }

    fn move_to(controller: &GCController, name: &str, [x, y]: [f32; 2]) {
        // SAFETY: as in `set`.
        unsafe {
            let dpads = controller.physicalInputProfile().dpads();
            let stick: Option<Retained<GCControllerDirectionPad>> =
                dpads.objectForKey(&NSString::from_str(name));
            stick.expect("a stick").setValueForXAxis_yAxis(x, y);
        }
    }

    fn button(button: PadButton, pressed: bool) -> Event<'static> {
        Event::PadButton {
            pad: A,
            button,
            pressed,
        }
    }

    fn stick(stick: Stick, value: Vec2) -> Event<'static> {
        let pad = A;
        Event::PadStick { pad, stick, value }
    }

    fn trigger(trigger: Trigger, value: f32) -> Event<'static> {
        let value = dead_zone(Vec2::new(value, 0.0)).x;
        Event::PadTrigger {
            pad: A,
            trigger,
            value,
        }
    }

    /// Every button of a pad of Apple's presses and releases as the engine's, at the place Apple
    /// puts it.
    #[test]
    fn apple_s_buttons_read_as_the_engine_s() {
        let mut gamepads = gamepads();
        let pad = made();
        let connected = Event::PadConnected { pad: A };
        assert_eq!(connect(&mut gamepads, &pad, None), [connected]);
        assert_eq!(gamepads.kinds(), [PadKind::Other], "Apple calls it MFi");
        assert_eq!(poll(&mut gamepads), []);
        let mut pressed = Vec::new();
        let digital = BUTTONS.into_iter().chain(face("MFi"));
        for (name, named) in digital.filter(|(name, _)| !name.ends_with("Trigger")) {
            match name.strip_prefix("Direction Pad ") {
                Some(way) => {
                    let to = match way {
                        "Up" => [0.0, 1.0],
                        "Down" => [0.0, -1.0],
                        "Left" => [-1.0, 0.0],
                        _ => [1.0, 0.0],
                    };
                    move_to(&pad, "Direction Pad", to);
                    assert_eq!(poll(&mut gamepads), [button(named, true)], "{name}");
                    move_to(&pad, "Direction Pad", [0.0; 2]);
                }
                None => {
                    set(&pad, name, 1.0);
                    assert_eq!(poll(&mut gamepads), [button(named, true)], "{name}");
                    set(&pad, name, 0.0);
                }
            }
            assert_eq!(poll(&mut gamepads), [button(named, false)], "{name}");
            pressed.push(named);
        }
        assert_eq!(
            pressed.len(),
            PadButton::ALL.len() - 2,
            "all but the triggers"
        );
    }

    /// A press and release between two frames both count, after the sticks' moves.
    #[test]
    fn apple_s_sticks_triggers_and_quick_presses_read_as_the_engine_s() {
        let mut gamepads = gamepads();
        let pad = made();
        connect(&mut gamepads, &pad, None);
        move_to(&pad, "Left Thumbstick", [0.0, 1.0]);
        move_to(&pad, "Right Thumbstick", [-0.5, 0.0]);
        set(&pad, "Button A", 1.0);
        set(&pad, "Button A", 0.0);
        assert_eq!(
            poll(&mut gamepads),
            [
                stick(Stick::Left, Vec2::Y),
                stick(Stick::Right, dead_zone(Vec2::new(-0.5, 0.0))),
                button(PadButton::South, true),
                button(PadButton::South, false),
            ]
        );
        assert_eq!(poll(&mut gamepads), [], "held still");
        // A trigger presses most of the way down, and lets go a little above that.
        set(&pad, "Right Trigger", 0.5);
        assert_eq!(poll(&mut gamepads), [trigger(Trigger::Right, 0.5)]);
        set(&pad, "Right Trigger", 0.8);
        let down = [
            trigger(Trigger::Right, 0.8),
            button(PadButton::RightTrigger, true),
        ];
        assert_eq!(poll(&mut gamepads), down);
        set(&pad, "Right Trigger", 0.7);
        assert_eq!(poll(&mut gamepads), [trigger(Trigger::Right, 0.7)]);
        set(&pad, "Right Trigger", 0.0);
        let up = [
            trigger(Trigger::Right, 0.0),
            button(PadButton::RightTrigger, false),
        ];
        assert_eq!(poll(&mut gamepads), up);
    }

    /// Out of focus, a pad gives nothing. One that goes lets go of what it held, and comes back
    /// under its number.
    #[test]
    fn apple_s_pads_follow_focus_and_keep_their_numbers() {
        let mut gamepads = gamepads();
        let pad = made();
        connect(&mut gamepads, &pad, None);
        set(&pad, "Button B", 1.0);
        assert_eq!(poll(&mut gamepads), [button(PadButton::East, true)]);
        let mut events = Vec::new();
        gamepads.focus(false, |event| events.push(event));
        assert_eq!(events, [button(PadButton::East, false)]);
        set(&pad, "Button A", 1.0);
        set(&pad, "Button A", 0.0);
        move_to(&pad, "Left Thumbstick", [1.0, 0.0]);
        assert_eq!(poll(&mut gamepads), []);
        move_to(&pad, "Left Thumbstick", [0.0, 0.0]);
        set(&pad, "Button B", 0.0);
        assert_eq!(poll(&mut gamepads), []);

        let long_ago = Instant::now() - SETTLE;
        gamepads.pads.focus(true, long_ago, &mut |_| {});
        assert_eq!(poll(&mut gamepads), []);
        set(&pad, "Button A", 1.0);
        assert_eq!(poll(&mut gamepads), [button(PadButton::South, true)]);
        let gone = [
            button(PadButton::South, false),
            Event::PadDisconnected { pad: A },
        ];
        assert_eq!(disconnect(&mut gamepads), gone);
        set(&pad, "Button A", 0.0);
        set(&pad, "Button A", 1.0);
        assert_eq!(poll(&mut gamepads), [], "its handlers are off");
        let again = made();
        let connected = Event::PadConnected { pad: A };
        assert_eq!(connect(&mut gamepads, &again, None), [connected]);
        let other = Event::PadConnected { pad: Pad(1) };
        assert_eq!(connect(&mut gamepads, &made(), None), [other]);
    }

    #[test]
    fn apple_s_categories_give_the_kind_and_the_face_s_layout() {
        use PadButton::{East, South};
        let pads = [
            ("DualSense", PadKind::PlayStation, South),
            ("DualShock 4", PadKind::PlayStation, South),
            ("Xbox One", PadKind::Xbox, South),
            ("Switch Pro Controller", PadKind::Nintendo, East),
            ("Nintendo Switch Joy-Con (L/R)", PadKind::Nintendo, East),
            ("Nintendo Switch Joy-Con (L)", PadKind::Nintendo, South),
            ("MFi", PadKind::Other, South),
            ("HID", PadKind::Other, South),
        ];
        for (category, kind, a) in pads {
            assert_eq!(PadKind::of(None, [category, "Pad"]), kind, "{category}");
            let face = face(category);
            assert_eq!(face[0], ("Button A", a), "{category}");
            let mut places: Vec<_> = face.iter().map(|&(_, place)| place as usize).collect();
            places.sort_unstable();
            assert_eq!(places, [0, 1, 2, 3], "{category}: each place once");
        }
    }

    const LOW: Option<Motor> = Some(Motor::Low);
    const HIGH: Option<Motor> = Some(Motor::High);

    /// A pad of Apple's in use, with haptics that tell what they do.
    fn shaken() -> (Gamepads, Context, Receiver<Did>) {
        let (fake, did) = Fake::new(true);
        let mut gamepads = gamepads();
        let pad = made();
        connect(&mut gamepads, &pad, Some(fake));
        let mut cx = Context::seeded(1);
        set(&pad, "Button A", 1.0);
        for event in poll(&mut gamepads) {
            cx.player.devices.record(&event, 1.0);
        }
        (gamepads, cx, did)
    }

    /// Starts a long rumble of the low motor, and waits until it's played.
    fn hit(gamepads: &mut Gamepads, cx: &mut Context, did: &Receiver<Did>) {
        cx.rumble(Rumble {
            low: 1.0,
            high: 0.0,
            duration: Duration::from_secs(60),
        });
        gamepads.rumble(cx);
        loop {
            match next_did(did) {
                Did::Opened => {}
                Did::Played(LOW, 1.0, _) => return,
                other => panic!("{other:?}"),
            }
        }
    }

    /// A rumble reaches the pad's haptics at the player's setting, and a frame that changes nothing
    /// tells them nothing.
    #[test]
    fn a_rumble_plays_on_the_pad_s_haptics() {
        let (mut gamepads, mut cx, did) = shaken();
        let mut settings = cx.player_settings().clone();
        settings.vibration = 0.5;
        cx.set_player_settings(settings);
        gamepads.rumble(&mut cx);
        let apple = |gamepads: &Gamepads| {
            let apple = gamepads.backends.apple.as_ref();
            apple.expect("it's open").shaker.is_some()
        };
        assert!(!apple(&gamepads), "no thread before the first rumble");
        cx.world_mut().rumble(
            0,
            Rumble {
                low: 1.0,
                high: 0.5,
                duration: Duration::from_secs(60),
            },
        );
        cx.rumble_queued();
        gamepads.rumble(&mut cx);
        assert!(apple(&gamepads));
        assert_eq!(next_did(&did), Did::Opened);
        let mut played = [next_did(&did), next_did(&did)].map(|did| match did {
            Did::Played(motor, strength, lasts) => {
                assert!(lasts <= Duration::from_secs(1), "{lasts:?}, a lease");
                (motor, strength)
            }
            other => panic!("{other:?}"),
        });
        played.sort_by(|a, b| b.1.total_cmp(&a.1));
        assert_eq!(played, [(LOW, 0.5), (HIGH, 0.25)]);
        gamepads.rumble(&mut cx);
        assert!(did.try_recv().is_err());
    }

    /// Each thing that stops rumble stops the motor, and none is left running.
    #[test]
    fn every_way_a_rumble_stops_reaches_the_haptics() {
        let (mut gamepads, mut cx, did) = shaken();
        // The world holds.
        hit(&mut gamepads, &mut cx, &did);
        cx.hold_world(true);
        cx.hold_sounds();
        gamepads.rumble(&mut cx);
        assert_eq!(next_did(&did), Did::Stopped(LOW));
        cx.hold_world(false);
        cx.hold_sounds();
        // The run pauses.
        hit(&mut gamepads, &mut cx, &did);
        cx.player.rumbles.pause(true);
        gamepads.rumble(&mut cx);
        assert_eq!(next_did(&did), Did::Stopped(LOW));
        cx.player.rumbles.pause(false);
        // The player turns it off.
        hit(&mut gamepads, &mut cx, &did);
        let settings = cx.player_settings().clone();
        let mut off = settings.clone();
        off.vibration = 0.0;
        cx.set_player_settings(off);
        gamepads.rumble(&mut cx);
        assert_eq!(next_did(&did), Did::Stopped(LOW));
        cx.player.rumbles.stop();
        cx.set_player_settings(settings);
        // The window loses focus, or is minimized, with no frame to follow.
        hit(&mut gamepads, &mut cx, &did);
        gamepads.still(&mut cx);
        assert_eq!(next_did(&did), Did::Stopped(LOW));
        // A frame finds it without focus.
        hit(&mut gamepads, &mut cx, &did);
        gamepads.focus(false, |_| {});
        gamepads.rumble(&mut cx);
        assert_eq!(next_did(&did), Did::Stopped(LOW));
        assert!(cx.player.rumbles.is_idle());
        gamepads.focus(true, |_| {});
        // The player takes to the keyboard, and back.
        hit(&mut gamepads, &mut cx, &did);
        (cx.player.devices).record(&Event::key(Key::KeyW, true, false), 1.0);
        gamepads.rumble(&mut cx);
        assert_eq!(next_did(&did), Did::Stopped(LOW));
        (cx.player.devices).record(&button(PadButton::South, true), 1.0);
        // The run ends.
        hit(&mut gamepads, &mut cx, &did);
        drop(gamepads);
        let closed: Vec<Did> = did.iter().collect();
        assert_eq!(closed, [Did::Closed(LOW), Did::Closed(HIGH)]);
    }

    /// Frames allocate nothing while a pad is used and shakes, with a tick that starts a rumble at
    /// each.
    #[test]
    fn frames_with_a_rumble_playing_allocate_nothing() {
        let (mut gamepads, mut cx, did) = shaken();
        let steady = Rumble {
            low: 0.5,
            high: 0.25,
            duration: Duration::from_millis(200),
        };
        let mut frames = |count: u32| {
            for _ in 0..count {
                cx.world_mut().rumble(0, steady);
                cx.rumble_queued();
                gamepads.poll(|_| {});
                gamepads.rumble(&mut cx);
            }
        };
        frames(100);
        assert_eq!(next_did(&did), Did::Opened);
        let (allocated, ()) = crate::allocations::counted(|| frames(1_000));
        assert_eq!(allocated, 0);
    }

    /// The pad that disconnects stops, and the rumble doesn't go on as it comes back.
    #[test]
    fn a_pad_that_disconnects_stops_shaking_for_good() {
        let (mut gamepads, mut cx, did) = shaken();
        hit(&mut gamepads, &mut cx, &did);
        disconnect(&mut gamepads);
        gamepads.rumble(&mut cx);
        assert_eq!(next_did(&did), Did::Closed(LOW));
        assert_eq!(next_did(&did), Did::Closed(HIGH));
        assert!(cx.player.rumbles.is_idle() && !gamepads.told.any());
        let (fake, again) = Fake::new(true);
        connect(&mut gamepads, &made(), Some(fake));
        gamepads.rumble(&mut cx);
        assert!(again.try_recv().is_err());
        hit(&mut gamepads, &mut cx, &again);
    }
}
