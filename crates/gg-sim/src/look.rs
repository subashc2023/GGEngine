//! A yaw and pitch the mouse turns, for first- and third-person views, and what each turns of its
//! entity. gg-engine's mouse look grabs the cursor and gives its motion.

use std::f32::consts::TAU;

use gg_core::math::{Quat, Vec2};

use crate::{Component, Reflect, Transform, World};

/// What a [`Look`] turns of its entity's [`Transform`] as [`turn_looks`] turns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum LookTurns {
    /// Its rotation, to the yaw then the pitch, as a camera looks.
    #[default]
    All,
    /// Its rotation, to the yaw alone, as a body walks where it looks.
    Yaw,
    /// Nothing: the game reads the yaw and pitch itself, such as for a camera on a rig.
    Nothing,
}

/// A yaw and pitch the mouse turns, for first- and third-person views.
///
/// [`turn`](Self::turn) applies the mouse's motion: right turns right, lowering the yaw, and down
/// looks down, lowering the pitch. The pitch stops at its limits. [`turn_looks`] turns every look
/// in the world, and its entity's transform as [`turns`](Self::turns) says. All of it is `f32`
/// arithmetic and libm's sines, so it turns alike on every machine.
///
/// The engine doesn't register it, so a game's own type of the name stays free. A game whose
/// scenes name it registers it ([`World::register`]).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Look {
    /// Its turn to its left about the world's up, in radians, from facing -Z, in [0, 2π).
    #[reflect(min = 0.0)]
    pub yaw: f32,
    /// Its turn up, in radians, between `min_pitch` and `max_pitch`.
    #[reflect(min = -1.553_343, max = 1.553_343)]
    pub pitch: f32,
    /// How far a unit of the mouse's motion turns it, in radians.
    #[reflect(min = 0.0, default = 0.0025)]
    pub sensitivity: f32,
    /// The furthest it looks down, in radians: below 0.
    #[reflect(min = -1.553_343, max = 1.553_343, default = -1.553_343)]
    pub min_pitch: f32,
    /// The furthest it looks up, in radians: above 0.
    #[reflect(min = -1.553_343, max = 1.553_343, default = 1.553_343)]
    pub max_pitch: f32,
    /// What it turns of its entity's transform.
    pub turns: LookTurns,
}

impl Default for Look {
    /// Facing -Z, level, 0.0025 radians a unit, up and down to 89°, turning all of its rotation.
    fn default() -> Self {
        Self {
            yaw: 0.0,
            pitch: 0.0,
            sensitivity: 0.0025,
            min_pitch: -Self::MAX_PITCH,
            max_pitch: Self::MAX_PITCH,
            turns: LookTurns::All,
        }
    }
}

impl Look {
    /// The furthest it turns up or down by default: 89°, in radians. It stops short of straight,
    /// where the yaw would spin.
    pub const MAX_PITCH: f32 = 1.553_343;

    /// Turns it by the mouse's motion `by`, right and down, `sensitivity` radians a unit.
    ///
    /// The yaw wraps into [0, 2π), and the pitch stops at its limits. Non-finite limits fall back
    /// to ±[`MAX_PITCH`](Self::MAX_PITCH), and inverted limits are swapped before clamping.
    pub fn turn(&mut self, by: Vec2) {
        let yaw = (self.yaw - by.x * self.sensitivity).rem_euclid(TAU);
        // `rem_euclid` can round up to 2π itself for a tiny negative yaw.
        self.yaw = if !yaw.is_finite() || yaw >= TAU {
            0.0
        } else {
            yaw
        };
        let min = if self.min_pitch.is_finite() {
            self.min_pitch
        } else {
            -Self::MAX_PITCH
        };
        let max = if self.max_pitch.is_finite() {
            self.max_pitch
        } else {
            Self::MAX_PITCH
        };
        let (min, max) = if min <= max { (min, max) } else { (max, min) };
        let pitch = self.pitch - by.y * self.sensitivity;
        self.pitch = if pitch.is_nan() {
            0.0_f32.clamp(min, max)
        } else {
            pitch.clamp(min, max)
        };
    }

    /// Its whole turn: the yaw about the world's up, then the pitch about its right.
    pub fn rotation(&self) -> Quat {
        Quat::from_rotation_y(self.yaw) * Quat::from_rotation_x(self.pitch)
    }

    /// Its yaw alone, as a turn: where a body walks as it looks.
    pub fn heading(&self) -> Quat {
        Quat::from_rotation_y(self.yaw)
    }
}

/// Turns every [`Look`] in `world` by the mouse's motion `by` ([`Look::turn`]), and its entity's
/// [`Transform`] as its [`turns`](Look::turns) says.
///
/// Call it in a tick, with the motion its command carried.
pub fn turn_looks(world: &mut World, by: Vec2) {
    for look in world.query_mut::<&mut Look>() {
        look.turn(by);
    }
    for (look, transform) in world.query_mut::<(&Look, &mut Transform)>() {
        match look.turns {
            LookTurns::All => transform.rotation = look.rotation(),
            LookTurns::Yaw => transform.rotation = look.heading(),
            LookTurns::Nothing => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Right turns right and down looks down, the yaw wraps and the pitch stops at its limit.
    #[test]
    fn the_mouse_turns_a_look() {
        let mut look = Look::default();
        look.turn(Vec2::new(100.0, 0.0));
        assert!(
            (look.yaw - (TAU - 0.25)).abs() < 1e-5,
            "right turns right: {}",
            look.yaw
        );
        look.turn(Vec2::new(-100.0, 0.0));
        assert!(
            look.yaw.abs() < 1e-5 || (TAU - look.yaw) < 1e-5,
            "{}",
            look.yaw
        );
        look.turn(Vec2::new(0.0, 100.0));
        assert!(
            (look.pitch + 0.25).abs() < 1e-6,
            "down looks down: {}",
            look.pitch
        );
        look.turn(Vec2::new(0.0, -10_000.0));
        assert_eq!(look.pitch, Look::MAX_PITCH, "it stops at its limit");
        for _ in 0..1000 {
            look.turn(Vec2::new(-1234.5, 0.0));
            assert!((0.0..TAU).contains(&look.yaw), "{}", look.yaw);
        }
    }

    /// `turn_looks` turns each look's transform as its `turns` says.
    #[test]
    fn turn_looks_turns_what_each_look_turns() {
        let mut world = World::default();
        let spawn = |world: &mut World, turns| {
            let look = Look {
                turns,
                ..Look::default()
            };
            world.spawn((look, Transform::IDENTITY))
        };
        let all = spawn(&mut world, LookTurns::All);
        let yaw = spawn(&mut world, LookTurns::Yaw);
        let nothing = spawn(&mut world, LookTurns::Nothing);
        turn_looks(&mut world, Vec2::new(-200.0, 100.0));
        let look = *world.get::<Look>(all).expect("a look");
        assert!((look.yaw - 0.5).abs() < 1e-6 && (look.pitch + 0.25).abs() < 1e-6);
        let rotation = |entity| world.get::<Transform>(entity).expect("placed").rotation;
        assert_eq!(rotation(all), look.rotation());
        assert_eq!(rotation(yaw), look.heading());
        assert_eq!(rotation(nothing), Quat::IDENTITY);
    }

    /// Inverted or non-finite pitch limits and `NaN` angles never panic in [`Look::turn`].
    #[test]
    fn turn_handles_inverted_and_non_finite_pitch_limits() {
        let mut inverted = Look {
            min_pitch: 0.5,
            max_pitch: -0.5,
            ..Look::default()
        };
        inverted.turn(Vec2::new(0.0, -10_000.0));
        assert_eq!(inverted.pitch, 0.5);
        inverted.turn(Vec2::new(0.0, 10_000.0));
        assert_eq!(inverted.pitch, -0.5);

        for (min_pitch, max_pitch) in [
            (f32::NAN, 0.5),
            (-0.5, f32::NAN),
            (f32::NAN, f32::NAN),
            (f32::INFINITY, f32::NEG_INFINITY),
            (f32::NAN, -2.0),
        ] {
            let mut look = Look {
                min_pitch,
                max_pitch,
                ..Look::default()
            };
            look.turn(Vec2::new(10.0, -10_000.0));
            assert!(
                look.pitch.is_finite() && (0.0..TAU).contains(&look.yaw),
                "min={min_pitch} max={max_pitch} -> yaw={} pitch={}",
                look.yaw,
                look.pitch
            );
        }

        let mut nan_angles = Look {
            yaw: f32::NAN,
            pitch: f32::NAN,
            min_pitch: 0.2,
            max_pitch: 0.8,
            ..Look::default()
        };
        nan_angles.turn(Vec2::new(1.0, 1.0));
        assert_eq!(nan_angles.yaw, 0.0);
        assert_eq!(nan_angles.pitch, 0.2);

        let mut nan_input = Look::default();
        nan_input.turn(Vec2::new(f32::NAN, f32::NAN));
        assert_eq!((nan_input.yaw, nan_input.pitch), (0.0, 0.0));
    }

    /// Reflection bounds on `Look`'s pitch fields reject non-finite and out-of-range values.
    #[test]
    fn look_reflection_bounds_pitch_fields() {
        use crate::reflect::Value;

        let mut world = World::default();
        world.register::<Look>().expect("registered");
        let entity = world.spawn(Look::default());
        for field in ["pitch", "min_pitch", "max_pitch"] {
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.0, -2.0] {
                let err = world
                    .set_field(entity, "Look", field, &Value::F32(bad))
                    .expect_err("out of range");
                assert_eq!(err.code(), "reflect.out_of_range", "{field}={bad}");
            }
            for good in [-Look::MAX_PITCH, 0.0, Look::MAX_PITCH] {
                world
                    .set_field(entity, "Look", field, &Value::F32(good))
                    .expect("in range");
            }
        }
    }
}
