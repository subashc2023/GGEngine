//! Holds the mix under full scale, so that many sounds at once, or a loud one, don't clip.
//!
//! It's last on the main bus. It hears each frame [`AHEAD`] before it plays it, so it turns the mix
//! down before a peak comes instead of cutting the peak off. What stays under the [`CEILING`] plays
//! as it is.

use std::collections::VecDeque;

use gg_core::math::libm::expf;
use kira::Frame;
use kira::effect::Effect;
use kira::info::Info;

/// The highest amplitude it lets through: -1 dB. The curve that a converter draws through the
/// samples rises a little above them.
pub(super) const CEILING: f32 = 0.891_250_9;

/// How far ahead it hears, in seconds, which is how much later the mix plays. It turns down over as
/// long, slowly enough not to click.
const AHEAD: f64 = 0.002;

/// How long it takes to turn most of the way back up, in seconds. A quicker return follows a low
/// note's own waves, which distorts it, and a slower one leaves a hole behind each bang.
const RETURNS: f32 = 0.15;

/// The gain nearest 1 that isn't taken as 1.
const NEARLY: f64 = 0.999_99;

pub(super) struct Limiter {
    /// The frames heard and not played yet, as a ring that starts at `at`.
    ahead: Box<[Frame]>,
    /// The gains of the last frames heard, as many and at the same places. Their mean is what plays,
    /// so the gain moves in a line and not in steps.
    gains: Box<[f32]>,
    /// The sum of `gains`.
    sum: f64,
    at: usize,
    /// How many frames it has heard.
    heard: u64,
    /// The gains that the frames of `ahead` need to stay under the ceiling, and the frame each is
    /// for. Only those that no later frame needs lower, so they rise and the first is the lowest.
    needed: VecDeque<(u64, f32)>,
    /// In `f64`, because the last steps back to 1 would round to nothing in `f32`, and it would stay
    /// a little short of it for good.
    gain: f64,
}

impl Limiter {
    /// One for kira to [`init`](Effect::init).
    pub(super) fn new() -> Self {
        Self::at_rate(1)
    }

    fn at_rate(sample_rate: u32) -> Self {
        let frames = (f64::from(sample_rate) * AHEAD).ceil() as usize;
        Self {
            ahead: vec![Frame::ZERO; frames].into(),
            gains: vec![1.0; frames].into(),
            sum: frames as f64,
            at: 0,
            heard: 0,
            needed: VecDeque::with_capacity(frames + 2),
            gain: 1.0,
        }
    }

    /// Hears `frame`, and gives the one that plays now. `back` is how far the gain returns in a
    /// frame, as a share of what's left.
    fn next(&mut self, frame: Frame, back: f64) -> Frame {
        // A frame that isn't a number, as a WAV can hold, would stay in the sum.
        let finite = frame.left.is_finite() && frame.right.is_finite();
        let frame = if finite { frame } else { Frame::ZERO };
        let needs = (CEILING / frame.left.abs().max(frame.right.abs())).min(1.0);
        while self.needed.back().is_some_and(|&(_, other)| other >= needs) {
            self.needed.pop_back();
        }
        self.needed.push_back((self.heard, needs));
        // The frame that plays now is the oldest whose need counts.
        let plays = self.heard.saturating_sub(self.ahead.len() as u64);
        while self.needed.front().is_some_and(|&(at, _)| at < plays) {
            self.needed.pop_front();
        }
        let lowest = (self.needed.front()).map_or(1.0, |&(_, needs)| f64::from(needs));
        self.gain = if lowest <= self.gain {
            lowest
        } else {
            let gain = self.gain + (lowest - self.gain) * back;
            if gain > NEARLY { lowest } else { gain }
        };
        self.heard += 1;
        let played = std::mem::replace(&mut self.ahead[self.at], frame);
        let gain = self.gain as f32;
        let before = std::mem::replace(&mut self.gains[self.at], gain);
        self.sum += f64::from(gain) - f64::from(before);
        self.at = (self.at + 1) % self.ahead.len();
        played * (self.sum / self.ahead.len() as f64) as f32
    }
}

impl Effect for Limiter {
    fn init(&mut self, sample_rate: u32, _: usize) {
        *self = Self::at_rate(sample_rate);
    }

    /// As another device takes over. What it holds is 2 ms of the old one's.
    fn on_change_sample_rate(&mut self, sample_rate: u32) {
        *self = Self::at_rate(sample_rate);
    }

    fn process(&mut self, frames: &mut [Frame], dt: f64, _: &Info) {
        let back = f64::from(1.0 - expf(-dt as f32 / RETURNS));
        for frame in frames {
            *frame = self.next(*frame, back);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use gg_core::math::libm::sinf;

    use super::*;

    const RATE: u32 = 48_000;

    /// What plays of `heard`, a side's samples, and the gain it was played at.
    fn limited(heard: impl Iterator<Item = f32>) -> Vec<(f32, f32)> {
        let mut limiter = Limiter::at_rate(RATE);
        let back = f64::from(1.0 - expf(-1.0 / RATE as f32 / RETURNS));
        let mut play = |sample| {
            // The other side a quarter as loud, and it's turned down alike.
            let played = limiter.next(Frame::new(sample, sample / 4.0), back);
            assert!((played.left - played.right * 4.0).abs() < 1e-5);
            (
                played.left,
                (limiter.sum / limiter.gains.len() as f64) as f32,
            )
        };
        heard.map(&mut play).collect()
    }

    fn sine(hz: f32, amplitude: f32, seconds: f32) -> impl Iterator<Item = f32> + Clone {
        let frames = (seconds * RATE as f32) as u32;
        (0..frames).map(move |at| amplitude * sinf(TAU * hz * at as f32 / RATE as f32))
    }

    /// Nothing passes the ceiling, whatever comes: a sine at four times full scale, a click alone
    /// and noise. A frame that isn't a number plays as silence, and what's after it plays.
    #[test]
    fn nothing_passes_the_ceiling() {
        let mut state = 1_u32;
        let noise = std::iter::repeat_with(move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1 << 23) as f32 * 6.0 - 3.0
        });
        let click = [0.0; 500].into_iter().chain([9.0]).chain([0.0; 500]);
        let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
        let heard = (sine(100.0, 4.0, 0.5).chain(click).chain(bad)).chain(noise.take(20_000));
        let played = limited(heard.chain(sine(440.0, 0.5, 2.0)));
        for &(sample, _) in &played {
            assert!(sample.abs() <= CEILING + 1e-5, "{sample}");
        }
        let end = played[played.len() - 1_000..].iter();
        let loudest = end.map(|(sample, _)| sample.abs()).fold(0.0, f32::max);
        assert!((loudest - 0.5).abs() < 1e-3, "{loudest}");
    }

    /// What's under the ceiling plays bit for bit, 2 ms later.
    #[test]
    fn what_is_under_the_ceiling_plays_as_it_is() {
        let heard: Vec<f32> = sine(440.0, 0.89, 0.2).collect();
        let played = limited(heard.iter().copied());
        let later = (f64::from(RATE) * AHEAD).ceil() as usize;
        for (at, &sample) in heard[..heard.len() - later].iter().enumerate() {
            assert_eq!(played[at + later].0, sample, "{at}");
        }
    }

    /// The gain moves evenly: it never jumps, barely moves with a steady low note's own waves, and
    /// is back soon after a bang.
    #[test]
    fn the_gain_moves_evenly() {
        let loud = sine(80.0, 2.0, 1.0);
        let quiet = sine(80.0, 0.1, 1.0);
        let played = limited(quiet.clone().chain(loud).chain(quiet));
        let gains: Vec<f32> = played.iter().map(|&(_, gain)| gain).collect();
        let jumps = gains.windows(2).map(|pair| (pair[1] - pair[0]).abs());
        assert!(jumps.fold(0.0, f32::max) < 0.02, "it clicks");
        let second = RATE as usize;
        let steady = &gains[second * 3 / 2..second * 2];
        let (low, high) = (steady.iter()).fold((1.0_f32, 0.0_f32), |(low, high), &gain| {
            (low.min(gain), high.max(gain))
        });
        assert!((low - CEILING / 2.0).abs() < 1e-3, "{low}");
        assert!(high / low < 1.06, "{low} to {high}");
        assert_eq!(gains[second - 1], 1.0, "before it");
        assert!(gains[second * 5 / 2] > 0.97, "half a second after it");
    }

    /// After a bang, the gain is back at 1, not a little short of it, at any rate a device has.
    #[test]
    fn the_gain_returns_whole() {
        for rate in [44_100_u32, 192_000, 384_000] {
            let mut limiter = Limiter::at_rate(rate);
            let back = f64::from(1.0 - expf(-1.0 / rate as f32 / RETURNS));
            limiter.next(Frame::from_mono(4.0), back);
            for _ in 0..rate * 2 {
                limiter.next(Frame::ZERO, back);
            }
            assert_eq!(limiter.sum, limiter.gains.len() as f64, "at {rate} Hz");
        }
    }
}
