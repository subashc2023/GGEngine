//! 3D characters, tested for slopes, steps, platforms, pushing and determinism.

use gg_core::math::{libm, to_radians};
use gg_world::WorldInternal;

use super::super::BoxCollider3D;
use super::super::tests::{crate_at, floor, step, transform};
use super::*;
use crate::{BodyType, Tick, WorldPhysics};

/// A character with the default capsule, 2 units tall and 0.5 in radius, its middle at `at`.
pub(in super::super) fn character(world: &mut World, at: Vec3) -> Entity {
    let at = Transform {
        translation: at.as_dvec3(),
        ..Transform::IDENTITY
    };
    let moved = (at, CharacterController3D::default());
    world.spawn((moved.0, moved.1, CapsuleCollider3D::default()))
}

/// A static box of `size` around `at`, turned by `rotation`.
pub(in super::super) fn wall(world: &mut World, at: Vec3, size: Vec3, rotation: Quat) -> Entity {
    let at = Transform {
        translation: at.as_dvec3(),
        rotation,
        ..Transform::IDENTITY
    };
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let boxed = BoxCollider3D {
        size,
        ..BoxCollider3D::default()
    };
    world.spawn((at, body, boxed))
}

fn controller(world: &World, entity: Entity) -> CharacterController3D {
    *world
        .get::<CharacterController3D>(entity)
        .expect("alive, with one")
}

fn set_velocity(world: &mut World, entity: Entity, velocity: Vec3) {
    let controller = world
        .get_mut::<CharacterController3D>(entity)
        .expect("alive");
    controller.velocity = velocity;
}

/// Where a character's middle rests on the floor's top, at y 0.5: its half height above, plus
/// the controller's gap, a hundredth of its height.
const ON_FLOOR: f32 = 0.5 + 1.0 + 0.02;

/// A character walking on flat ground goes its whole way each step, even where the floor's
/// normal rounds to straight up.
///
/// Here the cast that walks it hits the floor with the normal (0, 1 - 2^-53, 0). rapier 0.36's
/// controller takes the step's level part for a slide down a slope too gentle to slide on, and
/// drops it: the character went 2 mm of its 4.7 cm (rapier's issue 1019). The place and the
/// velocity are a networked test's steered fox's, whose client then parted from its server.
#[test]
fn a_character_walks_its_whole_way_where_the_floor_s_normal_rounds_to_straight_up() {
    let mut world = World::default();
    let at = Transform {
        translation: DVec3::new(0.0, -0.5, 0.0),
        scale: Vec3::new(16.0, 1.0, 16.0),
        ..Transform::IDENTITY
    };
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    world.spawn((at, body, BoxCollider3D::default()));
    let capsule = CapsuleCollider3D {
        height: 1.0,
        radius: 0.35,
        friction: 0.0,
        ..CapsuleCollider3D::default()
    };
    let start = DVec3::new(0.10435474512204644, 0.510099999999993, 2.036183866424652);
    let standing = CharacterController3D {
        grounded: true,
        ..CharacterController3D::default()
    };
    let at = Transform {
        translation: start,
        ..Transform::IDENTITY
    };
    let walker = world.spawn((at, capsule, standing));
    // A still step first, so rapier's queries hold the floor.
    step(&mut world, 1);
    assert_eq!(transform(&world, walker).translation, start);
    let velocity = Vec3::new(0.10601522, 0.0, 2.998126);
    set_velocity(&mut world, walker, velocity);
    step(&mut world, 1);
    let went = transform(&world, walker).translation - start;
    let way = (velocity * Tick::DT.as_secs_f32()).as_dvec3();
    assert!(went.distance(way) < 1e-6, "{went}, not {way}");
}

/// A character falls, lands grounded with its fall stopped, and walks at exactly its velocity.
/// Stopped, it stays put, its components unchanged from step to step.
#[test]
fn a_character_falls_lands_walks_and_stands() {
    let mut world = World::default();
    floor(&mut world);
    let walker = character(&mut world, Vec3::new(0.0, 4.0, 0.0));
    step(&mut world, 16);
    let falling = controller(&world, walker);
    assert!(
        !falling.grounded && falling.velocity.y < -2.0,
        "{falling:?}"
    );
    assert!(transform(&world, walker).translation.y < 4.0);
    step(&mut world, 64);
    let landed = controller(&world, walker);
    assert!(landed.grounded, "{landed:?}");
    assert_eq!(landed.velocity, Vec3::ZERO);
    let at = transform(&world, walker).translation;
    assert!((at.y - f64::from(ON_FLOOR)).abs() < 0.02, "{at}");
    set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, -1.0));
    step(&mut world, 64);
    let walked = transform(&world, walker).translation;
    let want = DVec3::new(at.x + 2.0, walked.y, at.z - 1.0);
    assert!(walked.distance(want) < 1e-9, "{walked}, not {want}");
    assert!((walked.y - at.y).abs() < 0.005, "{walked}");
    assert!(controller(&world, walker).grounded);
    assert_eq!(
        controller(&world, walker).velocity,
        Vec3::new(2.0, 0.0, -1.0)
    );
    set_velocity(&mut world, walker, Vec3::ZERO);
    step(&mut world, 8);
    world.advance();
    let tick = world.change_tick();
    let stood = transform(&world, walker);
    step(&mut world, 8);
    assert_eq!(transform(&world, walker), stood);
    let mut tables = world.tables().iter();
    let table = tables.find(|table| table.entities().contains(&walker));
    let table = table.expect("in a table");
    let row = table.entities().iter().position(|&it| it == walker);
    let row = row.expect("a row");
    for id in [
        world.component::<Transform>(),
        world.component::<CharacterController3D>(),
    ] {
        let changed = table.changed(id.expect("registered")).expect("a column");
        assert!(changed.row(row) < tick, "{} {tick}", changed.row(row));
    }
}

/// A character standing still on the floor touches it, and the floor touches the character.
///
/// The tool API's `touching` tells so, though the character moves by nothing and so hits
/// nothing. A character in the air touches nothing.
#[cfg(feature = "dev")]
#[test]
fn a_character_standing_still_touches_its_ground() {
    let mut world = World::default();
    let ground = floor(&mut world);
    let stander = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
    let flier = character(&mut world, Vec3::new(4.0, 6.0, 0.0));
    step(&mut world, 4);
    assert!(controller(&world, stander).grounded);
    assert_eq!(controller(&world, stander).velocity, Vec3::ZERO);
    let touching = |entity| crate::physics::touching(&world, entity);
    assert_eq!(touching(stander), [(ground, false)]);
    assert!(touching(ground).contains(&(stander, false)));
    assert_eq!(touching(flier), []);
}

/// A character that lost its capsule touches nothing before the next step takes it out, and
/// asking what touches its ground answers so.
#[cfg(feature = "dev")]
#[test]
fn a_character_without_a_capsule_touches_nothing() {
    let mut world = World::default();
    let ground = floor(&mut world);
    let stander = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
    step(&mut world, 4);
    let touching = |world: &World, entity| crate::physics::touching(world, entity);
    assert_eq!(touching(&world, stander), [(ground, false)]);
    world.remove::<CapsuleCollider3D>(stander).expect("alive");
    assert_eq!(touching(&world, stander), []);
    assert!(!touching(&world, ground).contains(&(stander, false)));
    step(&mut world, 1);
    let physics = world.resource::<Physics3D>().expect("stepped");
    assert_eq!(physics.characters.linked.len(), 0);
}

/// `touching` right after a teleport shows what a body or a character touches where it is
/// now, before the next step. What they touched before reads them no longer.
#[cfg(feature = "dev")]
#[test]
fn touching_follows_teleports_before_the_next_step() {
    let mut world = World::default();
    let ground = floor(&mut world);
    let ledge = wall(
        &mut world,
        Vec3::new(10.0, 0.0, 0.0),
        Vec3::new(4.0, 1.0, 4.0),
        Quat::IDENTITY,
    );
    let stander = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
    let dropped = crate_at(&mut world, Vec3::new(3.0, 1.0, 0.0), Quat::IDENTITY);
    step(&mut world, 30);
    let touching = |world: &World, entity| crate::physics::touching(world, entity);
    assert_eq!(touching(&world, stander), [(ground, false)]);
    assert_eq!(touching(&world, dropped), [(ground, false)]);
    let teleport = |world: &mut World, entity, at: Vec3| {
        let to = &mut world
            .get_mut::<Transform>(entity)
            .expect("alive")
            .translation;
        *to = at.as_dvec3();
    };
    teleport(&mut world, stander, Vec3::new(9.0, ON_FLOOR, -1.0));
    teleport(&mut world, dropped, Vec3::new(11.0, 1.0, 1.0));
    assert_eq!(touching(&world, stander), [(ledge, false)]);
    assert_eq!(touching(&world, dropped), [(ledge, false)]);
    // In ID order, which an unseeded world draws at random.
    let mut on_ledge = [(stander, false), (dropped, false)];
    on_ledge.sort_by_key(|&(it, _)| world.id(it));
    assert_eq!(touching(&world, ledge), on_ledge);
    assert_eq!(touching(&world, ground), []);
    step(&mut world, 1);
    assert_eq!(touching(&world, stander), [(ledge, false)]);
    assert_eq!(touching(&world, dropped), [(ledge, false)]);
}

/// `touching` right after a scale or collider edit shows what a body or a character touches
/// with its colliders as its components now make them, before the next step.
#[cfg(feature = "dev")]
#[test]
fn touching_follows_resizes_before_the_next_step() {
    let mut world = World::default();
    let ground = floor(&mut world);
    let ceiling = wall(
        &mut world,
        Vec3::new(0.0, 6.0, 0.0),
        Vec3::new(20.0, 1.0, 20.0),
        Quat::IDENTITY,
    );
    let stander = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
    let dropped = crate_at(&mut world, Vec3::new(3.0, 1.0, 0.0), Quat::IDENTITY);
    step(&mut world, 30);
    let touching = |world: &World, entity| crate::physics::touching(world, entity);
    assert_eq!(touching(&world, stander), [(ground, false)]);
    assert_eq!(touching(&world, dropped), [(ground, false)]);
    // Each grown to reach the ceiling: the character by its capsule, the box by its scale.
    world
        .get_mut::<CapsuleCollider3D>(stander)
        .expect("alive")
        .height = 9.0;
    world.get_mut::<Transform>(dropped).expect("alive").scale = Vec3::new(1.0, 10.0, 1.0);
    let mut both = [(ground, false), (ceiling, false)];
    both.sort_by_key(|&(it, _)| world.id(it));
    assert_eq!(touching(&world, stander), both);
    assert_eq!(touching(&world, dropped), both);
    let mut under = [(stander, false), (dropped, false)];
    under.sort_by_key(|&(it, _)| world.id(it));
    assert_eq!(touching(&world, ceiling), under);
    // Each shrunk to hang clear of the floor.
    world
        .get_mut::<CapsuleCollider3D>(stander)
        .expect("alive")
        .height = 0.5;
    world.get_mut::<Transform>(dropped).expect("alive").scale = Vec3::ONE;
    let shrunk = &mut world.get_mut::<BoxCollider3D>(dropped).expect("alive").size;
    *shrunk = Vec3::splat(0.1);
    assert_eq!(touching(&world, stander), []);
    assert_eq!(touching(&world, dropped), []);
    assert_eq!(touching(&world, ground), []);
}

/// A character walking into a wall at a slant slides along it by the part of its velocity
/// along the wall, and no farther into it than its capsule allows.
#[test]
fn a_character_slides_along_walls() {
    let mut world = World::default();
    floor(&mut world);
    // Its face at x 1.5.
    wall(
        &mut world,
        Vec3::new(2.0, 2.0, 0.0),
        Vec3::new(1.0, 3.0, 10.0),
        Quat::IDENTITY,
    );
    let walker = character(&mut world, Vec3::new(0.0, ON_FLOOR, -1.5));
    step(&mut world, 4);
    set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 2.0));
    step(&mut world, 64);
    let at = transform(&world, walker).translation;
    // Against the wall, its radius and the gap from it.
    assert!((at.x - 0.98).abs() < 0.03, "{at}");
    assert!(at.z > 0.0, "slid along: {at}");
}

/// A character walking into a corner sharper than square slides into it and stays there,
/// still, rather than jittering from one wall to the other.
#[test]
fn a_character_walking_into_a_corner_stays_still_there() {
    let mut world = World::default();
    floor(&mut world);
    // Two walls 60 degrees apart, their middles meeting at x 3, opening toward -X.
    for degrees in [30.0_f32, -30.0] {
        let turn = Quat::from_rotation_y(to_radians(degrees));
        let middle = Vec3::new(3.0, 2.0, 0.0) - turn * Vec3::new(3.0, 0.0, 0.0);
        wall(&mut world, middle, Vec3::new(6.0, 3.0, 0.5), turn);
    }
    let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR, 0.0));
    step(&mut world, 4);
    set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.3));
    // Into the corner, at x 1.46, in about 80 ticks.
    step(&mut world, 128);
    let stood = transform(&world, walker).translation;
    assert!(stood.x > 1.3, "in the corner: {stood}");
    for _ in 0..16 {
        step(&mut world, 1);
        let at = transform(&world, walker).translation;
        assert!(at.distance(stood) < 1e-3, "{at}, not {stood}");
    }
}

/// A character walking at a slant into a slope too steep to climb slides along its foot,
/// level, at the part of its velocity along it. It climbs one nearly upright no more.
#[test]
fn a_character_slides_level_along_a_slope_too_steep_to_climb() {
    for degrees in [60.0, 85.0] {
        let mut world = World::default();
        floor(&mut world);
        // A ramp rising along +X, its top face's low edge at x 0 on the floor's top.
        let angle = to_radians(degrees);
        let (sin, cos) = libm::sincosf(angle);
        let length = 6.0;
        let middle = Vec3::new(
            length * 0.5 * cos + 0.1 * sin,
            0.5 + length * 0.5 * sin - 0.1 * cos,
            0.0,
        );
        let size = Vec3::new(length, 0.2, 10.0);
        wall(&mut world, middle, size, Quat::from_rotation_z(angle));
        let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR, -3.0));
        step(&mut world, 4);
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 2.0));
        // At its foot, at x -0.3 for 60 degrees, in about 22 ticks.
        step(&mut world, 32);
        let reached = transform(&world, walker).translation;
        step(&mut world, 64);
        let went = transform(&world, walker).translation - reached;
        assert!(
            went.abs_diff_eq(DVec3::new(0.0, 0.0, 2.0), 0.005),
            "two units along a {degrees} degree slope, level: {went}"
        );
    }
}

/// A character walks through a sensor and through a wall in a group its capsule's filter
/// leaves out. It stops at a wall it meets. The sensor finds it (overlap starting, stopping).
/// Casts pass through only the sensor.
#[test]
fn a_character_walks_through_sensors_and_what_its_groups_dont_meet() {
    let mut world = World::default();
    floor(&mut world);
    let size = Vec3::new(1.0, 3.0, 4.0);
    let sensor = wall(&mut world, Vec3::new(-2.0, 2.0, 0.0), size, Quat::IDENTITY);
    world
        .get_mut::<BoxCollider3D>(sensor)
        .expect("alive")
        .sensor = true;
    let apart = wall(&mut world, Vec3::new(0.0, 2.0, 0.0), size, Quat::IDENTITY);
    world
        .get_mut::<BoxCollider3D>(apart)
        .expect("alive")
        .membership = 2;
    // Its face at x 2.5.
    wall(&mut world, Vec3::new(3.0, 2.0, 0.0), size, Quat::IDENTITY);
    let walker = character(&mut world, Vec3::new(-4.0, ON_FLOOR, 0.0));
    world
        .get_mut::<CapsuleCollider3D>(walker)
        .expect("alive")
        .filter = !2;
    step(&mut world, 4);
    let ray = crate::Ray::new(DVec3::new(-4.9, 1.5, 0.0), Vec3::X).excluding(walker);
    assert_eq!(world.cast_ray(ray).map(|hit| hit.entity), Some(apart));
    set_velocity(&mut world, walker, Vec3::new(3.0, 0.0, 0.0));
    let mut found = Vec::new();
    for _ in 0..192 {
        step(&mut world, 1);
        found.extend(world.contact_events());
    }
    let at = transform(&world, walker).translation;
    // Against the last wall, its radius and the gap from it.
    assert!((at.x - 1.98).abs() < 0.03, "{at}");
    let overlaps: Vec<_> = found
        .iter()
        .map(|event| {
            (
                event.contact.other(walker),
                event.contact.sensor,
                event.started,
            )
        })
        .collect();
    assert_eq!(
        overlaps,
        [(Some(sensor), true, true), (Some(sensor), true, false)]
    );
}

/// A character climbs a slope gentler than its `max_slope`. It doesn't climb a steeper one,
/// and slides along it at its foot.
#[test]
fn a_character_climbs_slopes_up_to_its_limit() {
    let mut world = World::default();
    floor(&mut world);
    // Ramps rising along +X from the floor, at 20 and 60 degrees, in lanes along Z.
    for (z, degrees) in [(-2.5_f32, 20.0_f32), (2.5, 60.0)] {
        let angle = to_radians(degrees);
        let (sin, cos) = libm::sincosf(angle);
        let length = 6.0;
        // Its top face's low edge at x 0 on the floor's top.
        let middle = Vec3::new(
            length * 0.5 * cos + 0.1 * sin,
            0.5 + length * 0.5 * sin - 0.1 * cos,
            z,
        );
        let size = Vec3::new(length, 0.2, 3.0);
        wall(&mut world, middle, size, Quat::from_rotation_z(angle));
    }
    let gentle = character(&mut world, Vec3::new(-1.5, ON_FLOOR, -2.5));
    let steep = character(&mut world, Vec3::new(-1.5, ON_FLOOR, 2.5));
    step(&mut world, 4);
    for walker in [gentle, steep] {
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
    }
    step(&mut world, 96);
    let climbed = transform(&world, gentle).translation;
    assert!(
        climbed.y > f64::from(ON_FLOOR + 0.4),
        "up the gentle slope: {climbed}"
    );
    let stopped = transform(&world, steep).translation;
    assert!(
        stopped.y < f64::from(ON_FLOOR + 0.3),
        "at the steep slope's foot: {stopped}"
    );
    assert!(stopped.x < 0.5, "{stopped}");
}

/// A static ramp 6 long and 3 wide, rising from x 0 toward `side` at `degrees`, its top face's
/// low edge on the floor's top.
fn ramp(world: &mut World, degrees: f32, side: f32) -> Entity {
    let angle = to_radians(degrees);
    let (sin, cos) = libm::sincosf(angle);
    let length = 6.0;
    let middle = Vec3::new(
        (length * 0.5 * cos + 0.1 * sin) * side,
        0.5 + length * 0.5 * sin - 0.1 * cos,
        0.0,
    );
    let size = Vec3::new(length, 0.2, 3.0);
    wall(world, middle, size, Quat::from_rotation_z(angle * side))
}

/// A character on a slope too steep to climb slides down it and stands nowhere on it, so it
/// can't jump from it. It stands again at its foot.
#[test]
fn a_character_slides_down_a_slope_too_steep_to_stand_on() {
    let mut world = World::default();
    floor(&mut world);
    ramp(&mut world, 60.0, 1.0);
    // Over the ramp where its face is 2.6 above the floor.
    let slider = character(&mut world, Vec3::new(1.5, 5.0, 0.0));
    let mut stood = 0;
    for _ in 0..128 {
        step(&mut world, 1);
        let on_it = transform(&world, slider).translation.y > f64::from(ON_FLOOR) + 0.1;
        stood += u32::from(on_it && controller(&world, slider).grounded);
    }
    assert_eq!(stood, 0, "ticks standing on the slope");
    let at = transform(&world, slider).translation;
    assert!(controller(&world, slider).grounded, "{at}");
    assert!(
        (at.y - f64::from(ON_FLOOR)).abs() < 0.03 && at.x < 0.0,
        "at its foot: {at}"
    );
}

/// A character that stops past a ledge's edge stands on the edge and stays, though it touches
/// the edge at a slant steeper than it climbs: the top beside the edge is level.
#[test]
fn a_character_stands_where_it_stops_past_a_ledge() {
    let mut world = World::default();
    floor(&mut world);
    // A ledge a unit high, its edge at x 0.
    let size = Vec3::new(4.0, 1.0, 3.0);
    wall(&mut world, Vec3::new(-2.0, 1.0, 0.0), size, Quat::IDENTITY);
    let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR + 1.0, 0.0));
    step(&mut world, 4);
    set_velocity(&mut world, walker, Vec3::new(1.0, 0.0, 0.0));
    // Until its middle is 0.4 past the edge, which it then touches 50 degrees from up.
    for _ in 0..128 {
        if transform(&world, walker).translation.x >= 0.4 {
            break;
        }
        step(&mut world, 1);
    }
    set_velocity(&mut world, walker, Vec3::ZERO);
    step(&mut world, 1);
    let at = transform(&world, walker).translation;
    assert!(at.x >= 0.4 && at.y > f64::from(ON_FLOOR) + 0.5, "{at}");
    step(&mut world, 32);
    assert!(controller(&world, walker).grounded);
    assert_eq!(transform(&world, walker).translation, at);
}

/// A character falling into a cleft between slopes too steep to climb stands where they wedge
/// it, still, its fall stopped.
#[test]
fn a_character_wedged_in_a_cleft_stands_there() {
    let mut world = World::default();
    floor(&mut world);
    // A cleft 60 degrees wide at x 0, too narrow for the character to reach the floor.
    ramp(&mut world, 60.0, 1.0);
    ramp(&mut world, 60.0, -1.0);
    let wedged = character(&mut world, Vec3::new(0.0, 5.0, 0.0));
    step(&mut world, 96);
    let held = controller(&world, wedged);
    assert!(held.grounded && held.velocity == Vec3::ZERO, "{held:?}");
    let at = transform(&world, wedged).translation;
    // Its lower sphere's middle 1.04 above the cleft's foot, the floor out of reach below.
    assert!(at.y > f64::from(ON_FLOOR) + 0.3, "{at}");
    step(&mut world, 16);
    assert_eq!(transform(&world, wedged).translation, at);
}

/// A character that climbs no slope at all, `max_slope` 0, still walks its whole way on flat
/// ground.
#[test]
fn a_character_climbing_no_slope_walks_on_flat_ground() {
    let mut world = World::default();
    floor(&mut world);
    let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR, 0.0));
    let held = world
        .get_mut::<CharacterController3D>(walker)
        .expect("alive");
    held.max_slope = 0.0;
    step(&mut world, 4);
    let at = transform(&world, walker).translation;
    set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
    step(&mut world, 64);
    let walked = transform(&world, walker).translation;
    let want = DVec3::new(at.x + 2.0, walked.y, at.z);
    assert!(walked.distance(want) < 1e-9, "{walked}, not {want}");
    assert!((walked.y - at.y).abs() < 0.005, "{walked}");
    assert!(controller(&world, walker).grounded);
}

/// A character walking from the floor onto a ramp of 5 degrees keeps going each tick, across
/// the fold where they meet and up the ramp.
#[test]
fn a_character_walks_across_a_shallow_fold() {
    let mut world = World::default();
    floor(&mut world);
    // Rising along +X, its top face's low edge at x 0 on the floor's top.
    let angle = to_radians(5.0);
    let (sin, cos) = libm::sincosf(angle);
    let length = 6.0;
    let middle = Vec3::new(
        length * 0.5 * cos + 0.1 * sin,
        0.5 + length * 0.5 * sin - 0.1 * cos,
        0.0,
    );
    let size = Vec3::new(length, 0.2, 3.0);
    wall(&mut world, middle, size, Quat::from_rotation_z(angle));
    let walker = character(&mut world, Vec3::new(-1.5, ON_FLOOR, 0.0));
    step(&mut world, 4);
    set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
    let mut least = f64::INFINITY;
    for _ in 0..96 {
        let was = transform(&world, walker).translation;
        step(&mut world, 1);
        least = least.min(transform(&world, walker).translation.x - was.x);
    }
    // Up the ramp, the slope and gravity take about 1.5% of a tick's walk across.
    let full = 2.0 * Tick::DT.as_secs_f64();
    assert!(least > 0.95 * full, "{least} of {full} in a tick");
    assert!(transform(&world, walker).translation.y > f64::from(ON_FLOOR) + 0.1);
}

/// A character climbs a step within its `step_height`, not a higher one, and walks off its
/// edge grounded throughout. Down a slope it keeps to the ground within its `snap`; one that
/// doesn't snap leaves it.
#[test]
fn a_character_climbs_steps_and_keeps_to_the_ground() {
    let mut world = World::default();
    floor(&mut world);
    // Steps 0.2 and 0.5 high, from x 1 to 2.5, in lanes along Z.
    wall(
        &mut world,
        Vec3::new(1.75, 0.6, -2.5),
        Vec3::new(1.5, 0.2, 3.0),
        Quat::IDENTITY,
    );
    wall(
        &mut world,
        Vec3::new(1.75, 0.75, 2.5),
        Vec3::new(1.5, 0.5, 3.0),
        Quat::IDENTITY,
    );
    let low = character(&mut world, Vec3::new(-1.0, ON_FLOOR, -2.5));
    let high = character(&mut world, Vec3::new(-1.0, ON_FLOOR, 2.5));
    step(&mut world, 4);
    for walker in [low, high] {
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
    }
    step(&mut world, 96);
    let up = transform(&world, low).translation;
    assert!(
        (up.y - f64::from(ON_FLOOR + 0.2)).abs() < 0.03 && up.x > 1.2,
        "on the step: {up}"
    );
    let held = transform(&world, high).translation;
    assert!(
        (held.y - f64::from(ON_FLOOR)).abs() < 0.03 && held.x < 0.6,
        "at its foot: {held}"
    );
    // Off the low step's far edge, at x 2.5, down to the floor: grounded throughout.
    let mut left = 0;
    for _ in 0..64 {
        step(&mut world, 1);
        left += u32::from(!controller(&world, low).grounded);
    }
    let down = transform(&world, low).translation;
    assert!(
        down.x > 3.0 && (down.y - f64::from(ON_FLOOR)).abs() < 0.03,
        "off the step: {down}"
    );
    assert_eq!(left, 0, "kept to the ground");
    // A 30 degree slope falls away faster than gravity takes a character down at first.
    let mut world = World::default();
    floor(&mut world);
    let angle = to_radians(30.0);
    let (sin, cos) = libm::sincosf(angle);
    let length = 6.0;
    let middle = Vec3::new(
        -length * 0.5 * cos - 0.1 * sin,
        0.5 + length * 0.5 * sin - 0.1 * cos,
        0.0,
    );
    let size = Vec3::new(length, 0.2, 4.0);
    wall(&mut world, middle, size, Quat::from_rotation_z(-angle));
    let snapping = character(&mut world, Vec3::new(-4.0, 5.0, -1.0));
    let unsnapped = character(&mut world, Vec3::new(-4.0, 5.0, 1.0));
    let held = world
        .get_mut::<CharacterController3D>(unsnapped)
        .expect("alive");
    held.snap = 0.0;
    step(&mut world, 64);
    let mut left = [0, 0];
    for walker in [snapping, unsnapped] {
        assert!(controller(&world, walker).grounded, "on the slope");
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
    }
    for _ in 0..32 {
        step(&mut world, 1);
        for (left, walker) in left.iter_mut().zip([snapping, unsnapped]) {
            *left += u32::from(!controller(&world, walker).grounded);
        }
    }
    assert!(left[0] == 0 && left[1] > 0, "ticks off the slope: {left:?}");
}

/// A character that jumps as it walks down a slope leaves with its jump's whole speed: the snap
/// that keeps it to the slope takes none of the rise.
#[test]
fn a_character_jumping_down_a_slope_keeps_its_jump() {
    let mut world = World::default();
    floor(&mut world);
    let angle = to_radians(30.0);
    let (sin, cos) = libm::sincosf(angle);
    let length = 6.0;
    let middle = Vec3::new(
        -length * 0.5 * cos - 0.1 * sin,
        0.5 + length * 0.5 * sin - 0.1 * cos,
        0.0,
    );
    let size = Vec3::new(length, 0.2, 4.0);
    wall(&mut world, middle, size, Quat::from_rotation_z(-angle));
    let jumper = character(&mut world, Vec3::new(-4.0, 5.0, 0.0));
    step(&mut world, 64);
    set_velocity(&mut world, jumper, Vec3::new(2.0, 0.0, 0.0));
    step(&mut world, 8);
    assert!(
        controller(&world, jumper).grounded,
        "walking down the slope"
    );
    set_velocity(&mut world, jumper, Vec3::new(2.0, 6.0, 0.0));
    step(&mut world, 1);
    let rising = controller(&world, jumper);
    // Less only the tick's gravity, 0.15.
    assert!(!rising.grounded && rising.velocity.y > 5.8, "{rising:?}");
}

/// A character given an upward velocity leaves the ground, slows, and lands where it left; one
/// rising into a ceiling stops rising there.
#[test]
fn a_character_jumps_and_lands_and_stops_under_ceilings() {
    let mut world = World::default();
    floor(&mut world);
    let jumper = character(&mut world, Vec3::new(-2.0, ON_FLOOR, 0.0));
    // Its bottom face at y 3.5.
    wall(
        &mut world,
        Vec3::new(2.0, 4.0, 0.0),
        Vec3::new(2.0, 1.0, 2.0),
        Quat::IDENTITY,
    );
    let under = character(&mut world, Vec3::new(2.0, ON_FLOOR, 0.0));
    step(&mut world, 4);
    for walker in [jumper, under] {
        set_velocity(&mut world, walker, Vec3::new(0.0, 6.0, 0.0));
    }
    step(&mut world, 8);
    let rising = controller(&world, jumper);
    assert!(!rising.grounded && rising.velocity.y > 4.0 && rising.velocity.y < 6.0);
    assert!(transform(&world, jumper).translation.y > f64::from(ON_FLOOR + 0.4));
    // The character's head is a unit above its middle. It stops just shy of y 3.5.
    let mut highest = transform(&world, under).translation.y;
    for _ in 0..96 {
        step(&mut world, 1);
        highest = highest.max(transform(&world, under).translation.y);
    }
    assert!(
        (2.45..2.5).contains(&highest),
        "under the ceiling: {highest}"
    );
    assert!(controller(&world, under).grounded);
    let landed = controller(&world, jumper);
    assert!(
        landed.grounded && landed.velocity == Vec3::ZERO,
        "{landed:?}"
    );
    let at = transform(&world, jumper).translation;
    assert!(
        (at.y - f64::from(ON_FLOOR)).abs() < 0.03 && (at.x + 2.0).abs() < 1e-9,
        "{at}"
    );
}

/// A character that jumps into a ceiling as it walks goes its whole way across while it rises
/// into the ceiling and slides along it.
#[test]
fn a_character_jumping_into_a_ceiling_keeps_its_walk() {
    let mut world = World::default();
    floor(&mut world);
    // Its bottom face 0.3 above the character's head, scaled as the floor is.
    let at = Transform {
        translation: DVec3::new(0.0, f64::from(ON_FLOOR) + 1.8, 0.0),
        scale: Vec3::new(10.0, 1.0, 10.0),
        ..Transform::IDENTITY
    };
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    world.spawn((at, body, BoxCollider3D::default()));
    let jumper = character(&mut world, Vec3::new(-2.0, ON_FLOOR, 0.0));
    step(&mut world, 4);
    let at = transform(&world, jumper).translation;
    // At the ceiling in about 4 ticks.
    set_velocity(&mut world, jumper, Vec3::new(2.0, 6.0, 0.0));
    let mut highest = 0.0_f64;
    for _ in 0..16 {
        step(&mut world, 1);
        highest = highest.max(transform(&world, jumper).translation.y - at.y);
    }
    assert!(highest > 0.25, "up to the ceiling: {highest}");
    let went = transform(&world, jumper).translation - at;
    assert!(
        went.abs_diff_eq(DVec3::new(0.5, went.y, 0.0), 1e-6),
        "{went}"
    );
}

#[test]
fn a_character_pushes_dynamic_bodies() {
    let mut world = World::default();
    floor(&mut world);
    let pushed = crate_at(&mut world, Vec3::new(1.5, 1.0, 0.0), Quat::IDENTITY);
    let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR, 0.0));
    step(&mut world, 16);
    set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
    step(&mut world, 96);
    let moved = transform(&world, pushed).translation;
    assert!(moved.x > 2.0, "pushed: {moved}");
    assert!(transform(&world, walker).translation.x > 1.0);
}

/// A kinematic box of `size` around `at`, going at `velocity`.
fn platform(world: &mut World, at: Vec3, size: Vec3, velocity: Vec3) -> Entity {
    let at = Transform {
        translation: at.as_dvec3(),
        ..Transform::IDENTITY
    };
    let body = RigidBody3D {
        body_type: BodyType::Kinematic,
        velocity,
        ..RigidBody3D::default()
    };
    let boxed = BoxCollider3D {
        size,
        ..BoxCollider3D::default()
    };
    world.spawn((at, body, boxed))
}

fn set_platform_velocity(world: &mut World, platform: Entity, velocity: Vec3) {
    let body = world.get_mut::<RigidBody3D>(platform).expect("alive");
    body.velocity = velocity;
}

/// A character standing on a kinematic body is carried across, up and down with it, grounded
/// all the while and where it stood. It walks on it as on the ground, as far again as the
/// platform takes it.
#[test]
fn a_character_rides_what_it_stands_on() {
    let mut world = World::default();
    let carrier = platform(&mut world, Vec3::ZERO, Vec3::new(6.0, 0.5, 6.0), Vec3::ZERO);
    // Its top at y 0.25.
    let rider = character(&mut world, Vec3::new(0.0, ON_FLOOR - 0.25, 0.0));
    step(&mut world, 8);
    assert!(controller(&world, rider).grounded);
    let on =
        |world: &World| transform(world, rider).translation - transform(world, carrier).translation;
    let stood = on(&world);
    for velocity in [
        Vec3::new(1.5, 0.0, -1.0),
        Vec3::new(0.0, 2.0, 0.0),
        Vec3::new(0.0, -2.0, 0.0),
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
    set_platform_velocity(&mut world, carrier, Vec3::new(1.0, 0.0, 0.0));
    set_velocity(&mut world, rider, Vec3::new(0.0, 0.0, 1.0));
    step(&mut world, 64);
    let walked = on(&world) - stood;
    assert!(
        walked.abs_diff_eq(DVec3::new(0.0, 0.0, 1.0), 0.05),
        "a unit along it: {walked}"
    );
}

/// A character on a carousel is carried round at its distance from the axis over many turns,
/// not drifting out along the body's velocity where it stands. It turns as far as the carousel
/// does and stays grounded.
#[test]
fn a_character_rides_a_carousel_round() {
    let mut world = World::default();
    let carousel = platform(
        &mut world,
        Vec3::ZERO,
        Vec3::new(12.0, 0.5, 12.0),
        Vec3::ZERO,
    );
    let rider = character(&mut world, Vec3::new(3.0, ON_FLOOR - 0.25, 0.0));
    step(&mut world, 8);
    let stood = transform(&world, rider).translation;
    let body = world.get_mut::<RigidBody3D>(carousel).expect("alive");
    body.angular_velocity = Vec3::new(0.0, 1.0, 0.0);
    let mut left = 0;
    // Ten seconds, a turn and a half.
    for _ in 0..640 {
        step(&mut world, 1);
        left += u32::from(!controller(&world, rider).grounded);
    }
    assert_eq!(left, 0, "grounded on it");
    let at = transform(&world, rider);
    let radius = DVec3::new(at.translation.x, 0.0, at.translation.z).length();
    assert!((radius - 3.0).abs() < 0.05, "{radius}, not 3");
    assert!((at.translation.y - stood.y).abs() < 0.01, "{at:?}");
    let turned = transform(&world, carousel).rotation;
    assert!(at.rotation.angle_between(turned) < 0.01, "{at:?} {turned}");
    let round = (Quat::from_rotation_y(10.0) * stood.as_vec3()).as_dvec3();
    assert!(
        at.translation.abs_diff_eq(round, 0.05),
        "{at:?}, not {round}"
    );
}

#[test]
fn characters_ride_a_platform_together() {
    let mut world = World::default();
    let carrier = platform(&mut world, Vec3::ZERO, Vec3::new(8.0, 0.5, 4.0), Vec3::ZERO);
    let riders = [-2.0, 2.0].map(|x| character(&mut world, Vec3::new(x, ON_FLOOR - 0.25, 0.0)));
    step(&mut world, 8);
    let on = |world: &World, rider| {
        transform(world, rider).translation - transform(world, carrier).translation
    };
    let stood = riders.map(|rider| on(&world, rider));
    set_platform_velocity(&mut world, carrier, Vec3::new(1.5, 0.0, -1.0));
    step(&mut world, 64);
    for (rider, stood) in riders.into_iter().zip(stood) {
        let held = on(&world, rider);
        assert!(held.abs_diff_eq(stood, 0.02), "{held}, not {stood}");
        assert!(controller(&world, rider).grounded);
    }
}

/// A character that a rising platform carries into a ceiling is crushed between them.
///
/// It stays finite, neither carried through the ceiling nor left below the lift's top. This
/// holds while the lift goes on and once it stops. It's `crushed` only while the lift presses
/// it into the ceiling.
#[test]
fn a_character_a_lift_carries_into_a_ceiling_stops_under_it() {
    let mut world = World::default();
    let lift = platform(&mut world, Vec3::ZERO, Vec3::new(4.0, 0.5, 4.0), Vec3::ZERO);
    // Its bottom face at y 3.5.
    wall(
        &mut world,
        Vec3::new(0.0, 4.0, 0.0),
        Vec3::new(6.0, 1.0, 6.0),
        Quat::IDENTITY,
    );
    let rider = character(&mut world, Vec3::new(0.0, ON_FLOOR - 0.25, 0.0));
    step(&mut world, 8);
    set_platform_velocity(&mut world, lift, Vec3::new(0.0, 2.0, 0.0));
    // The rider's head reaches the ceiling as the lift's top reaches 1.5, some 40 ticks up.
    step(&mut world, 32);
    assert!(!controller(&world, rider).crushed, "carried up freely");
    // The lift goes up 1.5, its top to 1.75. The rider's head, 2 above that, is past the
    // ceiling.
    step(&mut world, 16);
    assert!(
        controller(&world, rider).crushed,
        "pressed into the ceiling"
    );
    let between = |world: &World| {
        let at = transform(world, rider).translation;
        let top = transform(world, lift).translation.y + 0.25;
        assert!(at.is_finite(), "{at}");
        assert!(at.y < 3.5, "not through the ceiling: {at}");
        assert!(at.y > top, "not below the lift's top, {top}: {at}");
    };
    between(&world);
    set_platform_velocity(&mut world, lift, Vec3::ZERO);
    step(&mut world, 32);
    between(&world);
    assert!(!controller(&world, rider).crushed, "the lift stopped");
}

/// A character walking into an oncoming kinematic wall is pushed back before it, not passed
/// into.
#[test]
fn a_character_walking_into_a_moving_wall_stops_before_it() {
    let mut world = World::default();
    floor(&mut world);
    let oncoming = platform(
        &mut world,
        Vec3::new(3.0, 1.5, 0.0),
        Vec3::new(0.5, 2.0, 2.0),
        Vec3::new(-1.0, 0.0, 0.0),
    );
    let walker = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
    set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
    step(&mut world, 64);
    let face = transform(&world, oncoming).translation.x - 0.25;
    let at = transform(&world, walker).translation;
    assert!(face < 2.0, "the wall came on: {face}");
    assert!(
        at.x + 0.5 < face + 0.01,
        "before the wall: {at}, its face at {face}"
    );
    assert!(
        at.x + 0.5 > face - 0.1,
        "against it: {at}, its face at {face}"
    );
}

/// A kinematic body moving into a character pushes it rather than passing through: a wall
/// pushes one standing in its way along before it, and a platform rising under one in the air
/// (gravity 0) lifts it on its top.
#[test]
fn kinematic_bodies_push_characters() {
    let mut world = World::default();
    floor(&mut world);
    let wall = platform(
        &mut world,
        Vec3::new(-2.0, 1.5, 0.0),
        Vec3::new(0.5, 2.0, 2.0),
        Vec3::new(2.0, 0.0, 0.0),
    );
    let pushed = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
    step(&mut world, 64);
    let face = transform(&world, wall).translation.x + 0.25;
    let at = transform(&world, pushed).translation;
    assert!(face > -0.1, "the wall went on: {face}");
    assert!(
        at.x > face + 0.5 - 0.03,
        "before the wall: {at}, its face at {face}"
    );
    assert!(!controller(&world, pushed).crushed, "pushed freely");
    let mut world = World::default();
    let lift = platform(
        &mut world,
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(4.0, 0.5, 4.0),
        Vec3::new(0.0, 2.0, 0.0),
    );
    let floating = character(&mut world, Vec3::new(0.0, 3.0, 0.0));
    world
        .get_mut::<CharacterController3D>(floating)
        .expect("alive")
        .gravity = 0.0;
    step(&mut world, 96);
    let top = transform(&world, lift).translation.y + 0.25;
    let at = transform(&world, floating).translation;
    assert!(top > 3.0, "the lift went on: {top}");
    assert!(
        at.y - 1.0 > top - 0.03,
        "on its top: {at}, its top at {top}"
    );
    assert!(!controller(&world, floating).crushed, "lifted freely");
}

/// A kinematic wall pushing a character into a static wall crushes it between them. Pushed
/// clear of the static wall, it isn't.
#[test]
fn a_wall_pushing_a_character_into_another_crushes_it() {
    let mut world = World::default();
    floor(&mut world);
    let pusher = platform(
        &mut world,
        Vec3::new(-1.0, 1.5, 0.0),
        Vec3::new(0.5, 2.0, 2.0),
        Vec3::new(2.0, 0.0, 0.0),
    );
    // Its face at x 2.
    wall(
        &mut world,
        Vec3::new(2.5, 1.5, 0.0),
        Vec3::new(1.0, 2.0, 4.0),
        Quat::IDENTITY,
    );
    let pushed = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
    // The pusher reaches it in some 8 ticks, and has pushed it the 1.5 to the wall in 56.
    step(&mut world, 24);
    assert!(
        !controller(&world, pushed).crushed,
        "pushed clear of the wall"
    );
    step(&mut world, 48);
    assert!(controller(&world, pushed).crushed, "pressed into the wall");
    let at = transform(&world, pushed).translation;
    assert!(at.is_finite() && at.x < 2.0, "not through the wall: {at}");
    set_platform_velocity(&mut world, pusher, Vec3::ZERO);
    step(&mut world, 1);
    assert!(!controller(&world, pushed).crushed, "the pusher stopped");
}

/// A platform that a game moves and turns by its transform each tick, as a tween does, carries
/// a character on it like one moved by its velocities: grounded, where it stood, and turned
/// with it. A crate on it rides along as on a platform its velocities move. The platform's
/// transform stays exactly as set, and its velocities at 0.
#[test]
fn a_character_rides_a_platform_its_transform_moves() {
    // The first world's platform goes by its velocity, the second's by its transform.
    let mut worlds = [World::default(), World::default()];
    let made = worlds.each_mut().map(|world| {
        let size = Vec3::new(8.0, 0.5, 8.0);
        let carrier = platform(world, Vec3::ZERO, size, Vec3::ZERO);
        let rider = character(world, Vec3::new(0.0, ON_FLOOR - 0.25, 0.0));
        let held = crate_at(world, Vec3::new(2.0, 0.75, 2.0), Quat::IDENTITY);
        step(world, 16);
        (carrier, rider, held)
    });
    assert_eq!(made[0], made[1], "the same entities");
    let (carrier, rider, held) = made[0];
    let [by_velocity, world] = &mut worlds;
    let on =
        |world: &World| transform(world, rider).translation - transform(world, carrier).translation;
    let stood = on(world);
    let dt = Tick::DT.as_secs_f64();
    for velocity in [Vec3::new(1.5, 0.0, -1.0), Vec3::new(0.0, 2.0, 0.0)] {
        set_platform_velocity(by_velocity, carrier, velocity);
        for _ in 0..64 {
            let set = world.get_mut::<Transform>(carrier).expect("alive");
            set.translation += velocity.as_dvec3() * dt;
            let want = *set;
            step(by_velocity, 1);
            step(world, 1);
            assert_eq!(transform(world, carrier), want);
            let body = *world.get::<RigidBody3D>(carrier).expect("alive");
            assert_eq!(
                (body.velocity, body.angular_velocity),
                (Vec3::ZERO, Vec3::ZERO)
            );
            assert!(controller(world, rider).grounded, "going {velocity}");
        }
        let went = on(world);
        assert!(went.abs_diff_eq(stood, 0.02), "{went}, not {stood}");
        let [a, b] = [&*by_velocity, &*world].map(|world| transform(world, held).translation);
        assert!(a.abs_diff_eq(b, 0.01), "{b}, not {a}, going {velocity}");
    }
    let world = &mut worlds[1];
    // 0.6 of a radian about up, over a second.
    let turn = |tick: u32| Quat::from_rotation_y(0.6 * tick as f32 / 64.0);
    for tick in 1..=64 {
        world.get_mut::<Transform>(carrier).expect("alive").rotation = turn(tick);
        step(world, 1);
    }
    let facing = transform(world, rider).rotation;
    assert!(facing.angle_between(turn(64)) < 0.01, "{facing}");
    assert!(controller(world, rider).grounded);
}

/// A kinematic body set further than the speed cap reaches in a step is put there, leaving a
/// character on it behind.
#[test]
fn a_kinematic_body_set_far_is_put_there() {
    let mut world = World::default();
    floor(&mut world);
    let size = Vec3::new(4.0, 0.5, 4.0);
    let carrier = platform(&mut world, Vec3::new(0.0, 3.0, 0.0), size, Vec3::ZERO);
    let rider = character(&mut world, Vec3::new(0.0, ON_FLOOR + 2.75, 0.0));
    step(&mut world, 16);
    let was = transform(&world, rider).translation;
    let set = world.get_mut::<Transform>(carrier).expect("alive");
    set.translation.x = 100.0;
    step(&mut world, 1);
    assert_eq!(transform(&world, carrier).translation.x, 100.0);
    let now = transform(&world, rider).translation;
    assert!((now.x - was.x).abs() < 0.01, "left behind: {now}");
}

/// An entity with a controller and a `RigidBody3D`, or without a `CapsuleCollider3D`, isn't a
/// character, and is warned of once. The first moves as a body, the second not at all. An
/// entity given a capsule is a character from the next step.
#[test]
fn controllers_move_only_characters() {
    let mut world = World::default();
    floor(&mut world);
    let bodied = character(&mut world, Vec3::new(-2.0, 3.0, 0.0));
    world.insert(bodied, RigidBody3D::default()).expect("alive");
    let shapeless = character(&mut world, Vec3::new(2.0, 3.0, 0.0));
    world.remove::<CapsuleCollider3D>(shapeless).expect("alive");
    step(&mut world, 64);
    let physics = world.resource::<Physics3D>().expect("stepped");
    assert_eq!(physics.unmoved, [bodied, shapeless]);
    assert_eq!(physics.characters.linked.len(), 0);
    assert!(
        transform(&world, bodied).translation.y < 2.0,
        "fell as a body"
    );
    assert_eq!(transform(&world, shapeless).translation.y, 3.0);
    assert!(!controller(&world, shapeless).grounded);
    world
        .insert(shapeless, CapsuleCollider3D::default())
        .expect("alive");
    step(&mut world, 64);
    let physics = world.resource::<Physics3D>().expect("stepped");
    assert_eq!(physics.unmoved, [bodied]);
    assert_eq!(physics.characters.linked.len(), 1);
    assert!(controller(&world, shapeless).grounded);
}

/// Characters walking among crates over a floor with a ramp and a step, turning as they go.
/// The exactness tests and the reference hash step this course.
pub(in super::super) fn course(world: &mut World) -> Vec<Entity> {
    floor(world);
    let angle = to_radians(20.0);
    wall(
        world,
        Vec3::new(2.0, 0.7, 2.0),
        Vec3::new(4.0, 0.2, 2.0),
        Quat::from_rotation_z(angle),
    );
    wall(
        world,
        Vec3::new(-2.0, 0.6, -2.0),
        Vec3::new(2.0, 0.2, 2.0),
        Quat::IDENTITY,
    );
    for i in 0..6u8 {
        let i = f32::from(i);
        crate_at(
            world,
            Vec3::new(i - 2.5, 1.0 + i * 0.4, (i % 2.0) * 1.5 - 0.75),
            Quat::IDENTITY,
        );
    }
    let mut walkers = Vec::new();
    for i in 0..4u8 {
        let i = f32::from(i);
        let walker = character(world, Vec3::new(i * 1.5 - 2.25, 3.0, 3.5 - i));
        let velocity = Vec3::new(1.5 - i, 0.0, i - 1.5) * 1.5;
        let controller = world
            .get_mut::<CharacterController3D>(walker)
            .expect("alive");
        controller.velocity = velocity;
        walkers.push(walker);
    }
    walkers
}

/// Steps `ticks` times, steering the walkers like a game's input would.
///
/// Each step turns each walker's velocity a little about Y, and has the first walker jump
/// whenever it stands.
pub(in super::super) fn walk(world: &mut World, walkers: &[Entity], ticks: u32) {
    let turn = Quat::from_rotation_y(0.05);
    for _ in 0..ticks {
        for (i, &walker) in walkers.iter().enumerate() {
            let controller = world
                .get_mut::<CharacterController3D>(walker)
                .expect("alive");
            let across = turn * Vec3::new(controller.velocity.x, 0.0, controller.velocity.z);
            controller.velocity = Vec3::new(across.x, controller.velocity.y, across.z);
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
    world.register_saved::<Physics3D>().expect("saved");
    let walkers = course(&mut world);
    walk(&mut world, &walkers, 40);
    let mut text = String::new();
    world.save_whole(&mut text).expect("saved");
    let mut loaded = World::seeded(1);
    for registered in [
        loaded.register::<Transform>(),
        loaded.register::<RigidBody3D>(),
        loaded.register::<BoxCollider3D>(),
        loaded.register::<CapsuleCollider3D>(),
        loaded.register::<CharacterController3D>(),
        loaded.register_saved::<Physics3D>(),
    ] {
        registered.expect("registered");
    }
    let lines = (1..).zip(text.lines());
    let changes = loaded.load_whole(lines, true).expect("loaded");
    assert!(changes.is_empty(), "{changes:?}");
    assert_eq!(loaded.hash(), world.hash(), "loaded");
    let physics = loaded.resource::<Physics3D>().expect("loaded");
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
    assert_eq!(content, 0x8345_8b0e_911f_0912, "{content:#018x}");
}

/// A 3D character with a negative capsule radius or height clamps non-negative and steps
/// cleanly.
#[test]
fn a_character_with_negative_capsule_sizes_steps_without_panicking() {
    let mut world = World::default();
    floor(&mut world);
    let negative_radius = world.spawn((
        Transform::from_translation(DVec3::new(0.0, 2.0, 0.0)),
        CharacterController3D::default(),
        CapsuleCollider3D {
            radius: -1.0,
            height: 0.0,
            ..CapsuleCollider3D::default()
        },
    ));
    let negative_height = world.spawn((
        Transform::from_translation(DVec3::new(2.0, 2.0, 0.0)),
        CharacterController3D::default(),
        CapsuleCollider3D {
            radius: 0.5,
            height: -2.0,
            ..CapsuleCollider3D::default()
        },
    ));
    step(&mut world, 16);
    assert!(transform(&world, negative_radius).translation.is_finite());
    assert!(transform(&world, negative_height).translation.is_finite());
}
