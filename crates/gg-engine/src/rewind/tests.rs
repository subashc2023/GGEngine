//! Time rewound, tested: what's kept, playing back, holding still, the present kept, and the ring.

use gg_core::math::{DVec3, Vec2};

use super::*;
use crate::ecs::{Log, Operation};
use crate::player_input::PlayerInput;
use crate::{Entity, Transform};

/// A world whose rewind keeps `ticks` ticks, and an entity that moves a unit across each tick.
fn rewinding(ticks: u32) -> (World, Entity) {
    let mut world = World::seeded(1);
    let rewind = Rewind {
        seconds: ticks as f32 * Tick::SECONDS,
        ..Rewind::default()
    };
    world.spawn((rewind,));
    let mover = world.spawn((Transform::IDENTITY,));
    (world, mover)
}

/// Runs a tick as a layer would, with `Rewind` moved to `held` as its input.
fn tick(world: &mut World, mover: Entity, held: Option<bool>) {
    let mut input = Vec::new();
    if let Some(held) = held {
        input.push(PlayerInput::Action {
            player: 0,
            action: "Rewind".into(),
            value: if held { Vec2::X } else { Vec2::ZERO },
        });
    }
    world.take_player_input(&mut input);
    if !step_rewind(world) {
        let at = &mut world
            .get_mut::<Transform>(mover)
            .expect("alive")
            .translation;
        *at += DVec3::X;
    }
    world.clear_player_input();
}

fn x(world: &World, mover: Entity) -> f64 {
    world.get::<Transform>(mover).expect("alive").translation.x
}

fn rewind(world: &World) -> Rewind {
    world.query::<&Rewind>().next().expect("a rewind").clone()
}

/// Ticks forward keep copies, the oldest going past `seconds`. Holding the action plays them back
/// newest first, then holds still with none left; letting go runs forward from there.
#[test]
fn holding_plays_the_kept_ticks_back() {
    let (mut world, mover) = rewinding(4);
    for _ in 0..10 {
        tick(&mut world, mover, None);
    }
    assert_eq!(x(&world, mover), 10.0);
    assert_eq!(rewind(&world).kept, 4.0 * Tick::SECONDS);
    tick(&mut world, mover, Some(true));
    assert_eq!(
        x(&world, mover),
        9.0,
        "back to where the tenth tick started"
    );
    let state = rewind(&world);
    assert!(state.rewinding);
    assert_eq!(state.kept, 3.0 * Tick::SECONDS);
    let mut seen = Vec::new();
    for _ in 0..5 {
        tick(&mut world, mover, None);
        seen.push(x(&world, mover));
    }
    assert_eq!(
        seen,
        [8.0, 7.0, 6.0, 6.0, 6.0],
        "still held: back, then still with none kept"
    );
    assert!(
        !rewind(&world).rewinding,
        "holding still plays nothing back"
    );
    assert!(
        world.action_held_by_any("Rewind"),
        "the present's actions stay"
    );
    tick(&mut world, mover, Some(false));
    tick(&mut world, mover, None);
    assert_eq!(x(&world, mover), 8.0, "forward again from where it was");
    assert_eq!(rewind(&world).kept, 2.0 * Tick::SECONDS);
}

/// Played back, a world is as the kept tick started, every component alike.
#[test]
fn a_tick_played_back_is_the_world_as_it_was() {
    let (mut world, mover) = rewinding(64);
    let mut kept = Vec::new();
    for step in 0..20 {
        if step == 7 {
            world.spawn((Transform::from_translation(DVec3::Y),));
        }
        kept.push(world.clone());
        tick(&mut world, mover, None);
    }
    tick(&mut world, mover, Some(true));
    for back in (10..20).rev() {
        let was = &kept[back];
        let movers = |world: &World| world.query::<&Transform>().count();
        assert_eq!(movers(&world), movers(was), "{back}");
        assert_eq!(x(&world, mover), x(was, mover), "{back}");
        tick(&mut world, mover, None);
    }
}

/// The ring keeps at most its ticks however long it runs or how its seconds change, no slot past
/// them, and a world without a `Rewind` keeps nothing, though it had one.
#[test]
fn the_ring_keeps_at_most_its_seconds() {
    let (mut world, mover) = rewinding(5);
    let kept = |world: &World| {
        world
            .resource::<Kept>()
            .map_or((0, 0), |kept| (kept.len, kept.worlds.len()))
    };
    for _ in 0..12 {
        tick(&mut world, mover, None);
    }
    assert_eq!(kept(&world), (5, 5));
    for rewind in world.query_mut::<&mut Rewind>() {
        rewind.seconds = 3.0 * Tick::SECONDS;
    }
    tick(&mut world, mover, None);
    assert_eq!(
        kept(&world),
        (3, 3),
        "fewer kept, and no slot past them, where a copy would go round"
    );
    tick(&mut world, mover, Some(true));
    tick(&mut world, mover, Some(false));
    for rewind in world.query_mut::<&mut Rewind>() {
        rewind.seconds = 8.0 * Tick::SECONDS;
    }
    for _ in 0..20 {
        tick(&mut world, mover, None);
    }
    assert_eq!(kept(&world), (8, 8), "grown again past the wrap");
    tick(&mut world, mover, Some(true));
    let back = x(&world, mover);
    for _ in 0..7 {
        tick(&mut world, mover, None);
    }
    assert_eq!(
        x(&world, mover),
        back - 7.0,
        "the copies are in order after the ring grew"
    );
    let rewinds: Vec<Entity> = world.query::<(Entity, &Rewind)>().map(|(e, _)| e).collect();
    for rewind in rewinds {
        world.despawn(rewind).expect("alive");
    }
    tick(&mut world, mover, None);
    assert_eq!(kept(&world), (0, 0), "no copy once the `Rewind` goes");

    let mut plain = World::seeded(1);
    assert!(!step_rewind(&mut plain));
    assert!(plain.resource::<Kept>().is_none());
}

/// The copies a ring kept count until the next tick keeps a copy, though the seconds fell or the
/// `Rewind` went since: they stay in the ring until then. A ring forgotten, as a joiner joins,
/// counts what the seconds keep, alike on every peer.
#[test]
fn the_copies_kept_count_until_the_next_keep() {
    let (mut world, mover) = rewinding(5);
    for _ in 0..12 {
        tick(&mut world, mover, None);
    }
    for rewind in world.query_mut::<&mut Rewind>() {
        rewind.seconds = 3.0 * Tick::SECONDS;
    }
    assert_eq!(most_kept(&world), 5, "the ring holds 5 until its next keep");
    let mut joined = world.clone();
    forget(&mut joined);
    assert_eq!(
        most_kept(&joined),
        3,
        "a forgotten ring counts what its seconds keep"
    );
    tick(&mut world, mover, None);
    assert_eq!(most_kept(&world), 3);
    let rewinds: Vec<Entity> = world.query::<(Entity, &Rewind)>().map(|(e, _)| e).collect();
    for rewind in rewinds {
        world.despawn(rewind).expect("alive");
    }
    assert_eq!(most_kept(&world), 3, "the copies stay until the next tick");
    tick(&mut world, mover, None);
    assert_eq!(most_kept(&world), 0, "let go of");
}

/// An author's edit drops the ticks kept before it: playing back stops where the edit left the
/// world, so the log still undoes the edit, and lets go of what it kept.
#[test]
fn an_edit_drops_the_ticks_kept_before_it() {
    let (mut world, mover) = rewinding(64);
    let gone = world.spawn((Transform::IDENTITY,));
    let id = world.id(gone).expect("alive");
    tick(&mut world, mover, None);
    tick(&mut world, mover, None);
    let mut log = Log::default();
    let delete = Operation::Delete { entity: id };
    log.apply(&mut world, delete).expect("deleted");
    tick(&mut world, mover, None);
    for _ in 0..3 {
        tick(&mut world, mover, Some(true));
    }
    assert!(log.undo(&mut world).expect("undone"));
    assert!(world.entity(id).is_some(), "back");
    assert_eq!(x(&world, mover), 2.0, "back to the tick after the edit");
    assert_eq!(rewind(&world).kept, 0.0);
    log.redo(&mut world).expect("redone");
    log.clear(&mut world);
    assert!(world.entity(id).is_none());
}

/// A rewind past a refused scene change takes the world's count of refusals back, and the context
/// logs nothing for it.
#[test]
fn a_rewind_past_a_refused_scene_change_logs_nothing_again() {
    let mut cx = crate::Context::seeded(0);
    cx.world_mut().spawn((Rewind::default(),));
    let mover = cx.world_mut().spawn((Transform::IDENTITY,));
    tick(cx.world_mut(), mover, None);
    let refused = gg_core::Error::new("scene.missing", "no such scene");
    cx.world_mut().refuse_scene("scenes/gone.ron", &refused);
    let logged = crate::testing::logged();
    cx.confirm_scene();
    tick(cx.world_mut(), mover, Some(true));
    assert_eq!(cx.world().scenes_refused(), 0, "taken back with the world");
    cx.confirm_scene();
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["scene.missing"], "logged once, as refused");
    cx.world_mut().refuse_scene("scenes/gone.ron", &refused);
    cx.confirm_scene();
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["scene.missing"], "refused again, logged again");
}
