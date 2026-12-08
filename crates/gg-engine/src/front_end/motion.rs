//! What moves the front end: springs, fades and eases, each stepped by a frame's time, so they go
//! the same at any frame rate.

/// A value that moves to where it's sent and settles without overshooting, from any speed.
///
/// It's a critically damped spring, stepped exactly, so a long frame lands where short ones do.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Spring {
    pub(super) at: f32,
    speed: f32,
}

impl Spring {
    pub(super) fn new(at: f32) -> Self {
        Self { at, speed: 0.0 }
    }

    /// Puts it at `at`, still.
    pub(super) fn put(&mut self, at: f32) {
        *self = Self::new(at);
    }

    /// Moves it toward `to` for `dt` seconds. `rate` is how quick it is: it covers most of the way
    /// in about 3 / `rate` seconds.
    pub(super) fn step(&mut self, to: f32, rate: f32, dt: f32) {
        let off = self.at - to;
        let pull = (self.speed + rate * off) * dt;
        let decay = (-rate * dt).exp();
        self.at = to + (off + pull) * decay;
        self.speed = (self.speed - rate * pull) * decay;
    }
}

/// A value from 0 to 1 that goes to one or the other in a set time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Fade(f32);

impl Fade {
    pub(super) fn new(at: f32) -> Self {
        Self(at)
    }

    /// Moves it toward `to` by `dt` seconds of the `seconds` the whole way takes.
    pub(super) fn step(&mut self, to: f32, seconds: f32, dt: f32) {
        let by = dt / seconds.max(1e-3);
        self.0 = if to > self.0 {
            (self.0 + by).min(to)
        } else {
            (self.0 - by).max(to)
        };
    }

    /// Where it is, from 0 to 1.
    pub(super) fn at(self) -> f32 {
        self.0
    }

    /// Where it is, eased at both ends.
    pub(super) fn eased(self) -> f32 {
        smooth(self.0)
    }
}

/// `t` from 0 to 1, starting and ending gently.
pub(super) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `t` from 0 to 1, starting at once and settling slowly, as what arrives does.
pub(super) fn arrive(t: f32) -> f32 {
    let left = 1.0 - t.clamp(0.0, 1.0);
    1.0 - left * left * left * left
}

/// How far `at` is from `from` to `to`, from 0 to 1.
pub(super) fn along(at: f32, from: f32, to: f32) -> f32 {
    ((at - from) / (to - from).max(1e-6)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A spring lands in the same place at 30 and 240 frames a second, and never goes past.
    #[test]
    fn a_spring_settles_alike_at_any_frame_rate_without_overshooting() {
        let run = |rate: u32| {
            let mut spring = Spring::new(0.0);
            for _ in 0..rate / 5 {
                spring.step(1.0, 20.0, 1.0 / rate as f32);
                assert!(spring.at <= 1.0 + 1e-5, "{}", spring.at);
            }
            spring.at
        };
        let (slow, fast) = (run(30), run(240));
        assert!((slow - fast).abs() < 1e-3, "{slow} {fast}");
        assert!(slow > 0.85);
    }

    #[test]
    fn a_fade_takes_its_time_and_stops_at_its_ends() {
        let mut fade = Fade::default();
        for _ in 0..30 {
            fade.step(1.0, 1.0, 1.0 / 60.0);
        }
        assert!((fade.at() - 0.5).abs() < 1e-3, "{}", fade.at());
        for _ in 0..60 {
            fade.step(1.0, 1.0, 1.0 / 60.0);
        }
        assert_eq!(fade.at(), 1.0);
        fade.step(0.0, 0.5, 1.0);
        assert_eq!(fade.at(), 0.0);
    }
}
