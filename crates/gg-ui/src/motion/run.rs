//! Numbers on their way somewhere: eases and springs, each a function of the time since it began.
//!
//! Where a number is comes from that time alone, never from the step before. So it's in the same
//! place at any frame rate, and a frame of seconds lands it where short ones do.

use gg_core::math::libm::expf;

use crate::value::{Curve, Motion};

/// `N` numbers on their way together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Run<const N: usize> {
    from: [f32; N],
    pub(super) to: [f32; N],
    /// The speed each had already, in its units a second, as [`carried`] limits it.
    carried: [f32; N],
    motion: Motion,
    /// The seconds since it was at `from`.
    t: f32,
    /// Whether it hasn't moved yet.
    fresh: bool,
}

impl<const N: usize> Run<N> {
    /// From `from` to `to` by `motion`, from rest.
    pub(super) fn new(from: [f32; N], to: [f32; N], motion: Motion) -> Self {
        Self {
            from,
            to,
            carried: [0.0; N],
            motion,
            t: 0.0,
            fresh: true,
        }
    }

    /// From `from` to `to` by `motion`, with the speed this has now.
    ///
    /// `from` is where this is now, though the caller may measure from another place.
    pub(super) fn turned(&self, from: [f32; N], to: [f32; N], motion: Motion) -> Self {
        let (at, speed) = (self.at(), self.speed());
        let mut turned = Self::new(from, to, motion);
        turned.carried = std::array::from_fn(|lane| {
            let left = self.to[lane] - at[lane];
            // One that's still swinging on from a turn before had nowhere to go that way.
            let left = if left * speed[lane] > 0.0 {
                left.abs()
            } else {
                0.0
            };
            carried(motion, to[lane] - from[lane], speed[lane], left)
        });
        turned
    }

    /// Where they are.
    pub(super) fn at(&self) -> [f32; N] {
        std::array::from_fn(|lane| {
            let (from, to, carried) = (self.from[lane], self.to[lane], self.carried[lane]);
            place(self.motion, from, to, carried, self.t)
        })
    }

    /// How fast they go, in their units a second.
    pub(super) fn speed(&self) -> [f32; N] {
        std::array::from_fn(|lane| {
            let (from, to, carried) = (self.from[lane], self.to[lane], self.carried[lane]);
            speed(self.motion, from, to, carried, self.t)
        })
    }

    /// Moves them on by `by` seconds.
    pub(super) fn step(&mut self, by: Step) {
        self.t += self.takes(by);
    }

    /// The seconds of `by` that are this one's, once for each step.
    pub(super) fn takes(&mut self, by: Step) -> f32 {
        match std::mem::take(&mut self.fresh) {
            true => by.first,
            false => by.whole,
        }
    }

    /// Moves them on by `seconds`, as [`takes`](Self::takes) gave.
    pub(super) fn pass(&mut self, seconds: f32) {
        self.t += seconds;
    }

    /// Whether they're there.
    pub(super) fn over(&self) -> bool {
        match self.motion {
            Motion::None => true,
            Motion::Ease { seconds, .. } => self.t >= seconds,
            Motion::Spring { rate } => {
                let (at, speed) = (self.at(), self.speed());
                let there = (0..N).all(|lane| {
                    let near = ((self.to[lane] - self.from[lane]).abs() * 0.002).clamp(5e-4, 0.02);
                    (at[lane] - self.to[lane]).abs() <= near && speed[lane].abs() <= near * rate
                });
                there || self.t * rate > 40.0
            }
        }
    }
}

/// The time a step covers.
#[derive(Clone, Copy, Debug)]
pub(super) struct Step {
    pub(super) whole: f32,
    /// What a motion that begins in the step takes of it, at most [`FIRST`].
    pub(super) first: f32,
}

/// The most seconds a motion takes of the step it begins in.
///
/// It answers input in the same frame. But a frame that took a second to load a screen mustn't eat
/// the screen's `enter`.
const FIRST: f32 = 1.0 / 30.0;

/// The longest step. Past it every ease and spring is over anyway.
const LONGEST: f32 = 120.0;

impl Step {
    /// A step of `dt` seconds. One that isn't a time is none.
    pub(super) fn new(dt: f32) -> Self {
        let whole = if dt > 0.0 { dt.min(LONGEST) } else { 0.0 };
        Self {
            whole,
            first: whole.min(FIRST),
        }
    }
}

/// Sends what's at `at` to `to` by `motion`, with the speed it has if it's on its way already.
pub(super) fn aim<const N: usize>(
    run: &mut Option<Run<N>>,
    at: [f32; N],
    to: [f32; N],
    motion: Motion,
) {
    *run = match run {
        _ if motion == Motion::None => None,
        Some(run) if run.to == to => return,
        Some(run) => Some(run.turned(run.at(), to, motion)),
        None if at == to => None,
        None => Some(Run::new(at, to, motion)),
    };
}

/// Moves `run` on and gives where it is: `to` once it's there, and gone.
pub(super) fn go<const N: usize>(run: &mut Option<Run<N>>, to: [f32; N], by: Step) -> [f32; N] {
    let Some(running) = run else {
        return to;
    };
    running.step(by);
    if running.over() {
        *run = None;
        return to;
    }
    running.at()
}

/// How far along a motion from 0 to 1 is after `t` seconds, and whether it's over.
pub(super) fn along(motion: Motion, t: f32) -> (f32, bool) {
    let mut run = Run::new([0.0], [1.0], motion);
    run.t = t;
    let over = run.over();
    (if over { 1.0 } else { run.at()[0] }, over)
}

/// `t` from 0 to 1, starting and ending gently.
pub(super) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `t` from 0 to 1, starting at once and settling slowly, as what arrives does.
fn arrive(t: f32) -> f32 {
    let left = 1.0 - t.clamp(0.0, 1.0);
    1.0 - left * left * left * left
}

/// Where a number is, `t` seconds after it left `from`.
///
/// An ease adds a bump to its curve: it starts with the speed `carried` and is flat at the end. A
/// spring is critically damped.
fn place(motion: Motion, from: f32, to: f32, carried: f32, t: f32) -> f32 {
    match motion {
        Motion::None => to,
        Motion::Ease { seconds, .. } if t >= seconds => to,
        Motion::Ease { seconds, curve } => {
            let s = t / seconds;
            let left = 1.0 - s;
            let (eased, bump) = match curve {
                Curve::Smooth => (smooth(s), s * left * left),
                Curve::Arrive => (arrive(s), s * left * left * left * left),
                Curve::Linear => (s, s * left * left),
            };
            from + (to - from) * eased + carried * seconds * bump
        }
        Motion::Spring { rate } => {
            let off = from - to;
            to + (off + (carried + rate * off) * t) * expf(-rate * t)
        }
    }
}

/// How fast a number goes, `t` seconds after it left `from`: [`place`]'s slope.
fn speed(motion: Motion, from: f32, to: f32, carried: f32, t: f32) -> f32 {
    match motion {
        Motion::None => 0.0,
        Motion::Ease { seconds, .. } if t >= seconds => 0.0,
        Motion::Ease { seconds, curve } => {
            let s = t / seconds;
            let left = 1.0 - s;
            let (eased, bump) = match curve {
                Curve::Smooth => (6.0 * s * left, left * (1.0 - 3.0 * s)),
                Curve::Arrive => {
                    let cubed = left * left * left;
                    (4.0 * cubed, cubed * (1.0 - 5.0 * s))
                }
                Curve::Linear => (1.0, left * (1.0 - 3.0 * s)),
            };
            (to - from) * eased / seconds + carried * bump
        }
        Motion::Spring { rate } => {
            let off = from - to;
            let pull = carried + rate * off;
            (pull - rate * (off + pull * t)) * expf(-rate * t)
        }
    }
}

/// What of `speed` a motion takes over from the one before, with `way` still to go.
///
/// `left` is how far the one before had to go the way it went.
///
/// - Toward its end, no more than keeps it from going past.
/// - Away from it, as in a turn back, no more than keeps it short of where it was going before.
fn carried(motion: Motion, way: f32, speed: f32, left: f32) -> f32 {
    let toward = speed * way >= 0.0;
    let most = match motion {
        Motion::None => return 0.0,
        Motion::Ease { seconds, .. } if seconds <= 0.0 => return 0.0,
        Motion::Ease { seconds, .. } if !toward => 6.0 * left / seconds,
        Motion::Ease { seconds, curve } => {
            // `own` is the curve's own speed at its start, in ways a second.
            let (own, more) = match curve {
                Curve::Smooth => (0.0, 3.0),
                Curve::Arrive => (4.0, 1.0),
                Curve::Linear => (1.0, 3.0),
            };
            let pace = way.abs() / seconds;
            let over = (speed.abs() - own * pace).clamp(0.0, more * pace);
            return over.copysign(speed);
        }
        Motion::Spring { rate } => rate * if toward { way.abs() } else { left },
    };
    speed.min(most).max(-most)
}
