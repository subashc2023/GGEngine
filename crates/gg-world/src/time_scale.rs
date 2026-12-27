//! The simulation's time scale: how fast ticks run against real time, for slow motion and
//! hit-stop.
//!
//! A tick is always [`Tick::DT`](crate::Tick::DT) of the simulation, so the scale changes only how
//! many ticks a real second runs. What a tick does doesn't depend on it.
//!
//! - Recordings and replays: a replay runs a tick a frame whatever the scale, so it matches.
//! - Lockstep: peers' ticks set the scale alike, because it is a world resource. Each peer paces
//!   its ticks by its own world's scale, and waits for the others' inputs as always.
//! - Rollback and snapshots: the resource is copied with the world and saved in snapshot files.
//! - Hashes, scenes and recordings don't hold it.

use gg_core::{Error, Result};
use tracing::warn;

use crate::World;
use crate::codes;
use crate::ecs::Saved;

/// The least time scale: a tick a real second.
///
/// Ticks set the scale, so a tick has to come to set it back. A scale of 0 would never run one.
pub const MIN_TIME_SCALE: f32 = 1.0 / 64.0;

/// The most time scale. A frame runs at most 8 ticks, so a faster scale falls behind real time.
pub const MAX_TIME_SCALE: f32 = 4.0;

/// The world's time scale, a resource. A world without it runs at 1.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct TimeScale(f32);

impl Saved for TimeScale {
    const NAME: &'static str = "time_scale";

    fn prediction_digest(&self, _: &World) -> Option<u64> {
        Some(u64::from(self.0.to_bits()))
    }

    /// Saves the scale's bits, as 8 hex digits, so a restore runs at exactly the same rate.
    fn save(&self, _: &World) -> Result<String> {
        Ok(format!("{:08x}", self.0.to_bits()))
    }

    fn load(text: &str, _: &World) -> Result<Self> {
        let scale = u32::from_str_radix(text, 16).ok().map(f32::from_bits);
        let scale = scale.filter(|scale| (MIN_TIME_SCALE..=MAX_TIME_SCALE).contains(scale));
        scale.map(Self).ok_or_else(|| {
            let message = format!("`{text}` isn't a time scale's bits, 8 hex digits");
            Error::new(codes::SNAPSHOT_BAD, message)
        })
    }
}

impl World {
    /// How fast ticks run against real time: 1 is real time, 0.25 a quarter as fast.
    pub fn time_scale(&self) -> f32 {
        self.resource::<TimeScale>().map_or(1.0, |scale| scale.0)
    }

    /// Runs ticks `scale` times as fast as real time, from the next frame on.
    ///
    /// Set it in a tick, so replays, rollback and lockstep peers agree. Frames go on drawing
    /// between ticks, so motion stays smooth at any scale. Each tick still steps
    /// [`Tick::DT`](crate::Tick::DT), so the simulation is the same at any scale.
    ///
    /// - Slow motion: 0.25 for as many ticks as it lasts.
    /// - Hit-stop: a low scale for a tick or two, set back by a later tick. At 1/8, a tick lasts
    ///   125 ms of real time.
    /// - It is clamped to [`MIN_TIME_SCALE`] to [`MAX_TIME_SCALE`]. A NaN changes nothing and warns
    ///   (`clock.nan_time_scale`).
    /// - Headless runs that step a tick a frame, and a paused simulation's steps, ignore it.
    /// - Sounds play at the scale, so lower too: 0.25 is two octaves down. Music plays at its own
    ///   rate.
    pub fn set_time_scale(&mut self, scale: f32) {
        if scale.is_nan() {
            warn!(
                code = codes::CLOCK_NAN_TIME_SCALE.as_str(),
                "A time scale of NaN changes nothing: the time scale stays {}",
                self.time_scale()
            );
            return;
        }
        let scale = scale.clamp(MIN_TIME_SCALE, MAX_TIME_SCALE);
        match self.resource_mut::<TimeScale>() {
            Some(held) => held.0 = scale,
            None => drop(self.insert_resource(TimeScale(scale))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scale is clamped, NaN is refused, and a snapshot's text brings back its bits.
    #[test]
    fn the_time_scale_is_clamped_and_saved_exactly() {
        let logged = crate::test_support::logged();
        let mut world = World::default();
        assert_eq!(world.time_scale(), 1.0);
        world.set_time_scale(0.3);
        assert_eq!(world.time_scale(), 0.3);
        world.set_time_scale(f32::NAN);
        assert_eq!(world.time_scale(), 0.3);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["clock.nan_time_scale"]);
        world.set_time_scale(0.0);
        assert_eq!(world.time_scale(), MIN_TIME_SCALE);
        world.set_time_scale(f32::INFINITY);
        assert_eq!(world.time_scale(), MAX_TIME_SCALE);
        world.set_time_scale(0.3);
        let saved = world.resource::<TimeScale>().expect("set");
        let text = saved.save(&world).expect("saved");
        assert_eq!(
            TimeScale::load(&text, &world).expect("loaded"),
            TimeScale(0.3)
        );
        assert!(TimeScale::load("00000000", &world).is_err());
        assert!(TimeScale::load("a quarter", &world).is_err());
    }
}
