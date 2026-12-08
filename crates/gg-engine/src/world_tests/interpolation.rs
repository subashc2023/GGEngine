//! Drawing between ticks, as drawing draws it.

use gg_core::math::Vec4;
use gg_renderer::{Draws, Shaders, Sprite, Textures};

use std::iter;

use gg_core::math::{DVec3, Vec3};

use crate::draw::{Scratch, draw_world};
use crate::ecs::{Log, Operation};
use crate::font::Fonts;
use crate::interpolation::*;
use crate::placed::Placements;
use crate::transform::from_origin;
use crate::{Entity, Transform, World};

fn at(x: f32, z: f32) -> Transform {
    Transform {
        translation: Vec3::new(x, 0.0, z).as_dvec3(),
        ..Transform::IDENTITY
    }
}

fn sprite(n: f32) -> Sprite {
    Sprite {
        color: Vec4::splat(n),
        ..Sprite::default()
    }
}

fn moved(world: &mut World, entity: Entity, to: Transform) {
    *world.get_mut::<Transform>(entity).expect("alive") = to;
}

fn halfway(world: &World, past: &mut Past) -> Draws {
    past.resolve(world);
    let mut draws = Draws::default();
    let shaders = &mut Shaders::default();
    draw_world(
        world,
        past,
        &Placements::of(world, past, 0.5),
        (0.5, DVec3::ZERO),
        None,
        gg_core::math::Quat::IDENTITY,
        0,
        &mut draws,
        shaders,
        &mut Fonts::new(&mut Textures::default()),
        &mut Scratch::default(),
    );
    draws
}

/// Each way a tick breaks an entity's way on from where it was draws the entity where the tick
/// left it.
///
/// The ways: spawned; given a transform; in a despawned entity's slot; put back by an undone
/// delete; moved between parents, or from none to one; reset; from a non-finite transform;
/// mirrored. They draw beside entities halfway on, one of them in a row a despawn moved it to.
#[test]
fn what_a_tick_breaks_draws_where_the_tick_left_it() {
    let mut world = World::default();
    let pivot = world.spawn(Transform::IDENTITY);
    let other = world.spawn(at(20.0, 0.0));
    let mover = world.spawn((at(0.0, 0.0), sprite(0.0)));
    let freed = world.spawn((at(5.0, 0.3), sprite(9.0)));
    let deleted = world.spawn((at(7.0, 0.4), sprite(4.0)));
    let rooted = world.spawn((at(9.0, 0.6), sprite(6.0)));
    let reset = world.spawn((at(11.0, 0.7), sprite(7.0)));
    let unfinite = world.spawn((at(f32::NAN, 0.8), sprite(8.0)));
    let mirrored = world.spawn((at(15.0, 0.85), sprite(10.0)));
    let given = world.spawn(sprite(2.0));
    let child = world.spawn((at(1.0, 0.5), sprite(5.0)));
    world.set_parent(child, Some(pivot)).expect("alive");
    let mut log = Log::default();
    let id = world.id(deleted).expect("alive");
    let delete = Operation::Delete { entity: id };
    log.apply(&mut world, delete).expect("deleted");
    let swapped = world.spawn((at(30.0, 0.9), sprite(11.0)));
    let mut past = Past::default();
    past.capture(&mut world);

    // The tick.
    moved(&mut world, mover, at(2.0, 0.0));
    moved(&mut world, swapped, at(32.0, 0.9));
    // The table's last row, `swapped`, takes its row; the next spawn takes its slot.
    world.despawn(freed).expect("alive");
    let reused = world.spawn((at(6.0, 0.3), sprite(3.0)));
    assert_eq!(reused.slot(), freed.slot(), "the slot freed");
    let spawned = world.spawn((at(3.0, 0.1), sprite(1.0)));
    assert!(log.undo(&mut world).expect("undone"));
    moved(&mut world, deleted, at(8.0, 0.4));
    world.insert(given, at(4.0, 0.2)).expect("alive");
    world.set_parent(child, Some(other)).expect("alive");
    moved(&mut world, child, at(2.0, 0.5));
    world.set_parent(rooted, Some(pivot)).expect("alive");
    moved(&mut world, rooted, at(10.0, 0.6));
    moved(&mut world, reset, at(13.0, 0.7));
    world.reset_interpolation(reset).expect("alive");
    moved(&mut world, unfinite, at(14.0, 0.8));
    let flipped = Transform {
        scale: Vec3::new(-1.0, 1.0, 1.0),
        ..at(15.0, 0.85)
    };
    moved(&mut world, mirrored, flipped);

    // Back to front by z, with entity IDs; the deleted one is put back with its own.
    let deleted = world.entity(id).expect("put back");
    let mut want = Draws::default();
    want.draw_scene();
    for (matrix, n, entity) in [
        (at(1.0, 0.0).matrix_from(DVec3::ZERO), 0.0, mover),
        (at(3.0, 0.1).matrix_from(DVec3::ZERO), 1.0, spawned),
        (at(4.0, 0.2).matrix_from(DVec3::ZERO), 2.0, given),
        (at(6.0, 0.3).matrix_from(DVec3::ZERO), 3.0, reused),
        (at(8.0, 0.4).matrix_from(DVec3::ZERO), 4.0, deleted),
        (
            from_origin(at(20.0, 0.0).matrix() * at(2.0, 0.5).matrix(), DVec3::ZERO),
            5.0,
            child,
        ),
        (
            from_origin(
                Transform::IDENTITY.matrix() * at(10.0, 0.6).matrix(),
                DVec3::ZERO,
            ),
            6.0,
            rooted,
        ),
        (at(13.0, 0.7).matrix_from(DVec3::ZERO), 7.0, reset),
        (at(14.0, 0.8).matrix_from(DVec3::ZERO), 8.0, unfinite),
        (flipped.matrix_from(DVec3::ZERO), 10.0, mirrored),
        (at(31.0, 0.9).matrix_from(DVec3::ZERO), 11.0, swapped),
    ] {
        let id = world.id(entity).expect("alive").get();
        want.extend_sprites(iter::once((matrix, sprite(n), id)));
    }
    assert_eq!(halfway(&world, &mut past), want);
}

/// An entity given a transform to draw as instead draws as it says, not between ticks.
///
/// A client draws another player's entity this way. The entity carries its child, beside an
/// entity drawn halfway.
#[test]
fn an_entity_given_a_transform_draws_as_it_says_carrying_its_children() {
    let mut world = World::default();
    let theirs = world.spawn((at(0.0, 0.1), sprite(1.0)));
    let child = world.spawn((at(1.0, 0.05), sprite(2.0)));
    world.set_parent(child, Some(theirs)).expect("alive");
    let ours = world.spawn((at(0.0, 0.3), sprite(3.0)));
    let mut past = Past::default();
    past.capture(&mut world);
    moved(&mut world, theirs, at(2.0, 0.1));
    moved(&mut world, ours, at(2.0, 0.3));
    let id = |entity: Entity| world.id(entity).expect("alive");
    let instead = at(10.0, 0.1);
    past.instead(&world, &[(id(theirs), instead)]);
    let mut want = Draws::default();
    want.draw_scene();
    for (matrix, n, entity) in [
        (instead.matrix_from(DVec3::ZERO), 1.0, theirs),
        (
            from_origin(instead.matrix() * at(1.0, 0.05).matrix(), DVec3::ZERO),
            2.0,
            child,
        ),
        (at(1.0, 0.3).matrix_from(DVec3::ZERO), 3.0, ours),
    ] {
        want.extend_sprites(iter::once((matrix, sprite(n), id(entity).get())));
    }
    assert_eq!(halfway(&world, &mut past), want);
}

/// A child moved to another parent draws where the tick left it.
///
/// The move moves no row. A sibling beside it still draws on its way.
#[test]
fn a_child_given_another_parent_draws_where_the_tick_left_it() {
    let mut world = World::default();
    let first = world.spawn(Transform::IDENTITY);
    let second = world.spawn(at(20.0, 0.0));
    let [moved_away, sibling] = [(1.0, 0.5, 5.0), (0.0, 0.6, 6.0)].map(|(x, z, n)| {
        let child = world.spawn((at(x, z), sprite(n)));
        world.set_parent(child, Some(first)).expect("alive");
        child
    });
    let mut past = Past::default();
    past.capture(&mut world);
    world.set_parent(moved_away, Some(second)).expect("alive");
    moved(&mut world, moved_away, at(2.0, 0.5));
    moved(&mut world, sibling, at(2.0, 0.6));
    let mut want = Draws::default();
    want.draw_scene();
    let id = |entity: Entity| world.id(entity).expect("alive").get();
    let carried = at(20.0, 0.0).matrix() * at(2.0, 0.5).matrix();
    let halfway_there = Transform::IDENTITY.matrix() * at(1.0, 0.6).matrix();
    let drawn = [
        (
            from_origin(carried, DVec3::ZERO),
            sprite(5.0),
            id(moved_away),
        ),
        (
            from_origin(halfway_there, DVec3::ZERO),
            sprite(6.0),
            id(sibling),
        ),
    ];
    want.extend_sprites(drawn.into_iter());
    assert_eq!(halfway(&world, &mut past), want);
}

/// A world restored from a snapshot in a tick, or replaced, draws all of it where the tick
/// left it.
///
/// This holds though its handles and rows are as before.
#[test]
fn a_world_restored_or_replaced_draws_where_the_tick_left_it() {
    let mut world = World::seeded(1);
    let mover = world.spawn((at(0.0, 0.0), sprite(0.0)));
    let snapshot = world.clone();
    let mut past = Past::default();
    past.capture(&mut world);
    world.clone_from(&snapshot);
    moved(&mut world, mover, at(2.0, 0.0));
    let id = world.id(mover).expect("alive").get();
    let mut want = Draws::default();
    want.draw_scene();
    want.extend_sprites(iter::once((
        at(2.0, 0.0).matrix_from(DVec3::ZERO),
        sprite(0.0),
        id,
    )));
    assert_eq!(halfway(&world, &mut past), want, "restored");

    past.capture(&mut world);
    let mut other = World::seeded(1);
    let same = other.spawn((at(4.0, 0.0), sprite(0.0)));
    assert_eq!(same, mover, "the same handle");
    world = other;
    let id = world.id(same).expect("alive").get();
    let mut want = Draws::default();
    want.draw_scene();
    want.extend_sprites(iter::once((
        at(4.0, 0.0).matrix_from(DVec3::ZERO),
        sprite(0.0),
        id,
    )));
    assert_eq!(halfway(&world, &mut past), want, "replaced");
}

/// Copying and finding take no more memory once grown.
///
/// The ticks move every entity, despawn one (moving another's row) and spawn into its slot.
#[test]
fn capturing_and_resolving_again_take_no_more_memory() {
    let mut world = World::default();
    let pivot = world.spawn(Transform::IDENTITY);
    let mut entities: Vec<Entity> = (0..100)
        .map(|i| world.spawn((at(i as f32, 0.0), sprite(0.0))))
        .collect();
    let child = world.spawn((Transform::IDENTITY, sprite(1.0)));
    world.set_parent(child, Some(pivot)).expect("alive");
    let mut past = Past::default();
    let mut grown = None;
    for round in 0..4 {
        past.capture(&mut world);
        for transform in world.query_mut::<&mut Transform>() {
            transform.translation.x += 1.0;
        }
        let gone = entities.swap_remove(round * 7);
        world.despawn(gone).expect("alive");
        entities.push(world.spawn((at(0.0, 0.0), sprite(0.0))));
        // Emptied, keeping its memory, so only this round's map fills it.
        past.clear_slots();
        halfway(&world, &mut past);
        assert!(past.has_slots(), "round {round} moved a row");
        let held = past.held();
        assert_eq!(
            *grown.get_or_insert_with(|| held.clone()),
            held,
            "round {round}"
        );
    }
}

/// A kept past, copying only changes, draws each row bit for bit like a past copied afresh.
///
/// The fresh past is copied each tick. The ticks move entities, move all through a query,
/// change a parent, reset, change table, spawn, despawn, and change nothing.
#[test]
fn a_kept_past_draws_from_what_a_fresh_one_does() {
    let mut world = World::default();
    let entities: Vec<Entity> = (0..8)
        .map(|i| world.spawn((at(i as f32, 0.0), sprite(0.0))))
        .collect();
    let pivot = world.spawn(at(-1.0, 0.0));
    world
        .set_parent(entities[0], Some(pivot))
        .expect("no cycle");
    let mut kept = Past::default();
    type Tick = fn(&mut World, &[Entity], Entity);
    let ticks: [(&str, Tick); 8] = [
        ("some moved", |world, entities, _| {
            moved(world, entities[2], at(9.0, 0.0))
        }),
        ("all moved", |world, _, _| {
            for transform in world.query_mut::<&mut Transform>() {
                transform.translation.y += 1.0;
            }
        }),
        ("nothing", |_, _, _| {}),
        ("a parent changed", |world, entities, pivot| {
            world
                .set_parent(entities[3], Some(pivot))
                .expect("no cycle");
        }),
        ("one reset", |world, entities, _| {
            moved(world, entities[4], at(20.0, 0.0));
            world.reset_interpolation(entities[4]).expect("alive");
        }),
        ("one to another table", |world, entities, _| {
            world
                .insert(entities[5], gg_renderer::Circle::default())
                .expect("alive");
            moved(world, entities[5], at(30.0, 0.0));
        }),
        ("a despawn", |world, entities, _| {
            world.despawn(entities[6]).expect("alive")
        }),
        ("a spawn", |world, _, _| {
            world.spawn((at(40.0, 0.0), sprite(0.0)));
        }),
    ];
    for (what, tick) in ticks {
        // As a tick starts: a fresh copy, and the kept past's copy of changes since it last
        // copied.
        let mut fresh = Past::default();
        fresh.capture(&mut world);
        kept.capture(&mut world);
        tick(&mut world, &entities, pivot);
        fresh.resolve(&world);
        kept.resolve(&world);
        for index in 0..world.tables().len() {
            let bits = |past: &Past| format!("{:?}", past.from(&world, index));
            assert_eq!(bits(&kept), bits(&fresh), "after {what}, table {index}");
        }
    }
}

/// A tick passed without a copy, as a lockstep run's ticks are, draws nothing between ticks.
/// The next copy is taken afresh.
#[test]
fn a_tick_passed_without_a_copy_draws_where_it_left_the_world() {
    let mut world = World::default();
    let entity = world.spawn((at(0.0, 0.0), sprite(0.0)));
    let mut past = Past::default();
    past.capture(&mut world);
    let tick = world.change_tick();
    past.pass(&mut world);
    assert!(world.change_tick() > tick, "the change tick moves on");
    moved(&mut world, entity, at(4.0, 0.0));
    past.resolve(&world);
    for index in 0..world.tables().len() {
        assert!(past.from(&world, index).is_none(), "table {index}");
    }
    past.capture(&mut world);
    moved(&mut world, entity, at(8.0, 0.0));
    past.resolve(&world);
    let (table, row) = world.table_row(entity).expect("alive");
    let from = past.from(&world, table as usize).expect("copied");
    assert_eq!(from[row as usize], at(4.0, 0.0));
}
