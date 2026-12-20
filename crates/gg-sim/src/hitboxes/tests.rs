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

/// Deterministic PRNG for hitbox fuzzing.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn range_usize(&mut self, max: usize) -> usize {
        (self.next() as usize) % max
    }

    fn f32_signed(&mut self, scale: f32) -> f32 {
        let u = (self.next() >> 40) as f32 / ((1u32 << 24) as f32);
        (u * 2.0 - 1.0) * scale
    }
}

/// Reference naive N² hitbox step mirroring the canonical specification bit-for-bit.
fn step_reference(world: &mut World) {
    let mut fighters: Vec<(EntityId, Entity, Option<u32>)> = world
        .query::<(Entity, &Hitboxes)>()
        .map(|(e, _)| (world.id(e).expect("alive"), e, None))
        .collect();
    fighters.sort_unstable_by_key(|&(id, ..)| id);
    for &(_, entity, _) in &fighters {
        if world.get::<Hitboxes>(entity).is_some_and(|hb| hb.stop > 0) {
            world.get_mut::<Hitboxes>(entity).expect("queried").stop -= 1;
        }
    }
    let mut out = Vec::new();
    for (fighter, (_, entity, swing)) in fighters.iter_mut().enumerate() {
        let placed = world.global_transform(*entity).expect("alive").matrix;
        let (cell, flipped) = shown(world, *entity);
        let hitboxes = world.get::<Hitboxes>(*entity).expect("queried");
        let untouchable =
            (world.get::<crate::PlatformerMotor>(*entity)).is_some_and(|motor| motor.invulnerable);
        for hitbox in hitboxes.out_on(cell) {
            if untouchable && hitbox.kind == HitboxKind::Hurt {
                continue;
            }
            if hitbox.kind == HitboxKind::Attack && swing.is_none() {
                *swing = Some(hitbox.swing);
            }
            let bounds = hitbox.bounds(&placed, flipped);
            if !bounds[0].is_finite()
                || !bounds[1].is_finite()
                || !(bounds[0].x < bounds[1].x && bounds[0].y < bounds[1].y)
            {
                continue;
            }
            out.push((fighter, *hitbox, bounds));
        }
    }
    for &(_, entity, swing) in &fighters {
        if world
            .get::<Hitboxes>(entity)
            .is_some_and(|was| was.swing != swing)
        {
            let hb = world.get_mut::<Hitboxes>(entity).expect("queried");
            hb.swing = swing;
            hb.struck.clear();
        }
    }
    let mut hits = Vec::new();
    'fighters: for (fighter, &(_, attacker, _)) in fighters.iter().enumerate() {
        let struck = &world.get::<Hitboxes>(attacker).expect("queried").struck;
        let first = hits.len();
        for &(af, ahb, abounds) in &out {
            if af != fighter || ahb.kind != HitboxKind::Attack {
                continue;
            }
            for &(hf, hhb, hbounds) in &out {
                if hits.len() == MOST_HITS {
                    break 'fighters;
                }
                if struck.len() + (hits.len() - first) >= MOST_STRUCK {
                    break;
                }
                let defender = fighters[hf].1;
                if hhb.kind != HitboxKind::Hurt
                    || hf == fighter
                    || struck.contains(&defender)
                    || hits[first..].iter().any(|h: &Hit| h.defender == defender)
                {
                    continue;
                }
                let ([a_min, a_max], [b_min, b_max]) = (abounds, hbounds);
                if a_min.x < b_max.x && b_min.x < a_max.x && a_min.y < b_max.y && b_min.y < a_max.y
                {
                    let (min, max) = (a_min.max(b_min), a_max.min(b_max));
                    hits.push(Hit {
                        attacker,
                        defender,
                        point: ((min + max) * 0.5).as_vec2(),
                        damage: ahb.damage,
                        stop: ahb.stop,
                    });
                }
            }
        }
    }
    let dt = Tick::DT.as_secs_f32();
    for hit in &hits {
        let attacker = world.get_mut::<Hitboxes>(hit.attacker).expect("queried");
        attacker.struck.push(hit.defender);
        for entity in [hit.attacker, hit.defender] {
            let hb = world.get_mut::<Hitboxes>(entity).expect("queried");
            hb.stop = hb.stop.max(hit.stop);
            if let Some(fb) = world.get_mut::<Flipbook>(entity) {
                fb.delay = fb.delay.max(hit.stop as f32 * dt);
            }
        }
        world.send(hit.defender, "Hit", hit).expect("alive");
        world.send(hit.attacker, "HitLanded", hit).expect("alive");
    }
}

/// Captures exact bit-level `Hit` events sent on the last tick.
fn exact_events(world: &mut World) -> Vec<(Entity, String, Value)> {
    world.turn_events();
    (0..)
        .map_while(|i| world.received_event(i))
        .map(|(to, name, val)| (to, name.to_owned(), val.clone()))
        .collect()
}

/// Randomized fuzz suite verifying bit-for-bit equivalence between the CSR spatial hash grid and
/// the reference N² resolver across multi-attack/multi-hurt boxes, swings, `MOST_HITS`,
/// `MOST_STRUCK`, giant 10,000-unit boxes, `1e30` outliers, tiny boxes, and touching edges.
#[test]
fn spatial_grid_matches_naive_reference_fuzz() {
    let mut rng = Rng(0x5eed_cafe_1234_5678);

    // 1. Randomized multi-tick scenarios covering sparse, dense, giant, extreme, and tiny boxes.
    for case in 0..16u64 {
        let mut fast = World::seeded(100 + case);
        let n = match case {
            0 => 5,  // below LINEAR_THRESHOLD
            1 => 16, // exact LINEAR_THRESHOLD
            2 => 64, // high overlap / MOST_HITS pressure
            _ => 24 + rng.range_usize(40),
        };
        let mut entities = Vec::with_capacity(n);
        for i in 0..n {
            let (x, y) = match (case, i % 10) {
                // Extreme 1e30 outliers (both overlapping pairs and distant).
                (_, 9) if case % 2 == 0 => (1.0e30, 1.0e30),
                (_, 8) if case % 2 == 0 => (-1.0e30, 1.0e30),
                // Exact touching edges on integer grid.
                (3, _) => ((i % 8) as f64, (i / 8) as f64),
                (2, _) => (
                    f64::from(rng.f32_signed(1.5)),
                    f64::from(rng.f32_signed(1.5)),
                ),
                _ => (
                    f64::from(rng.f32_signed(12.0)),
                    f64::from(rng.f32_signed(12.0)),
                ),
            };
            let box_count = 1 + rng.range_usize(5);
            let mut boxes = Vec::with_capacity(box_count);
            for b in 0..box_count {
                let kind = if (b == 0 && i % 3 != 0) || rng.next().is_multiple_of(2) {
                    HitboxKind::Hurt
                } else {
                    HitboxKind::Attack
                };
                let (center, size) = if i == 0 && b == 0 && case % 3 == 0 {
                    // Giant 10,000x10,000 hurt/attack box (routes to `large` or query fallback).
                    (Vec2::ZERO, Vec2::splat(10_000.0))
                } else if i == 1 && b == 0 && case % 3 == 1 {
                    // Tiny sub-1e-6 box.
                    (Vec2::ZERO, Vec2::splat(1.0e-9))
                } else if case == 3 {
                    // Exact unit square for touching-edge tests.
                    (Vec2::ZERO, Vec2::ONE)
                } else {
                    (
                        Vec2::new(rng.f32_signed(2.0), rng.f32_signed(2.0)),
                        Vec2::new(
                            0.25 + rng.f32_signed(2.5).abs(),
                            0.25 + rng.f32_signed(2.5).abs(),
                        ),
                    )
                };
                boxes.push(Hitbox {
                    kind,
                    first: 0,
                    frames: 1 + (rng.next() % 3) as u32,
                    center,
                    size,
                    damage: 1 + (rng.next() % 10) as u32,
                    stop: (rng.next() % 3) as u32,
                    swing: (rng.next() % 3) as u32,
                });
            }
            let at = Transform::from_translation(DVec3::new(x, y, 0.0));
            let hb = Hitboxes {
                boxes,
                ..Hitboxes::default()
            };
            let flipped = rng.next().is_multiple_of(3);
            let mut sprite = Sprite::default();
            if flipped {
                sprite.rect = [Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)];
            }
            let e = fast.spawn((at, sprite, hb));
            entities.push(e);
        }

        let mut slow = fast.clone();
        for t in 0..4u32 {
            // Mutate swings and positions between ticks to exercise struck_mark & entity_to_fighter.
            if t > 0 {
                for (idx, &e) in entities.iter().enumerate() {
                    let dx = f64::from(rng.f32_signed(0.8));
                    let dy = f64::from(rng.f32_signed(0.8));
                    let flip_swing = idx % 5 == (t as usize % 5);
                    for w in [&mut fast, &mut slow] {
                        let tr = w.get_mut::<Transform>(e).expect("alive");
                        if tr.translation.x.abs() < 1.0e20 {
                            tr.translation.x += dx;
                            tr.translation.y += dy;
                        }
                        if flip_swing {
                            let hb = w.get_mut::<Hitboxes>(e).expect("alive");
                            for b in &mut hb.boxes {
                                b.swing = b.swing.wrapping_add(1);
                            }
                        }
                    }
                }
            }
            step(&mut fast);
            step_reference(&mut slow);
            assert_eq!(
                exact_events(&mut fast),
                exact_events(&mut slow),
                "case {case} tick {t}: events differ"
            );
            assert_eq!(
                fast.hash(),
                slow.hash(),
                "case {case} tick {t}: world hash differs"
            );
        }
    }

    // 2. Explicit MOST_HITS (1024) and MOST_STRUCK (256) saturation parity with multi-hurt boxes.
    let mut fast = World::seeded(999);
    let big_attacker = fighter(
        &mut fast,
        0.0,
        vec![
            Hitbox {
                kind: HitboxKind::Attack,
                center: Vec2::ZERO,
                size: Vec2::splat(20.0),
                damage: 7,
                stop: 1,
                swing: 0,
                first: 0,
                frames: 4,
            },
            Hitbox {
                kind: HitboxKind::Attack,
                center: Vec2::new(1.0, 0.0),
                size: Vec2::splat(20.0),
                damage: 9,
                stop: 2,
                swing: 0,
                first: 0,
                frames: 4,
            },
        ],
        None,
    );
    for i in 0..300 {
        let x = ((i % 20) as f64 - 10.0) * 0.4;
        let y = ((i / 20) as f64 - 7.5) * 0.4;
        let e = fast.spawn((
            Transform::from_translation(DVec3::new(x, y, 0.0)),
            Hitboxes {
                boxes: vec![
                    Hitbox {
                        kind: HitboxKind::Hurt,
                        center: Vec2::new(-0.2, 0.0),
                        size: Vec2::new(0.8, 0.8),
                        frames: 4,
                        ..Hitbox::default()
                    },
                    Hitbox {
                        kind: HitboxKind::Hurt,
                        center: Vec2::new(0.2, 0.1),
                        size: Vec2::new(0.8, 0.8),
                        frames: 4,
                        ..Hitbox::default()
                    },
                ],
                ..Hitboxes::default()
            },
        ));
        let _ = e;
    }
    let mut slow = fast.clone();
    for t in 0..3 {
        step(&mut fast);
        step_reference(&mut slow);
        assert_eq!(
            exact_events(&mut fast),
            exact_events(&mut slow),
            "sat tick {t}"
        );
        assert_eq!(fast.hash(), slow.hash(), "sat hash tick {t}");
    }
    assert_eq!(
        fast.get::<Hitboxes>(big_attacker)
            .expect("alive")
            .struck
            .len(),
        MOST_STRUCK
    );
}

/// Steady hitbox ticks with active spatial hash grid (100 fighters moving across cell boundaries,
/// already-struck swings, and live attack/hurt boxes) allocate zero heap memory.
#[test]
fn steady_hitbox_ticks_allocate_nothing() {
    let mut world = World::seeded(77);
    let mut entities = Vec::with_capacity(100);
    for i in 0..100 {
        let x = (i % 10) as f64 * 1.1;
        let y = (i / 10) as f64 * 1.1;
        let e = world.spawn((
            Transform::from_translation(DVec3::new(x, y, 0.0)),
            Hitboxes {
                boxes: vec![attack(0, 64), hurt()],
                ..Hitboxes::default()
            },
        ));
        entities.push(e);
    }
    // Warm up workspaces and settle initial swing hits.
    for _ in 0..4 {
        step(&mut world);
        world.turn_events();
    }
    let (allocated, ()) = crate::allocations::counted(|| {
        for tick in 0..20 {
            let delta = if tick % 2 == 0 { 0.05 } else { -0.05 };
            for &e in &entities {
                world.get_mut::<Transform>(e).expect("alive").translation.x += delta;
            }
            step(&mut world);
            world.turn_events();
        }
    });
    assert_eq!(allocated, 0, "steady hitbox ticks must allocate nothing");
}

/// 5,000 sparse fighters step quickly via the CSR spatial hash grid and produce exact hits.
#[test]
fn five_thousand_sparse_fighters_step_quickly() {
    let mut world = World::seeded(5000);
    // Arrange 5,000 fighters in 2,500 isolated pairs spaced 10 units apart: each left fighter hits
    // its partner on the right, and nothing else.
    for pair in 0..2_500 {
        let col = (pair % 50) as f64 * 10.0;
        let row = (pair / 50) as f64 * 10.0;
        // First 200 pairs have active attacks; the remaining 4,600 fighters only have hurt boxes
        // so hits stay well below MOST_HITS = 1024 and every single expected hit resolves.
        if pair < 200 {
            world.spawn((
                Transform::from_translation(DVec3::new(col, row, 0.0)),
                Hitboxes {
                    boxes: vec![attack(0, 64), hurt()],
                    ..Hitboxes::default()
                },
            ));
            world.spawn((
                Transform::from_translation(DVec3::new(col + 1.0, row, 0.0)),
                Hitboxes {
                    boxes: vec![hurt()],
                    ..Hitboxes::default()
                },
            ));
        } else {
            world.spawn((
                Transform::from_translation(DVec3::new(col, row, 0.0)),
                Hitboxes {
                    boxes: vec![hurt()],
                    ..Hitboxes::default()
                },
            ));
            world.spawn((
                Transform::from_translation(DVec3::new(col + 3.0, row, 0.0)),
                Hitboxes {
                    boxes: vec![hurt()],
                    ..Hitboxes::default()
                },
            ));
        }
    }
    step(&mut world);
    let hits = sent(&mut world, "Hit");
    assert_eq!(hits.len(), 200, "exact sparse hits across 5,000 fighters");
    // Second tick (same swing): 0 new hits.
    step(&mut world);
    assert!(sent(&mut world, "Hit").is_empty());
}
