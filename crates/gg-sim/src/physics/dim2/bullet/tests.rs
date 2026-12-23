//! Bullets, tested: their flight, their hits and what they pass through, emitters' volleys, and
//! their cost.

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::time::Instant;

use gg_core::math::{DVec3, Vec2, Vec3, libm};
use gg_renderer::{Mipmaps, Textures};
use gg_world::WorldInternal;
use gg_world::sheet::{Described, SheetCells};

use super::super::tests::{step, transform};
use super::*;
use crate::reflect::Value;
use crate::{BodyType, BoxCollider2D, RigidBody2D, step_physics};

/// A bullet at `at` going at `velocity`, with what `bullet` says otherwise.
fn shoot(world: &mut World, at: Vec2, velocity: Vec2, bullet: Bullet2D) -> Entity {
    let at = Transform::from_translation(at.extend(0.0).as_dvec3());
    world.spawn((at, Bullet2D { velocity, ..bullet }))
}

/// A static box of `size` around `at`, in groups `membership`.
fn wall(world: &mut World, at: Vec2, size: Vec2, membership: u32) -> Entity {
    let at = Transform::from_translation(at.extend(0.0).as_dvec3());
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    let boxed = BoxCollider2D {
        size,
        membership,
        ..BoxCollider2D::default()
    };
    world.spawn((at, body, boxed))
}

/// The `BulletHit` events the last step sent, as scripts receive them in the next tick.
fn hits(world: &mut World) -> Vec<(Entity, Value)> {
    world.turn_events();
    (0..)
        .map_while(|at| world.received_event(at))
        .filter(|(_, name, _)| *name == "BulletHit")
        .map(|(entity, _, event)| (entity, event.clone()))
        .collect()
}

/// The world's bullets' velocities, in their order.
fn velocities(world: &World) -> Vec<Vec2> {
    (world.query::<&Bullet2D>())
        .map(|bullet| bullet.velocity)
        .collect()
}

fn near(a: Vec2, b: Vec2) -> bool {
    (a - b).length() < 1.0e-4
}

#[test]
fn a_bullet_flies_straight_and_ends_after_its_ticks() {
    let mut world = World::default();
    let bullet = Bullet2D {
        ticks: 64,
        ..Bullet2D::default()
    };
    let shot = shoot(&mut world, Vec2::ZERO, Vec2::new(4.0, 2.0), bullet);
    step(&mut world, 32);
    let at = transform(&world, shot).translation;
    assert!(
        (at.x - 2.0).abs() < 1.0e-9 && (at.y - 1.0).abs() < 1.0e-9,
        "{at}"
    );
    assert_eq!(world.get::<Bullet2D>(shot).map(|b| b.ticks), Some(32));
    step(&mut world, 31);
    assert!(world.contains(shot), "a tick left");
    step(&mut world, 1);
    assert!(!world.contains(shot), "ran out");
}

#[test]
fn a_bullet_spawned_with_no_ticks_flies_until_it_hits() {
    let mut world = World::default();
    let bullet = Bullet2D {
        ticks: 0,
        ..Bullet2D::default()
    };
    let shot = shoot(&mut world, Vec2::ZERO, Vec2::new(8.0, 0.0), bullet);
    step(&mut world, 1_000);
    assert!(world.contains(shot));
    assert_eq!(world.get::<Bullet2D>(shot).map(|b| b.ticks), Some(0));
}

#[test]
fn a_bullet_turns_and_speeds_up() {
    let mut world = World::default();
    let bullet = Bullet2D {
        turn: FRAC_PI_2,
        acceleration: 1.0,
        ..Bullet2D::default()
    };
    let shot = shoot(&mut world, Vec2::ZERO, Vec2::new(2.0, 0.0), bullet);
    step(&mut world, 64);
    let velocity = world.get::<Bullet2D>(shot).expect("alive").velocity;
    // A quarter turn in a second, and a unit a second faster.
    assert!(near(velocity, Vec2::new(0.0, 3.0)), "{velocity}");
    let facing = transform(&world, shot).rotation * Vec3::X;
    assert!(
        (facing - Vec3::Y).length() < 1.0e-4,
        "faces its velocity: {facing}"
    );
}

#[test]
fn a_bullet_slowing_stops_rather_than_turning_back() {
    let mut world = World::default();
    let bullet = Bullet2D {
        acceleration: -4.0,
        ..Bullet2D::default()
    };
    let shot = shoot(&mut world, Vec2::ZERO, Vec2::new(1.0, 0.0), bullet);
    step(&mut world, 64);
    assert_eq!(
        world.get::<Bullet2D>(shot).expect("alive").velocity,
        Vec2::ZERO
    );
    let at = transform(&world, shot).translation.x;
    assert!(at > 0.0 && at < 0.2, "{at}");
}

#[test]
fn a_bullet_hits_a_wall_and_sends_where() {
    let mut world = World::default();
    let target = wall(
        &mut world,
        Vec2::new(3.0, 0.0),
        Vec2::new(1.0, 4.0),
        u32::MAX,
    );
    let owner = world.spawn(());
    let bullet = Bullet2D {
        radius: 0.2,
        damage: 7,
        owner: Some(owner),
        ..Bullet2D::default()
    };
    let shot = shoot(&mut world, Vec2::ZERO, Vec2::new(16.0, 0.0), bullet);
    // A tick goes a quarter unit, and the wall's face is 2.3 from its middle's start.
    step(&mut world, 9);
    assert!(world.contains(shot), "short of the wall");
    step(&mut world, 1);
    assert!(!world.contains(shot), "hit");
    let sent = hits(&mut world);
    assert_eq!(sent.len(), 1);
    let (struck, event) = &sent[0];
    assert_eq!(*struck, target);
    let expected = BulletHit {
        owner: Some(owner),
        point: Vec2::new(2.3, 0.0),
        velocity: Vec2::new(16.0, 0.0),
        damage: 7,
    };
    let Value::Struct(fields) = event else {
        panic!("{event:?}");
    };
    let point = fields
        .iter()
        .find(|(name, _)| name == "point")
        .expect("a point");
    let Value::Vec2(point) = point.1 else {
        panic!("{point:?}");
    };
    assert!(near(point, expected.point), "{point}");
    let Value::Struct(want) = expected.to_value() else {
        unreachable!();
    };
    for ((name, got), (_, want)) in fields.iter().zip(&want) {
        if name != "point" {
            assert_eq!(got, want, "{name}");
        }
    }
}

#[test]
fn a_fast_bullet_hits_a_thin_wall_it_would_jump_over() {
    let mut world = World::default();
    let target = wall(
        &mut world,
        Vec2::new(5.0, 0.0),
        Vec2::new(0.05, 4.0),
        u32::MAX,
    );
    // 4 units a tick, so it starts 3 short of the wall and would end a unit past it.
    let shot = shoot(
        &mut world,
        Vec2::ZERO,
        Vec2::new(256.0, 0.0),
        Bullet2D::default(),
    );
    step(&mut world, 2);
    assert!(!world.contains(shot));
    assert_eq!(hits(&mut world).first().map(|hit| hit.0), Some(target));
}

#[test]
fn a_bullet_passes_through_its_owner_and_what_its_groups_dont_meet() {
    let mut world = World::default();
    let owner = wall(&mut world, Vec2::ZERO, Vec2::ONE, u32::MAX);
    let other_group = wall(&mut world, Vec2::new(2.0, 0.0), Vec2::ONE, 2);
    let target = wall(&mut world, Vec2::new(4.0, 0.0), Vec2::ONE, 1);
    let bullet = Bullet2D {
        filter: 1,
        owner: Some(owner),
        ..Bullet2D::default()
    };
    let shot = shoot(&mut world, Vec2::ZERO, Vec2::new(8.0, 0.0), bullet);
    step(&mut world, 64);
    assert!(!world.contains(shot));
    let struck: Vec<Entity> = hits(&mut world).into_iter().map(|hit| hit.0).collect();
    assert_eq!(struck, [target], "not {owner:?} or {other_group:?}");
}

#[test]
fn bullets_hit_sensors_and_characters_but_not_each_other() {
    let mut world = World::default();
    let at = Transform::from_translation(DVec3::new(3.0, 0.0, 0.0));
    let sensor = BoxCollider2D {
        sensor: true,
        ..BoxCollider2D::default()
    };
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    let hurtbox = world.spawn((at, body, sensor));
    let at = Transform::from_translation(DVec3::new(0.0, 5.0, 0.0));
    let character = world.spawn((at, crate::CharacterController2D::default(), sensor));
    let crossing = [
        shoot(
            &mut world,
            Vec2::ZERO,
            Vec2::new(8.0, 0.0),
            Bullet2D::default(),
        ),
        shoot(
            &mut world,
            Vec2::new(3.0, -3.0),
            Vec2::new(0.0, 8.0),
            Bullet2D::default(),
        ),
    ];
    let up = shoot(
        &mut world,
        Vec2::ZERO,
        Vec2::new(0.0, 8.0),
        Bullet2D::default(),
    );
    let mut struck = Vec::new();
    for _ in 0..64 {
        step(&mut world, 1);
        struck.extend(hits(&mut world).into_iter().map(|hit| hit.0));
    }
    assert!(crossing.iter().all(|&shot| !world.contains(shot)));
    assert!(!world.contains(up));
    struck.sort();
    let mut want = vec![hurtbox, hurtbox, character];
    want.sort();
    assert_eq!(struck, want);
}

#[test]
fn a_bullet_under_a_parent_doesnt_fly() {
    let mut world = World::default();
    let parent = world.spawn(Transform::IDENTITY);
    let shot = shoot(
        &mut world,
        Vec2::ZERO,
        Vec2::new(8.0, 0.0),
        Bullet2D::default(),
    );
    world.set_parent(shot, Some(parent)).expect("parented");
    step(&mut world, 8);
    assert_eq!(transform(&world, shot).translation, DVec3::ZERO);
}

#[test]
fn an_emitter_fires_rings_that_spin_and_waits_between() {
    let mut world = World::default();
    let ship = world.spawn(Transform::from_translation(DVec3::new(1.0, 2.0, 0.5)));
    let emitter = BulletEmitter2D {
        every: 4,
        count: 4,
        spread: TAU,
        angle: 0.0,
        spin: 0.1,
        speed: 2.0,
        size: 0.5,
        ..BulletEmitter2D::default()
    };
    let gun = world.spawn((Transform::IDENTITY, emitter));
    world.set_parent(gun, Some(ship)).expect("parented");
    step(&mut world, 1);
    let first = velocities(&world);
    assert_eq!(first.len(), 4);
    for (n, velocity) in first.iter().enumerate() {
        let way = PI / 2.0 * n as f32;
        // Each has flown a tick.
        assert!(
            near(*velocity, Vec2::new(libm::cosf(way), libm::sinf(way)) * 2.0),
            "{velocity}"
        );
    }
    for (bullet, at) in world.query::<(&Bullet2D, &Transform)>() {
        assert_eq!(bullet.owner, Some(ship), "owned by the root");
        assert_eq!(at.translation.z, 0.5);
        assert_eq!(at.scale, Vec3::new(0.5, 0.5, 1.0));
    }
    step(&mut world, 3);
    assert_eq!(velocities(&world).len(), 4, "waits");
    step(&mut world, 1);
    let second = &velocities(&world)[4..];
    assert!(near(
        second[0],
        Vec2::new(libm::cosf(0.1), libm::sinf(0.1)) * 2.0
    ));
    world.get_mut::<BulletEmitter2D>(gun).expect("alive").firing = false;
    step(&mut world, 16);
    assert_eq!(velocities(&world).len(), 8, "held fire");
}

#[test]
fn an_emitter_spreads_a_fan_and_aims_at_its_target() {
    let mut world = World::default();
    let target = world.spawn(Transform::from_translation(DVec3::new(0.0, -5.0, 0.0)));
    let emitter = BulletEmitter2D {
        count: 3,
        spread: FRAC_PI_2,
        target: Some(target),
        ..BulletEmitter2D::default()
    };
    world.spawn((Transform::IDENTITY, emitter));
    step(&mut world, 1);
    let ways: Vec<f32> = (velocities(&world).iter()).map(|v| heading(*v)).collect();
    let down = -FRAC_PI_2;
    let want = [down - FRAC_PI_2 / 2.0, down, down + FRAC_PI_2 / 2.0];
    assert_eq!(ways.len(), want.len());
    for (got, want) in ways.iter().zip(want) {
        assert!((got - want).abs() < 1.0e-5, "{ways:?}");
    }
}

/// An emitter keeps no more of its bullets alive than its count for its ticks, whatever happens to
/// them, and 640 volleys of bullets that fly until they hit. So bullets whose ticks are taken to 0
/// each tick, or that lose their `Bullet2D`, stop its volleys, and an emitter of bullets that never
/// hit stops at 640 volleys.
#[test]
fn an_emitter_keeps_at_most_its_bullets_alive() {
    let gun = |ticks: u32| {
        let mut world = World::default();
        let emitter = BulletEmitter2D {
            every: 1,
            count: 4,
            spread: TAU,
            ticks,
            ..BulletEmitter2D::default()
        };
        world.spawn((Transform::IDENTITY, emitter));
        world
    };
    let alive = |world: &World| world.query::<&Transform>().count() - 1;
    let mut world = gun(0);
    step(&mut world, 700);
    assert_eq!(
        alive(&world),
        4 * 640,
        "640 volleys that fly until they hit"
    );
    for strip in [false, true] {
        let mut world = gun(8);
        for _ in 0..64 {
            let bullets: Vec<Entity> = (world.query::<(Entity, &Bullet2D)>())
                .map(|(bullet, _)| bullet)
                .collect();
            for bullet in bullets {
                match strip {
                    false => world.get_mut::<Bullet2D>(bullet).expect("a bullet").ticks = 0,
                    true => drop(world.remove::<Bullet2D>(bullet)),
                }
            }
            step(&mut world, 1);
        }
        assert_eq!(alive(&world), 4 * 8, "stripped: {strip}");
    }
}

/// An emitter's light goes with each bullet it fires, disc or sprite. One without a light fires
/// bullets without one.
#[test]
fn an_emitters_light_goes_with_each_bullet() {
    let light = Light {
        kind: gg_world::LightKind::Point,
        color: Vec3::new(1.0, 0.5, 0.2),
        intensity: 2.0e6,
        range: Some(3.0),
        ..Light::default()
    };
    for (texture, light) in [
        (None, Some(light)),
        (Some(Texture::WHITE), Some(light)),
        (None, None),
    ] {
        let mut world = World::default();
        let emitter = BulletEmitter2D {
            count: 3,
            spread: TAU,
            texture,
            light,
            ..BulletEmitter2D::default()
        };
        world.spawn((Transform::IDENTITY, emitter));
        step(&mut world, 1);
        let bullets: Vec<Entity> = (world.query::<(Entity, &Bullet2D)>())
            .map(|(bullet, _)| bullet)
            .collect();
        let lights: Vec<_> = (bullets.iter())
            .map(|&bullet| world.get::<Light>(bullet).copied())
            .collect();
        assert_eq!(lights, [light; 3], "{texture:?}");
    }
}

/// An emitter's bullets show its cell of a sheet inside the cell's gutter, as wide as its `size`,
/// by its sampler. Without a cell they show the whole texture, as they do of one without a sheet.
#[test]
fn an_emitters_bullets_show_its_cell() {
    let sheet = Textures::default().add("shots", [1, 1], &[0; 4], Mipmaps::None);
    let sheet = sheet.expect("a texture");
    let cells = [[40, 14], [8, 12]];
    let cells = SheetCells::from_parts(cells, (1, 4), (None, 1.0), [0.0; 2], &[]);
    let described = Described {
        cells,
        normal: None,
        surface: None,
        packed: None,
    };
    let inside = [
        Vec2::new(21.0 / 40.0, 1.0 / 14.0),
        Vec2::new(29.0 / 40.0, 13.0 / 14.0),
    ];
    let whole = [Vec2::ZERO, Vec2::ONE];
    for (texture, cell, rect, tall) in [
        (sheet, 2, inside, 0.75),
        (sheet, u32::MAX, whole, 0.5),
        (Texture::WHITE, 2, whole, 0.5),
    ] {
        let mut world = World::default();
        (world.assets_mut()).add_texture(sheet, "shots.png".into(), "shots".into());
        (world.assets_mut()).set_sheet(sheet, Some(described.clone()));
        let emitter = BulletEmitter2D {
            texture: Some(texture),
            cell,
            sampler: Sampler::NearestClamp,
            size: 0.5,
            ..BulletEmitter2D::default()
        };
        world.spawn((Transform::IDENTITY, emitter));
        step(&mut world, 1);
        let mut fired = world.query::<(&Sprite, &Transform, &Bullet2D)>();
        let (sprite, at, _) = fired.next().expect("a bullet");
        assert_eq!((sprite.rect, sprite.sampler), (rect, Sampler::NearestClamp));
        assert_eq!(at.scale, Vec3::new(0.5, tall, 1.0));
    }
}

/// A bullet an emitter fires, a sprite or a disc with its mark and any light, measures no more
/// than an emitter counts for it.
#[test]
fn a_fired_bullet_measures_within_what_its_emitter_counts() {
    for texture in [None, Some(Texture::WHITE)] {
        for light in [None, Some(Light::default())] {
            let mut world = World::default();
            let emitter = BulletEmitter2D {
                texture,
                light,
                ..BulletEmitter2D::default()
            };
            world.spawn((Transform::IDENTITY, emitter));
            step(&mut world, 1);
            let fired = world.query::<(Entity, &Fired)>().next().expect("fired").0;
            let measured = world.measure_tree(&mut crate::ecs::Measured::default(), fired);
            let counted = emitter.made_bytes(&world) / emitter.most();
            assert!(measured <= counted, "{measured}: {texture:?}, {light:?}");
        }
    }
}

/// A bullet's `Fired` is the engine's: no set writes it, and no script gives or takes it away
/// (`reflect.read_only`), in a world that registered it as a bullet first had one.
#[test]
fn fired_is_read_only() {
    let mut world = World::default();
    world.spawn((Transform::IDENTITY, BulletEmitter2D::default()));
    step(&mut world, 1);
    let fired = world.query::<(Entity, &Fired)>().next().expect("fired").0;
    let set = world.set_field(fired, "Fired", "", &Value::Option(None));
    let set = set.expect_err("refused");
    let removed = world.remove_named(fired, "Fired").expect_err("refused");
    let other = world.spawn(Transform::IDENTITY);
    let added = world.add_named(other, "Fired", &Value::Option(None));
    let added = added.expect_err("refused");
    for error in [&set, &removed, &added] {
        assert_eq!(error.code(), "reflect.read_only", "{error:#}");
    }
    let says = |error: &gg_core::Error, text: &str| format!("{error:#}").contains(text);
    assert!(
        says(
            &set,
            "the engine keeps it, as it counts a bullet toward the emitter that fired it"
        ),
        "{set:#}"
    );
    let given = "the engine gives a bullet its `Fired` as an emitter fires it, and counts the \
                 bullet toward the emitter while it lives: a script gives and takes away none";
    assert!(says(&removed, given), "{removed:#}");
    assert!(says(&added, given), "{added:#}");
}

#[test]
fn a_snapshot_flies_bullets_as_its_world_does() {
    let mut world = World::default();
    barrage(&mut world);
    step(&mut world, 50);
    let mut copy = world.clone();
    step(&mut world, 50);
    step(&mut copy, 50);
    assert!(world.query::<&Bullet2D>().count() > 50);
    assert_eq!(world.hash(), copy.hash());
}

/// A boss's volleys at a moving ship among walls: rings that spin, petals that turn and speed up,
/// and fans aimed at the ship.
fn barrage(world: &mut World) {
    for (at, size) in [
        (Vec2::new(0.0, 8.0), Vec2::new(16.0, 1.0)),
        (Vec2::new(0.0, -8.0), Vec2::new(16.0, 1.0)),
        (Vec2::new(-8.0, 0.0), Vec2::new(1.0, 16.0)),
        (Vec2::new(8.0, 0.0), Vec2::new(1.0, 16.0)),
    ] {
        wall(world, at, size, 1);
    }
    let at = Transform::from_translation(DVec3::new(2.0, -5.0, 0.0));
    let body = RigidBody2D {
        body_type: BodyType::Kinematic,
        velocity: Vec2::new(-0.5, 0.0),
        ..RigidBody2D::default()
    };
    let ship = world.spawn((at, body, BoxCollider2D::default()));
    let emitters = [
        BulletEmitter2D {
            every: 5,
            count: 9,
            spread: TAU,
            spin: 0.3,
            ..BulletEmitter2D::default()
        },
        BulletEmitter2D {
            every: 7,
            count: 6,
            spread: TAU,
            turn: 0.8,
            acceleration: 1.5,
            radius: 0.15,
            ..BulletEmitter2D::default()
        },
        BulletEmitter2D {
            every: 11,
            count: 3,
            spread: 0.4,
            target: Some(ship),
            speed: 9.0,
            ..BulletEmitter2D::default()
        },
    ];
    for emitter in emitters {
        let at = Transform::from_translation(DVec3::new(0.0, 4.0, 0.0));
        world.spawn((at, emitter));
    }
}

/// The world's hash after four seconds of a barrage.
///
/// CI checks it on every platform. A difference on only some platforms is a determinism bug, not
/// a value to change here.
#[test]
fn a_barrage_hashes_as_its_reference_says() {
    let mut world = World::seeded(7);
    barrage(&mut world);
    step(&mut world, 256);
    assert!(world.query::<&Bullet2D>().count() > 100);
    let content = world.hash().content;
    assert_eq!(content, 0x3400_9abf_f552_54d7, "{content:#018x}");
}

/// An emitter with `spread > TAU` still emits an even ring, and a bullet with a negative radius
/// sweeps cleanly without panicking.
#[test]
fn spread_past_tau_emits_an_even_ring_and_negative_bullet_radius_clamps() {
    let mut world = World::default();
    let emitter = BulletEmitter2D {
        every: 4,
        count: 4,
        spread: 4.0 * TAU,
        angle: 0.0,
        speed: 2.0,
        ..BulletEmitter2D::default()
    };
    world.spawn((Transform::IDENTITY, emitter));
    step(&mut world, 1);
    let fired = velocities(&world);
    assert_eq!(fired.len(), 4);
    for (n, velocity) in fired.iter().enumerate() {
        let way = PI / 2.0 * n as f32;
        assert!(
            near(*velocity, Vec2::new(libm::cosf(way), libm::sinf(way)) * 2.0),
            "{n}: {velocity}"
        );
    }

    let mut world = World::default();
    wall(&mut world, Vec2::new(2.0, 0.0), Vec2::ONE, u32::MAX);
    let shot = shoot(
        &mut world,
        Vec2::ZERO,
        Vec2::new(4.0, 0.0),
        Bullet2D {
            radius: -1.0,
            ..Bullet2D::default()
        },
    );
    step(&mut world, 4);
    assert!(transform(&world, shot).translation.is_finite());
}

/// What 4,000 bullets cost, 100 spawned and 100 ending each tick, beside 20 targets.
#[test]
#[ignore = "a measurement, run in release"]
fn bullets_probe() {
    let mut world = World::default();
    for n in 0..20 {
        wall(
            &mut world,
            Vec2::new(n as f32 * 3.0 - 30.0, 20.0),
            Vec2::ONE,
            1,
        );
    }
    let emitter = BulletEmitter2D {
        every: 1,
        count: 100,
        spread: TAU,
        spin: 0.05,
        ticks: 40,
        speed: 8.0,
        filter: 1,
        ..BulletEmitter2D::default()
    };
    world.spawn((Transform::IDENTITY, emitter));
    step(&mut world, 80);
    let mut times: Vec<f64> = (0..200)
        .map(|_| {
            let start = Instant::now();
            step_physics(&mut world);
            start.elapsed().as_secs_f64() * 1_000.0
        })
        .collect();
    times.sort_by(f64::total_cmp);
    let live = world.query::<&Bullet2D>().count();
    println!(
        "{live} bullets: a step's median {:.3} ms, p95 {:.3} ms",
        times[100], times[190]
    );
}
