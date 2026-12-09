use gg_core::math::Vec4Swizzles;

use super::*;
use crate::World;

/// A landing squashes by the whole share, easing back to rest over `recover`; a later jump
/// stretches instead.
#[test]
fn a_landing_squashes_and_a_jump_stretches_easing_back() {
    let juice = MotorJuice::default();
    let mut motor = PlatformerMotor::default();
    assert_eq!(juice.scale(&motor, 0.0), Vec2::ONE, "at rest");
    motor.since_land = 0;
    assert_eq!(juice.scale(&motor, 0.0), Vec2::new(1.3, 0.7));
    // Halfway through 0.15 s, the 4.8th tick.
    let half = juice.scale(&motor, 4.8);
    assert!(
        (half - Vec2::new(1.15, 0.85)).abs().max_element() < 1.0e-5,
        "{half}"
    );
    motor.since_land = 10;
    assert_eq!(juice.scale(&motor, 0.0), Vec2::ONE, "eased back");
    motor.since_jump = 1;
    let stretched = juice.scale(&motor, 0.0);
    assert!(stretched.x < 1.0 && stretched.y > 1.0, "{stretched}");
    motor.since_dash = 0;
    assert_eq!(juice.fade(&motor, 0.0), 1.0);
    motor.since_dash = 16;
    assert_eq!(juice.fade(&motor, 0.0), 0.0);
}

/// A squashed entity's matrix scales about its pivot, which stays put; others' stay as they were.
#[test]
fn a_squash_keeps_its_pivot_put() {
    let mut world = World::default();
    let [squashed, other] = [(), ()].map(|()| world.spawn(()));
    let mut squashes = Squashes::default();
    let slot = squashed.slot();
    squashes
        .by_slot
        .resize(slot + 1, (Entity::DEAD, Vec2::ONE, Vec2::ZERO));
    squashes.by_slot[slot] = (squashed, Vec2::new(1.5, 0.5), Vec2::new(0.0, -0.5));
    squashes.set.push(slot as u32);
    let placed = Mat4::from_translation(Vec3::new(3.0, 2.0, 0.0));
    let matrix = squashes.on(squashed, placed);
    let feet = matrix * Vec4::new(0.0, -0.5, 0.0, 1.0);
    assert_eq!(feet.xyz(), Vec3::new(3.0, 1.5, 0.0));
    let head = matrix * Vec4::new(0.5, 0.5, 0.0, 1.0);
    assert_eq!(head.xyz(), Vec3::new(3.75, 2.0, 0.0));
    assert_eq!(squashes.on(other, placed), placed);
    assert!(squashes.any());
}
