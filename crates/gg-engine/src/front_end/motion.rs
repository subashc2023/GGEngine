//! The front end's fades, stepped by a frame's time, so they go the same at any frame rate. Its
//! screens move by gg-ui's motion.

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

#[cfg(test)]
mod tests {
    use super::*;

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
