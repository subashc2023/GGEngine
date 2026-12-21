//! 2D characters, tested as 3D's are. Slopes, steps and walls are tested facing both ways,
//! because rapier2d's own controller treats them unlike.

use gg_core::math::{DVec2, DVec3, Quat, libm, to_radians};
use gg_world::WorldInternal;

use super::super::tests::{controller, crate_at, step, transform};
use super::*;
use crate::{BodyType, Tween, WorldAnimation, WorldPhysics};

/// A static floor 100 units wide, its top at y 0.
fn floor(world: &mut World) -> Entity {
    wall(world, Vec2::new(0.0, -0.5), Vec2::new(100.0, 1.0), 0.0)
}

/// A static box of `size` around `at`, turned `angle` counterclockwise.
fn wall(world: &mut World, at: Vec2, size: Vec2, angle: f32) -> Entity {
    let at = Transform {
        translation: at.extend(0.0).as_dvec3(),
        rotation: Quat::from_rotation_z(angle),
        ..Transform::IDENTITY
    };
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    let boxed = BoxCollider2D {
        size,
        ..BoxCollider2D::default()
    };
    world.spawn((at, body, boxed))
}

/// A character a unit wide and 2 tall, its middle at `at`.
fn character(world: &mut World, at: Vec2) -> Entity {
    let at = Transform {
        translation: at.extend(0.0).as_dvec3(),
        ..Transform::IDENTITY
    };
    let boxed = BoxCollider2D {
        size: Vec2::new(1.0, 2.0),
        ..BoxCollider2D::default()
    };
    world.spawn((at, CharacterController2D::default(), boxed))
}

/// A kinematic box of `size` around `at`, going at `velocity`.
fn platform(world: &mut World, at: Vec2, size: Vec2, velocity: Vec2) -> Entity {
    let at = Transform {
        translation: at.extend(0.0).as_dvec3(),
        ..Transform::IDENTITY
    };
    let body = RigidBody2D {
        body_type: BodyType::Kinematic,
        velocity,
        ..RigidBody2D::default()
    };
    let boxed = BoxCollider2D {
        size,
        ..BoxCollider2D::default()
    };
    world.spawn((at, body, boxed))
}

fn set_velocity(world: &mut World, entity: Entity, velocity: Vec2) {
    let controller = world
        .get_mut::<CharacterController2D>(entity)
        .expect("alive");
    controller.velocity = velocity;
}

fn set_platform_velocity(world: &mut World, platform: Entity, velocity: Vec2) {
    let body = world.get_mut::<RigidBody2D>(platform).expect("alive");
    body.velocity = velocity;
}

fn at(world: &World, entity: Entity) -> DVec2 {
    transform(world, entity).translation.truncate()
}

/// Where a character's middle rests on the floor's top, at y 0: its half height above, plus its
/// gap, a hundredth of its height.
const ON_FLOOR: f32 = 1.0 + 0.02;

/// Each side: +1 builds a test as written, -1 mirrors it across x 0.
const SIDES: [f32; 2] = [1.0, -1.0];

/// A character falls, lands grounded with its fall stopped, and walks at its velocity. Stopped,
/// it stays put, its components unchanged from step to step.
#[test]
fn a_character_falls_lands_walks_and_stands() {
    let mut world = World::default();
    floor(&mut world);
    let walker = character(&mut world, Vec2::new(0.0, 4.0));
    step(&mut world, 16);
    let falling = controller(&world, walker);
    assert!(
        !falling.grounded && falling.velocity.y < -2.0,
        "{falling:?}"
    );
    step(&mut world, 64);
    let landed = controller(&world, walker);
    assert!(landed.grounded, "{landed:?}");
    assert_eq!(landed.velocity, Vec2::ZERO);
    let stood = at(&world, walker);
    assert!((stood.y - f64::from(ON_FLOOR)).abs() < 0.02, "{stood}");
    assert_eq!(transform(&world, walker).translation.z, 0.0);
    set_velocity(&mut world, walker, Vec2::new(2.0, 0.0));
    step(&mut world, 64);
    let walked = at(&world, walker);
    assert!((walked.x - stood.x - 2.0).abs() < 0.02, "{walked}");
    assert!((walked.y - stood.y).abs() < 0.005, "{walked}");
    assert!(controller(&world, walker).grounded);
    assert_eq!(controller(&world, walker).velocity, Vec2::new(2.0, 0.0));
    set_velocity(&mut world, walker, Vec2::ZERO);
    step(&mut world, 8);
    world.advance();
    let tick = world.change_tick();
    let still = transform(&world, walker);
    step(&mut world, 8);
    assert_eq!(transform(&world, walker), still);
    let mut tables = world.tables().iter();
    let table = tables.find(|table| table.entities().contains(&walker));
    let table = table.expect("in a table");
    let row = table.entities().iter().position(|&it| it == walker);
    let row = row.expect("a row");
    for id in [
        world.component::<Transform>(),
        world.component::<CharacterController2D>(),
    ] {
        let changed = table.changed(id.expect("registered")).expect("a column");
        assert!(changed.row(row) < tick, "{} {tick}", changed.row(row));
    }
}

/// Physics made again from the components, as a joiner's is, holds a standing character on its
/// floor at the next step, and walks it as before: the floor is in rapier's broad phase before
/// any step.
#[test]
fn a_character_stands_on_its_floor_in_physics_made_again() {
    let mut world = World::default();
    floor(&mut world);
    let walker = character(&mut world, Vec2::new(0.0, 4.0));
    step(&mut world, 80);
    assert!(controller(&world, walker).grounded);
    let mut made = super::super::tests::rebuilt(&world);
    for velocity in [Vec2::ZERO, Vec2::new(2.0, 0.0)] {
        set_velocity(&mut world, walker, velocity);
        set_velocity(&mut made, walker, velocity);
        for tick in 0..8 {
            step(&mut world, 1);
            step(&mut made, 1);
            assert_eq!(at(&made, walker), at(&world, walker), "{velocity} {tick}");
            assert!(controller(&made, walker).grounded, "{velocity} {tick}");
        }
    }
}

/// A character moves as its circle where it has no box, and lands a radius and its gap above the
/// floor.
#[test]
fn a_character_moves_as_its_circle_without_a_box() {
    let mut world = World::default();
    floor(&mut world);
    let at_start = Transform {
        translation: DVec3::new(0.0, 3.0, 0.0),
        ..Transform::IDENTITY
    };
    let round = world.spawn((
        at_start,
        CharacterController2D::default(),
        CircleCollider2D::default(),
    ));
    step(&mut world, 64);
    assert!(controller(&world, round).grounded);
    let y = at(&world, round).y;
    assert!((y - 0.51).abs() < 0.01, "{y}");
}

/// A character walking into a wall stops against it, on either side alike. Jumping while it walks
/// into the wall, it rises and falls back as it would in the open: it doesn't cling.
#[test]
fn a_character_meets_walls_alike_on_both_sides() {
    let mut went = Vec::new();
    for side in SIDES {
        let mut world = World::default();
        floor(&mut world);
        // Its face at x 2.5, times `side`.
        wall(
            &mut world,
            Vec2::new(3.0 * side, 3.0),
            Vec2::new(1.0, 6.0),
            0.0,
        );
        let walker = character(&mut world, Vec2::new(0.0, ON_FLOOR));
        step(&mut world, 4);
        set_velocity(&mut world, walker, Vec2::new(3.0 * side, 0.0));
        step(&mut world, 64);
        let stopped = at(&world, walker);
        // Against the wall, its half width and the gap from it.
        assert!(
            (stopped.x * f64::from(side) - 1.98).abs() < 0.03,
            "{stopped}"
        );
        set_velocity(&mut world, walker, Vec2::new(3.0 * side, 5.0));
        let mut airborne = 0;
        for _ in 0..96 {
            step(&mut world, 1);
            airborne += u32::from(!controller(&world, walker).grounded);
        }
        assert!(controller(&world, walker).grounded, "landed");
        went.push((stopped.x * f64::from(side), airborne));
    }
    // About a second in the air at 5 units a second up.
    assert!((60..=72).contains(&went[0].1), "{went:?}");
    assert_eq!(went[0].1, went[1].1, "alike on both sides: {went:?}");
    assert!((went[0].0 - went[1].0).abs() < 1e-6, "{went:?}");
}

/// A character walks through a sensor and through a wall in a group its collider's filter leaves
/// out. It stops at a wall it meets. The sensor finds it (overlap starting, stopping).
#[test]
fn a_character_walks_through_sensors_and_what_its_groups_dont_meet() {
    let mut world = World::default();
    floor(&mut world);
    let size = Vec2::new(1.0, 3.0);
    let sensor = wall(&mut world, Vec2::new(-2.0, 1.5), size, 0.0);
    world
        .get_mut::<BoxCollider2D>(sensor)
        .expect("alive")
        .sensor = true;
    let apart = wall(&mut world, Vec2::new(0.0, 1.5), size, 0.0);
    world
        .get_mut::<BoxCollider2D>(apart)
        .expect("alive")
        .membership = 2;
    // Its face at x 2.5.
    wall(&mut world, Vec2::new(3.0, 1.5), size, 0.0);
    let walker = character(&mut world, Vec2::new(-4.0, ON_FLOOR));
    world
        .get_mut::<BoxCollider2D>(walker)
        .expect("alive")
        .filter = !2;
    step(&mut world, 4);
    set_velocity(&mut world, walker, Vec2::new(3.0, 0.0));
    let mut found = Vec::new();
    for _ in 0..192 {
        step(&mut world, 1);
        found.extend(world.contact_events());
    }
    let stopped = at(&world, walker);
    assert!((stopped.x - 1.98).abs() < 0.03, "{stopped}");
    let overlaps: Vec<_> = (found.iter())
        .map(|event| {
            let other = event.contact.other(walker);
            (other, event.contact.sensor, event.started)
        })
        .collect();
    assert_eq!(
        overlaps,
        [(Some(sensor), true, true), (Some(sensor), true, false)]
    );
    assert_eq!(
        world.collider_at_2d(stopped, None),
        Some(walker),
        "a character's collider is found"
    );
    assert_eq!(world.collider_at_2d(stopped, Some(walker)), None);
}

/// A ramp rising away from x 0 toward `side` at `degrees`, its top face's low edge on the floor at
/// x 0.
fn ramp(world: &mut World, degrees: f32, side: f32) -> Entity {
    let angle = to_radians(degrees);
    let (sin, cos) = libm::sincosf(angle);
    let length = 6.0;
    let middle = Vec2::new(
        (length * 0.5 * cos + 0.1 * sin) * side,
        length * 0.5 * sin - 0.1 * cos,
    );
    wall(world, middle, Vec2::new(length, 0.2), angle * side)
}

/// A character climbs a slope gentler than its `max_slope` and doesn't climb a steeper one, on
/// either side alike.
#[test]
fn a_character_climbs_slopes_up_to_its_limit() {
    for side in SIDES {
        for (degrees, climbs) in [(20.0, true), (60.0, false)] {
            let mut world = World::default();
            floor(&mut world);
            ramp(&mut world, degrees, side);
            let walker = character(&mut world, Vec2::new(-1.5 * side, ON_FLOOR));
            step(&mut world, 4);
            set_velocity(&mut world, walker, Vec2::new(2.0 * side, 0.0));
            step(&mut world, 96);
            let went = at(&world, walker);
            if climbs {
                assert!(went.y > f64::from(ON_FLOOR + 0.4), "up the slope: {went}");
            } else {
                assert!(went.y < f64::from(ON_FLOOR + 0.3), "at its foot: {went}");
                assert!(went.x * f64::from(side) < 0.5, "{went}");
            }
        }
    }
}

/// A character on a slope too steep to climb slides down it and stands nowhere on it, so it can't
/// jump from it. It stands again at its foot. On either side alike.
#[test]
fn a_character_slides_down_a_slope_too_steep_to_stand_on() {
    for side in SIDES {
        let mut world = World::default();
        floor(&mut world);
        ramp(&mut world, 60.0, side);
        // Over the ramp where its face is 1.7 to 3.5 above the floor.
        let slider = character(&mut world, Vec2::new(1.5 * side, 5.0));
        let mut stood = 0;
        for _ in 0..128 {
            step(&mut world, 1);
            let on_it = at(&world, slider).y > f64::from(ON_FLOOR) + 0.1;
            stood += u32::from(on_it && controller(&world, slider).grounded);
        }
        assert_eq!(stood, 0, "ticks standing on the slope");
        let foot = at(&world, slider);
        assert!(controller(&world, slider).grounded, "{foot}");
        let across = foot.x * f64::from(side);
        assert!(
            (foot.y - f64::from(ON_FLOOR)).abs() < 0.03 && across < 0.0,
            "at its foot: {foot}"
        );
    }
}

/// A character falling into a cleft between slopes too steep to climb stands where they wedge it,
/// still, its fall stopped.
#[test]
fn a_character_wedged_in_a_cleft_stands_there() {
    let mut world = World::default();
    floor(&mut world);
    // A cleft 60 degrees wide at x 0, too narrow for the character to reach the floor.
    for side in SIDES {
        ramp(&mut world, 60.0, side);
    }
    let wedged = character(&mut world, Vec2::new(0.0, 5.0));
    step(&mut world, 96);
    let held = controller(&world, wedged);
    assert!(held.grounded && held.velocity == Vec2::ZERO, "{held:?}");
    let stood = at(&world, wedged);
    // Its corners 0.87 above the cleft's foot, the floor out of reach below.
    assert!(stood.y > f64::from(ON_FLOOR) + 0.5, "{stood}");
    step(&mut world, 16);
    assert_eq!(at(&world, wedged), stood);
}

/// A character that stops past a ledge's edge stands on the edge and stays, though it touches the
/// edge at a slant steeper than it climbs: the top beside the edge is level. A circle touches the
/// edge so, where a box stands on the top.
#[test]
fn a_character_stands_where_it_stops_past_a_ledge() {
    let mut world = World::default();
    floor(&mut world);
    // A ledge a unit high, its edge at x 0.
    wall(&mut world, Vec2::new(-2.0, 0.5), Vec2::new(4.0, 1.0), 0.0);
    let at_start = Transform {
        translation: DVec3::new(-1.0, 1.51, 0.0),
        ..Transform::IDENTITY
    };
    let round = CircleCollider2D::default();
    let walker = world.spawn((at_start, CharacterController2D::default(), round));
    step(&mut world, 4);
    set_velocity(&mut world, walker, Vec2::new(1.0, 0.0));
    // Until its middle is 0.4 past the edge, which it then touches 52 degrees from up.
    for _ in 0..128 {
        if at(&world, walker).x >= 0.4 {
            break;
        }
        step(&mut world, 1);
    }
    set_velocity(&mut world, walker, Vec2::ZERO);
    step(&mut world, 1);
    let stood = at(&world, walker);
    assert!(stood.x >= 0.4 && stood.y > 1.0, "{stood}");
    step(&mut world, 32);
    assert!(controller(&world, walker).grounded);
    assert_eq!(at(&world, walker), stood);
}

/// A character climbs a step within its `step_height`, not a higher one, and walks off its edge
/// grounded throughout. On either side alike.
#[test]
fn a_character_climbs_steps_and_keeps_to_the_ground() {
    for side in SIDES {
        for (height, climbs) in [(0.2, true), (0.5, false)] {
            let mut world = World::default();
            floor(&mut world);
            // From x 1 to 2.5.
            let middle = Vec2::new(1.75 * side, height * 0.5);
            wall(&mut world, middle, Vec2::new(1.5, height), 0.0);
            let walker = character(&mut world, Vec2::new(-side, ON_FLOOR));
            step(&mut world, 4);
            set_velocity(&mut world, walker, Vec2::new(2.0 * side, 0.0));
            step(&mut world, 96);
            let went = at(&world, walker);
            let across = went.x * f64::from(side);
            if !climbs {
                assert!((went.y - f64::from(ON_FLOOR)).abs() < 0.03, "{went}");
                assert!(across < 0.6, "at its foot: {went}");
                continue;
            }
            let on = f64::from(ON_FLOOR + height);
            assert!((went.y - on).abs() < 0.03 && across > 1.2, "on it: {went}");
            // Off the far edge, at 2.5, down to the floor: grounded throughout.
            let mut left = 0;
            for _ in 0..64 {
                step(&mut world, 1);
                left += u32::from(!controller(&world, walker).grounded);
            }
            let down = at(&world, walker);
            let across = down.x * f64::from(side);
            assert!(
                across > 3.0 && (down.y - f64::from(ON_FLOOR)).abs() < 0.03,
                "off the step: {down}"
            );
            assert_eq!(left, 0, "kept to the ground");
        }
    }
}

/// Down a 30 degree slope, a character keeps to the ground within its `snap`. One that doesn't
/// snap leaves it. On either side alike.
#[test]
fn a_character_keeps_to_the_ground_down_slopes() {
    for side in SIDES {
        let mut world = World::default();
        floor(&mut world);
        // Falling away toward `side` from x -5.
        let (sin, cos) = libm::sincosf(to_radians(30.0));
        let length = 6.0;
        let middle = Vec2::new(
            (-length * 0.5 * cos - 0.1 * sin) * side,
            length * 0.5 * sin - 0.1 * cos,
        );
        wall(
            &mut world,
            middle,
            Vec2::new(length, 0.2),
            -to_radians(30.0) * side,
        );
        let snapping = character(&mut world, Vec2::new(-4.0 * side, 5.0));
        let mut unsnapped = World::default();
        unsnapped.clone_from(&world);
        unsnapped
            .get_mut::<CharacterController2D>(snapping)
            .expect("alive")
            .snap = 0.0;
        let mut left = [0, 0];
        for (left, world) in left.iter_mut().zip([&mut world, &mut unsnapped]) {
            step(world, 64);
            assert!(controller(world, snapping).grounded, "on the slope");
            set_velocity(world, snapping, Vec2::new(2.0 * side, 0.0));
            for _ in 0..32 {
                step(world, 1);
                *left += u32::from(!controller(world, snapping).grounded);
            }
        }
        assert!(left[0] == 0 && left[1] > 0, "ticks off the slope: {left:?}");
    }
}

/// A character given an upward velocity leaves the ground, slows, and lands where it left; one
/// rising into a ceiling stops rising there.
#[test]
fn a_character_jumps_and_lands_and_stops_under_ceilings() {
    let mut world = World::default();
    floor(&mut world);
    let jumper = character(&mut world, Vec2::new(-3.0, ON_FLOOR));
    // Its bottom face at y 3.5.
    wall(&mut world, Vec2::new(3.0, 4.0), Vec2::new(2.0, 1.0), 0.0);
    let under = character(&mut world, Vec2::new(3.0, ON_FLOOR));
    step(&mut world, 4);
    for walker in [jumper, under] {
        set_velocity(&mut world, walker, Vec2::new(0.0, 6.0));
    }
    step(&mut world, 8);
    let rising = controller(&world, jumper);
    assert!(!rising.grounded && rising.velocity.y > 4.0 && rising.velocity.y < 6.0);
    // The character's head is a unit above its middle. It stops just shy of y 3.5.
    let mut highest = at(&world, under).y;
    for _ in 0..96 {
        step(&mut world, 1);
        highest = highest.max(at(&world, under).y);
    }
    assert!(
        (2.45..2.5).contains(&highest),
        "under the ceiling: {highest}"
    );
    assert!(controller(&world, under).grounded);
    let landed = controller(&world, jumper);
    assert!(
        landed.grounded && landed.velocity == Vec2::ZERO,
        "{landed:?}"
    );
    let went = at(&world, jumper);
    assert!(
        (went.y - f64::from(ON_FLOOR)).abs() < 0.03 && (went.x + 3.0).abs() < 1e-9,
        "{went}"
    );
}

#[test]
fn a_character_pushes_dynamic_bodies() {
    let mut world = World::default();
    floor(&mut world);
    let pushed = crate_at(&mut world, 1.5, 0.5, 0.0);
    let walker = character(&mut world, Vec2::new(-1.0, ON_FLOOR));
    step(&mut world, 16);
    set_velocity(&mut world, walker, Vec2::new(2.0, 0.0));
    step(&mut world, 96);
    let moved = at(&world, pushed);
    assert!(moved.x > 2.0, "pushed: {moved}");
    assert!(at(&world, walker).x > 1.0);
}

/// A character standing on a kinematic body is carried across, up and down with it, grounded
/// all the while and where it stood. It walks on it as on the ground, as far again as the
/// platform takes it.
#[test]
fn a_character_rides_what_it_stands_on() {
    let mut world = World::default();
    let carrier = platform(&mut world, Vec2::ZERO, Vec2::new(6.0, 0.5), Vec2::ZERO);
    // Its top at y 0.25.
    let rider = character(&mut world, Vec2::new(0.0, ON_FLOOR + 0.25));
    step(&mut world, 8);
    assert!(controller(&world, rider).grounded);
    let on = |world: &World| at(world, rider) - at(world, carrier);
    let stood = on(&world);
    for velocity in [
        Vec2::new(1.5, 0.0),
        Vec2::new(0.0, 2.0),
        Vec2::new(0.0, -2.0),
    ] {
        set_platform_velocity(&mut world, carrier, velocity);
        let mut left = 0;
        for _ in 0..64 {
            step(&mut world, 1);
            left += u32::from(!controller(&world, rider).grounded);
        }
        assert_eq!(left, 0, "grounded on it going {velocity}");
        let held = on(&world);
        assert!(
            held.abs_diff_eq(stood, 0.02),
            "{held}, not {stood}, going {velocity}"
        );
    }
    set_platform_velocity(&mut world, carrier, Vec2::new(1.0, 0.0));
    set_velocity(&mut world, rider, Vec2::new(-1.0, 0.0));
    step(&mut world, 64);
    let walked = on(&world) - stood;
    assert!(
        walked.abs_diff_eq(DVec2::new(-1.0, 0.0), 0.05),
        "a unit along it: {walked}"
    );
}

/// A character on a turning wheel's rim is carried along with it, at its distance from the axis.
#[test]
fn a_character_rides_a_turning_body() {
    let mut world = World::default();
    let wheel = platform(&mut world, Vec2::ZERO, Vec2::new(8.0, 0.5), Vec2::ZERO);
    let rider = character(&mut world, Vec2::new(2.0, ON_FLOOR + 0.25));
    step(&mut world, 8);
    let stood = at(&world, rider);
    world
        .get_mut::<RigidBody2D>(wheel)
        .expect("alive")
        .angular_velocity = 0.25;
    // Half a second, an eighth of a radian: the rider stays on the tilting top.
    step(&mut world, 32);
    let went = at(&world, rider);
    assert!(went.y > stood.y + 0.2, "lifted as the wheel turns: {went}");
    assert!((went.length() - stood.length()).abs() < 0.05, "{went}");
    assert!(controller(&world, rider).grounded);
}

#[test]
fn characters_ride_a_platform_together() {
    let mut world = World::default();
    let carrier = platform(&mut world, Vec2::ZERO, Vec2::new(8.0, 0.5), Vec2::ZERO);
    let riders = [-2.0, 2.0].map(|x| character(&mut world, Vec2::new(x, ON_FLOOR + 0.25)));
    step(&mut world, 8);
    let on = |world: &World, rider| at(world, rider) - at(world, carrier);
    let stood = riders.map(|rider| on(&world, rider));
    set_platform_velocity(&mut world, carrier, Vec2::new(1.5, -1.0));
    step(&mut world, 64);
    for (rider, stood) in riders.into_iter().zip(stood) {
        let held = on(&world, rider);
        assert!(held.abs_diff_eq(stood, 0.02), "{held}, not {stood}");
        assert!(controller(&world, rider).grounded);
    }
}

/// A character that a rising platform carries into a ceiling is crushed between them.
///
/// It stays finite, neither carried through the ceiling nor left below the lift's top. This holds
/// while the lift goes on and once it stops. It's `crushed` only while the lift presses it into
/// the ceiling.
#[test]
fn a_character_a_lift_carries_into_a_ceiling_stops_under_it() {
    let mut world = World::default();
    let lift = platform(&mut world, Vec2::ZERO, Vec2::new(4.0, 0.5), Vec2::ZERO);
    // Its bottom face at y 3.5.
    wall(&mut world, Vec2::new(0.0, 4.0), Vec2::new(6.0, 1.0), 0.0);
    let rider = character(&mut world, Vec2::new(0.0, ON_FLOOR + 0.25));
    step(&mut world, 8);
    set_platform_velocity(&mut world, lift, Vec2::new(0.0, 2.0));
    // The rider's head reaches the ceiling as the lift's top reaches 1.48, some 39 ticks up.
    step(&mut world, 32);
    assert!(!controller(&world, rider).crushed, "carried up freely");
    step(&mut world, 16);
    assert!(
        controller(&world, rider).crushed,
        "pressed into the ceiling"
    );
    let between = |world: &World| {
        let went = at(world, rider);
        let top = at(world, lift).y + 0.25;
        assert!(went.is_finite(), "{went}");
        assert!(went.y < 3.5, "not through: {went}");
        assert!(went.y > top, "not below the lift's top, {top}: {went}");
    };
    between(&world);
    set_platform_velocity(&mut world, lift, Vec2::ZERO);
    step(&mut world, 32);
    between(&world);
    assert!(!controller(&world, rider).crushed, "the lift stopped");
}

/// A character walking into an oncoming kinematic wall is pushed back before it, not passed into.
#[test]
fn a_character_walking_into_a_moving_wall_stops_before_it() {
    let mut world = World::default();
    floor(&mut world);
    let oncoming = platform(
        &mut world,
        Vec2::new(3.0, 1.0),
        Vec2::new(0.5, 2.0),
        Vec2::new(-1.0, 0.0),
    );
    let walker = character(&mut world, Vec2::new(0.0, ON_FLOOR));
    set_velocity(&mut world, walker, Vec2::new(2.0, 0.0));
    step(&mut world, 64);
    let face = at(&world, oncoming).x - 0.25;
    let went = at(&world, walker);
    assert!(face < 2.0, "the wall came on: {face}");
    assert!(
        went.x + 0.5 < face + 0.01,
        "before it: {went}, its face at {face}"
    );
    assert!(
        went.x + 0.5 > face - 0.1,
        "against it: {went}, its face at {face}"
    );
}

/// A kinematic body moving into a character pushes it rather than passing through: a wall pushes
/// one standing in its way along before it, and a platform rising under one in the air (gravity
/// 0) lifts it on its top.
#[test]
fn kinematic_bodies_push_characters() {
    let mut world = World::default();
    floor(&mut world);
    let pusher = platform(
        &mut world,
        Vec2::new(-2.0, 1.0),
        Vec2::new(0.5, 2.0),
        Vec2::new(2.0, 0.0),
    );
    let pushed = character(&mut world, Vec2::new(0.0, ON_FLOOR));
    step(&mut world, 64);
    let face = at(&world, pusher).x + 0.25;
    let went = at(&world, pushed);
    assert!(face > -0.1, "the wall went on: {face}");
    assert!(
        went.x > face + 0.5 - 0.03,
        "before it: {went}, its face at {face}"
    );
    assert!(!controller(&world, pushed).crushed, "pushed freely");
    let mut world = World::default();
    let lift = platform(
        &mut world,
        Vec2::ZERO,
        Vec2::new(4.0, 0.5),
        Vec2::new(0.0, 2.0),
    );
    let floating = character(&mut world, Vec2::new(0.0, 3.0));
    world
        .get_mut::<CharacterController2D>(floating)
        .expect("alive")
        .gravity = 0.0;
    step(&mut world, 96);
    let top = at(&world, lift).y + 0.25;
    let went = at(&world, floating);
    assert!(top > 3.0, "the lift went on: {top}");
    assert!(
        went.y - 1.0 > top - 0.03,
        "on its top: {went}, its top at {top}"
    );
    assert!(!controller(&world, floating).crushed, "lifted freely");
}

/// A kinematic wall pushing a character into a static wall crushes it between them. Pushed clear
/// of the static wall, it isn't.
#[test]
fn a_wall_pushing_a_character_into_another_crushes_it() {
    let mut world = World::default();
    floor(&mut world);
    let pusher = platform(
        &mut world,
        Vec2::new(-1.0, 1.0),
        Vec2::new(0.5, 2.0),
        Vec2::new(2.0, 0.0),
    );
    // Its face at x 2.
    wall(&mut world, Vec2::new(2.5, 1.0), Vec2::new(1.0, 2.0), 0.0);
    let pushed = character(&mut world, Vec2::new(0.0, ON_FLOOR));
    // The pusher reaches it in some 8 ticks, and has pushed it the 1.5 to the wall in 56.
    step(&mut world, 24);
    assert!(!controller(&world, pushed).crushed, "pushed clear");
    step(&mut world, 48);
    assert!(controller(&world, pushed).crushed, "pressed into the wall");
    let went = at(&world, pushed);
    assert!(
        went.is_finite() && went.x < 2.0,
        "not through the wall: {went}"
    );
    set_platform_velocity(&mut world, pusher, Vec2::ZERO);
    step(&mut world, 1);
    assert!(!controller(&world, pushed).crushed, "the pusher stopped");
}

/// A platform a game moves by its transform each tick, as a tween does, carries a character on
/// it like one moved by its velocity: grounded and where it stood. Its velocity stays 0, and its
/// transform stays exactly as the game set it.
#[test]
fn a_character_rides_a_platform_its_transform_moves() {
    let mut world = World::default();
    let carrier = platform(&mut world, Vec2::ZERO, Vec2::new(6.0, 0.5), Vec2::ZERO);
    let rider = character(&mut world, Vec2::new(0.0, ON_FLOOR + 0.25));
    step(&mut world, 8);
    let on = |world: &World| at(world, rider) - at(world, carrier);
    let stood = on(&world);
    let dt = Tick::DT.as_secs_f64();
    for velocity in [DVec2::new(1.5, 0.0), DVec2::new(0.0, 2.0)] {
        for _ in 0..64 {
            let set = world.get_mut::<Transform>(carrier).expect("alive");
            set.translation += (velocity * dt).extend(0.0);
            let want = set.translation;
            step(&mut world, 1);
            assert_eq!(transform(&world, carrier).translation, want);
            let body = world.get::<RigidBody2D>(carrier).expect("alive");
            assert_eq!(body.velocity, Vec2::ZERO);
            assert!(controller(&world, rider).grounded, "going {velocity}");
        }
        let held = on(&world);
        assert!(held.abs_diff_eq(stood, 0.02), "{held}, not {stood}");
    }
}

/// An entity with a controller and a `RigidBody2D`, or without a box or circle collider, isn't a
/// character, and is warned of once. The first moves as a body, the second not at all. An entity
/// given a box is a character from the next step.
#[test]
fn controllers_move_only_characters() {
    let mut world = World::default();
    floor(&mut world);
    let bodied = character(&mut world, Vec2::new(-2.0, 3.0));
    world.insert(bodied, RigidBody2D::default()).expect("alive");
    let shapeless = character(&mut world, Vec2::new(2.0, 3.0));
    world.remove::<BoxCollider2D>(shapeless).expect("alive");
    step(&mut world, 64);
    let physics = world.resource::<Physics2D>().expect("stepped");
    assert_eq!(physics.unmoved, [bodied, shapeless]);
    assert_eq!(physics.characters.linked.len(), 0);
    assert!(at(&world, bodied).y < 2.0, "fell as a body");
    assert_eq!(at(&world, shapeless).y, 3.0);
    assert!(!controller(&world, shapeless).grounded);
    world
        .insert(shapeless, BoxCollider2D::default())
        .expect("alive");
    step(&mut world, 64);
    let physics = world.resource::<Physics2D>().expect("stepped");
    assert_eq!(physics.unmoved, [bodied]);
    assert_eq!(physics.characters.linked.len(), 1);
    assert!(controller(&world, shapeless).grounded);
}

/// A world with only a character gets its 2D physics, and warns it unstepped until a layer steps
/// it.
#[test]
fn a_world_of_characters_gets_its_physics() {
    let mut world = World::default();
    character(&mut world, Vec2::new(0.0, 3.0));
    assert_eq!(
        crate::physics::unstepped(&world),
        Some("CharacterController2D")
    );
    step(&mut world, 1);
    assert!(world.resource::<Physics2D>().is_some());
    assert_eq!(crate::physics::unstepped(&world), None);
}

/// A character standing still on the floor touches it, and the floor touches the character. A
/// character in the air touches nothing. A character teleported touches what it touches there,
/// before the next step.
#[cfg(feature = "dev")]
#[test]
fn a_character_touches_its_ground_and_follows_teleports() {
    let mut world = World::default();
    let ground = floor(&mut world);
    let ledge = wall(&mut world, Vec2::new(20.0, 5.0), Vec2::new(4.0, 1.0), 0.0);
    let stander = character(&mut world, Vec2::new(0.0, ON_FLOOR));
    let flier = character(&mut world, Vec2::new(4.0, 6.0));
    world
        .get_mut::<CharacterController2D>(flier)
        .expect("alive")
        .gravity = 0.0;
    step(&mut world, 4);
    assert!(controller(&world, stander).grounded);
    let touching = |world: &World, entity| crate::physics::touching(world, entity);
    assert_eq!(touching(&world, stander), [(ground, false)]);
    assert!(touching(&world, ground).contains(&(stander, false)));
    assert_eq!(touching(&world, flier), []);
    let teleported = &mut world.get_mut::<Transform>(stander).expect("alive");
    teleported.translation = DVec3::new(20.0, 5.5 + f64::from(ON_FLOOR), 0.0);
    assert_eq!(touching(&world, stander), [(ledge, false)]);
    assert!(!touching(&world, ground).contains(&(stander, false)));
    step(&mut world, 1);
    assert_eq!(touching(&world, stander), [(ledge, false)]);
}

/// A character that lost its collider touches nothing before the next step takes it out, and
/// asking what touches it or its ground answers so.
#[cfg(feature = "dev")]
#[test]
fn a_character_without_a_collider_touches_nothing() {
    let mut world = World::default();
    let ground = floor(&mut world);
    let stander = character(&mut world, Vec2::new(0.0, ON_FLOOR));
    step(&mut world, 4);
    let touching = |world: &World, entity| crate::physics::touching(world, entity);
    assert_eq!(touching(&world, stander), [(ground, false)]);
    world.remove::<BoxCollider2D>(stander).expect("alive");
    assert_eq!(touching(&world, stander), []);
    assert!(!touching(&world, ground).contains(&(stander, false)));
    step(&mut world, 1);
    let physics = world.resource::<Physics2D>().expect("stepped");
    assert_eq!(physics.characters.linked.len(), 0);
}

/// A character whose circle gave way to a box that isn't finite keeps moving as its circle, as a
/// value that isn't finite is kept as it was.
#[test]
fn a_box_not_finite_in_place_of_a_circle_keeps_the_circle() {
    let mut world = World::default();
    floor(&mut world);
    let at_start = Transform {
        translation: DVec3::new(0.0, 3.0, 0.0),
        ..Transform::IDENTITY
    };
    let round = CircleCollider2D::default();
    let rounded = world.spawn((at_start, CharacterController2D::default(), round));
    step(&mut world, 64);
    let unfinite = BoxCollider2D {
        size: Vec2::NAN,
        ..BoxCollider2D::default()
    };
    world.insert(rounded, unfinite).expect("alive");
    world.remove::<CircleCollider2D>(rounded).expect("alive");
    step(&mut world, 4);
    assert!(controller(&world, rounded).grounded);
    let physics = world.resource::<Physics2D>().expect("stepped");
    let kept = &physics.characters.linked[0];
    assert_eq!(
        (kept.box_collider, kept.circle_collider),
        (None, Some(round))
    );
}

/// Characters walking among crates over a floor with a ramp and a step, turning back now and
/// then. The exactness tests and the reference hash step this course.
fn course(world: &mut World) -> Vec<Entity> {
    floor(world);
    ramp(world, 20.0, 1.0);
    wall(world, Vec2::new(-3.0, 0.1), Vec2::new(2.0, 0.2), 0.0);
    for i in 0..6u8 {
        let i = f32::from(i);
        crate_at(world, i * 1.2 - 3.0, 1.0 + i * 0.6, 0.0);
    }
    let mut walkers = Vec::new();
    for i in 0..4u8 {
        let i = f32::from(i);
        let walker = character(world, Vec2::new(i * 1.5 - 2.25, 3.0 + i));
        set_velocity(world, walker, Vec2::new((1.5 - i) * 1.5, 0.0));
        walkers.push(walker);
    }
    walkers
}

/// Steps `ticks` times, steering the walkers like a game's input would: each turns back every
/// second, and the first jumps whenever it stands.
fn walk(world: &mut World, walkers: &[Entity], ticks: u32) {
    for tick in 1..=ticks {
        let turn = tick % 64 == 0;
        for (i, &walker) in walkers.iter().enumerate() {
            let controller = world
                .get_mut::<CharacterController2D>(walker)
                .expect("alive");
            if turn {
                controller.velocity.x = -controller.velocity.x;
            }
            if i == 0 && controller.grounded {
                controller.velocity.y = 4.0;
            }
        }
        step(world, 1);
    }
}

/// A snapshot of a world of walking characters and crates steps bit for bit like the world it
/// came from. This holds for the snapshot restored and for a copy of it.
#[test]
fn a_snapshot_with_characters_steps_as_its_world_did() {
    let mut world = World::seeded(7);
    let walkers = course(&mut world);
    walk(&mut world, &walkers, 40);
    let snapshot = world.clone();
    walk(&mut world, &walkers, 60);
    let went = world.hash();
    let mut copy = snapshot.clone();
    walk(&mut copy, &walkers, 60);
    assert_eq!(copy.hash(), went, "a copy");
    world.clone_from(&snapshot);
    walk(&mut world, &walkers, 60);
    assert_eq!(world.hash(), went, "restored");
}

/// A world whose characters walk and push crates, saved whole to text and loaded into another
/// process's world, steps as the world it was saved from did, bit for bit.
#[test]
#[cfg(feature = "dev")]
fn a_world_saved_whole_with_characters_steps_as_it_did() {
    use crate::ecs::Saved as _;

    let mut world = World::seeded(7);
    world.register_saved::<Physics2D>().expect("saved");
    let walkers = course(&mut world);
    walk(&mut world, &walkers, 40);
    let mut text = String::new();
    world.save_whole(&mut text).expect("saved");
    let mut loaded = World::seeded(1);
    for registered in [
        loaded.register::<Transform>(),
        loaded.register::<RigidBody2D>(),
        loaded.register::<BoxCollider2D>(),
        loaded.register::<CharacterController2D>(),
        loaded.register_saved::<Physics2D>(),
    ] {
        registered.expect("registered");
    }
    let lines = (1..).zip(text.lines());
    let changes = loaded.load_whole(lines, true).expect("loaded");
    assert!(changes.is_empty(), "{changes:?}");
    assert_eq!(loaded.hash(), world.hash(), "loaded");
    let physics = loaded.resource::<Physics2D>().expect("loaded");
    assert_eq!(physics.characters.linked.len(), walkers.len());
    let saved = physics.save(&loaded).expect("saved again");
    assert!(text.contains(&saved), "it saves as it loaded");
    walk(&mut world, &walkers, 60);
    walk(&mut loaded, &walkers, 60);
    assert_eq!(loaded.hash(), world.hash(), "stepped on");
}

/// The world's hash after characters walk the course for four seconds. CI checks it on every
/// platform: a difference on only some platforms is a determinism bug, not a value to change
/// here.
#[test]
fn a_course_hashes_as_its_reference_says() {
    let mut world = World::seeded(7);
    let walkers = course(&mut world);
    walk(&mut world, &walkers, 256);
    let content = world.hash().content;
    assert_eq!(content, 0x0bc6_a575_abce_ba30, "{content:#018x}");
}

/// A tween of a kinematic lift's height carries a character on it up, as a velocity would.
#[test]
fn a_tween_of_a_lift_carries_its_rider() {
    let mut world = World::default();
    let lift = platform(&mut world, Vec2::ZERO, Vec2::new(4.0, 0.5), Vec2::ZERO);
    let rider = character(&mut world, Vec2::new(0.0, ON_FLOOR + 0.25));
    step(&mut world, 8);
    let tween = Tween::new("Transform", "translation.y", 0.0_f32, 2.0_f32, 1.0);
    world.tween(lift, tween).expect("a field of a vector");
    let mut left = 0;
    for _ in 0..80 {
        crate::step_animation(&mut world);
        step(&mut world, 1);
        left += u32::from(!controller(&world, rider).grounded);
    }
    assert_eq!(at(&world, lift).y, 2.0);
    assert_eq!(left, 0, "grounded on it");
    let on = at(&world, rider).y - at(&world, lift).y;
    assert!((on - f64::from(ON_FLOOR + 0.25)).abs() < 0.02, "{on}");
}

/// A character joined to a body moves it as a body would: here a crate hangs from a character by
/// a rope, and follows it as it walks.
#[test]
fn a_joint_holds_a_character_to_a_body() {
    let mut world = World::default();
    floor(&mut world);
    let walker = character(&mut world, Vec2::new(0.0, ON_FLOOR));
    let towed = crate_at(&mut world, -2.0, 0.5, 0.0);
    let rope = crate::Joint2D {
        body_a: Some(walker),
        body_b: Some(towed),
        kind: crate::JointKind2D::Rope,
        length: 2.5,
        ..crate::Joint2D::default()
    };
    world.spawn(rope);
    step(&mut world, 8);
    set_velocity(&mut world, walker, Vec2::new(2.0, 0.0));
    step(&mut world, 128);
    let (walked, pulled) = (at(&world, walker), at(&world, towed));
    assert!(walked.x > 3.0, "{walked}");
    assert!(
        walked.x - pulled.x < 2.6,
        "pulled along: {pulled}, {walked}"
    );
}

/// A one-way box of `size` around `at`, its top facing up, of `body_type`.
fn ledge(world: &mut World, at: Vec2, size: Vec2, body_type: BodyType) -> Entity {
    let at = Transform {
        translation: at.extend(0.0).as_dvec3(),
        ..Transform::IDENTITY
    };
    let body = RigidBody2D {
        body_type,
        ..RigidBody2D::default()
    };
    let boxed = BoxCollider2D {
        size,
        one_way: true,
        ..BoxCollider2D::default()
    };
    world.spawn((at, body, boxed))
}

/// A character jumps up through a one-way ledge, isn't grounded while inside it, and lands on its
/// top.
#[test]
fn a_character_jumps_up_through_a_one_way_ledge_and_lands_on_it() {
    let mut world = World::default();
    floor(&mut world);
    // Its top at y 2.75.
    ledge(
        &mut world,
        Vec2::new(0.0, 2.5),
        Vec2::new(4.0, 0.5),
        BodyType::Static,
    );
    let jumper = character(&mut world, Vec2::new(0.0, ON_FLOOR));
    step(&mut world, 4);
    set_velocity(&mut world, jumper, Vec2::new(0.0, 8.0));
    let mut grounded_in_air = 0;
    for _ in 0..120 {
        step(&mut world, 1);
        let y = at(&world, jumper).y;
        let controller = controller(&world, jumper);
        grounded_in_air += u32::from(controller.grounded && y > 1.5 && y < 3.7);
    }
    assert_eq!(grounded_in_air, 0, "grounded inside the ledge");
    let landed = controller(&world, jumper);
    assert!(
        landed.grounded && landed.velocity == Vec2::ZERO,
        "{landed:?}"
    );
    let y = at(&world, jumper).y;
    assert!((y - f64::from(ON_FLOOR + 2.75)).abs() < 0.03, "{y}");
}

/// A character walks through a one-way box from either side, grounded on the floor all the way.
#[test]
fn a_character_walks_through_a_one_way_box_from_either_side() {
    for side in SIDES {
        let mut world = World::default();
        floor(&mut world);
        ledge(
            &mut world,
            Vec2::new(0.0, 0.5),
            Vec2::new(1.0, 1.0),
            BodyType::Static,
        );
        let walker = character(&mut world, Vec2::new(-2.0 * side, ON_FLOOR));
        step(&mut world, 4);
        set_velocity(&mut world, walker, Vec2::new(2.0 * side, 0.0));
        let mut left = 0;
        // Two seconds.
        for _ in 0..128 {
            step(&mut world, 1);
            left += u32::from(!controller(&world, walker).grounded);
        }
        assert_eq!(left, 0, "side {side}");
        let went = at(&world, walker);
        assert!(
            (went.x - 2.0 * f64::from(side)).abs() < 0.02,
            "side {side}: {went}"
        );
        assert!(
            (went.y - f64::from(ON_FLOOR)).abs() < 0.005,
            "side {side}: {went}"
        );
    }
}

/// A character dropping through stands still no longer: it falls through the one-way ledge to the
/// floor, and physics clears `drop_through` once it's clear. Set on solid ground, it's cleared at
/// the next step, and the character stays.
#[test]
fn a_character_drops_through_a_one_way_ledge() {
    let mut world = World::default();
    floor(&mut world);
    ledge(
        &mut world,
        Vec2::new(0.0, 2.5),
        Vec2::new(4.0, 0.5),
        BodyType::Static,
    );
    let dropper = character(&mut world, Vec2::new(0.0, ON_FLOOR + 2.75));
    step(&mut world, 8);
    assert!(controller(&world, dropper).grounded);
    world
        .get_mut::<CharacterController2D>(dropper)
        .expect("alive")
        .drop_through = true;
    step(&mut world, 4);
    assert!(
        controller(&world, dropper).drop_through,
        "still near the ledge"
    );
    step(&mut world, 60);
    let landed = controller(&world, dropper);
    assert!(landed.grounded && !landed.drop_through, "{landed:?}");
    let stood = at(&world, dropper);
    assert!((stood.y - f64::from(ON_FLOOR)).abs() < 0.03, "{stood}");
    world
        .get_mut::<CharacterController2D>(dropper)
        .expect("alive")
        .drop_through = true;
    step(&mut world, 1);
    assert!(!controller(&world, dropper).drop_through);
    step(&mut world, 8);
    assert!((at(&world, dropper).y - stood.y).abs() < 0.005);
}

/// A kinematic one-way platform pushes a character only by its top: across it passes through, and
/// up it lifts the character standing in its way.
#[test]
fn a_one_way_platform_pushes_only_by_its_top() {
    let mut world = World::default();
    floor(&mut world);
    let walker = character(&mut world, Vec2::new(0.0, ON_FLOOR));
    // At the character's waist, coming from the left.
    let across = ledge(
        &mut world,
        Vec2::new(-3.0, 1.0),
        Vec2::new(1.0, 0.25),
        BodyType::Kinematic,
    );
    set_platform_velocity(&mut world, across, Vec2::new(3.0, 0.0));
    step(&mut world, 120);
    assert!(at(&world, across).x > 2.0);
    assert!(at(&world, walker).x.abs() < 1e-6, "{}", at(&world, walker));
    // Its top just under the floor's, rising under the character.
    let lift = ledge(
        &mut world,
        Vec2::new(0.0, -0.2),
        Vec2::new(2.0, 0.25),
        BodyType::Kinematic,
    );
    set_platform_velocity(&mut world, lift, Vec2::new(0.0, 1.0));
    step(&mut world, 120);
    let lifted = at(&world, walker).y - at(&world, lift).y;
    assert!(
        (lifted - f64::from(ON_FLOOR + 0.125)).abs() < 0.03,
        "{lifted}"
    );
    assert!(controller(&world, walker).grounded);
}

/// A crate dropped onto a one-way ledge rests on it, and one thrown up from below passes through
/// and lands on its top. A snapshot taken while one is inside steps as its world did.
#[test]
fn dynamic_bodies_pass_up_through_a_one_way_ledge_and_rest_on_it() {
    let mut world = World::seeded(3);
    floor(&mut world);
    ledge(
        &mut world,
        Vec2::new(0.0, 2.5),
        Vec2::new(6.0, 0.5),
        BodyType::Static,
    );
    let dropped = crate_at(&mut world, -2.0, 5.0, 0.0);
    let thrown = crate_at(&mut world, 2.0, 0.5, 0.0);
    world
        .get_mut::<RigidBody2D>(thrown)
        .expect("alive")
        .velocity = Vec2::new(0.0, 9.0);
    // Inside the ledge.
    step(&mut world, 16);
    let inside = at(&world, thrown).y;
    assert!(inside > 2.0 && inside < 3.5, "{inside}");
    let snapshot = world.clone();
    step(&mut world, 180);
    for (crate_, name) in [(dropped, "dropped"), (thrown, "thrown")] {
        let rested = at(&world, crate_).y;
        assert!((rested - 3.25).abs() < 0.05, "{name}: {rested}");
    }
    let mut copy = snapshot;
    step(&mut copy, 180);
    assert_eq!(copy.hash(), world.hash());
}

/// A 2D character with a negative circle radius clamps its radius non-negative and steps cleanly.
#[test]
fn a_character_with_negative_circle_radius_steps_without_panicking() {
    let mut world = World::default();
    floor(&mut world);
    let walker = world.spawn((
        Transform::from_translation(DVec3::new(0.0, 1.0, 0.0)),
        CharacterController2D::default(),
        CircleCollider2D {
            radius: -1.0,
            ..CircleCollider2D::default()
        },
    ));
    step(&mut world, 16);
    assert!(transform(&world, walker).translation.is_finite());
}
