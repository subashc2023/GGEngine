//! Platformer motors, driven tick by tick by their actions as a layer shares them.

use gg_core::math::{DVec2, Vec2};
use gg_world::WorldInternal;

use super::*;
use crate::physics::dim2::tests::controller;
use crate::player_input::PlayerInput;
use crate::{BodyType, BoxCollider2D, Hitbox, HitboxKind, Hitboxes, RigidBody2D, step_physics};

/// A static box from `min` to `max`.
fn block(world: &mut World, min: Vec2, max: Vec2) -> Entity {
    let at = Transform {
        translation: ((min + max) * 0.5).extend(0.0).as_dvec3(),
        ..Transform::IDENTITY
    };
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    let boxed = BoxCollider2D {
        size: max - min,
        ..BoxCollider2D::default()
    };
    world.spawn((at, body, boxed))
}

/// A hero's box, three quarters of a unit wide and one tall.
const SIZE: Vec2 = Vec2::new(0.75, 1.0);

/// Where a hero's middle stands over ground whose top is at 0: half its height, and its gap.
const STANDS: f64 = 0.51;

/// A hero with a default motor, its middle at `at`.
fn hero(world: &mut World, at: Vec2) -> Entity {
    let at = Transform {
        translation: at.extend(0.0).as_dvec3(),
        ..Transform::IDENTITY
    };
    let boxed = BoxCollider2D {
        size: SIZE,
        ..BoxCollider2D::default()
    };
    let motor = PlatformerMotor::default();
    world.spawn((at, CharacterController2D::default(), boxed, motor))
}

/// A world with ground from x -20 to 20 under 0, and a hero standing on it at `x`, settled.
fn standing(x: f32) -> (World, Entity) {
    let mut world = World::seeded(5);
    block(&mut world, Vec2::new(-20.0, -1.0), Vec2::new(20.0, 0.0));
    let hero = hero(&mut world, Vec2::new(x, 0.6));
    for _ in 0..16 {
        tick(&mut world, &[]);
    }
    assert!(controller(&world, hero).grounded);
    (world, hero)
}

/// Runs a tick with the actions moved to the values given, as a layer would share them. Returns
/// the names of the events the tick sent.
fn tick(world: &mut World, actions: &[(&str, Vec2)]) -> Vec<String> {
    let mut input: Vec<PlayerInput> = (actions.iter())
        .map(|&(action, value)| PlayerInput::Action {
            player: 0,
            action: action.to_owned(),
            value,
        })
        .collect();
    world.take_player_input(&mut input);
    step_physics(world);
    world.clear_player_input();
    world.turn_events();
    let mut sent = Vec::new();
    while let Some((_, name, _)) = world.received_event(sent.len()) {
        sent.push(name.to_owned());
    }
    sent
}

/// Runs `count` ticks with nothing moved.
fn wait(world: &mut World, count: u32) {
    for _ in 0..count {
        tick(world, &[]);
    }
}

const PRESS: Vec2 = Vec2::X;
const LET_GO: Vec2 = Vec2::ZERO;

fn motor(world: &World, hero: Entity) -> &PlatformerMotor {
    world.get::<PlatformerMotor>(hero).expect("a motor")
}

fn at(world: &World, hero: Entity) -> DVec2 {
    let transform = world.get::<Transform>(hero).expect("placed");
    transform.translation.truncate()
}

/// Runs off a ledge's end at x 0. Returns the world as it starts the first tick off the ground.
fn off_the_ledge() -> (World, Entity) {
    let mut world = World::seeded(5);
    block(&mut world, Vec2::new(-20.0, -1.0), Vec2::new(0.0, 0.0));
    let hero = hero(&mut world, Vec2::new(-3.0, 0.6));
    wait(&mut world, 16);
    tick(&mut world, &[("Walk", Vec2::X)]);
    for _ in 0..200 {
        if !controller(&world, hero).grounded {
            return (world, hero);
        }
        tick(&mut world, &[]);
    }
    panic!("never left the ledge: {}", at(&world, hero));
}

/// Coyote time is 6 ticks: a jump at the 6th tick off the ledge leaves, and at the 7th doesn't.
#[test]
fn a_jump_within_coyote_time_leaves_and_one_just_after_doesnt() {
    let (left, hero) = off_the_ledge();
    assert_eq!(ticks(PlatformerMotor::default().coyote_time), 6);
    for (late, jumps) in [(1, true), (6, true), (7, false)] {
        let mut world = left.clone();
        wait(&mut world, late - 1);
        let sent = tick(&mut world, &[("Jump", PRESS)]);
        let motor = motor(&world, hero);
        assert_eq!(
            sent.contains(&"Jumped".to_owned()),
            jumps,
            "tick {late}: {sent:?}"
        );
        assert_eq!(motor.since_jump == 0, jumps, "tick {late}");
        let rising = controller(&world, hero).velocity.y > 0.0;
        assert_eq!(rising, jumps, "tick {late}: {:?}", controller(&world, hero));
    }
}

/// A press of jump up to 5 ticks before landing jumps as it lands; one earlier is forgotten.
#[test]
fn a_buffered_jump_fires_on_landing() {
    let mut world = World::seeded(5);
    block(&mut world, Vec2::new(-20.0, -1.0), Vec2::new(20.0, 0.0));
    let hero = hero(&mut world, Vec2::new(0.0, 4.0));
    let falling = world.clone();
    let mut landed = 0;
    while !controller(&world, hero).grounded {
        tick(&mut world, &[]);
        landed += 1;
        assert!(landed < 200, "never landed");
    }
    // `landed` ticks in, the hero stands; the next tick reads it.
    for (before, jumps) in [(0, true), (4, true), (5, false), (8, false)] {
        let mut world = falling.clone();
        wait(&mut world, landed - 1 - before);
        let pressed = tick(&mut world, &[("Jump", PRESS)]);
        assert!(
            !pressed.contains(&"Jumped".to_owned()),
            "{before}: in the air"
        );
        let mut sent = pressed;
        for _ in 0..before {
            sent.extend(tick(&mut world, &[]));
        }
        let landing = tick(&mut world, &[]);
        assert!(
            landing.contains(&"Landed".to_owned()),
            "{before}: {landing:?}"
        );
        let jumped = landing.contains(&"Jumped".to_owned());
        assert_eq!(jumped, jumps, "{before} ticks early: {landing:?}");
        assert_eq!(controller(&world, hero).velocity.y > 0.0, jumps, "{before}");
    }
}

/// How high a hero rises in 64 ticks from a jump held `held` ticks, with gravity near the top
/// `apex` of itself.
fn peak(held: u32, apex: f32) -> f64 {
    let (mut world, hero) = standing(0.0);
    world
        .get_mut::<PlatformerMotor>(hero)
        .expect("a motor")
        .apex_gravity = apex;
    tick(&mut world, &[("Jump", PRESS)]);
    let mut highest = at(&world, hero).y;
    for tick_number in 1..64 {
        let actions: &[(&str, Vec2)] = match tick_number == held {
            true => &[("Jump", LET_GO)],
            false => &[],
        };
        tick(&mut world, actions);
        highest = highest.max(at(&world, hero).y);
    }
    highest - STANDS
}

/// A jump held to its top rises about 2.6 units, more than without apex hang. One let go after 3
/// ticks rises less than half as high.
#[test]
fn letting_go_early_jumps_lower() {
    let held = peak(64, 0.5);
    let tapped = peak(3, 0.5);
    assert!((2.5..2.8).contains(&held), "{held}");
    assert!(tapped < held / 2.0, "{tapped} against {held}");
    let unhung = peak(64, 1.0);
    assert!(held > unhung + 0.05, "{held} against {unhung}");
}

/// A dash freezes 3 ticks, then goes exactly its distance in 10 ticks, then slows to running.
#[test]
fn a_dash_goes_its_distance() {
    let (mut world, hero) = standing(0.0);
    let from = at(&world, hero);
    let sent = tick(&mut world, &[("Dash", PRESS)]);
    assert_eq!(sent, ["Dashed"]);
    wait(&mut world, 2);
    assert_eq!(at(&world, hero), from, "frozen");
    wait(&mut world, 10);
    let went = at(&world, hero) - from;
    assert!((went.x - 3.5).abs() < 1.0e-5, "{went}");
    assert!(went.y.abs() < 1.0e-5, "{went}");
    assert_eq!(motor(&world, hero).dashing, 1);
    tick(&mut world, &[("Dash", LET_GO)]);
    assert_eq!(motor(&world, hero).dashing, 0);
    let speed = controller(&world, hero).velocity.x;
    assert!(speed <= 7.5 && speed > 6.0, "{speed}");

    // Up and right goes as far, along the diagonal, in the air.
    let mut world = World::seeded(5);
    let hero = super::tests::hero(&mut world, Vec2::new(0.0, 10.0));
    wait(&mut world, 1);
    let from = at(&world, hero);
    tick(&mut world, &[("Walk", Vec2::ONE), ("Dash", PRESS)]);
    wait(&mut world, 12);
    let went = at(&world, hero) - from;
    assert!((went.length() - 3.5).abs() < 1.0e-4, "{went}");
    assert!((went.x - went.y).abs() < 1.0e-4, "{went}");
}

/// A hero falling beside a wall on its right, pressing into it, slides; a jump pushes it left
/// and up, and holding right doesn't bring it back during the lock.
#[test]
fn a_wall_jump_goes_away_from_the_wall() {
    let mut world = World::seeded(5);
    block(&mut world, Vec2::new(-20.0, -1.0), Vec2::new(20.0, 0.0));
    block(&mut world, Vec2::new(1.0, 0.0), Vec2::new(2.0, 20.0));
    // 0.1 from the wall, within its grace.
    let hero = hero(&mut world, Vec2::new(1.0 - 0.375 - 0.1, 8.0));
    tick(&mut world, &[("Walk", Vec2::X)]);
    wait(&mut world, 40);
    assert_eq!(motor(&world, hero).wall, 1);
    let sliding = controller(&world, hero).velocity.y;
    assert!(
        (sliding + 3.5).abs() < 0.2,
        "slides at the wall's speed: {sliding}"
    );
    let x = at(&world, hero).x;
    let sent = tick(&mut world, &[("Jump", PRESS)]);
    assert_eq!(sent, ["WallJumped"]);
    let velocity = controller(&world, hero).velocity;
    assert!(velocity.x < -8.0 && velocity.y > 10.0, "{velocity}");
    assert_eq!(motor(&world, hero).facing, -1.0);
    // Still holding right, through the lock.
    for _ in 0..ticks(0.15) {
        tick(&mut world, &[]);
        assert!(controller(&world, hero).velocity.x < -8.0);
    }
    assert!(
        at(&world, hero).x < x - 1.0,
        "{} from {x}",
        at(&world, hero).x
    );
}

/// A hero jumping straight up under a ceiling whose corner clips it by `clip` units, its top at
/// 2.5. Returns the hero's highest middle and where it is across then.
fn jump_under(clip: f32) -> (f64, f64) {
    let (mut world, hero) = standing(0.0);
    let edge = -SIZE.x / 2.0 + clip;
    block(&mut world, Vec2::new(-10.0, 2.5), Vec2::new(edge, 3.5));
    wait(&mut world, 1);
    tick(&mut world, &[("Jump", PRESS)]);
    let mut highest = at(&world, hero);
    for _ in 0..48 {
        tick(&mut world, &[]);
        if at(&world, hero).y > highest.y {
            highest = at(&world, hero);
        }
    }
    (highest.y, highest.x)
}

/// A ceiling's corner clipping the hero by 2 pixels of 16 a unit is rounded: it rises past the
/// ceiling, slid right by the least step clear. One clipping half a tile stops it.
#[test]
fn a_jump_slides_round_a_corner_clipped_by_2_pixels_and_not_half_a_tile() {
    let (high, across) = jump_under(2.0 / 16.0);
    assert!(high > 2.5 + STANDS, "rose past the ceiling: {high}");
    // The steps are an eighth of 0.25: the fourth leaves the box's edge on the corner's, so the
    // fifth clears it.
    assert!((across - 5.0 * 0.25 / 8.0).abs() < 1.0e-9, "{across}");
    let (high, across) = jump_under(0.5);
    assert!(high < 2.5 - 0.5, "stopped under the ceiling: {high}");
    assert_eq!(across, 0.0);
}

/// A dash along the ground into a ledge 0.2 high pops up onto it, though the hero climbs no steps.
#[test]
fn a_dash_pops_up_onto_a_ledge_it_clips() {
    let (mut world, hero) = standing(0.0);
    block(&mut world, Vec2::new(2.0, 0.0), Vec2::new(20.0, 0.2));
    world
        .get_mut::<CharacterController2D>(hero)
        .expect("a controller")
        .step_height = 0.0;
    tick(&mut world, &[("Dash", PRESS)]);
    wait(&mut world, 24);
    let on = at(&world, hero);
    assert!(on.x > 2.5, "{on}");
    assert!((on.y - (0.2 + STANDS)).abs() < 0.01, "on the ledge: {on}");
    assert!(controller(&world, hero).grounded);
}

/// A dash in the air spends the only dash; another press does nothing until it lands.
#[test]
fn dashes_refill_on_landing() {
    let mut world = World::seeded(5);
    block(&mut world, Vec2::new(-20.0, -1.0), Vec2::new(20.0, 0.0));
    let hero = hero(&mut world, Vec2::new(0.0, 6.0));
    wait(&mut world, 2);
    assert_eq!(motor(&world, hero).dashes_left, 1);
    assert_eq!(tick(&mut world, &[("Dash", PRESS)]), ["Dashed"]);
    assert_eq!(motor(&world, hero).dashes_left, 0);
    wait(&mut world, 14);
    tick(&mut world, &[("Dash", LET_GO)]);
    assert!(tick(&mut world, &[("Dash", PRESS)]).is_empty());
    assert_eq!(motor(&world, hero).dashing, 0);
    let mut landed = false;
    for _ in 0..200 {
        if tick(&mut world, &[]).contains(&"Landed".to_owned()) {
            landed = true;
            break;
        }
    }
    assert!(landed);
    assert_eq!(motor(&world, hero).dashes_left, 1);
}

/// Gives `hero` `count` air jumps, all of them left.
fn give_air_jumps(world: &mut World, hero: Entity, count: u32) {
    let motor = world.get_mut::<PlatformerMotor>(hero).expect("a motor");
    motor.air_jumps = count;
    motor.air_jumps_left = count;
}

/// Ticks until the hero lands, at most 200. Returns the events sent meanwhile.
fn until_landed(world: &mut World) -> Vec<String> {
    let mut sent = Vec::new();
    for _ in 0..200 {
        let tick = tick(world, &[]);
        let landed = tick.contains(&"Landed".to_owned());
        sent.extend(tick);
        if landed {
            return sent;
        }
    }
    panic!("never landed: {sent:?}");
}

/// A press in the air spends an air jump, and one with none left does nothing. A jump from the
/// ground spends none, and landing gives it back.
#[test]
fn an_air_jump_jumps_again_until_it_lands() {
    let (mut world, hero) = standing(0.0);
    world
        .get_mut::<PlatformerMotor>(hero)
        .expect("a motor")
        .air_jumps = 1;
    wait(&mut world, 1);
    assert_eq!(motor(&world, hero).air_jumps_left, 1, "given back standing");
    assert_eq!(tick(&mut world, &[("Jump", PRESS)]), ["Jumped"]);
    assert_eq!(motor(&world, hero).air_jumps_left, 1, "from the ground");
    tick(&mut world, &[("Jump", LET_GO)]);
    // Past coyote time, high in the air.
    wait(&mut world, 10);
    let falling = controller(&world, hero).velocity.y;
    assert_eq!(tick(&mut world, &[("Jump", PRESS)]), ["Jumped"]);
    assert_eq!(motor(&world, hero).air_jumps_left, 0);
    let rising = controller(&world, hero).velocity.y;
    assert!(rising > 12.0 && rising > falling, "{falling} to {rising}");
    tick(&mut world, &[("Jump", LET_GO)]);
    assert!(tick(&mut world, &[("Jump", PRESS)]).is_empty(), "none left");
    tick(&mut world, &[("Jump", LET_GO)]);
    let sent = until_landed(&mut world);
    assert!(!sent.contains(&"Jumped".to_owned()), "{sent:?}");
    assert_eq!(motor(&world, hero).air_jumps_left, 1);

    // A motor without air jumps jumps only from the ground, as before.
    let (mut world, hero) = standing(0.0);
    tick(&mut world, &[("Jump", PRESS)]);
    tick(&mut world, &[("Jump", LET_GO)]);
    wait(&mut world, 10);
    assert!(tick(&mut world, &[("Jump", PRESS)]).is_empty());
    assert_eq!(motor(&world, hero).air_jumps_left, 0);
}

/// Only a press of its own tick jumps in the air. A press during a dash is still buffered as the
/// dash ends in the air, and doesn't spend the air jump; the next press does.
#[test]
fn a_buffered_press_waits_for_the_ground_rather_than_jump_in_the_air() {
    let mut world = World::seeded(5);
    let hero = hero(&mut world, Vec2::new(0.0, 10.0));
    give_air_jumps(&mut world, hero, 1);
    wait(&mut world, 1);
    assert_eq!(tick(&mut world, &[("Dash", PRESS)]), ["Dashed"]);
    while motor(&world, hero).dashing > 3 {
        tick(&mut world, &[]);
    }
    let mut sent = tick(&mut world, &[("Jump", PRESS)]);
    while motor(&world, hero).dashing > 0 {
        sent.extend(tick(&mut world, &[]));
    }
    assert!(sent.is_empty(), "{sent:?}");
    let ended = motor(&world, hero);
    assert!(ended.buffer > 0, "still buffered");
    assert_eq!(ended.air_jumps_left, 1);
    assert!(tick(&mut world, &[("Jump", LET_GO)]).is_empty());
    assert_eq!(tick(&mut world, &[("Jump", PRESS)]), ["Jumped"]);
    assert_eq!(motor(&world, hero).air_jumps_left, 0);
}

/// Coyote time and a wall in reach come before an air jump, so a jump off a ledge's end or off a
/// wall keeps it for later.
#[test]
fn coyote_time_and_a_wall_come_before_an_air_jump() {
    let (mut world, hero) = off_the_ledge();
    give_air_jumps(&mut world, hero, 1);
    wait(&mut world, 2);
    assert_eq!(tick(&mut world, &[("Jump", PRESS)]), ["Jumped"]);
    assert_eq!(motor(&world, hero).air_jumps_left, 1, "within coyote time");
    tick(&mut world, &[("Jump", LET_GO)]);
    assert_eq!(tick(&mut world, &[("Jump", PRESS)]), ["Jumped"]);
    assert_eq!(motor(&world, hero).air_jumps_left, 0);

    let mut world = World::seeded(5);
    block(&mut world, Vec2::new(-20.0, -1.0), Vec2::new(20.0, 0.0));
    block(&mut world, Vec2::new(1.0, 0.0), Vec2::new(2.0, 20.0));
    let hero = super::tests::hero(&mut world, Vec2::new(1.0 - 0.375 - 0.1, 8.0));
    give_air_jumps(&mut world, hero, 1);
    tick(&mut world, &[("Walk", Vec2::X)]);
    wait(&mut world, 40);
    assert_eq!(motor(&world, hero).wall, 1);
    assert_eq!(tick(&mut world, &[("Jump", PRESS)]), ["WallJumped"]);
    assert_eq!(motor(&world, hero).air_jumps_left, 1, "off the wall");
    tick(&mut world, &[("Jump", LET_GO)]);
    wait(&mut world, 10);
    assert_eq!(motor(&world, hero).wall, 0, "away from the wall");
    assert_eq!(tick(&mut world, &[("Jump", PRESS)]), ["Jumped"]);
    assert_eq!(motor(&world, hero).air_jumps_left, 0);
}

/// Letting go of jump cuts an air jump as it cuts one from the ground.
#[test]
fn letting_go_cuts_an_air_jump() {
    let mut world = World::seeded(5);
    let hero = hero(&mut world, Vec2::new(0.0, 10.0));
    give_air_jumps(&mut world, hero, 1);
    wait(&mut world, 1);
    for held in [true, false] {
        let mut world = world.clone();
        assert_eq!(tick(&mut world, &[("Jump", PRESS)]), ["Jumped"]);
        let jumped = controller(&world, hero).velocity.y;
        let actions: &[(&str, Vec2)] = if held { &[] } else { &[("Jump", LET_GO)] };
        tick(&mut world, actions);
        let next = controller(&world, hero).velocity.y;
        if held {
            assert!(next > jumped - 1.0, "{jumped} to {next}");
        } else {
            assert!(next < 0.4 * jumped, "{jumped} to {next}");
        }
    }
}

/// Running turns round faster than it starts, and down while falling falls faster.
#[test]
fn turning_is_snappier_than_starting_and_down_falls_faster() {
    let (mut world, hero) = standing(0.0);
    tick(&mut world, &[("Walk", Vec2::X)]);
    let started = controller(&world, hero).velocity.x;
    wait(&mut world, 30);
    assert_eq!(controller(&world, hero).velocity.x, 7.5);
    tick(&mut world, &[("Walk", Vec2::NEG_X)]);
    let turned = 7.5 - controller(&world, hero).velocity.x;
    assert!(turned > 1.9 * started, "{turned} against {started}");

    let mut world = World::seeded(5);
    let hero = super::tests::hero(&mut world, Vec2::new(0.0, 100.0));
    wait(&mut world, 120);
    assert_eq!(controller(&world, hero).velocity.y, -16.0);
    tick(&mut world, &[("Walk", Vec2::NEG_Y)]);
    wait(&mut world, 60);
    assert_eq!(controller(&world, hero).velocity.y, -24.0);
}

/// A roll is invulnerable for its first 13 ticks: an attack box over the hero's hurt box hits it
/// only once they're over.
#[test]
fn a_roll_is_invulnerable_and_hitboxes_pass_it_by() {
    let (mut world, hero) = standing(0.0);
    let hurt = Hitboxes {
        boxes: vec![Hitbox {
            size: Vec2::splat(4.0),
            ..Hitbox::default()
        }],
        ..Hitboxes::default()
    };
    world.insert(hero, hurt).expect("added");
    let sent = tick(&mut world, &[("Roll", PRESS)]);
    assert_eq!(sent, ["Rolled"]);
    assert!(motor(&world, hero).invulnerable);
    let at_hero = Transform {
        translation: at(&world, hero).extend(0.0),
        ..Transform::IDENTITY
    };
    let attack = Hitboxes {
        boxes: vec![Hitbox {
            kind: HitboxKind::Attack,
            size: Vec2::splat(40.0),
            ..Hitbox::default()
        }],
        ..Hitboxes::default()
    };
    let attacker = world.spawn((at_hero, attack));
    let struck = |world: &World| {
        let hitboxes = world.get::<Hitboxes>(attacker).expect("boxes");
        hitboxes.struck.contains(&hero)
    };
    for _ in 1..13 {
        tick(&mut world, &[]);
        assert!(motor(&world, hero).invulnerable);
        assert!(!struck(&world));
    }
    tick(&mut world, &[]);
    assert!(!motor(&world, hero).invulnerable);
    assert!(struck(&world));
}

/// Down and jump on a one-way platform drop through it rather than jump.
#[test]
fn down_and_jump_drop_through_a_one_way_platform() {
    let mut world = World::seeded(5);
    block(&mut world, Vec2::new(-20.0, -1.0), Vec2::new(20.0, 0.0));
    let ledge = block(&mut world, Vec2::new(-3.0, 2.0), Vec2::new(3.0, 2.3));
    world
        .get_mut::<BoxCollider2D>(ledge)
        .expect("a box")
        .one_way = true;
    let hero = hero(&mut world, Vec2::new(0.0, 3.0));
    wait(&mut world, 32);
    assert!((at(&world, hero).y - (2.3 + STANDS)).abs() < 0.01);
    let sent = tick(&mut world, &[("Walk", Vec2::NEG_Y), ("Jump", PRESS)]);
    assert!(sent.is_empty(), "{sent:?}");
    wait(&mut world, 64);
    assert!(
        (at(&world, hero).y - STANDS).abs() < 0.01,
        "{}",
        at(&world, hero)
    );
}

/// Two copies of a run, one taken mid-dash, hash alike as they go on: the motor's state is the
/// world's.
#[test]
fn a_copy_mid_dash_runs_on_alike() {
    let (mut world, hero) = standing(0.0);
    tick(
        &mut world,
        &[("Walk", Vec2::new(1.0, 1.0)), ("Jump", PRESS)],
    );
    wait(&mut world, 10);
    tick(&mut world, &[("Dash", PRESS)]);
    wait(&mut world, 5);
    assert!(motor(&world, hero).dashing > 0);
    let mut copy = world.clone();
    for world in [&mut world, &mut copy] {
        wait(world, 60);
    }
    assert_eq!(world.hash(), copy.hash());
    assert_eq!(motor(&world, hero), motor(&copy, hero));
}

/// A thousand ticks of running, jumping, wall sliding, wall jumping and dashing round a room: the
/// motors' own work allocates nothing once warmed.
#[test]
fn the_motor_allocates_nothing_over_1000_ticks() {
    let mut world = World::seeded(5);
    block(&mut world, Vec2::new(-10.0, -1.0), Vec2::new(10.0, 0.0));
    block(&mut world, Vec2::new(-11.0, 0.0), Vec2::new(-10.0, 20.0));
    block(&mut world, Vec2::new(10.0, 0.0), Vec2::new(11.0, 20.0));
    block(&mut world, Vec2::new(-2.0, 2.5), Vec2::new(2.0, 3.0));
    for x in [-6.0, 0.0, 6.0] {
        hero(&mut world, Vec2::new(x, 0.6));
    }
    let mut motors = Motors::default();
    // Every 8 ticks the next of these moves.
    let script: [(&str, Vec2); 12] = [
        ("Walk", Vec2::X),
        ("Jump", PRESS),
        ("Jump", LET_GO),
        ("Dash", PRESS),
        ("Dash", LET_GO),
        ("Walk", Vec2::new(-1.0, 1.0)),
        ("Jump", PRESS),
        ("Dash", PRESS),
        ("Jump", LET_GO),
        ("Dash", LET_GO),
        ("Roll", PRESS),
        ("Roll", LET_GO),
    ];
    let mut allocated = 0;
    for number in 0..1064_u32 {
        let mut input = Vec::new();
        if number % 8 == 0 {
            let (action, value) = script[(number / 8) as usize % script.len()];
            input.push(PlayerInput::Action {
                player: 0,
                action: action.to_owned(),
                value,
            });
        }
        world.take_player_input(&mut input);
        let (made, ()) = crate::allocations::counted(|| drive(&mut world, &mut motors));
        if number >= 64 {
            allocated += made;
        }
        for &(entity, name, event) in &motors.events {
            world.send(entity, name, &event).expect("alive");
        }
        super::super::step(&mut world);
        world.clear_player_input();
    }
    assert_eq!(allocated, 0);
    let dashed = world
        .query::<&PlatformerMotor>()
        .all(|motor| motor.since_dash < 255);
    assert!(dashed, "each dashed in the last 4 seconds");
}

/// Extreme motor fields don't overflow, underflow, or inject NaNs, and zero signs match across
/// platforms.
#[test]
fn extreme_motor_state_and_zero_signs_stay_deterministic() {
    let (mut world, hero) = standing(0.0);
    {
        let motor = world.get_mut::<PlatformerMotor>(hero).expect("a motor");
        motor.rolling = 100;
        motor.since_jump = u32::MAX;
        motor.since_land = u32::MAX;
        motor.since_dash = u32::MAX;
    }
    tick(&mut world, &[]);
    let after = motor(&world, hero);
    assert_eq!(after.rolling, 99);
    assert!(after.invulnerable);
    assert_eq!(
        (after.since_jump, after.since_land, after.since_dash),
        (SINCE_MOST, SINCE_MOST, SINCE_MOST)
    );

    // Infinite `dash_time` saturates `dashing` instead of overflowing `u32::MAX + 1`.
    let (mut world, hero) = standing(0.0);
    world
        .get_mut::<PlatformerMotor>(hero)
        .expect("a motor")
        .dash_time = f32::INFINITY;
    tick(&mut world, &[("Dash", PRESS)]);
    assert_eq!(motor(&world, hero).dashing, u32::MAX);
    assert!(controller(&world, hero).velocity.is_finite());

    // Negative `run_speed` at the end of a zero-velocity dash avoids `0.0 / 0.0`.
    let (mut world, hero) = standing(0.0);
    {
        let motor = world.get_mut::<PlatformerMotor>(hero).expect("a motor");
        motor.run_speed = -5.0;
        motor.dashing = 1;
    }
    world
        .get_mut::<CharacterController2D>(hero)
        .expect("a controller")
        .velocity = Vec2::ZERO;
    tick(&mut world, &[]);
    assert!(controller(&world, hero).velocity.is_finite());

    // Zero-sign determinism across `(+0.0, -0.0)` regardless of platform `f32::min`/`f32::max`.
    let pos = 0.0_f32.to_bits();
    assert_eq!(min_f32(0.0, -0.0).to_bits(), pos);
    assert_eq!(min_f32(-0.0, 0.0).to_bits(), pos);
    assert_eq!(max_f32(0.0, -0.0).to_bits(), pos);
    assert_eq!(max_f32(-0.0, 0.0).to_bits(), pos);
    assert_eq!(toward(-0.0, 0.0, 0.0).to_bits(), pos);
    assert_eq!(toward(0.0, -0.0, 0.0).to_bits(), pos);
}
