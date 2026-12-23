//! Juice for platformer motors: squash and stretch, and a dash's afterimages, drawn only.
//!
//! Each frame draws them from the motor's state and the frame's place between ticks. So no hash,
//! snapshot, scene or recording holds them, only the components they're drawn from, and a rewind
//! or replay draws them alike.

use gg_core::math::{Vec2, Vec4};

use crate::{Component, PlatformerMotor, Tick};

#[cfg(test)]
mod tests;

/// Draws its entity's [`PlatformerMotor`] with juice: its sprite squashes as it lands and
/// stretches as it jumps, and afterimages trail its dashes.
///
/// An entity without a sprite has its children's drawn so, as a character of a baked sheet is.
///
/// Only drawing changes. The entity's transform stays as physics left it, and the world holds
/// nothing of the effects but this component. The motor's events (`Landed` and the rest) are for
/// what the world does hold, such as a particle burst of dust or a camera's shake.
///
/// - A squash or stretch eases back over `recover`. The later of a landing and a jump shows.
/// - It squashes about `pivot`, which stays put, such as the feet.
/// - `afterimages` copies of its sprite, tinted by `afterimage_color`, lie evenly between where a
///   dash started and where it is. They fade over `afterimage_time` from the dash's start, the
///   oldest faintest.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct MotorJuice {
    /// How much a landing squashes: wider and shorter by this share.
    #[reflect(min = 0.0, max = 1.0, default = 0.3)]
    pub squash: f32,
    /// How much a jump stretches: taller and narrower by this share.
    #[reflect(min = 0.0, max = 1.0, default = 0.25)]
    pub stretch: f32,
    /// How long a squash or stretch takes to ease back, in seconds.
    #[reflect(min = 0.0, default = 0.15)]
    pub recover: f32,
    /// The point that stays put as it squashes, in its entity's space: the feet of a unit sprite.
    #[reflect(default = Vec2::new(0.0, -0.5))]
    pub pivot: Vec2,
    /// How many afterimages trail a dash: none at 0.
    #[reflect(default = 4)]
    pub afterimages: u32,
    /// How long from a dash's start its afterimages take to fade out, in seconds.
    #[reflect(min = 0.0, default = 0.25)]
    pub afterimage_time: f32,
    /// What afterimages' sprites' colors multiply by, linear.
    #[reflect(color, default = AFTERIMAGE)]
    pub afterimage_color: Vec4,
}

/// Afterimages' default tint: a pale blue, half seen.
const AFTERIMAGE: Vec4 = Vec4::new(0.55, 0.8, 1.0, 0.5);

impl Default for MotorJuice {
    fn default() -> Self {
        Self {
            squash: 0.3,
            stretch: 0.25,
            recover: 0.15,
            pivot: Vec2::new(0.0, -0.5),
            afterimages: 4,
            afterimage_time: 0.25,
            afterimage_color: AFTERIMAGE,
        }
    }
}

impl MotorJuice {
    /// How much `motor`'s sprite scales across and up, `alpha` of the way through the tick after
    /// its latest: 1 and 1 at rest.
    pub fn scale(&self, motor: &PlatformerMotor, alpha: f32) -> Vec2 {
        let eased = |ticks: u32| {
            let seconds = (ticks as f32 + alpha) * Tick::SECONDS;
            match self.recover > 0.0 && seconds < self.recover {
                true => 1.0 - seconds / self.recover,
                false => 0.0,
            }
        };
        if motor.since_land <= motor.since_jump {
            let squash = self.squash * eased(motor.since_land);
            Vec2::new(1.0 + squash, 1.0 - squash)
        } else {
            let stretch = self.stretch * eased(motor.since_jump);
            Vec2::new(1.0 - stretch, 1.0 + stretch)
        }
    }
}
