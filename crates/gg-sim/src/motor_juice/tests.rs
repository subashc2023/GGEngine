use super::*;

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
}
