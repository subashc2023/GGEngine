//! Gamepads: through gilrs, and on macOS through Apple's GameController where it takes the pad.
//!
//! - `Pads` is what layers see of them, and knows nothing of either. It owns the dead zones, stick
//!   and trigger moves as one event, and the focus rule.
//! - `Numbers` gives each pad its number, whichever of the two reads it.
//! - [`gil`] is the only code that names gilrs. On macOS, `apple` reads GameController's pads, and
//!   `haptics` shakes them through Core Haptics. [`claims`] has each pad report through only one of
//!   the two.
//! - Rumble comes mixed ([`rumble`](crate::rumble)), and [`Told`] has a pad's motors hear only of
//!   changes.

// GameController's classes are unsafe to call, allowed only in this module.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod apple;
mod claims;
mod gil;
// So are Core Haptics', allowed only in this module.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod haptics;

use std::mem;
use std::time::{Duration, Instant};

use gg_core::math::Vec2;
use tracing::info;

use self::claims::Claims;
use self::gil::Gil;
use crate::rumble::{Motor, Told};
use crate::{Context, Event, Pad, PadButton, PadKind, Stick, Trigger};

/// How far from rest a stick or trigger must go to count, and how far counts as all the way.
///
/// `FULL` is set so a worn stick still reaches it. These are Microsoft's dead zone for the pads
/// Windows.Gaming.Input reads, and gilrs gives them to those pads too.
const DEAD_ZONE: f32 = 0.1;
const FULL: f32 = 0.9;
/// How long after the main window gains focus the pads' input starts to count.
///
/// It is long enough for gilrs's threads to have read the pads in focus. They read every 8 ms on
/// Windows.Gaming.Input, and every 10 on XInput. This matters because Windows gives pads only to
/// the focused window. So what's held as focus returns waits for its next press. A backend slower
/// than that would count it at once.
const SETTLE: Duration = Duration::from_millis(40);

/// The gamepads of a windowed run. Headless runs and replays have none.
#[derive(Default)]
pub(crate) struct Gamepads {
    backends: Backends,
    claims: Claims,
    numbers: Numbers,
    pads: Pads,
    told: Told,
}

/// What reads the pads and shakes them.
#[derive(Default)]
struct Backends {
    /// Always there once open. It's polled before `gil`, so GameController's pads are known first.
    #[cfg(target_os = "macos")]
    apple: Option<apple::Apple>,
    /// `None` when gilrs couldn't start, or failed too often since.
    gil: Option<Gil>,
}

impl Gamepads {
    /// Starts reading the pads, or logs why not and goes on without.
    ///
    /// `focused` says whether the main window has focus.
    pub(crate) fn open(focused: bool) -> Self {
        let _zone = gg_core::zone!();
        Self {
            backends: Backends {
                #[cfg(target_os = "macos")]
                apple: Some(apple::Apple::open()),
                gil: Gil::open(),
            },
            pads: Pads {
                counts_from: focused.then(Instant::now),
                counting: focused,
                pads: Vec::new(),
            },
            ..Self::default()
        }
    }

    /// Each pad's kind, by its number, as of the last poll.
    pub(crate) fn kinds(&self) -> &[PadKind] {
        &self.numbers.kinds
    }

    pub(crate) fn poll(&mut self, mut emit: impl FnMut(Event<'static>)) {
        let _zone = gg_core::zone!();
        let Self {
            backends,
            claims,
            numbers,
            pads,
            ..
        } = self;
        let now = Instant::now();
        let mut read = |reading| pads.read(reading, &mut emit);
        #[cfg(target_os = "macos")]
        if let Some(apple) = &mut backends.apple {
            apple.poll(claims, numbers, now, &mut read);
        }
        if let Some(gil) = &mut backends.gil
            && !gil.poll(claims, numbers, now, &mut read)
        {
            backends.gil = None;
        }
        pads.moved(now, &mut emit);
    }

    /// The main window gained or lost focus. Call it before the layers hear.
    pub(crate) fn focus(&mut self, focused: bool, mut emit: impl FnMut(Event<'static>)) {
        self.pads.focus(focused, Instant::now(), &mut emit);
    }

    /// The main window was restored from minimized, with no frame polling the pads.
    pub(crate) fn restored(&mut self, mut emit: impl FnMut(Event<'static>)) {
        self.pads.restored(Instant::now(), &mut emit);
    }

    /// Shakes the pad last used as `cx`'s rumbles say, once a frame has run. Every other pad's
    /// motors stop.
    ///
    /// If that pad is gone, or the main window has no focus, every rumble ends. Costs nothing once
    /// the last has ended. Allocates nothing while the motors go on as they were; gilrs may, as
    /// it's told of a change.
    pub(crate) fn rumble(&mut self, cx: &mut Context) {
        if cx.player.rumbles.is_idle() && !self.told.any() {
            return;
        }
        let _zone = gg_core::zone!();
        let now = Instant::now();
        let pad = cx.player.devices.pad().filter(|&pad| self.feels(pad));
        let mix = cx.mix_rumbles(pad.is_some(), now);
        let Self {
            backends,
            numbers,
            told,
            ..
        } = self;
        told.follow(pad, mix, now, |pad, motor, strength, lasts| {
            backends.run(numbers, pad, motor, strength, lasts);
        });
    }

    /// Whether a rumble on `pad` is felt: it's connected, and the main window has focus.
    fn feels(&self, pad: Pad) -> bool {
        self.pads.counts_from.is_some() && self.numbers.is_connected(pad)
    }

    /// Ends every rumble of `cx`'s and stops the motors at once, where the next frame may be late
    /// or never come.
    pub(crate) fn still(&mut self, cx: &mut Context) {
        cx.player.rumbles.stop();
        let Self {
            backends,
            numbers,
            told,
            ..
        } = self;
        told.still(|pad, motor, strength, lasts| {
            backends.run(numbers, pad, motor, strength, lasts);
        });
    }
}

impl Backends {
    /// Runs `pad`'s motor at `strength` for `lasts` at most, or stops it at 0.
    fn run(&mut self, numbers: &Numbers, pad: Pad, motor: Motor, strength: f32, lasts: Duration) {
        match numbers.source(pad) {
            Some(Source::Gilrs(id)) => {
                if let Some(gil) = &mut self.gil {
                    gil.run(id, motor, strength, lasts);
                }
            }
            #[cfg(target_os = "macos")]
            Some(Source::Apple(key)) => {
                if let Some(apple) = &mut self.apple {
                    apple.run(key, motor, strength, lasts);
                }
            }
            None => {}
        }
    }
}

/// A pad as what reads it knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// gilrs's number for it.
    Gilrs(usize),
    #[cfg(target_os = "macos")]
    Apple(u64),
}

/// Each pad's number, by which layers know it ([`Pad`]).
///
/// A pad keeps its number as it comes and goes. One that reconnects is known by its source, where
/// that tells pads apart, and else by its name: it takes the lowest number of a pad of that name
/// that's gone. So only pads of one name can swap numbers, where both were gone at once.
#[derive(Debug, Default)]
struct Numbers {
    /// By number.
    known: Vec<Known>,
    /// Each pad's kind, by its number.
    kinds: Vec<PadKind>,
}

#[derive(Debug)]
struct Known {
    source: Source,
    /// As the OS gives it. Often a model's, which several pads share.
    name: String,
    connected: bool,
}

impl Numbers {
    fn connect(&mut self, source: Source, name: &str, kind: PadKind) -> Pad {
        let same = |known: &Known| known.source == source && known.name == name;
        let back = |known: &Known| !known.connected && known.name == name;
        let at = (self.known.iter().position(same))
            .or_else(|| self.known.iter().position(back))
            .unwrap_or(self.known.len());
        let known = Known {
            source,
            name: name.to_owned(),
            connected: true,
        };
        if at == self.known.len() {
            self.known.push(known);
            self.kinds.push(kind);
        } else {
            self.known[at] = known;
            self.kinds[at] = kind;
        }
        info!(pad = at, name, ?kind, ?source, "Gamepad connected");
        Pad(at)
    }

    /// The number of the pad of `source`, which disconnected. `None` if it wasn't connected.
    fn disconnect(&mut self, source: Source) -> Option<Pad> {
        let pad = self.of(source)?;
        self.known[pad.0].connected = false;
        info!(pad = pad.0, "Gamepad disconnected");
        Some(pad)
    }

    /// The number of the connected pad of `source`.
    fn of(&self, source: Source) -> Option<Pad> {
        let this = |known: &Known| known.connected && known.source == source;
        self.known.iter().position(this).map(Pad)
    }

    fn source(&self, pad: Pad) -> Option<Source> {
        self.known.get(pad.0).map(|known| known.source)
    }

    fn is_connected(&self, pad: Pad) -> bool {
        self.known.get(pad.0).is_some_and(|known| known.connected)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Reading {
    Button(Pad, PadButton, bool),
    /// One of a stick's axes (0 across, 1 up), -1 to 1.
    Stick(Pad, Stick, usize, f32),
    Trigger(Pad, Trigger, f32),
    Connected(Pad),
    Disconnected(Pad),
}

/// What layers see of the pads.
///
/// - Readings go through the dead zone.
/// - A stick's or trigger's moves come at their last reading, once a poll and before each of its
///   pad's button events. So a press sees the moves before it.
/// - No input comes out of focus, on any platform. Windows gives pads only to the focused window,
///   while Linux and macOS give them to any.
/// - A pad's connecting and disconnecting come once each, in focus or out. Some backends report a
///   pad found at start again.
#[derive(Debug, Default)]
struct Pads {
    /// When input starts to count: `SETTLE` after the main window gained focus. `None` while
    /// unfocused.
    counts_from: Option<Instant>,
    /// Whether input counts, as of the last poll.
    counting: bool,
    /// Each pad's controls by number, from its first reading.
    pads: Vec<Controls>,
}
#[derive(Debug, Default, Clone)]
struct Controls {
    /// Whether the layers heard that the pad connected, and not since that it disconnected.
    connected: bool,
    buttons: [Control; PadButton::ALL.len()],
    sticks: [Control; 2],
    triggers: [Control; 2],
}

impl Controls {
    fn each(&mut self) -> impl Iterator<Item = &mut Control> {
        let Self {
            buttons,
            sticks,
            triggers,
            ..
        } = self;
        buttons.iter_mut().chain(sticks).chain(triggers)
    }
}

/// A button (0 or 1 in `x`), trigger (travel in `x`) or stick (position).
#[derive(Debug, Default, Clone, Copy)]
struct Control {
    /// Before the dead zone.
    read: Vec2,
    /// As the layers last saw it.
    shown: Vec2,
    /// Whether the control was away from rest as input began to count. It stays unseen until it
    /// has rested.
    muted: bool,
}

impl Control {
    /// Shows the layers the control, and returns the value if it changed.
    ///
    /// The control shows at rest while input doesn't count and while it is muted.
    fn show(&mut self, counting: bool) -> Option<Vec2> {
        let value = dead_zone(self.read);
        self.muted &= value != Vec2::ZERO;
        let seen = if counting && !self.muted {
            value
        } else {
            Vec2::ZERO
        };
        (seen != self.shown).then(|| {
            self.shown = seen;
            seen
        })
    }
}

/// A reading through the dead zone.
///
/// The dead zone is round, so a stick near an axis doesn't snap onto it. The reading is scaled from
/// exactly 0 at the zone's edge to 1 at `FULL`, where it stops. A trigger's travel is across. A
/// button's 0 or 1 is unchanged.
fn dead_zone(read: Vec2) -> Vec2 {
    let length = read.length();
    if length <= DEAD_ZONE {
        return Vec2::ZERO;
    }
    let scaled = (length - DEAD_ZONE) / (FULL - DEAD_ZONE);
    (read * (scaled / length)).clamp_length_max(1.0)
}

impl Pads {
    fn read(&mut self, reading: Reading, emit: &mut impl FnMut(Event<'static>)) {
        match reading {
            Reading::Button(pad, button, pressed) => {
                self.moved_on(pad, emit);
                let counting = self.counting;
                let control = &mut self.controls(pad).buttons[button as usize];
                control.read = Vec2::new(f32::from(u8::from(pressed)), 0.0);
                if let Some(seen) = control.show(counting) {
                    let pressed = seen.x > 0.0;
                    emit(Event::PadButton {
                        pad,
                        button,
                        pressed,
                    });
                }
            }
            Reading::Stick(pad, stick, axis, value) => {
                self.controls(pad).sticks[stick as usize].read[axis] = value;
            }
            Reading::Trigger(pad, trigger, value) => {
                self.controls(pad).triggers[trigger as usize].read.x = value;
            }
            // gilrs starts a reconnected pad afresh, even one it had.
            Reading::Connected(pad) | Reading::Disconnected(pad) => {
                self.let_go(pad, emit);
                let connected = reading == Reading::Connected(pad);
                let fresh = Controls {
                    connected,
                    ..Controls::default()
                };
                let was = mem::replace(self.controls(pad), fresh).connected;
                match (was, connected) {
                    (false, true) => emit(Event::PadConnected { pad }),
                    (true, false) => emit(Event::PadDisconnected { pad }),
                    _ => {}
                }
            }
        }
    }

    /// Ends a poll at `now`.
    ///
    /// Once input counts, it emits each stick and trigger that moved since last seen, at its last
    /// reading. As counting starts, what's away from rest is muted until it has rested, like a key
    /// counts from its next press.
    fn moved(&mut self, now: Instant, emit: &mut impl FnMut(Event<'static>)) {
        if !self.counting && self.counts_from.is_some_and(|from| now >= from) {
            self.counting = true;
            for control in self.pads.iter_mut().flat_map(Controls::each) {
                control.muted = dead_zone(control.read) != Vec2::ZERO;
            }
        }
        for pad in 0..self.pads.len() {
            self.moved_on(Pad(pad), emit);
        }
    }

    fn moved_on(&mut self, pad: Pad, emit: &mut impl FnMut(Event<'static>)) {
        let counting = self.counting;
        let Some(controls) = self.pads.get_mut(pad.0) else {
            return;
        };
        for (stick, control) in [Stick::Left, Stick::Right]
            .into_iter()
            .zip(&mut controls.sticks)
        {
            if let Some(value) = control.show(counting) {
                emit(Event::PadStick { pad, stick, value });
            }
        }
        let triggers = [Trigger::Left, Trigger::Right].into_iter();
        for (trigger, control) in triggers.zip(&mut controls.triggers) {
            if let Some(value) = control.show(counting) {
                let value = value.x;
                emit(Event::PadTrigger {
                    pad,
                    trigger,
                    value,
                });
            }
        }
    }

    /// Lets go of each control of `pad` that the layers saw away from rest.
    fn let_go(&mut self, pad: Pad, emit: &mut impl FnMut(Event<'static>)) {
        let Some(controls) = self.pads.get_mut(pad.0) else {
            return;
        };
        let rest = |control: &mut Control| mem::take(&mut control.shown) != Vec2::ZERO;
        for (button, control) in PadButton::ALL.into_iter().zip(&mut controls.buttons) {
            if rest(control) {
                emit(Event::PadButton {
                    pad,
                    button,
                    pressed: false,
                });
            }
        }
        for (stick, control) in [Stick::Left, Stick::Right]
            .into_iter()
            .zip(&mut controls.sticks)
        {
            if rest(control) {
                let value = Vec2::ZERO;
                emit(Event::PadStick { pad, stick, value });
            }
        }
        let triggers = [Trigger::Left, Trigger::Right].into_iter();
        for (trigger, control) in triggers.zip(&mut controls.triggers) {
            if rest(control) {
                let value = 0.0;
                emit(Event::PadTrigger {
                    pad,
                    trigger,
                    value,
                });
            }
        }
    }

    /// Losing focus lets go of everything.
    ///
    /// Nothing counts until `SETTLE` after focus returns at `now`. What the pads did out of focus
    /// (which gilrs may still hold) and just after is ignored.
    fn focus(&mut self, focused: bool, now: Instant, emit: &mut impl FnMut(Event<'static>)) {
        if focused {
            self.counts_from.get_or_insert(now + SETTLE);
            return;
        }
        self.counts_from = None;
        self.counting = false;
        for pad in 0..self.pads.len() {
            self.let_go(Pad(pad), emit);
        }
    }

    /// The main window was restored at `now` after unpolled frames.
    ///
    /// What the pads did meanwhile is ignored, like input out of focus.
    fn restored(&mut self, now: Instant, emit: &mut impl FnMut(Event<'static>)) {
        if self.counts_from.is_some() {
            self.focus(false, now, emit);
            self.focus(true, now, emit);
        }
    }

    fn controls(&mut self, pad: Pad) -> &mut Controls {
        if self.pads.len() <= pad.0 {
            self.pads.resize_with(pad.0 + 1, Controls::default);
        }
        &mut self.pads[pad.0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Pad = Pad(0);
    const B: Pad = Pad(1);
    const NONE: [Event<'static>; 0] = [];

    fn near(read: Vec2, value: Vec2) -> bool {
        (read - value).length() < 1e-6
    }

    fn pads(t: Instant) -> Pads {
        Pads {
            counts_from: Some(t),
            counting: true,
            pads: Vec::new(),
        }
    }

    fn poll(pads: &mut Pads, at: Instant, readings: &[Reading]) -> Vec<Event<'static>> {
        let mut events = Vec::new();
        let mut emit = |event| events.push(event);
        for &reading in readings {
            pads.read(reading, &mut emit);
        }
        pads.moved(at, &mut emit);
        events
    }

    fn focus(pads: &mut Pads, focused: bool, at: Instant) -> Vec<Event<'static>> {
        let mut events = Vec::new();
        pads.focus(focused, at, &mut |event| events.push(event));
        events
    }

    fn stick(pad: Pad, stick: Stick, value: Vec2) -> Event<'static> {
        Event::PadStick { pad, stick, value }
    }

    fn button(pad: Pad, button: PadButton, pressed: bool) -> Event<'static> {
        Event::PadButton {
            pad,
            button,
            pressed,
        }
    }

    #[test]
    fn the_dead_zone_is_round_and_scaled_from_its_edge_to_all_the_way() {
        // Round: (0.07, 0.07) is less than 0.1 from rest.
        assert_eq!(dead_zone(Vec2::new(0.07, 0.07)), Vec2::ZERO);
        assert_eq!(dead_zone(Vec2::new(0.0, -DEAD_ZONE)), Vec2::ZERO);
        // Scaled from edge to full, along an axis or across.
        assert!(near(dead_zone(Vec2::new(0.0, 0.3)), Vec2::new(0.0, 0.25)));
        assert!(near(dead_zone(Vec2::new(0.3, -0.4)), Vec2::new(0.3, -0.4)));
        for full in [Vec2::new(0.0, FULL), Vec2::new(-0.95, 0.0)] {
            let read = dead_zone(full);
            assert!(near(read, full.normalize()), "{read}");
        }
        // A square gate's corner goes as far as straight.
        let corner = dead_zone(Vec2::ONE);
        assert!(near(corner, Vec2::ONE.normalize()), "{corner}");
        assert_eq!(dead_zone(Vec2::X), Vec2::X);
    }

    #[test]
    fn a_poll_gives_a_stick_once_at_its_last_reading_and_its_moves_before_a_press() {
        let t = Instant::now();
        let mut pads = pads(t);
        let read = [
            Reading::Stick(A, Stick::Left, 0, 0.3),
            Reading::Stick(A, Stick::Left, 0, 0.5),
            Reading::Stick(A, Stick::Left, 1, 0.5),
            Reading::Trigger(A, Trigger::Right, 0.5),
            Reading::Button(A, PadButton::South, true),
            Reading::Stick(A, Stick::Right, 1, -1.0),
            Reading::Stick(B, Stick::Left, 1, 0.05),
        ];
        let diagonal = dead_zone(Vec2::new(0.5, 0.5));
        let trigger = Event::PadTrigger {
            pad: A,
            trigger: Trigger::Right,
            value: dead_zone(Vec2::new(0.5, 0.0)).x,
        };
        assert_eq!(
            poll(&mut pads, t, &read),
            [
                stick(A, Stick::Left, diagonal),
                trigger,
                button(A, PadButton::South, true),
                stick(A, Stick::Right, Vec2::NEG_Y),
            ]
        );
        // What hasn't moved, or moves within the dead zone, gives nothing.
        let still = [
            Reading::Button(A, PadButton::South, true),
            Reading::Stick(A, Stick::Right, 1, -1.0),
            Reading::Stick(B, Stick::Left, 1, -0.05),
        ];
        assert_eq!(poll(&mut pads, t, &still), NONE);
    }

    #[test]
    fn out_of_focus_nothing_counts_and_what_is_held_as_focus_returns_counts_once_it_has_rested() {
        let t = Instant::now();
        let mut pads = pads(t);
        let held = [
            Reading::Stick(A, Stick::Left, 0, 1.0),
            Reading::Button(A, PadButton::South, true),
        ];
        poll(&mut pads, t, &held);
        assert_eq!(
            focus(&mut pads, false, t),
            [
                button(A, PadButton::South, false),
                stick(A, Stick::Left, Vec2::ZERO),
            ]
        );
        let away = [
            Reading::Button(A, PadButton::East, true),
            Reading::Button(A, PadButton::South, false),
            Reading::Button(A, PadButton::South, true),
            Reading::Stick(A, Stick::Left, 0, 0.5),
        ];
        assert_eq!(poll(&mut pads, t, &away), NONE);
        // Nothing counts just after focus returns either. A frame polls before gilrs rereads the
        // pads. Then West, pressed while away, is read.
        let back = t + Duration::from_secs(1);
        assert_eq!(focus(&mut pads, true, back), NONE);
        assert_eq!(poll(&mut pads, back, &[]), NONE);
        let late = [Reading::Button(A, PadButton::West, true)];
        assert_eq!(poll(&mut pads, back + SETTLE / 2, &late), NONE);
        // What's away from rest stays muted while held and moving.
        let moving = [
            Reading::Stick(A, Stick::Left, 0, 0.8),
            Reading::Button(A, PadButton::East, false),
        ];
        assert_eq!(poll(&mut pads, back + SETTLE, &moving), NONE);
        let again = [
            Reading::Stick(A, Stick::Left, 0, 0.0),
            Reading::Button(A, PadButton::South, false),
            Reading::Button(A, PadButton::South, true),
            Reading::Button(A, PadButton::West, false),
            Reading::Button(A, PadButton::West, true),
            Reading::Stick(A, Stick::Left, 0, -1.0),
        ];
        assert_eq!(
            poll(&mut pads, back + SETTLE, &again),
            [
                button(A, PadButton::South, true),
                button(A, PadButton::West, true),
                stick(A, Stick::Left, Vec2::NEG_X),
            ]
        );
    }

    #[test]
    fn restored_from_minimized_what_the_pads_did_meanwhile_counts_for_nothing() {
        let t = Instant::now();
        let mut pads = pads(t);
        poll(&mut pads, t, &[Reading::Button(A, PadButton::South, true)]);
        let mut let_go = Vec::new();
        pads.restored(t, &mut |event| let_go.push(event));
        assert_eq!(let_go, [button(A, PadButton::South, false)]);
        // What the unpolled frames would have read.
        let meanwhile = [
            Reading::Button(A, PadButton::South, false),
            Reading::Button(A, PadButton::North, true),
        ];
        assert_eq!(poll(&mut pads, t, &meanwhile), NONE);
        assert_eq!(poll(&mut pads, t + SETTLE, &[]), NONE);
        let again = [
            Reading::Button(A, PadButton::North, false),
            Reading::Button(A, PadButton::North, true),
        ];
        assert_eq!(
            poll(&mut pads, t + SETTLE, &again),
            [button(A, PadButton::North, true)]
        );
    }

    #[test]
    fn a_pad_that_disconnects_or_connects_again_lets_go_of_what_it_held_alone() {
        let t = Instant::now();
        let mut pads = pads(t);
        let connected = Event::PadConnected { pad: A };
        assert_eq!(poll(&mut pads, t, &[Reading::Connected(A)]), [connected]);
        let held = [
            Reading::Button(A, PadButton::DPadUp, true),
            Reading::Trigger(A, Trigger::Left, 1.0),
            Reading::Button(B, PadButton::South, true),
        ];
        poll(&mut pads, t, &held);
        let let_go = [
            button(A, PadButton::DPadUp, false),
            Event::PadTrigger {
                pad: A,
                trigger: Trigger::Left,
                value: 0.0,
            },
        ];
        let lost = poll(&mut pads, t, &[Reading::Disconnected(A)]);
        assert_eq!(lost[..2], let_go, "it lets go first");
        assert_eq!(lost[2..], [Event::PadDisconnected { pad: A }]);
        // Back and held again, then connected again over it, like gilrs restarts a known pad. The
        // layers hear of it once.
        assert_eq!(poll(&mut pads, t, &[Reading::Connected(A)]), [connected]);
        poll(&mut pads, t, &held[..2]);
        assert_eq!(poll(&mut pads, t, &[Reading::Connected(A)]), let_go);
        // B holds South still.
        let released = [Reading::Button(B, PadButton::South, false)];
        assert_eq!(
            poll(&mut pads, t, &released),
            [button(B, PadButton::South, false)]
        );
    }

    #[test]
    fn a_pad_connects_and_disconnects_out_of_focus_too() {
        let t = Instant::now();
        let mut pads = pads(t);
        focus(&mut pads, false, t);
        let both = [
            Reading::Connected(B),
            Reading::Button(B, PadButton::South, true),
            Reading::Disconnected(B),
            Reading::Disconnected(B),
        ];
        let events = [
            Event::PadConnected { pad: B },
            Event::PadDisconnected { pad: B },
        ];
        assert_eq!(poll(&mut pads, t, &both), events);
    }

    /// A pad that reconnects keeps its number, by what its source says or by its name. Another
    /// pad's gets a new one.
    #[test]
    fn a_pad_that_reconnects_keeps_its_number() {
        let mut numbers = Numbers::default();
        let [first, second] = [Source::Gilrs(0), Source::Gilrs(1)];
        let connect =
            |numbers: &mut Numbers, source, name| numbers.connect(source, name, PadKind::Other).0;
        assert_eq!(connect(&mut numbers, first, "Wired"), 0);
        assert_eq!(connect(&mut numbers, second, "Wired"), 1);
        assert_eq!(connect(&mut numbers, first, "Wired"), 0, "told of it again");
        // Both gone, each comes back as its source says.
        assert_eq!(numbers.disconnect(first), Some(Pad(0)));
        assert_eq!(numbers.disconnect(second), Some(Pad(1)));
        assert_eq!(numbers.disconnect(second), None, "once");
        assert!(!numbers.is_connected(Pad(1)));
        assert_eq!(numbers.of(first), None);
        assert_eq!(connect(&mut numbers, second, "Wired"), 1);
        // Its source numbers it anew, as gilrs does on macOS, so its name tells.
        assert_eq!(connect(&mut numbers, Source::Gilrs(2), "Wired"), 0);
        assert_eq!(numbers.source(Pad(0)), Some(Source::Gilrs(2)));
        // Another pad is a new number's, and so is one more of a name whose pads are all here.
        assert_eq!(connect(&mut numbers, Source::Gilrs(3), "Arcade"), 2);
        assert_eq!(connect(&mut numbers, Source::Gilrs(4), "Wired"), 3);
        assert_eq!(numbers.kinds.len(), 4);
    }

    /// A rumble is felt on a connected pad, in focus.
    #[test]
    fn a_pad_is_felt_while_connected_and_in_focus() {
        let mut gamepads = Gamepads::default();
        let pad = (gamepads.numbers).connect(Source::Gilrs(0), "Wired", PadKind::Other);
        assert!(!gamepads.feels(pad), "out of focus");
        gamepads.focus(true, |_| {});
        assert!(gamepads.feels(pad));
        assert!(!gamepads.feels(B), "no such pad");
        gamepads.numbers.disconnect(Source::Gilrs(0));
        assert!(!gamepads.feels(pad));
    }

    #[test]
    fn buttons_are_in_the_order_of_their_list() {
        for (i, button) in PadButton::ALL.into_iter().enumerate() {
            assert_eq!(button as usize, i, "{button:?}");
        }
    }
}
