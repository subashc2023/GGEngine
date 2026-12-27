//! Hordes, tested: seeking, keeping apart, touching, hits, deaths and drops, pickups, spawns,
//! determinism, allocations and cost.

use std::time::Instant;

use gg_core::math::{DVec3, Vec2, Vec3, libm};
use gg_world::WorldInternal;

use crate::ecs::Bundle;
use crate::horde::*;
use crate::reflect::{Reflect, Value};
use crate::{
    BodyType, BoxCollider2D, Bullet2D, BulletEmitter2D, Context, Entity, NavMeshVolume2D, Prefab,
    PrefabRoot, RigidBody2D, Tick, Transform, World, step_physics,
};

/// What swarmers and spawners measure through the prefabs they reach, pinned: a gem, a minion that
/// drops it, and a boss that drops it and keeps minions, counted alone, spawned, and in the world.
#[test]
fn swarms_measure_as_pinned() {
    use crate::Name;
    use crate::ecs::Measured;

    let mut world = World::seeded(1);
    let registered = world.register_all::<(Transform, Name, SwarmSpawner2D, Swarmer2D)>();
    registered.expect("described");
    let scene = |entities: &[&str]| format!("(entities: {{{}}})\n", entities.join(", "));
    let texts = [
        (
            "gem.prefab",
            scene(&["\"0000000000000a01\": (Name: (\"gem\"))"]),
        ),
        (
            "minion.prefab",
            scene(&["\"0000000000000a01\": (Swarmer2D: (drop: Some(\"gem.prefab\")))"]),
        ),
        (
            "boss.prefab",
            scene(&[
                "\"0000000000000a01\": (Swarmer2D: (drop: Some(\"gem.prefab\"), health: 40))",
                "\"0000000000000a02\": (SwarmSpawner2D: (prefab: Some(\"minion.prefab\"), \
                 most: 50), Parent: (\"0000000000000a01\"))",
            ]),
        ),
    ];
    let assets = world.assets_mut();
    let [gem, minion, boss] = texts.map(|(path, text)| {
        assets.add_prefab(path.into(), path.into(), Some(text.as_str().into()))
    });
    let counted = [
        world.instance_bytes(gem),
        world.instance_bytes(minion),
        world.instance_bytes(boss),
        world.spawned_bytes(minion, 10),
        world.spawned_bytes(boss, 3),
    ];
    world.spawn(SwarmSpawner2D {
        prefab: Some(boss),
        most: 2,
        ..SwarmSpawner2D::default()
    });
    world.spawn(Swarmer2D {
        drop: Some(minion),
        ..Swarmer2D::default()
    });
    let measured = world.measure(&mut Measured::default());
    assert_eq!((counted, measured), ([299, 592, 912, 8910, 48183], 49399));
}

/// Steps `world`'s physics `ticks` times, turning its events as each tick starts.
fn tick(world: &mut World, ticks: u32) {
    for _ in 0..ticks {
        world.turn_events();
        step_physics(world);
    }
}

/// The events named `name` that the last tick sent, as scripts receive them in the next.
fn received(world: &mut World, name: &str) -> Vec<(Entity, Value)> {
    world.turn_events();
    (0..)
        .map_while(|at| world.received_event(at))
        .filter(|(_, named, _)| *named == name)
        .map(|(entity, _, event)| (entity, event.clone()))
        .collect()
}

fn at(x: f32, y: f32) -> Transform {
    Transform::from_translation(DVec3::new(f64::from(x), f64::from(y), 0.0))
}

fn place_of(world: &World, entity: Entity) -> Vec2 {
    let at = world.get::<Transform>(entity).expect("placed").translation;
    Vec2::new(at.x as f32, at.y as f32)
}

/// A prefab at `path` of one entity with `components`, added to `world`'s assets.
fn prefab(world: &mut World, path: &str, components: impl Bundle) -> Prefab {
    let mut scratch = world.scratch();
    let entity = scratch.spawn(components);
    let text = scratch.save_scene(&[entity]).expect("saved");
    let assets = world.assets_mut();
    assets.add_prefab(path.into(), path.into(), Some(text.into()))
}

/// A world of a context's, with the engine's types registered.
fn context() -> Context {
    Context::seeded(1)
}

/// The swarmers' places, in no order.
fn swarm(world: &World) -> Vec<(Entity, Vec2, f32)> {
    let swarmers = world.query::<(Entity, &Swarmer2D, &Transform)>();
    let placed = swarmers.map(|(entity, swarmer, transform)| {
        let at = transform.translation.truncate().as_vec2();
        (entity, at, swarmer.radius)
    });
    placed.collect()
}

#[test]
fn swarmers_reach_their_target_and_touch_it() {
    let mut world = World::default();
    let hero = world.spawn(at(0.0, 0.0));
    for n in 0..24 {
        let turn = n as f32 * std::f32::consts::TAU / 24.0;
        let from = Vec2::new(libm::cosf(turn), libm::sinf(turn)) * 10.0;
        let swarmer = Swarmer2D {
            target: Some(hero),
            speed: 4.0,
            damage: 3,
            every: 16,
            ..Swarmer2D::default()
        };
        world.spawn((at(from.x, from.y), swarmer));
    }
    tick(&mut world, 320);
    let mut touches = 0;
    let mut last = std::collections::HashMap::new();
    let mut soonest = u32::MAX;
    for number in 0..64 {
        tick(&mut world, 1);
        for (to, event) in received(&mut world, "SwarmContact") {
            let contact = SwarmContact::from_value(&event).expect("a contact");
            assert_eq!((to, contact.damage), (hero, 3));
            assert!(contact.point.length() <= 0.5, "{contact:?}");
            if let Some(previous) = last.insert(contact.swarmer, number) {
                soonest = soonest.min(number - previous);
            }
            touches += 1;
        }
    }
    for (entity, place, _) in swarm(&world) {
        assert!(place.length() < 2.0, "{entity} at {place}");
        let swarmer = world.get::<Swarmer2D>(entity).expect("a swarmer");
        assert!(swarmer.heaped, "{entity} stopped");
    }
    // The ring nearest the hero touches it each 16 ticks.
    assert_eq!(soonest, 16);
    assert!(touches >= 8, "{touches} touches");
    assert_eq!(world.resource::<Horde2D>().map(Horde2D::swarmers), Some(24));
}

#[test]
fn flowing_swarmers_reach_their_target_round_a_wall() {
    let mut world = World::default();
    let volume = NavMeshVolume2D {
        size: Vec2::new(40.0, 30.0),
        agent_radius: 0.25,
        cell_size: 0.25,
    };
    world.spawn((at(0.0, 0.0), volume));
    // A wall from y -10 to 10 between the swarm at the left and the hero at the right.
    let wall = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    let size = BoxCollider2D {
        size: Vec2::new(1.0, 20.0),
        ..BoxCollider2D::default()
    };
    world.spawn((at(0.0, 0.0), wall, size));
    let hero = world.spawn(at(6.0, 0.0));
    let mut swarmers = Vec::new();
    for n in 0..30 {
        let from = Vec2::new(-6.0 - (n % 5) as f32 * 0.6, (n / 5) as f32 * 0.6 - 1.5);
        let swarmer = Swarmer2D {
            target: Some(hero),
            speed: 4.0,
            flow: true,
            ..Swarmer2D::default()
        };
        swarmers.push(world.spawn((at(from.x, from.y), swarmer)));
    }
    for _ in 0..1200 {
        tick(&mut world, 1);
        for &entity in &swarmers {
            let place = place_of(&world, entity);
            let inside = place.x.abs() < 0.5 && place.y.abs() < 10.0;
            assert!(!inside, "{entity} inside the wall at {place}");
        }
    }
    for entity in swarmers {
        let place = place_of(&world, entity);
        assert!(
            place.distance(Vec2::new(6.0, 0.0)) < 3.0,
            "{entity} at {place}"
        );
    }
}

#[test]
fn settled_swarmers_overlap_no_more_than_a_little() {
    let mut world = World::default();
    let hero = world.spawn(at(0.0, 0.0));
    // A packed block, all heading for the hero in its middle.
    for n in 0..256 {
        let from = Vec2::new((n % 16) as f32 * 0.2 - 1.5, (n / 16) as f32 * 0.2 - 1.5);
        let swarmer = Swarmer2D {
            target: Some(hero),
            speed: 3.0,
            radius: 0.2 + (n % 3) as f32 * 0.05,
            ..Swarmer2D::default()
        };
        world.spawn((at(from.x, from.y), swarmer));
    }
    tick(&mut world, 1000);
    let placed = swarm(&world);
    assert_eq!(placed.len(), 256);
    let mut worst: f32 = 0.0;
    for (n, &(_, a, ra)) in placed.iter().enumerate() {
        for &(_, b, rb) in &placed[n + 1..] {
            let overlap = (ra + rb - a.distance(b)) / (ra + rb);
            worst = worst.max(overlap);
        }
    }
    assert!(
        worst < 0.05,
        "two overlap by {:.1}% of their radii",
        worst * 100.0
    );
}

#[test]
fn a_bullet_hits_a_swarmer_and_another_kills_it() {
    let mut cx = context();
    let world = cx.world_mut();
    let gem = prefab(
        world,
        "gem.prefab",
        (Transform::IDENTITY, Pickup2D::default()),
    );
    let gunner = world.spawn(at(0.0, 0.0));
    let swarmer = Swarmer2D {
        health: 2,
        knockback: 3.0,
        drop: Some(gem),
        events: true,
        membership: 2,
        ..Swarmer2D::default()
    };
    let foe = world.spawn((at(4.0, 0.0), swarmer));
    let shot = |world: &mut World, filter: u32| {
        let bullet = Bullet2D {
            velocity: Vec2::new(16.0, 0.0),
            owner: Some(gunner),
            filter,
            ..Bullet2D::default()
        };
        world.spawn((at(0.0, 0.0), bullet))
    };

    // A bullet whose groups don't meet the swarmer's passes it.
    let passing = shot(world, 1);
    tick(world, 24);
    assert!(world.contains(passing), "passed by");
    assert_eq!(world.get::<Swarmer2D>(foe).map(|s| s.health), Some(2));
    let _ = world.despawn(passing);

    let first = shot(world, 2);
    let mut hits = Vec::new();
    for _ in 0..24 {
        tick(world, 1);
        hits.extend(received(world, "SwarmHit"));
    }
    assert!(!world.contains(first), "spent");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].0, foe);
    let swarmed = *world.get::<Swarmer2D>(foe).expect("alive");
    assert_eq!(swarmed.health, 1);
    assert!(place_of(world, foe).x > 4.0, "pushed back");
    let pushed = world.resource::<Horde2D>().expect("a horde");
    assert!(pushed.hits().is_empty(), "hits are the last step's");

    let mut kills = Vec::new();
    let place = place_of(world, foe);
    shot(world, 2);
    for _ in 0..24 {
        tick(world, 1);
        kills.extend(received(world, "SwarmKill"));
    }
    assert!(!world.contains(foe), "killed");
    assert_eq!(kills.len(), 1, "{kills:?}");
    assert_eq!(kills[0].0, gunner);
    let dropped: Vec<Vec2> = (world.query::<(&Pickup2D, &Transform)>())
        .map(|(_, transform)| transform.translation.truncate().as_vec2())
        .collect();
    assert_eq!(dropped.len(), 1);
    assert!(dropped[0].distance(place) < 0.5, "{dropped:?} near {place}");
}

#[test]
fn an_aura_strikes_only_swarmers_within_reach() {
    let mut world = World::default();
    let aura = Strike2D {
        radius: 2.0,
        damage: 1,
        every: 16,
        knockback: 2.0,
        filter: 1,
        ..Strike2D::default()
    };
    world.spawn((at(0.0, 0.0), aura));
    let foe = |world: &mut World, x: f32, membership: u32| {
        let swarmer = Swarmer2D {
            health: 5,
            membership,
            ..Swarmer2D::default()
        };
        world.spawn((at(x, 0.0), swarmer))
    };
    let near = foe(&mut world, 1.0, 1);
    let edge = foe(&mut world, -2.2, 1);
    let far = foe(&mut world, 2.3, 1);
    let other = foe(&mut world, 0.5, 2);
    let health = |world: &World, entity| world.get::<Swarmer2D>(entity).map(|s| s.health);
    tick(&mut world, 1);
    assert_eq!(health(&world, near), Some(4));
    assert_eq!(health(&world, edge), Some(4), "its circle reaches in");
    assert_eq!(health(&world, far), Some(5));
    assert_eq!(health(&world, other), Some(5), "its groups don't meet");
    let horde = world.resource::<Horde2D>().expect("a horde");
    assert_eq!(horde.hits().len(), 2);
    let pushed = world.get::<Swarmer2D>(near).expect("alive").push;
    assert!(
        pushed.x > 1.0 && pushed.y == 0.0,
        "away from its middle: {pushed}"
    );
    tick(&mut world, 15);
    assert_eq!(health(&world, near), Some(4), "not due yet");
    tick(&mut world, 1);
    assert_eq!(health(&world, near), Some(3));
}

#[test]
fn a_scripts_strike_and_aim_find_swarmers() {
    let mut world = World::default();
    let swarmer = Swarmer2D {
        health: 2,
        events: true,
        ..Swarmer2D::default()
    };
    let a = world.spawn((at(3.0, 0.0), swarmer));
    let b = world.spawn((at(0.0, -2.0), swarmer));
    assert_eq!(nearest_swarmer(&world, Vec2::ZERO, 10.0), Some(b));
    assert_eq!(nearest_swarmer(&world, Vec2::ZERO, 1.5), None);
    assert_eq!(
        crate::horde::strike_messages(&world, Vec2::ZERO, 2.0, 2, Some(a)),
        2
    );
    assert_eq!(
        strike_swarm(&mut world, Vec2::ZERO, 2.0, 2, 1.0, Some(a)),
        1
    );
    assert_eq!(world.get::<Swarmer2D>(b).map(|s| s.health), Some(0));
    assert_eq!(
        nearest_swarmer(&world, Vec2::ZERO, 10.0),
        Some(a),
        "b has none left"
    );
    let hits = received(&mut world, "SwarmHit");
    assert_eq!(hits.len(), 1);
    assert_eq!(world.received_event(1), Some((a, "SwarmKill", &hits[0].1)));
    tick(&mut world, 1);
    assert!(received(&mut world, "SwarmKill").is_empty(), "already sent");
    assert!(!world.contains(b), "died at the step");
    assert!(world.contains(a));
}

#[test]
fn pickups_fly_to_a_collector_and_are_collected() {
    let mut world = World::default();
    let collector = Collector2D {
        pull: 3.0,
        reach: 0.5,
        collected: 0,
    };
    let hero = world.spawn((at(0.0, 0.0), collector));
    let gem = |world: &mut World, x: f32, value: u32, ticks: u32| {
        let pickup = Pickup2D {
            value,
            ticks,
            ..Pickup2D::default()
        };
        world.spawn((at(x, 0.0), pickup))
    };
    let pulled = gem(&mut world, 2.5, 3, 0);
    let lying = gem(&mut world, 6.0, 5, 0);
    let fading = gem(&mut world, -8.0, 7, 10);
    tick(&mut world, 9);
    assert!(world.contains(fading), "a tick left");
    tick(&mut world, 1);
    assert!(!world.contains(fading), "lay too long");
    tick(&mut world, 20);
    assert!(!world.contains(pulled), "collected");
    assert!(world.contains(lying));
    let collected = |world: &World| world.get::<Collector2D>(hero).map(|c| c.collected);
    assert_eq!(collected(&world), Some(3));
    world
        .get_mut::<Transform>(hero)
        .expect("placed")
        .translation
        .x = 4.0;
    tick(&mut world, 30);
    assert!(!world.contains(lying));
    assert_eq!(collected(&world), Some(8));
}

/// A foe prefab of health `health` that drops `drop`, and a gem prefab that lies `ticks`.
fn foes(world: &mut World, health: u32, ticks: u32) -> Prefab {
    let pickup = Pickup2D {
        ticks,
        ..Pickup2D::default()
    };
    let gem = prefab(world, "gem.prefab", (Transform::IDENTITY, pickup));
    let swarmer = Swarmer2D {
        health,
        speed: 2.0,
        radius: 0.2,
        knockback: 2.0,
        drop: Some(gem),
        ..Swarmer2D::default()
    };
    let scale = Transform::IDENTITY.with_scale(Vec3::new(0.4, 0.4, 1.0));
    prefab(world, "foe.prefab", (scale, swarmer))
}

#[test]
fn a_spawner_spawns_round_its_edge_up_to_its_most() {
    let mut cx = context();
    let world = cx.world_mut();
    let foe = foes(world, 1, 0);
    let hero = world.spawn(at(10.0, 5.0));
    let spawner = SwarmSpawner2D {
        prefab: Some(foe),
        rate: 640.0,
        most: 50,
        around: Some(hero),
        edge: Vec2::new(5.0, 3.0),
        ..SwarmSpawner2D::default()
    };
    let spawning = world.spawn((at(0.0, 0.0), spawner));
    tick(world, 1);
    let spawned = swarm(world);
    assert_eq!(spawned.len(), 10);
    for &(entity, _, _) in &spawned {
        // Where it spawned, before its first move.
        let swarmer = world.get::<Swarmer2D>(entity).expect("a swarmer");
        let at = place_of(world, entity) - swarmer.velocity * Tick::SECONDS - Vec2::new(10.0, 5.0);
        let distance = (at.abs() - Vec2::new(5.0, 3.0)).max_element();
        assert!(
            at.is_finite() && distance.abs() < 1e-3,
            "{entity} spawned at {at} from the hero"
        );
        assert_eq!(swarmer.target, Some(hero));
        assert_eq!(world.get::<PrefabRoot>(entity), Some(&PrefabRoot(foe)));
        let scale = world.get::<Transform>(entity).expect("placed").scale;
        assert_eq!(scale, Vec3::new(0.4, 0.4, 1.0), "the prefab's");
    }
    tick(world, 9);
    assert_eq!(swarm(world).len(), 50);
    let due = world
        .get::<SwarmSpawner2D>(spawning)
        .expect("a spawner")
        .due;
    assert_eq!(due, 0.0, "nothing owed at the cap");
    // A copy saves and loads as the prefab's instance.
    let (entity, ..) = swarm(world)[0];
    let text = world.save_scene(&[hero, entity]).expect("saved");
    assert!(text.contains("PrefabRoot"), "{text}");
    let mut loaded = world.scratch();
    loaded.load_scene(&text).expect("loaded");
    let back = loaded
        .entity(world.id(entity).expect("alive"))
        .expect("loaded");
    assert_eq!(
        loaded.get::<Swarmer2D>(back),
        world.get::<Swarmer2D>(entity)
    );
}

/// A spawner keeps the world to its `most` instances of its prefab, by their `PrefabRoot`s, though
/// its prefab holds no `Swarmer2D` or its instances lose theirs.
#[test]
fn a_spawner_keeps_its_most_instances_whatever_they_hold() {
    for stripped in [false, true] {
        let mut cx = context();
        let world = cx.world_mut();
        let rock = match stripped {
            false => prefab(world, "rock.prefab", Transform::IDENTITY),
            true => foes(world, 1, 0),
        };
        let spawner = SwarmSpawner2D {
            prefab: Some(rock),
            rate: 640.0,
            most: 8,
            ..SwarmSpawner2D::default()
        };
        world.spawn((at(0.0, 0.0), spawner));
        for _ in 0..16 {
            let swarmers: Vec<Entity> = swarm(world).into_iter().map(|(e, ..)| e).collect();
            for swarmer in swarmers {
                drop(world.remove::<Swarmer2D>(swarmer));
            }
            tick(world, 1);
        }
        let instances = world.query::<&PrefabRoot>().count();
        assert_eq!(instances, 8, "stripped: {stripped}");
    }
}

/// Kills past a small `most` still drop, up to the cap on drops, or the spawners' `most` where
/// that's more. Here each tick kills the foes as they come, and nothing collects their gems.
///
/// Where drops stopped at the `most`, 64 ticks of kills at a `most` of 4 left 4 gems.
#[test]
fn drops_go_on_past_a_small_most_and_stop_at_their_cap() {
    let gems = |most: u32, cap: Option<u32>| {
        let mut cx = context();
        let world = cx.world_mut();
        let mut horde = Horde2D::default();
        horde.set_most_drops(cap);
        world.insert_resource(horde);
        let foe = foes(world, 1, 0);
        let spawner = SwarmSpawner2D {
            prefab: Some(foe),
            rate: 640.0,
            most,
            ..SwarmSpawner2D::default()
        };
        world.spawn((at(0.0, 0.0), spawner));
        let mut killed = 0;
        for _ in 0..64 {
            tick(world, 1);
            killed += world.resource::<Horde2D>().expect("stepped").killed();
            for swarmer in world.query_mut::<&mut Swarmer2D>() {
                swarmer.health = 0;
            }
        }
        (killed, world.query::<&Pickup2D>().count())
    };
    let (killed, left) = gems(4, None);
    assert!(killed > 100, "{killed} killed");
    assert_eq!(left, killed as usize, "a gem for each death");
    assert_eq!(gems(4, Some(32)), (killed, 32), "the cap");
    assert_eq!(gems(4, Some(2)), (killed, 4), "the most, past the cap");
}

/// A hero circling, an aura, a gun and a collector, beset by a spawner's foes, which drop gems.
fn beset(world: &mut World, foe: Prefab, most: u32) -> Entity {
    let aura = Strike2D {
        radius: 3.0,
        damage: 1,
        every: 8,
        knockback: 4.0,
        ..Strike2D::default()
    };
    let gun = BulletEmitter2D {
        every: 4,
        count: 12,
        spread: std::f32::consts::TAU,
        spin: 0.2,
        speed: 12.0,
        ticks: 48,
        ..BulletEmitter2D::default()
    };
    let hero = world.spawn((at(0.0, 0.0), aura, gun, Collector2D::default()));
    let spawner = SwarmSpawner2D {
        prefab: Some(foe),
        rate: 320.0,
        most,
        around: Some(hero),
        edge: Vec2::new(12.0, 7.0),
        seed: 7,
        ..SwarmSpawner2D::default()
    };
    world.spawn((at(0.0, 0.0), spawner));
    hero
}

/// Moves `hero` round a circle by tick `number`.
fn circle(world: &mut World, hero: Entity, number: u32) {
    let turn = number as f32 * 0.01;
    let place = Vec2::new(libm::cosf(turn), libm::sinf(turn)) * 4.0;
    let transform = world.get_mut::<Transform>(hero).expect("placed");
    transform.translation = place.as_dvec2().extend(0.0);
}

#[test]
fn a_steady_horde_allocates_nothing() {
    let mut cx = context();
    let world = cx.world_mut();
    let foe = foes(world, 1, 64);
    let hero = beset(world, foe, 400);
    let mut number = 0;
    let mut run = |world: &mut World, ticks: u32| {
        for _ in 0..ticks {
            circle(world, hero, number);
            tick(world, 1);
            number += 1;
        }
    };
    // Long enough for a full lap (`2π / 0.01 ≈ 628` ticks) so the bullets, pickups, swarmers and
    // spatial cells have reached their most.
    run(world, 640);
    let killed = world.resource::<Horde2D>().map(Horde2D::killed);
    let (allocated, ()) = crate::allocations::counted(|| run(world, 200));
    assert_eq!(allocated, 0);
    let swarmers = world.resource::<Horde2D>().map(Horde2D::swarmers);
    assert!(swarmers.is_some_and(|n| n > 200), "{swarmers:?} swarmers");
    let collected = world
        .get::<Collector2D>(hero)
        .expect("collecting")
        .collected;
    assert!(collected > 20, "{collected} collected; {killed:?} killed");
}

/// Rewind a full run to its midpoint and check the second half again.
fn hashes(rewind: bool) -> Vec<crate::ecs::WorldHash> {
    let mut cx = context();
    let world = cx.world_mut();
    let foe = foes(world, 2, 200);
    let hero = beset(world, foe, 300);
    let step = |world: &mut World, number| {
        circle(world, hero, number);
        tick(world, 1);
        world.hash()
    };
    let mut hashes: Vec<_> = (0..150).map(|n| step(world, n)).collect();
    let snapshot = rewind.then(|| (world.clone(), world.hash()));
    hashes.extend((150..300).map(|n| step(world, n)));
    if let Some((snapshot, saved)) = snapshot {
        assert_ne!(world.hash(), saved);
        world.clone_from(&snapshot);
        assert_eq!(world.hash(), saved);
        for (number, &expected) in (150..).zip(&hashes[150..]) {
            assert_eq!(step(world, number), expected, "restored tick {number}");
        }
    }
    let collected = world
        .get::<Collector2D>(hero)
        .expect("collecting")
        .collected;
    assert!(collected > 10, "{collected} collected");
    hashes
}

#[test]
fn a_seeded_horde_steps_alike_twice_and_through_a_snapshot() {
    assert_eq!(hashes(false), hashes(true));
}

#[test]
fn non_finite_pushes_strikes_and_far_translations_keep_transforms_finite() {
    let mut cx = context();
    let world = cx.world_mut();
    let target = world.spawn((
        at(0.0, 0.0),
        Strike2D {
            radius: 5.0,
            damage: 0,
            every: 1,
            knockback: f32::INFINITY,
            ..Strike2D::default()
        },
        Collector2D {
            pull: 10.0,
            reach: 0.5,
            ..Collector2D::default()
        },
    ));
    let poisoned = world.spawn((
        at(1.0, 0.0),
        Swarmer2D {
            target: Some(target),
            push: Vec2::NAN,
            radius: f32::INFINITY,
            speed: f32::NAN,
            knockback: f32::NAN,
            health: 10,
            ..Swarmer2D::default()
        },
    ));
    let struck_foe = world.spawn((
        at(2.0, 0.0),
        Swarmer2D {
            target: Some(target),
            health: 10,
            events: true,
            ..Swarmer2D::default()
        },
    ));
    let far_gem = prefab(world, "far_gem.prefab", (at(0.0, 0.0), Pickup2D::default()));
    let far_foe = world.spawn((
        Transform::from_translation(DVec3::new(1.0e100, 0.0, 0.0)),
        Swarmer2D {
            target: Some(target),
            health: 1,
            drop: Some(far_gem),
            ..Swarmer2D::default()
        },
    ));
    let spawner_foe = foes(world, 5, 0);
    world.spawn((
        at(0.0, 0.0),
        SwarmSpawner2D {
            prefab: Some(spawner_foe),
            rate: 120.0,
            most: 2,
            edge: Vec2::new(f32::NAN, f32::INFINITY),
            ..SwarmSpawner2D::default()
        },
    ));
    world.spawn((
        at(3.0, 0.0),
        Pickup2D {
            speed: f32::NAN,
            ticks: 10,
            ..Pickup2D::default()
        },
    ));
    assert_eq!(strike_swarm(world, Vec2::NAN, 5.0, 1, 1.0, Some(target)), 0);
    assert_eq!(
        strike_swarm(world, Vec2::ZERO, -5.0, 1, 1.0, Some(target)),
        0
    );
    assert_eq!(nearest_swarmer(world, Vec2::NAN, 10.0), None);
    assert_eq!(nearest_swarmer(world, Vec2::ZERO, -10.0), None);
    assert_eq!(nearest_swarmer(world, Vec2::ZERO, f32::NAN), None);
    assert_eq!(
        nearest_swarmer(world, Vec2::ZERO, f32::INFINITY),
        Some(poisoned)
    );
    assert_eq!(
        strike_swarm(world, Vec2::ZERO, 5.0, 0, f32::NAN, Some(target)),
        2
    );
    world.get_mut::<Swarmer2D>(far_foe).expect("alive").health = 0;
    tick(world, 2);
    for transform in world.query::<&Transform>() {
        assert!(transform.translation.is_finite(), "{transform:?}");
    }
    for entity in [poisoned, struck_foe] {
        let swarmer = world.get::<Swarmer2D>(entity).expect("alive");
        assert!(
            swarmer.push.is_finite() && swarmer.velocity.is_finite(),
            "{entity:?}: push={}, velocity={}",
            swarmer.push,
            swarmer.velocity
        );
    }
    assert_eq!(
        world.get::<Swarmer2D>(poisoned).expect("alive").push,
        Vec2::ZERO
    );
}

/// What a horde costs at 10,000 and 30,000 swarmers round a circling hero, beside the world's
/// hash and snapshots.
///
/// ```sh
/// cargo test --release -p gg-engine --lib horde_probe -- --ignored --nocapture
/// ```
#[test]
#[ignore = "a measurement, run in release"]
fn horde_probe() {
    for count in [10_000, 30_000] {
        let mut cx = context();
        let world = cx.world_mut();
        let foe = foes(world, 1_000_000, 0);
        let hero = beset(world, foe, count);
        let spawner = world
            .query::<(Entity, &SwarmSpawner2D)>()
            .next()
            .expect("one")
            .0;
        world.get_mut::<SwarmSpawner2D>(spawner).expect("one").rate = 1.0e6;
        world.get_mut::<SwarmSpawner2D>(spawner).expect("one").edge = Vec2::new(40.0, 25.0);
        let mut number = 0;
        let mut run = |world: &mut World| {
            circle(world, hero, number);
            world.turn_events();
            let start = Instant::now();
            step_physics(world);
            number += 1;
            let horde = world.resource::<Horde2D>().expect("a horde");
            let step = start.elapsed().as_secs_f64() * 1_000.0;
            (horde.time().as_secs_f64() * 1_000.0, step)
        };
        for _ in 0..600 {
            run(world);
        }
        let mut times: Vec<(f64, f64)> = (0..300).map(|_| run(world)).collect();
        let swarmers = world.resource::<Horde2D>().expect("a horde").swarmers();
        times.sort_by(|a, b| a.0.total_cmp(&b.0));
        let horde = times[150].0;
        times.sort_by(|a, b| a.1.total_cmp(&b.1));
        let step = times[150].1;
        let least = |runs: u32, f: &mut dyn FnMut()| {
            (0..runs)
                .map(|_| {
                    let start = Instant::now();
                    f();
                    start.elapsed().as_secs_f64() * 1_000.0
                })
                .fold(f64::INFINITY, f64::min)
        };
        let hash = least(5, &mut || {
            std::hint::black_box(world.hash());
        });
        let clone = least(5, &mut || drop(std::hint::black_box(world.clone())));
        let mut kept = world.clone();
        let clone_in = least(5, &mut || kept.clone_from(world));
        let entities = world.query::<&Transform>().count();
        println!(
            "{swarmers} swarmers, {entities} entities: horde {horde:.2} ms, physics step \
             {step:.2} ms (medians); hash {hash:.2} ms, snapshot {clone:.2} ms, into a kept \
             copy {clone_in:.2} ms (least of 5)"
        );
    }
}
