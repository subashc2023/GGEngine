//! Hitboxes, tested: boxes out by cell, where they're placed, the order hits resolve in, a hit
//! per swing, hit-stop, and runs that go alike.

use gg_core::math::{DVec3, Quat, Vec3};
use gg_world::WorldInternal;

use super::*;
use crate::reflect::Value;
use crate::{Playback, Transform, step_animation, step_physics};

/// A tick of what hits read: animation, then physics, which resolves hits last.
fn tick(world: &mut World) {
    step_animation(world);
    step_physics(world);
}

/// The events of `name` the last tick sent, as scripts receive them in the next: each one's
/// entity, attacker and defender.
fn sent(world: &mut World, name: &str) -> Vec<(Entity, Entity, Entity)> {
    world.turn_events();
    let entity = |event: &Value, field: &str| match event {
        Value::Struct(fields) => match fields.iter().find(|(name, _)| name.as_ref() == field) {
            Some((_, Value::Entity(entity))) => *entity,
            other => panic!("{field}: {other:?}"),
        },
        other => panic!("{other:?}"),
    };
    (0..)
        .map_while(|at| world.received_event(at))
        .filter(|(_, sent, _)| *sent == name)
        .map(|(to, _, event)| (to, entity(event, "attacker"), entity(event, "defender")))
        .collect()
}

/// A fighter at `x` with `boxes` and, if any, `flipbook`.
fn fighter(world: &mut World, x: f64, boxes: Vec<Hitbox>, flipbook: Option<Flipbook>) -> Entity {
    let at = Transform::from_translation(DVec3::new(x, 0.0, 0.0));
    let hitboxes = Hitboxes {
        boxes,
        ..Hitboxes::default()
    };
    match flipbook {
        Some(flipbook) => world.spawn((at, Sprite::default(), flipbook, hitboxes)),
        None => world.spawn((at, hitboxes)),
    }
}

/// An attack box reaching from the origin to 1 across, on the cells from `first`.
fn attack(first: u32, frames: u32) -> Hitbox {
    Hitbox {
        kind: HitboxKind::Attack,
        first,
        frames,
        center: Vec2::new(0.5, 0.0),
        size: Vec2::new(1.0, 0.5),
        ..Hitbox::default()
    }
}

/// A hurt box a unit square round the origin, on every cell up to 64.
fn hurt() -> Hitbox {
    Hitbox {
        frames: 64,
        ..Hitbox::default()
    }
}

/// A tick resolves at most [`MOST_HITS`] hits, in the order hits resolve, and a swing strikes at
/// most [`MOST_STRUCK`] entities. So 64 fighters on one spot, each striking every other, send at
/// most 1,024 of each event a tick, and a swing among 300 strikes 256 of them.
#[test]
fn hits_stop_at_their_most_a_tick_and_a_swing() {
    let mut world = World::default();
    for _ in 0..64 {
        fighter(&mut world, 0.0, vec![attack(0, 64), hurt()], None);
    }
    tick(&mut world);
    let landed = sent(&mut world, "HitLanded");
    assert_eq!(landed.len(), 1024, "a tick's hits");
    let mut world = World::default();
    let attacker = fighter(&mut world, 0.0, vec![attack(0, 64)], None);
    for _ in 0..300 {
        fighter(&mut world, 0.5, vec![hurt()], None);
    }
    for _ in 0..4 {
        tick(&mut world);
    }
    let struck = &world.get::<Hitboxes>(attacker).expect("a fighter").struck;
    assert_eq!(struck.len(), 256, "a swing's");
}

/// A box is out on the cells from its first for its frames, and a flipbook's cell decides which
/// are out. At 16 cells a second, a cell lasts 4 of 64 ticks, so an attack on cell 2 hits at the
/// eighth tick, the first that shows it.
#[test]
fn boxes_are_out_on_their_cells_as_the_flipbook_shows_them() {
    let hitbox = attack(2, 3);
    let out: Vec<u32> = (0..8).filter(|&cell| hitbox.out_on(cell)).collect();
    assert_eq!(out, [2, 3, 4]);
    let edge = Hitbox {
        first: u32::MAX,
        ..hitbox
    };
    assert!(edge.out_on(u32::MAX), "counted past u32 without wrapping");

    let mut world = World::seeded(3);
    let flipbook = Flipbook {
        columns: 8,
        frames: 8,
        rate: 16.0,
        playback: Playback::Loop,
        ..Flipbook::default()
    };
    let attacker = fighter(&mut world, 0.0, vec![attack(2, 1)], Some(flipbook));
    let defender = fighter(&mut world, 1.2, vec![hurt()], None);
    let mut struck_at = Vec::new();
    for at in 1..=40 {
        tick(&mut world);
        if !sent(&mut world, "Hit").is_empty() {
            struck_at.push(at);
        }
    }
    // Cell 2 shows from the eighth tick of each round of 32, and each showing is a swing.
    assert_eq!(struck_at, [8, 40]);
    let hitboxes = world.get::<Hitboxes>(attacker).expect("a fighter");
    assert_eq!(hitboxes.swing, Some(0));
    assert_eq!(hitboxes.struck, [defender]);
}

/// A box is in its entity's space: placed, scaled and turned with it, and kept upright. A sprite
/// flipped across mirrors it.
#[test]
fn boxes_place_with_their_entity_and_mirror_with_its_sprite() {
    let hitbox = Hitbox {
        center: Vec2::new(0.25, 0.1),
        size: Vec2::new(0.5, 0.2),
        ..Hitbox::default()
    };
    let placed = Transform::from_translation(DVec3::new(10.0, -2.0, 1.0))
        .with_scale(Vec3::new(2.0, 3.0, 1.0))
        .matrix();
    let close = |[min, max]: [DVec2; 2], want: [[f64; 2]; 2]| {
        let near = |a: DVec2, b: [f64; 2]| (a - DVec2::from(b)).abs().max_element() < 1.0e-6;
        near(min, want[0]) && near(max, want[1])
    };
    let bounds = hitbox.bounds(&placed, false);
    assert!(close(bounds, [[10.0, -2.0], [11.0, -1.4]]), "{bounds:?}");
    let bounds = hitbox.bounds(&placed, true);
    assert!(close(bounds, [[9.0, -2.0], [10.0, -1.4]]), "{bounds:?}");
    // A quarter turn swaps its width and height, and turns its middle.
    let turned =
        Transform::IDENTITY.with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_2));
    let bounds = hitbox.bounds(&turned.matrix(), false);
    assert!(close(bounds, [[-0.2, 0.0], [0.0, 0.5]]), "{bounds:?}");

    // Mirrored by its sprite, the attack reaches the other way.
    let mut world = World::seeded(5);
    let flipped = Flipbook::default();
    let attacker = fighter(&mut world, 0.0, vec![attack(0, 1)], Some(flipped));
    let behind = fighter(&mut world, -1.2, vec![hurt()], None);
    let ahead = fighter(&mut world, 1.2, vec![hurt()], None);
    let sprite = world.get_mut::<Sprite>(attacker).expect("a sprite");
    sprite.rect = [Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)];
    tick(&mut world);
    assert_eq!(sent(&mut world, "Hit"), [(behind, attacker, behind)]);
    assert!(world.contains(ahead));
}

/// Hits resolve by the attackers' IDs, then the defenders', whatever order the entities were
/// spawned in. Every hit of a tick is found before any applies, so fighters in reach of each other
/// all trade. Boxes whose edges only touch don't meet.
#[test]
fn hits_resolve_in_order_of_ids_and_trade() {
    let mut world = World::seeded(11);
    let boxes = || {
        let reach = Hitbox {
            size: Vec2::new(4.0, 0.5),
            center: Vec2::ZERO,
            ..attack(0, 1)
        };
        vec![reach, hurt()]
    };
    let fighters: Vec<Entity> = [0.0, 1.0, -1.0]
        .into_iter()
        .map(|x| fighter(&mut world, x, boxes(), None))
        .collect();
    // Reaches 2 each way from 0.0; a hurt box reaches 0.5 each way from 2.5, so the edges touch.
    let touching = fighter(&mut world, 2.5, vec![hurt()], None);
    tick(&mut world);
    let mut by_id = fighters.clone();
    by_id.sort_by_key(|&entity| world.id(entity));
    assert_ne!(by_id, fighters, "IDs ordered apart from spawns");
    let mut want = Vec::new();
    for &attacker in &by_id {
        let mut defenders = fighters.clone();
        if attacker == fighters[1] {
            // From 1.0 it reaches the box at 2.5, past touching.
            defenders.push(touching);
        }
        defenders.retain(|&defender| defender != attacker);
        defenders.sort_by_key(|&defender| world.id(defender));
        want.extend(defenders.into_iter().map(|defender| (attacker, defender)));
    }
    let landed: Vec<_> = sent(&mut world, "HitLanded")
        .into_iter()
        .map(|(to, attacker, defender)| {
            assert_eq!(to, attacker);
            (attacker, defender)
        })
        .collect();
    assert_eq!(landed, want);
    assert!(
        !want
            .iter()
            .any(|&(attacker, defender)| defender == touching && attacker != fighters[1]),
        "edges that touch don't meet"
    );
}

/// A swing hits each entity once however long its box is out. Another `swing` hits again, and so
/// does the same one after a tick without an attack box.
#[test]
fn a_swing_hits_each_entity_once() {
    let mut world = World::seeded(13);
    let attacker = fighter(&mut world, 0.0, vec![attack(0, 1)], None);
    let defender = fighter(&mut world, 1.2, vec![hurt()], None);
    let mut hits = 0;
    let mut run = |world: &mut World, ticks: usize| {
        for _ in 0..ticks {
            tick(world);
            hits += sent(world, "Hit").len();
        }
        hits
    };
    assert_eq!(run(&mut world, 20), 1, "one swing");
    let struck = &world.get::<Hitboxes>(attacker).expect("a fighter").struck;
    assert_eq!(struck, &[defender]);
    world
        .get_mut::<Hitboxes>(attacker)
        .expect("a fighter")
        .boxes[0]
        .swing = 1;
    assert_eq!(run(&mut world, 20), 2, "another swing");
    world
        .get_mut::<Hitboxes>(attacker)
        .expect("a fighter")
        .boxes[0]
        .first = 1;
    assert_eq!(run(&mut world, 1), 2, "no attack box out");
    assert_eq!(
        world.get::<Hitboxes>(attacker).expect("a fighter").swing,
        None
    );
    world
        .get_mut::<Hitboxes>(attacker)
        .expect("a fighter")
        .boxes[0]
        .first = 0;
    assert_eq!(run(&mut world, 20), 3, "the same swing, again");
}

/// A hit holds both fighters' flipbooks on their cells for the attack's `stop` ticks, and their
/// `stop` counts down to 0 as the wait ends.
#[test]
fn hit_stop_holds_both_flipbooks_for_its_ticks() {
    let mut world = World::seeded(17);
    let flipbook = Flipbook {
        columns: 8,
        frames: 8,
        rate: 64.0,
        playback: Playback::Loop,
        ..Flipbook::default()
    };
    let stopping = Hitbox {
        stop: 6,
        ..attack(0, 8)
    };
    let attacker = fighter(&mut world, 0.0, vec![stopping], Some(flipbook));
    let defender = fighter(&mut world, 1.2, vec![hurt()], Some(flipbook));
    tick(&mut world);
    assert_eq!(sent(&mut world, "Hit").len(), 1);
    let state = |world: &World, entity| {
        let cell = world.get::<Flipbook>(entity).expect("a flipbook").cell();
        (cell, world.get::<Hitboxes>(entity).expect("a fighter").stop)
    };
    for left in (0..6).rev() {
        tick(&mut world);
        assert_eq!(state(&world, attacker), (1, left), "held on cell 1");
        assert_eq!(state(&world, defender), (1, left));
    }
    tick(&mut world);
    assert_eq!(state(&world, attacker), (2, 0), "playing again");
    assert_eq!(state(&world, defender), (2, 0));
    assert_eq!(sent(&mut world, "Hit").len(), 0, "the same swing");
}

/// Two fighters walking at each other, swinging as their flipbooks loop, go alike from the start
/// and from a copy taken mid-fight, as rollback restores one: the same hashes and hits each tick.
#[test]
fn a_fight_goes_alike_from_the_start_and_from_a_copy() {
    let fight = || {
        let mut world = World::seeded(19);
        let swings = Flipbook {
            columns: 6,
            frames: 6,
            rate: 12.0,
            playback: Playback::Loop,
            ..Flipbook::default()
        };
        let boxes = |stop| {
            let jab = Hitbox {
                stop,
                damage: 3,
                ..attack(2, 1)
            };
            let kick = Hitbox {
                swing: 1,
                center: Vec2::new(0.7, -0.2),
                ..jab
            };
            vec![hurt(), jab, Hitbox { first: 4, ..kick }]
        };
        let left = fighter(&mut world, -3.0, boxes(4), Some(swings));
        let right = Flipbook {
            delay: 0.1,
            ..swings
        };
        let right = fighter(&mut world, 3.0, boxes(2), Some(right));
        let sprite = world.get_mut::<Sprite>(right).expect("a sprite");
        sprite.rect = [Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)];
        (world, [left, right])
    };
    let walk = |world: &mut World, fighters: [Entity; 2]| {
        for (entity, way) in fighters.into_iter().zip([1.0, -1.0]) {
            if world.get::<Hitboxes>(entity).expect("a fighter").stop > 0 {
                continue;
            }
            let at = &mut world
                .get_mut::<Transform>(entity)
                .expect("placed")
                .translation;
            if at.x.abs() > 0.6 {
                at.x += way * 0.05;
            }
        }
    };
    let run = |world: &mut World, fighters, ticks| {
        let mut seen = Vec::new();
        for _ in 0..ticks {
            walk(world, fighters);
            tick(world);
            seen.push((world.hash().content, sent(world, "Hit")));
        }
        seen
    };
    let (mut world, fighters) = fight();
    let first = run(&mut world, fighters, 120);
    let hits: usize = first.iter().map(|(_, hits)| hits.len()).sum();
    assert!(hits >= 4, "they trade blows: {hits}");
    let (mut again, fighters) = fight();
    assert_eq!(run(&mut again, fighters, 120), first, "from the start");

    let (mut world, fighters) = fight();
    let before = run(&mut world, fighters, 50);
    let mut copy = world.clone();
    let after = run(&mut world, fighters, 70);
    assert_eq!(run(&mut copy, fighters, 70), after, "from a copy");
    assert_eq!([before, after].concat(), first);
}

/// Non-finite and zero-area attack hitboxes never strike defenders.
#[test]
fn non_finite_attack_hitboxes_never_strike() {
    let mut world = World::seeded(23);
    let bad = vec![
        Hitbox {
            center: Vec2::NAN,
            ..attack(0, 1)
        },
        Hitbox {
            size: Vec2::NAN,
            ..attack(0, 1)
        },
        Hitbox {
            center: Vec2::INFINITY,
            ..attack(0, 1)
        },
        Hitbox {
            size: Vec2::INFINITY,
            ..attack(0, 1)
        },
        Hitbox {
            center: Vec2::ZERO,
            size: Vec2::ZERO,
            ..attack(0, 1)
        },
    ];
    fighter(&mut world, 0.0, bad, None);
    fighter(&mut world, 0.0, vec![hurt()], None);
    tick(&mut world);
    assert!(sent(&mut world, "Hit").is_empty());
    assert!(sent(&mut world, "HitLanded").is_empty());
}
