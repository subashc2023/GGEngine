//! gilrs's gamepads: every pad on Windows and Linux, and on macOS those GameController doesn't take
//! ([`Claims`]). This is the only code that names gilrs.
//!
//! Its force feedback shakes pads on Windows and Linux. It has none on macOS.

use std::panic::{self, AssertUnwindSafe};
use std::thread;
use std::time::{Duration, Instant};

use gilrs::ev::filter::axis_dpad_to_button;
use gilrs::ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Repeat, Ticks};
use gilrs::{Axis, Button, EventType, Filter, GamepadId, Gilrs, GilrsBuilder};
use tracing::{debug, warn};

use super::claims::Claims;
use super::{Numbers, Reading, Source};
use crate::codes;
use crate::rumble::Motor;
use crate::{PadButton, PadKind, Stick, Trigger};

/// How often gilrs may panic as it reads events, before the run goes on without it.
///
/// A pad whose input outruns its connection costs some, and then reads on. One that gilrs never
/// lists would panic at each of its events for good.
const MOST_PANICS: u32 = 256;

/// How long gilrs's thread may take to tell the motors what it was told: two of its turns of 50 ms,
/// and some.
const TURNS: Duration = Duration::from_millis(120);

pub(super) struct Gil {
    gilrs: Gilrs,
    /// The pads there as the run started, until the first poll reads them.
    found: Vec<GamepadId>,
    panics: u32,
    shaking: Option<Shaking>,
}

/// The pad gilrs shakes, or last shook.
struct Shaking {
    pad: GamepadId,
    /// Each motor at its strongest, in [`Motor::ALL`]'s order. Its gain is its strength.
    motors: [Effect; 2],
    running: [bool; 2],
    /// When a motor was last told anything.
    told: Instant,
}

impl Gil {
    /// Starts gilrs, or warns `engine.gamepads` and gives `None`.
    pub(super) fn open() -> Option<Self> {
        // No gilrs filters: their dead zone differs by backend, and the engine applies its own.
        // No state kept as events come: the D-pad filter that `poll` runs reads the state, so
        // `update` must write it after.
        //
        // Force feedback starts a thread here rather than at the first rumble. gilrs can't turn it
        // on later, and a second `Gilrs` made then couldn't tell two pads of one model apart.
        let build = || {
            GilrsBuilder::new()
                .with_default_filters(false)
                .set_update_state(false)
                .with_force_feedback(cfg!(not(target_os = "macos")))
                .build()
                .map_err(|error| error.to_string())
        };
        let problem = match panic::catch_unwind(build) {
            Ok(Ok(gilrs)) => {
                // Some backends also report these as connected.
                let found = gilrs.gamepads().map(|(id, _)| id).collect();
                return Some(Self {
                    gilrs,
                    found,
                    panics: 0,
                    shaking: None,
                });
            }
            Ok(Err(problem)) => problem,
            Err(_) => "it panicked".to_owned(),
        };
        warn!(
            code = codes::ENGINE_GAMEPADS.as_str(),
            "gilrs couldn't start, so the gamepads it would read are off: {problem}"
        );
        None
    }

    /// Reads what its pads did into `read`, and numbers those that `claims` leaves it.
    ///
    /// Returns whether it may go on. Once it has panicked [`MOST_PANICS`] times, it warns
    /// `engine.gamepads`, its pads disconnect, and it's to be dropped.
    pub(super) fn poll(
        &mut self,
        claims: &mut Claims,
        numbers: &mut Numbers,
        now: Instant,
        read: &mut impl FnMut(Reading),
    ) -> bool {
        for id in std::mem::take(&mut self.found) {
            self.connected(id, claims, numbers, now, read);
        }
        loop {
            let gilrs = &mut self.gilrs;
            // A D-pad that reports as a hat, like on Linux and macOS, becomes its four buttons.
            let next = || {
                let event = gilrs.next_event().filter_ev(&axis_dpad_to_button, gilrs)?;
                if !event.is_dropped() {
                    gilrs.update(&event);
                }
                Some(event)
            };
            let event = match caught(&mut self.panics, next) {
                Caught::Ran(Some(event)) => event,
                Caught::Ran(None) => break,
                Caught::Panicked => continue,
                Caught::TooOften => {
                    self.lost(numbers, read);
                    return false;
                }
            };
            let source = Source::Gilrs(event.id.into());
            match event.event {
                EventType::Connected => self.connected(event.id, claims, numbers, now, read),
                EventType::Disconnected => {
                    claims.gone(event.id.into());
                    if let Some(pad) = numbers.disconnect(source) {
                        read(Reading::Disconnected(pad));
                    }
                }
                // A pad that waits, or that GameController reads, has no number here.
                other => {
                    if let Some(pad) = numbers.of(source)
                        && let Some(reading) = reading(pad, other)
                    {
                        read(reading);
                    }
                }
            }
        }
        self.show_due(claims, numbers, now, read);
        self.gilrs.inc();
        true
    }

    /// Takes up pad `id`, which connected or was there at the start.
    fn connected(
        &mut self,
        id: GamepadId,
        claims: &mut Claims,
        numbers: &mut Numbers,
        now: Instant,
        read: &mut impl FnMut(Reading),
    ) {
        // `connected_gamepad` rather than `gamepad`, which can panic (gilrs #206). It's `None` for
        // a pad gone again, whose disconnection follows.
        let Some(gamepad) = self.gilrs.connected_gamepad(id) else {
            return;
        };
        let kind = PadKind::of(gamepad.vendor_id(), [gamepad.name(), gamepad.os_name()]);
        let gave_way = claims.connected(id.into(), gamepad.os_name(), kind, now);
        for id in gave_way {
            if let Some(pad) = numbers.disconnect(Source::Gilrs(id)) {
                read(Reading::Disconnected(pad));
            }
        }
        // Where nothing else reads pads, it needn't wait.
        self.show_due(claims, numbers, now, read);
    }

    /// Numbers the pads that are gilrs's to report from now on.
    fn show_due(
        &self,
        claims: &mut Claims,
        numbers: &mut Numbers,
        now: Instant,
        read: &mut impl FnMut(Reading),
    ) {
        while let Some((id, name, kind)) = claims.due(now) {
            let pad = numbers.connect(Source::Gilrs(id), name, kind);
            read(Reading::Connected(pad));
        }
    }

    /// Disconnects its pads, as it's given up.
    fn lost(&self, numbers: &mut Numbers, read: &mut impl FnMut(Reading)) {
        warn!(
            code = codes::ENGINE_GAMEPADS.as_str(),
            panics = MOST_PANICS,
            "gilrs panicked {MOST_PANICS} times reading gamepads, so those it reads are off"
        );
        for pad in 0..numbers.known.len() {
            let source = numbers.known[pad].source;
            if matches!(source, Source::Gilrs(_))
                && let Some(pad) = numbers.disconnect(source)
            {
                read(Reading::Disconnected(pad));
            }
        }
    }

    /// Runs pad `pad`'s motor at `strength` for `lasts` at most, in steps of 50 ms, or stops it at
    /// 0. A pad without motors does nothing.
    pub(super) fn run(&mut self, pad: usize, motor: Motor, strength: f32, lasts: Duration) {
        let is_pad = |shaking: &Shaking| usize::from(shaking.pad) == pad;
        if !self.shaking.as_ref().is_some_and(is_pad) {
            if strength == 0.0 {
                return;
            }
            // The other pad's effects stop as they drop.
            self.shaking = self.motors_of(pad);
        }
        let Some(shaking) = &mut self.shaking else {
            return;
        };
        let effect = &shaking.motors[motor as usize];
        let told = if strength > 0.0 {
            (effect.set_gain(strength))
                .and_then(|()| effect.set_repeat(Repeat::For(Ticks::from(lasts))))
                .and_then(|()| effect.play())
        } else {
            effect.stop()
        };
        if let Err(error) = told {
            debug!(pad, %error, "gilrs didn't take a rumble");
        }
        shaking.running[motor as usize] = strength > 0.0;
        shaking.told = Instant::now();
    }

    /// Pad `pad`'s motors, at rest. `None` if it's gone or has none.
    fn motors_of(&mut self, pad: usize) -> Option<Shaking> {
        let (id, _) = (self.gilrs.gamepads())
            .find(|(id, gamepad)| usize::from(*id) == pad && gamepad.is_ff_supported())?;
        let mut effect = |kind| {
            let effect = BaseEffect {
                kind,
                ..BaseEffect::default()
            };
            let mut builder = EffectBuilder::new();
            builder.add_effect(effect).gamepads(&[id]);
            builder.finish(&mut self.gilrs).ok()
        };
        let magnitude = u16::MAX;
        // gilrs's strong motor is the low one.
        let low = effect(BaseEffectType::Strong { magnitude })?;
        let high = effect(BaseEffectType::Weak { magnitude })?;
        Some(Shaking {
            pad: id,
            motors: [low, high],
            running: [false; 2],
            told: Instant::now(),
        })
    }
}

impl Drop for Gil {
    /// Stops the motors, and waits for gilrs's thread to have told them if they just ran. The
    /// process may end next, and Windows may leave a motor as it was last told.
    fn drop(&mut self) {
        let Some(shaking) = self.shaking.take() else {
            return;
        };
        let runs = shaking.running.contains(&true);
        let told = if runs { Instant::now() } else { shaking.told };
        // Its effects' drop stops them.
        drop(shaking);
        thread::sleep(TURNS.saturating_sub(told.elapsed()));
    }
}

/// What came of a call into gilrs.
#[derive(Debug, PartialEq)]
enum Caught<T> {
    Ran(T),
    /// It panicked, and reads on from the next event.
    Panicked,
    /// It panicked for the [`MOST_PANICS`]th time.
    TooOften,
}

/// Runs `call`, which reads gilrs's next event, and counts its panic in `panics`.
///
/// gilrs 0.11.2 looks an event's pad up in a list by index, and panics if the pad isn't in it yet
/// (gilrs #206). On Windows, a pad's input can come before its connection does. The event is taken
/// off gilrs's queue first, and the lookup changes nothing, so the next call reads on. The panic
/// logs as any other does.
fn caught<T>(panics: &mut u32, call: impl FnOnce() -> T) -> Caught<T> {
    match panic::catch_unwind(AssertUnwindSafe(call)) {
        Ok(value) => Caught::Ran(value),
        Err(_) => {
            *panics += 1;
            if *panics < MOST_PANICS {
                Caught::Panicked
            } else {
                Caught::TooOften
            }
        }
    }
}

/// A gilrs event of `pad` in the engine's names. `None` for an event the engine doesn't name.
fn reading(pad: crate::Pad, event: EventType) -> Option<Reading> {
    Some(match event {
        EventType::ButtonPressed(button, _) => Reading::Button(pad, pad_button(button)?, true),
        EventType::ButtonReleased(button, _) => Reading::Button(pad, pad_button(button)?, false),
        // A digital button's changes repeat its presses and releases.
        EventType::ButtonChanged(button, value, _) => match pad_button(button)? {
            PadButton::LeftTrigger => Reading::Trigger(pad, Trigger::Left, value),
            PadButton::RightTrigger => Reading::Trigger(pad, Trigger::Right, value),
            _ => return None,
        },
        EventType::AxisChanged(axis, value, _) => {
            let (stick, axis) = stick_axis(axis)?;
            Reading::Stick(pad, stick, axis, value)
        }
        _ => return None,
    })
}

/// Maps gilrs's button names to the engine's.
///
/// gilrs's `LeftTrigger` is the bumper, and `LeftTrigger2` the trigger. C and Z have no engine
/// name, because few pads have them.
fn pad_button(button: Button) -> Option<PadButton> {
    Some(match button {
        Button::South => PadButton::South,
        Button::East => PadButton::East,
        Button::North => PadButton::North,
        Button::West => PadButton::West,
        Button::LeftTrigger => PadButton::LeftShoulder,
        Button::RightTrigger => PadButton::RightShoulder,
        Button::LeftTrigger2 => PadButton::LeftTrigger,
        Button::RightTrigger2 => PadButton::RightTrigger,
        Button::Select => PadButton::Select,
        Button::Start => PadButton::Start,
        Button::Mode => PadButton::Mode,
        Button::LeftThumb => PadButton::LeftThumb,
        Button::RightThumb => PadButton::RightThumb,
        Button::DPadUp => PadButton::DPadUp,
        Button::DPadDown => PadButton::DPadDown,
        Button::DPadLeft => PadButton::DPadLeft,
        Button::DPadRight => PadButton::DPadRight,
        Button::C | Button::Z | Button::Unknown => return None,
    })
}

/// A stick's axis: 0 across, 1 up.
///
/// Two kinds of axis have none: a D-pad left as a hat, and the Z axes some Linux drivers report
/// triggers as (gilrs #200).
fn stick_axis(axis: Axis) -> Option<(Stick, usize)> {
    Some(match axis {
        Axis::LeftStickX => (Stick::Left, 0),
        Axis::LeftStickY => (Stick::Left, 1),
        Axis::RightStickX => (Stick::Right, 0),
        Axis::RightStickY => (Stick::Right, 1),
        Axis::LeftZ | Axis::RightZ | Axis::DPadX | Axis::DPadY | Axis::Unknown => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gilrs_names_map_to_the_engines_by_position() {
        let names = [
            (Button::LeftTrigger, Some(PadButton::LeftShoulder)),
            (Button::RightTrigger, Some(PadButton::RightShoulder)),
            (Button::LeftTrigger2, Some(PadButton::LeftTrigger)),
            (Button::RightTrigger2, Some(PadButton::RightTrigger)),
            (Button::South, Some(PadButton::South)),
            (Button::DPadLeft, Some(PadButton::DPadLeft)),
            (Button::C, None),
            (Button::Unknown, None),
        ];
        for (button, name) in names {
            assert_eq!(pad_button(button), name, "{button:?}");
        }
        assert_eq!(stick_axis(Axis::RightStickY), Some((Stick::Right, 1)));
        assert_eq!(stick_axis(Axis::LeftZ), None);
    }

    /// A panic in gilrs costs its event. Only one that goes on panicking is given up.
    #[test]
    fn a_panic_in_gilrs_costs_an_event_until_it_panics_too_often() {
        let mut panics = 0;
        let empty: [u8; 0] = [];
        let lookup = |at: usize| empty[at];
        assert_eq!(caught(&mut panics, || 7), Caught::Ran(7));
        assert_eq!(caught(&mut panics, || lookup(2)), Caught::Panicked);
        assert_eq!(caught(&mut panics, || 8), Caught::Ran(8), "it reads on");
        panics = MOST_PANICS - 1;
        assert_eq!(caught(&mut panics, || lookup(2)), Caught::TooOften);
    }
}
