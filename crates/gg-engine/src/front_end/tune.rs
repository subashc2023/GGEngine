//! Picks a first run's graphics: the best preset that this machine runs the scene behind the title
//! by, and past the lowest, a render scale it runs it at.
//!
//! It times the GPU from the top preset down, where nobody sees the picture change: behind the
//! mark, and then behind the first run's page, which is black. The player sees what it picked on
//! that page, and nothing is kept until they continue.

use crate::Graphics;

/// The longest the scene behind the title may take the GPU, in milliseconds: most of a frame at 60
/// a second, with some left for levels that show more.
///
/// A GPU with less to do slows its clock, so a short time says little. One as long as this is a GPU
/// that's busy, at its full speed.
pub(super) const MOST: f32 = 13.0;

/// The frames that a preset's images take to be made and to come back timed.
const SETTLES: usize = 16;

/// The frames a preset is timed over. The middle one counts, so a hitch doesn't.
const TIMED: usize = 31;

/// The timing of one preset.
#[derive(Debug, Default)]
pub(super) struct Tune {
    /// The graphics and the player's render scale that are timed. Others in the settings are the
    /// player's choice.
    pub(super) timing: Option<(Graphics, Option<f32>)>,
    /// The view's size in pixels, as it's timed.
    pub(super) size: [u32; 2],
    /// Frames since the preset was set.
    frames: usize,
    times: Vec<f32>,
}

/// What a preset's timing came to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Timed {
    /// Not enough frames yet.
    Goes,
    /// The machine runs it, in this many milliseconds.
    Runs(f32),
    /// It's too much, at this many.
    TooMuch(f32),
}

impl Tune {
    /// Starts over, because the scene or the preset changed.
    pub(super) fn again(&mut self) {
        self.frames = 0;
        self.times.clear();
    }

    /// Counts a frame that took the GPU `gpu` milliseconds. Once it answers, it has started over.
    pub(super) fn frame(&mut self, gpu: f32) -> Timed {
        self.frames += 1;
        if self.frames > SETTLES {
            self.times.push(gpu);
        }
        if self.times.len() < TIMED {
            return Timed::Goes;
        }
        self.times.sort_unstable_by(f32::total_cmp);
        let middle = self.times[TIMED / 2];
        self.again();
        match middle > MOST {
            true => Timed::TooMuch(middle),
            false => Timed::Runs(middle),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed(tune: &mut Tune, gpu: impl Fn(usize) -> f32) -> Timed {
        let answers = (0..SETTLES + TIMED).map(|frame| tune.frame(gpu(frame)));
        let answers: Vec<Timed> = answers.collect();
        let (last, before) = answers.split_last().expect("frames");
        assert!(before.iter().all(|answer| *answer == Timed::Goes));
        *last
    }

    /// A preset's middle frame decides, so neither what it takes to settle nor a hitch does.
    #[test]
    fn a_preset_is_judged_by_its_middle_frame() {
        let mut tune = Tune::default();
        assert_eq!(timed(&mut tune, |_| 8.0), Timed::Runs(8.0));
        assert_eq!(timed(&mut tune, |_| 20.0), Timed::TooMuch(20.0));
        let hitches = |frame| {
            if frame < SETTLES || frame % 5 == 0 {
                90.0
            } else {
                8.0
            }
        };
        assert_eq!(timed(&mut tune, hitches), Timed::Runs(8.0));
        tune.frame(1.0);
        tune.again();
        assert_eq!(timed(&mut tune, |_| MOST), Timed::Runs(MOST));
    }
}
