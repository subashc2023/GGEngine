//! Time rewound, tested: what's kept, playing back, holding still, the present kept, and the ring.

use std::collections::VecDeque;

use gg_core::math::{DVec3, Vec2};
use gg_world::WorldInternal;

use super::*;
use crate::codes;
use crate::ecs::{Log, Operation};
use crate::player_input::PlayerInput;
use crate::{Entity, Transform, WorldInput};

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

fn rewind_action(held: bool) -> PlayerInput {
    PlayerInput::Action {
        player: 0,
        action: "Rewind".into(),
        value: if held { Vec2::X } else { Vec2::ZERO },
    }
}

/// Runs a tick as a layer would, with `Rewind` moved to `held` as its input.
fn tick(world: &mut World, mover: Entity, held: Option<bool>) {
    world.take_player_input(&mut held.into_iter().map(rewind_action).collect());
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
    for (position, played) in [(8., true), (7., true), (6., true), (6., false), (6., false)] {
        tick(&mut world, mover, None);
        assert_eq!(x(&world, mover), position);
        assert_eq!(rewind(&world).rewinding, played);
    }
    assert_eq!(rewound_count(&world), 4, "holding still plays nothing back");
    assert!(
        world.action_held_by_any("Rewind"),
        "the present's actions stay"
    );
    tick(&mut world, mover, Some(false));
    tick(&mut world, mover, None);
    assert_eq!(x(&world, mover), 8.0, "forward again from where it was");
    assert_eq!(rewind(&world).kept, 2.0 * Tick::SECONDS);
}

/// Playback follows the saved ticks back across a spawn. The current tick's input stays.
#[test]
fn a_tick_played_back_is_the_world_as_it_was() {
    let (mut world, mover) = rewinding(64);
    let mut frames = Vec::new();
    for step in 0..20 {
        world.set_now(step);
        if step == 7 {
            world.spawn((Transform::from_translation(DVec3::Y),));
        }
        let movers = world.query::<(Entity, &Transform)>().map(|(e, t)| (e, *t));
        frames.push(movers.collect::<Vec<_>>());
        tick(&mut world, mover, None);
    }
    world.take_player_input(&mut vec![
        rewind_action(true),
        PlayerInput::Pressed {
            player: 1,
            ui: "menu".into(),
            node: "pause".into(),
        },
    ]);
    for (back, movers) in frames.iter().enumerate().rev() {
        assert!(step_rewind(&mut world));
        assert_eq!(world.now(), back as u64);
        assert_eq!(rewound_count(&world), (frames.len() - back) as u64);
        assert_eq!(world.query::<&Transform>().count(), movers.len());
        for (entity, transform) in movers {
            assert_eq!(world.get::<Transform>(*entity), Some(transform), "{back}");
        }
        assert_eq!(world.ui_pressed("menu", "pause"), (back == 19).then_some(1));
        world.clear_player_input();
    }
    assert_eq!(oldest_tick(&world), None);
}

/// The scripts' saves stay the present's, as their file holds them, back past the first of them.
#[test]
fn what_scripts_saved_stays_as_time_plays_back() {
    use crate::luau::saves::{self, Saves};
    use crate::reflect::Value;

    let (mut world, mover) = rewinding(8);
    for level in 0..4 {
        tick(&mut world, mover, None);
        if level > 1 {
            world.insert_resource(Saves::of("level", Value::Int(level)));
        }
    }
    let saved = saves::line(&world).expect("saved");
    for _ in 0..4 {
        tick(&mut world, mover, Some(true));
        assert_eq!(saves::line(&world).as_ref(), Some(&saved));
    }
    assert_eq!(x(&world, mover), 0.0);
}

fn remove_rewind(world: &mut World) {
    let (entity, _) = world.query::<(Entity, &Rewind)>().next().expect("a rewind");
    world.despawn(entity).expect("alive");
}

/// The ring drops the oldest copies and their slots as its seconds shrink.
/// Playing back and forgetting free the copies' bytes but keep the slots spare.
#[test]
fn the_ring_counts_ticks_slots_and_bytes_as_its_seconds_change() {
    let (mut world, mover) = rewinding(5);
    let copy = bytes_of(&world);
    let check = |world: &World, ticks: usize, slots: usize| {
        assert_eq!(held(world), (ticks, ticks as u64 * copy));
        assert_eq!(copies(world).count(), slots);
    };
    for step in 0..12 {
        world.set_now(step);
        tick(&mut world, mover, None);
    }
    check(&world, 5, 5);
    assert_eq!(oldest_tick(&world), Some(7));
    let counted: u64 = kept(&world).into_iter().map(bytes_of).sum();
    assert_eq!(counted, 5 * copy, "as a fresh measure counts each");
    let mut joined = world.clone();
    tick(&mut joined, mover, Some(true));
    check(&joined, 4, 5);
    forget(&mut joined);
    check(&joined, 0, 5);
    check(&world, 5, 5);
    drop(joined);

    for rewind in world.query_mut::<&mut Rewind>() {
        rewind.seconds = 3.0 * Tick::SECONDS;
    }
    world.set_now(12);
    tick(&mut world, mover, None);
    check(&world, 3, 3);
    assert_eq!(oldest_tick(&world), Some(10));
    tick(&mut world, mover, Some(true));
    tick(&mut world, mover, Some(false));
    for rewind in world.query_mut::<&mut Rewind>() {
        rewind.seconds = 8.0 * Tick::SECONDS;
    }
    for _ in 0..20 {
        tick(&mut world, mover, None);
    }
    check(&world, 8, 8);
    let at = x(&world, mover);
    for back in 1..=8 {
        tick(&mut world, mover, (back == 1).then_some(true));
        assert_eq!(x(&world, mover), at - f64::from(back));
        check(&world, 8 - back as usize, 8);
    }
    remove_rewind(&mut world);
    tick(&mut world, mover, None);
    check(&world, 0, 0);

    let mut plain = World::seeded(1);
    assert!(!step_rewind(&mut plain));
    assert!(plain.resource::<Kept>().is_none());
}

/// A 10 s `Rewind` keeps copies of the world while their bytes fit its budget, the oldest going
/// past it: a world of 64 names of 4 KiB, held to 10 copies' bytes, keeps 10 ticks of its 640.
/// Half the names grown tenfold make the next keep drop the oldest copies to within the budget,
/// and their slots with them.
#[test]
fn the_ring_keeps_its_copies_within_its_bytes() {
    let (mut world, mover) = rewinding(640);
    let names: Vec<Entity> = (0..64)
        .map(|_| world.spawn(crate::Name("x".repeat(4096))))
        .collect();
    let copy = bytes_of(&world);
    let most = 10 * copy;
    limit(&mut world, most);
    for _ in 0..640 {
        tick(&mut world, mover, None);
    }
    assert_eq!(
        rewind(&world).kept,
        10.0 * Tick::SECONDS,
        "10 copies' bytes"
    );
    assert_eq!(held(&world), (10, most));
    for &name in &names[..32] {
        world.get_mut::<crate::Name>(name).expect("named").0 = "x".repeat(40960);
    }
    tick(&mut world, mover, None);
    let grown = bytes_of(&world);
    let old = (most - grown) / copy;
    let ticks = old as usize + 1;
    assert_eq!(held(&world), (ticks, old * copy + grown));
    assert_eq!(copies(&world).count(), ticks, "dropped slots go too");
    assert_eq!(x(kept(&world)[0], mover), 640.0 - old as f64);

    limit(&mut world, grown - 1);
    tick(&mut world, mover, None);
    assert_eq!(held(&world), (1, grown), "one oversized copy stays");
    assert_eq!(copies(&world).count(), 1);
    tick(&mut world, mover, Some(true));
    assert_eq!(x(&world, mover), 641.0);
}

/// Each peer should keep the newest ticks that fit, as measured afresh.
fn check_peers(mut host: World, mut joiner: World, mover: Entity, name: Entity) {
    let most = 8 * bytes_of(&host);
    limit(&mut host, most);
    limit(&mut joiner, most);
    let mut sizes = VecDeque::new();
    for step in 0..96 {
        // A name that grows and shrinks, so the copies' bytes change as they go.
        let length = (step * 37 % 64) * 256;
        for world in [&mut host, &mut joiner] {
            world.get_mut::<crate::Name>(name).expect("named").0 = "y".repeat(length);
            tick(world, mover, None);
        }
        sizes.push_back(bytes_of(&host));
        while sizes.iter().sum::<u64>() > most {
            sizes.pop_front();
        }
        for world in [&host, &joiner] {
            assert_eq!(
                held(world),
                (sizes.len(), sizes.iter().sum()),
                "step {step}"
            );
            assert_eq!(
                rewind(world).kept,
                sizes.len() as f32 * Tick::SECONDS,
                "step {step}"
            );
        }
    }
}

/// Worlds stepped alike keep and drop the same copies, though one forgot its ring, as a lockstep
/// host does as its joiner joins, and keeps its old slots as spares.
#[test]
fn worlds_stepped_alike_drop_the_same_copies() {
    let named = || {
        let (mut world, mover) = rewinding(64);
        let name = world.spawn(crate::Name("y".repeat(8192)));
        (world, mover, name)
    };
    let (mut world, mover, name) = named();
    let (other, ..) = named();
    for _ in 0..32 {
        tick(&mut world, mover, None);
    }
    forget(&mut world);
    check_peers(world, other, mover, name);
}

/// Spare slots count with the copies kept, and go past the ring's bytes together. Rings cut short
/// by forgets, each shorter than the last and ending on a large copy, leave those copies in slots
/// no later ring reaches. Spare slots that fit stay, for their memory.
///
/// Where spare slots went only with the copies kept, each forget left one more large copy: past
/// the ring's bytes after the third, and twice them after the sixth.
#[test]
fn spare_slots_count_within_the_ring_s_bytes() {
    let (mut world, mover) = rewinding(64);
    let name = world.spawn(crate::Name(String::new()));
    let named = |world: &mut World, bytes: usize| {
        world.get_mut::<crate::Name>(name).expect("named").0 = "z".repeat(bytes);
    };
    named(&mut world, 1 << 20);
    let most = 3 * bytes_of(&world);
    limit(&mut world, most);
    for (round, ticks) in [12, 10, 8, 6, 4, 2].into_iter().enumerate() {
        named(&mut world, 0);
        for _ in 0..ticks {
            tick(&mut world, mover, None);
        }
        named(&mut world, 1 << 20);
        tick(&mut world, mover, None);
        assert!(held(&world).1 <= most, "round {round}: the copies kept");
        forget(&mut world);
        let slotted: u64 = copies(&world).map(bytes_of).sum();
        assert!(
            slotted <= most,
            "round {round}: {slotted} bytes in spare slots, of {most}"
        );
        if round == 1 {
            assert_eq!(copies(&world).count(), 13, "the spare slots that fit stay");
        }
    }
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
    let refused = gg_core::Error::new(codes::SCENE_NOT_FOUND, "no such scene");
    cx.world_mut().refuse_scene("scenes/gone.ron", &refused);
    let logged = crate::testing::logged();
    cx.confirm_scene();
    tick(cx.world_mut(), mover, Some(true));
    assert_eq!(cx.world().scenes_refused(), 0, "taken back with the world");
    cx.confirm_scene();
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["scene.not_found"], "logged once, as refused");
    cx.world_mut().refuse_scene("scenes/gone.ron", &refused);
    cx.confirm_scene();
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["scene.not_found"], "refused again, logged again");
}

/// A joiner's copies count as its host's, so the two keep and drop the same ticks. The joiner
/// loads the host's world packed, with the table the host's rows left. It lacks the host's record
/// of a refused scene change, whose message may hold one machine's paths: each copy counts the
/// record at its most.
#[test]
fn a_joiner_s_copies_count_as_its_host_s() {
    let (mut host, mover) = rewinding(64);
    let name = host.spawn(crate::Name("y".repeat(4096)));
    // A table the name's row left, empty.
    host.insert(name, Transform::IDENTITY).expect("alive");
    host.remove::<Transform>(name).expect("alive");
    let refused = gg_core::Error::new(
        codes::SCENE_NOT_FOUND,
        "no scene at /home/host/game/gone.ron",
    );
    host.refuse_scene("scenes/gone.ron", &refused);
    let mut packed = Vec::new();
    host.save_packed(&mut packed, None, true).expect("saved");
    let mut joiner = World::seeded(2);
    let registered = joiner.register_all::<(Rewind, Transform, crate::Name)>();
    registered.expect("described");
    joiner.load_packed(&packed, true).expect("loaded");
    assert!(host.refused_bytes() > 0, "the host's record");
    assert_eq!(joiner.refused_bytes(), 0, "a record isn't saved");
    assert_eq!(
        joiner.tables().len(),
        host.tables().len(),
        "empty tables too"
    );
    assert_eq!(bytes_of(&joiner), bytes_of(&host));
    check_peers(host, joiner, mover, name);
}

/// Marks whose sets give an entity 256 tables.
#[derive(Clone, crate::Component)]
struct Bit0(u8);
#[derive(Clone, crate::Component)]
struct Bit1(u8);
#[derive(Clone, crate::Component)]
struct Bit2(u8);
#[derive(Clone, crate::Component)]
struct Bit3(u8);
#[derive(Clone, crate::Component)]
struct Bit4(u8);
#[derive(Clone, crate::Component)]
struct Bit5(u8);
#[derive(Clone, crate::Component)]
struct Bit6(u8);
#[derive(Clone, crate::Component)]
struct Bit7(u8);

/// Gives `entity` mark `bit`, or takes it away.
fn mark(world: &mut World, entity: Entity, bit: u32, on: bool) {
    macro_rules! marked {
        ($($bit:literal => $mark:ident),*) => {
            match (bit, on) {
                $(
                    ($bit, true) => world.insert(entity, $mark(0)).expect("alive"),
                    ($bit, false) => drop(world.remove::<$mark>(entity).expect("alive")),
                )*
                _ => unreachable!("8 marks"),
            }
        };
    }
    marked!(0 => Bit0, 1 => Bit1, 2 => Bit2, 3 => Bit3, 4 => Bit4, 5 => Bit5, 6 => Bit6, 7 => Bit7);
}

/// A slot whose room is far more than the copy it's to take is copied afresh. So rows that move to
/// a table of their own each tick, leaving the last empty, leave each copy's room within 3 times
/// its bytes: 2 times for the room the slot kept, and once for the copy. Copied into its memory,
/// each slot of 4 would keep the room of every table it held, 64 in 256 ticks.
#[test]
fn the_ring_lets_go_of_the_room_rows_left() {
    assert_eq!(LARGER, 2);
    let (mut world, mover) = rewinding(4);
    let rows: Vec<Entity> = (0..1024)
        .map(|_| world.spawn((Transform::IDENTITY,)))
        .collect();
    for step in 1..256u32 {
        // One mark changes each step, by its Gray code, so each step's set of marks is new.
        let bit = step.trailing_zeros();
        let on = (step ^ (step >> 1)) & (1 << bit) != 0;
        for &row in &rows {
            mark(&mut world, row, bit, on);
        }
        tick(&mut world, mover, None);
        for copy in kept(&world) {
            let (room, bytes) = (copy.room_bytes(), bytes_of(copy));
            assert!(
                room <= (LARGER + 1) * bytes,
                "step {step}: {room} bytes of room for a copy of {bytes}"
            );
        }
    }
}

/// Touching 2D and 3D physics bodies (plus sensor overlaps) contribute deterministic
/// `Physics2D::state_bytes` and `Physics3D::state_bytes` to `Rewind`'s `copy_bytes`.
#[test]
fn touching_bodies_count_physics_state_bytes() {
    use gg_core::math::Vec3;

    let build = |touching: bool| {
        let mut world = World::seeded(11);
        world.spawn((Rewind::default(),));
        let gap = if touching { 0.5 } else { 50.0 };
        // 2D static floor, touching dynamic box, and overlapping sensor.
        world.spawn((
            Transform::IDENTITY,
            crate::RigidBody2D {
                body_type: crate::BodyType::Static,
                ..crate::RigidBody2D::default()
            },
            crate::BoxCollider2D {
                size: Vec2::splat(2.0),
                ..crate::BoxCollider2D::default()
            },
        ));
        world.spawn((
            Transform::from_translation(DVec3::new(0.0, gap, 0.0)),
            crate::RigidBody2D::default(),
            crate::BoxCollider2D {
                size: Vec2::splat(2.0),
                ..crate::BoxCollider2D::default()
            },
        ));
        world.spawn((
            Transform::from_translation(DVec3::new(0.0, 0.5, 0.0)),
            crate::RigidBody2D {
                body_type: crate::BodyType::Static,
                ..crate::RigidBody2D::default()
            },
            crate::BoxCollider2D {
                size: Vec2::splat(2.0),
                sensor: true,
                ..crate::BoxCollider2D::default()
            },
        ));
        // 3D static floor and touching dynamic box.
        world.spawn((
            Transform::IDENTITY,
            crate::RigidBody3D {
                body_type: crate::BodyType::Static,
                ..crate::RigidBody3D::default()
            },
            crate::BoxCollider3D {
                size: Vec3::splat(2.0),
                ..crate::BoxCollider3D::default()
            },
        ));
        world.spawn((
            Transform::from_translation(DVec3::new(0.0, gap, 0.0)),
            crate::RigidBody3D::default(),
            crate::BoxCollider3D {
                size: Vec3::splat(2.0),
                ..crate::BoxCollider3D::default()
            },
        ));
        for _ in 0..3 {
            crate::step_physics(&mut world);
        }
        world
    };

    let apart = build(false);
    let touching = build(true);
    let twin = build(true);
    let physics = |world: &World| {
        let p2 = world.resource::<crate::Physics2D>().expect("stepped");
        let p3 = world.resource::<crate::Physics3D>().expect("stepped");
        (p2.state_bytes(), p3.state_bytes())
    };
    let (a2, a3) = physics(&apart);
    let (t2, t3) = physics(&touching);
    assert!(t2 > a2, "2D contacts/overlaps: {t2} vs {a2}");
    assert!(t3 > a3, "3D contacts: {t3} vs {a3}");
    assert_eq!(
        bytes_of(&touching),
        bytes_of(&apart) + (t2 - a2) + (t3 - a3),
        "the ring charges both contact sets exactly once"
    );
    assert_eq!(physics(&touching), physics(&twin));
    assert_eq!(
        bytes_of(&touching),
        bytes_of(&twin),
        "physics accounting is deterministic across identical worlds"
    );
}

fn with_wall() -> (World, Entity) {
    let mut world = World::seeded(13);
    world.spawn((Rewind {
        seconds: 16.0 * Tick::SECONDS,
        ..Rewind::default()
    },));
    world.spawn((
        Transform::IDENTITY,
        crate::NavMeshVolume2D {
            size: Vec2::new(12.0, 12.0),
            agent_radius: 0.25,
            cell_size: 0.5,
        },
    ));
    let wall = world.spawn((
        Transform::IDENTITY,
        crate::RigidBody2D {
            body_type: crate::BodyType::Static,
            ..crate::RigidBody2D::default()
        },
        crate::BoxCollider2D {
            size: Vec2::new(2.0, 2.0),
            ..crate::BoxCollider2D::default()
        },
    ));

    (world, wall)
}

fn bake(world: &mut World) -> (usize, u64) {
    crate::step_navigation(world);
    let (id, bytes) = live_mesh(world).expect("baked");
    assert_ne!(id, 0);
    assert!(bytes > 0);
    (id, bytes)
}

fn move_wall(world: &mut World, wall: Entity, x: f64) -> (usize, u64) {
    world.advance();
    world
        .get_mut::<Transform>(wall)
        .expect("alive")
        .translation
        .x = x;
    bake(world)
}

/// Static navmeshes shared with the live world cost nothing extra.
/// Each distinct unshared mesh costs its bytes once, even after a return to the same geometry.
#[test]
fn static_shared_vs_rebaked_navmesh_accounting_and_f1_f2_f1() {
    let (mut world, wall) = with_wall();
    let (id1, b1) = bake(&mut world);
    let base_copy = bytes_of(&world);
    for _ in 0..5 {
        assert!(!step_rewind(&mut world));
        assert_eq!(bake(&mut world), (id1, b1));
    }
    assert_eq!(held(&world), (5, 5 * base_copy));

    let (id2, b2) = move_wall(&mut world, wall, 2.0);
    assert_ne!(id2, id1);
    assert_eq!(held(&world), (5, 5 * base_copy + b1));
    assert!(!step_rewind(&mut world));
    assert_eq!(held(&world), (6, 6 * base_copy + b1));

    let (id3, b3) = move_wall(&mut world, wall, 0.0);
    assert_ne!(id3, id1);
    assert_ne!(id3, id2);
    assert_eq!(b3, b1, "same geometry measures the same bytes");
    assert!(!step_rewind(&mut world));
    assert_eq!(
        held(&world),
        (7, 7 * base_copy + b1 + b2),
        "F1 -> F2 -> F1 must keep the first navmesh distinct from the third"
    );

    // The newest two copies and the previous mesh fit exactly.
    let mut previous = (id3, b3);
    for step in 1..=6 {
        let tight = 2 * base_copy + previous.1;
        limit(&mut world, tight);
        let current = move_wall(&mut world, wall, f64::from(step) * 0.5);
        assert_ne!(current.0, previous.0);
        assert!(!step_rewind(&mut world));
        assert_eq!(held(&world), (2, tight), "step {step}");
        let meshes: Vec<_> = kept(&world).into_iter().map(live_mesh).collect();
        assert_eq!(meshes, [Some(previous), Some(current)], "step {step}");
        previous = current;
    }
}

/// Shared rollback rings recycle uniquely-owned `Arc<World>` buffers through `RecyclePool` with
/// exact pointer reuse and zero steady-state allocations, then drain idle spares once sharing ends.
#[test]
fn shared_rollback_reuses_arc_world_pointers_and_drains_idle_pool() {
    use std::collections::HashSet;

    let (mut world, mover) = rewinding(4);
    for _ in 0..4 {
        tick(&mut world, mover, None);
    }

    // Maintain a 2-tick rollback window of predicted snapshots that share the ring.
    let mut predicted: VecDeque<World> = VecDeque::new();
    for _ in 0..8 {
        predicted.push_back(world.clone());
        tick(&mut world, mover, None);
        if predicted.len() > 2
            && let Some(mut confirmed) = predicted.pop_front()
        {
            release(&mut confirmed);
        }
    }
    assert!(shared(&world) > 0);

    // Warm up using the exact steady-state `clone_from` rollback loop before measuring allocations.
    let mut pred = predicted.pop_front().expect("predicted");
    release(&mut pred);
    let mut predict = |world: &mut World, mut spare: World| {
        spare.clone_from(world);
        predicted.push_back(spare);
        tick(world, mover, None);
        let mut confirmed = predicted.pop_front().expect("predicted");
        release(&mut confirmed);
        confirmed
    };
    for _ in 0..8 {
        pred = predict(&mut world, pred);
    }

    // Record the warmed set of `Arc<World>` pointers circulating through the ring and pool.
    let mut known_ptrs: HashSet<_> = copies(&world).map(std::ptr::from_ref).collect();
    for _ in 0..8 {
        pred = predict(&mut world, pred);
        known_ptrs.extend(copies(&world).map(std::ptr::from_ref));
    }

    for step in 0..16 {
        let (allocs, next_pred) = crate::allocations::counted(|| predict(&mut world, pred));
        pred = next_pred;
        assert_eq!(allocs, 0, "step {step}: steady shared rollback allocates 0");
        for copy in copies(&world) {
            assert!(
                known_ptrs.contains(&std::ptr::from_ref(copy)),
                "step {step}: expected recycled Arc<World> pointer"
            );
        }
    }

    // Release all remaining predicted snapshots: spares accumulate in the pool, then drain on the
    // very next unshared tick once `shared == 0 && worlds.len() >= most`.
    for mut pred in predicted.drain(..) {
        release(&mut pred);
    }
    assert_eq!(shared(&world), 0);
    assert!(recycled(&world) > 0, "released clones returned spares");
    tick(&mut world, mover, None);
    assert_eq!(
        recycled(&world),
        0,
        "idle pool drains once ring is full and unshared"
    );
}

#[derive(Clone, Copy, crate::Component)]
struct Big([u64; 128]);

/// `take_or_clone` drops recycled spares whose `room_bytes()` exceeds `LARGER * bytes` instead of
/// keeping oversized allocations in circulation.
#[test]
fn oversized_spares_are_shed_by_recycle_pool() {
    let (mut world, mover) = rewinding(2);
    let big: Vec<Entity> = (0..1024).map(|_| world.spawn(Big([0; 128]))).collect();
    tick(&mut world, mover, None);
    tick(&mut world, mover, None);
    let mut clone = world.clone();
    for entity in big {
        world.despawn(entity).expect("alive");
    }
    let small_bytes = bytes_of(&world);
    for copy in copies(&clone) {
        assert!(
            copy.room_bytes() > LARGER * small_bytes,
            "cloned spares start oversized: {} vs {}",
            copy.room_bytes(),
            LARGER * small_bytes
        );
    }

    // Replace both shared slots on `world` with small snapshots, then release `clone` so the 2
    // oversized `Arc<World>`s enter the recycle pool.
    tick(&mut world, mover, None);
    tick(&mut world, mover, None);
    release(&mut clone);
    assert_eq!(recycled(&world), 2);

    // Hold a share so the next tick calls `take_or_clone`, which must shed both oversized spares.
    let _hold = world.clone();
    tick(&mut world, mover, None);
    assert_eq!(recycled(&world), 0, "oversized spares were shed");
    for copy in kept(&world) {
        assert!(
            copy.room_bytes() <= LARGER * small_bytes,
            "kept copy fits within LARGER * bytes"
        );
    }
}

/// The clone owns the two oldest snapshots once the full ring replaces them.
fn share_and_replace_two(world: &mut World, mover: Entity) -> World {
    let clone = world.clone();
    tick(world, mover, None);
    tick(world, mover, None);
    clone
}

/// Despawning `Rewind` frees both ring slots and recycled spares immediately, whether or not
/// external world clones still exist.
#[test]
fn despawning_rewind_cleans_ring_and_pool_with_and_without_clones() {
    for keep_clone in [false, true] {
        let (mut world, mover) = rewinding(4);
        for _ in 0..4 {
            tick(&mut world, mover, None);
        }
        let mut temp_clone = share_and_replace_two(&mut world, mover);
        let held_clone = keep_clone.then(|| world.clone());
        release(&mut temp_clone);
        assert_eq!(recycled(&world), 2);

        remove_rewind(&mut world);
        tick(&mut world, mover, None);
        assert_eq!(copies(&world).count(), 0);
        assert_eq!(recycled(&world), 0);
        assert_eq!(held(&world), (0, 0));
        if let Some(mut clone) = held_clone {
            assert_eq!(recycled(&clone), 0, "shared pool cleared immediately");
            assert_eq!(recycled_bytes(&clone), 0);
            tick(&mut clone, mover, Some(true));
            assert_eq!(x(&clone, mover), 5.0, "the clone can still rewind");
        }
    }
}

/// A byte-capped ring (`slots < most`) drains idle spares from `RecyclePool` on the next unshared
/// tick once no clone shares the ring.
#[test]
fn byte_capped_ring_drains_idle_spares_once_unshared() {
    let (mut world, mover) = rewinding(640);
    for _ in 0..64 {
        world.spawn(Big([0; 128]));
    }
    let copy = bytes_of(&world);
    let budget = 5 * copy;
    limit(&mut world, budget);

    for _ in 0..8 {
        tick(&mut world, mover, None);
    }
    assert_eq!(held(&world), (5, budget));
    assert_eq!(copies(&world).count(), 5);

    let mut clone = share_and_replace_two(&mut world, mover);
    release(&mut clone);
    assert_eq!(shared(&world), 0);
    assert_eq!(recycled(&world), 2, "spares entered the recycle pool");
    assert!(recycled_bytes(&world) > 0 && recycled_bytes(&world) <= budget);

    // Next unshared tick reaches the byte cap (`worlds.len() == slots == 5 < most == 640`) and
    // must drain the idle pool instead of leaking spares forever.
    tick(&mut world, mover, None);
    assert_eq!(
        recycled(&world),
        0,
        "byte-capped ring drains idle spares once unshared"
    );
    assert_eq!(recycled_bytes(&world), 0);
}

/// `RecyclePool` rejects spares that would push pooled `room_bytes()` past `kept.most`, even well
/// below `MAX_RECYCLED`, and updates recorded bytes cleanly as `take_or_clone` pops spares.
#[test]
fn recycle_pool_enforces_ring_byte_budget() {
    let (mut world, mover) = rewinding(16);
    for _ in 0..512 {
        world.spawn(Big([0; 128]));
    }
    let copy = bytes_of(&world);
    let budget = 2 * copy;
    limit(&mut world, budget);

    tick(&mut world, mover, None);
    tick(&mut world, mover, None);
    assert_eq!(held(&world), (2, budget));
    let spare_room = copies(&world).next().expect("slot").room_bytes();

    // Six snapshots fit the slot limit but exceed the byte budget.
    let clones: Vec<_> = (0..3)
        .map(|_| share_and_replace_two(&mut world, mover))
        .collect();
    let mut holds = vec![world.clone()];
    for mut clone in clones {
        release(&mut clone);
    }
    let pooled = budget / spare_room;
    assert!((1..6).contains(&pooled));
    assert_eq!(recycled(&world) as u64, pooled);
    assert_eq!(recycled_bytes(&world), pooled * spare_room);

    // With every slot shared, each tick must reuse exactly one spare.
    for left in (0..pooled).rev() {
        holds.push(world.clone());
        tick(&mut world, mover, None);
        assert_eq!(recycled(&world) as u64, left);
        assert_eq!(recycled_bytes(&world), left * spare_room);
    }
}

/// Removing and rebuilding `Navigation` (as `Edit::Renew` does) while pre-renew kept or spare
/// slots exist must keep the new `Arc<NavMesh>` distinct from old ones even at identical size.
#[test]
fn navmesh_accounting_across_remove_resource_and_spares() {
    let (mut world, _) = with_wall();
    let (id1, b1) = bake(&mut world);
    let base_copy = bytes_of(&world);

    for _ in 0..3 {
        assert!(!step_rewind(&mut world));
    }
    assert_eq!(held(&world), (3, 3 * base_copy));

    // Remove `Navigation` and rebake identical geometry while 3 kept slots hold `id1`.
    assert!(world.remove_resource::<crate::Navigation>().is_some());
    let (id2, b2) = bake(&mut world);
    assert_ne!(id2, id1, "rebaked Arc<NavMesh> has a distinct pointer");
    assert_eq!(b2, b1, "identical geometry measures identical bytes");
    assert_eq!(
        held(&world),
        (3, 3 * base_copy + b1),
        "pre-renew kept navmesh is no longer shared with live"
    );
    assert!(!step_rewind(&mut world));
    assert_eq!(held(&world), (4, 4 * base_copy + b1));
    assert_eq!(
        world.resource::<Kept>().expect("kept").mesh_slotted,
        b1 + b2
    );

    // Forget kept snapshots (leaving 3 spares with `id1` and 1 spare with `id2`), remove
    // `Navigation` again, and rebake a third identical-size mesh `id3`.
    forget(&mut world);
    assert!(world.remove_resource::<crate::Navigation>().is_some());
    let (id3, b3) = bake(&mut world);
    assert_ne!(id3, id1);
    assert_ne!(id3, id2);
    assert_eq!(b3, b1);
    let ring = world.resource::<Kept>().expect("kept");
    assert_eq!(ring.unshared_slotted_mesh(live_mesh(&world)), b1 + b2);
    assert!(!step_rewind(&mut world));
    let ring = world.resource::<Kept>().expect("kept");
    assert_eq!(ring.mesh_slotted, b1 + b2 + b3);
    assert_eq!(ring.unshared_slotted_mesh(live_mesh(&world)), b1 + b2);

    // Two spares still share id1. Replacing only one of them frees no mesh.
    let mut short = world.clone();
    limit(&mut short, 4 * base_copy + b1 + b2 - 1);
    assert!(!step_rewind(&mut short));
    assert_eq!(
        copies(&short).count(),
        2,
        "spares exceed the limit by one byte"
    );
    assert_eq!(held(&short), (2, 2 * base_copy));

    // Replacing the last spare with id1 frees its mesh, so the spare with id2 still fits.
    assert!(!step_rewind(&mut world));
    limit(&mut world, 4 * base_copy + b2);
    assert!(!step_rewind(&mut world));
    assert_eq!(copies(&world).count(), 4);
    assert_eq!(held(&world), (3, 3 * base_copy));
    let ring = world.resource::<Kept>().expect("kept");
    assert_eq!(ring.unshared_slotted_mesh(live_mesh(&world)), b2);
}

/// Rewinding across a navmesh rebake and then rebaking a distinct identical-size navmesh must not
/// collide with the pre-rewind navmesh sitting in a spare slot.
#[test]
fn navmesh_accounting_across_rewind_and_diverging_rebake() {
    let (mut world, wall) = with_wall();
    let (id1, b1) = bake(&mut world);
    let base_copy = bytes_of(&world);
    assert!(!step_rewind(&mut world));
    assert!(!step_rewind(&mut world));

    let (id2, b2) = move_wall(&mut world, wall, 2.0);
    assert_ne!(id2, id1);
    assert!(!step_rewind(&mut world));
    assert_eq!(held(&world), (3, 3 * base_copy + b1));

    // The first playback leaves id2 live and in a spare, but only id1 remains kept.
    world.take_player_input(&mut vec![rewind_action(true)]);
    assert!(step_rewind(&mut world));
    world.clear_player_input();
    assert_eq!(live_mesh(&world), Some((id2, b2)));
    assert_eq!(held(&world), (2, 2 * base_copy + b1));
    assert!(step_rewind(&mut world));
    world.clear_player_input();
    assert_eq!(live_mesh(&world), Some((id1, b1)));
    assert_eq!(held(&world), (1, base_copy));

    // Release rewind, move wall to x = 2.0 again (identical geometry -> identical size `b3 == b2`),
    // and rebake a new `Arc<NavMesh>` (`id3`) while `id2` still sits in spare slot 2.
    world.take_player_input(&mut vec![rewind_action(false)]);
    let (id3, b3) = move_wall(&mut world, wall, 2.0);
    assert_ne!(id3, id1);
    assert_ne!(id3, id2, "diverged rebake must not collide with spare slot");
    assert_eq!(b3, b2, "identical geometry measures identical bytes");

    // Step forward: overwrites spare slot 1 (`id1`) with `id3`, leaving slot 0 (`id1`, kept),
    // slot 1 (`id3`, kept/live), and slot 2 (`id2`, spare).
    assert!(!step_rewind(&mut world));
    world.clear_player_input();
    assert_eq!(held(&world), (2, 2 * base_copy + b1));
    let kept_res = world.resource::<Kept>().expect("kept");
    assert_eq!(kept_res.worlds.len(), 3);
    assert_eq!(kept_res.mesh_slotted, b1 + b2 + b3);
    assert_eq!(kept_res.unshared_slotted_mesh(live_mesh(&world)), b1 + b2);
}

/// Releasing a log entry that kept vacated entities increments `author_releases` without changing
/// `author_steps`, and causes `step_rewind` to drop kept copies so rewinding cannot resurrect
/// freed slots or IDs.
#[test]
fn releasing_a_log_drops_kept_rewind_copies_without_bumping_author_steps() {
    let (mut world, mover) = rewinding(64);
    let gone = world.spawn((Transform::IDENTITY,));
    let id = world.id(gone).expect("alive");
    tick(&mut world, mover, None);
    let mut log = Log::default();
    log.apply(&mut world, Operation::Delete { entity: id })
        .expect("deleted");
    assert!(world.keeps_id(id), "vacated slot kept for undo");
    tick(&mut world, mover, None);
    tick(&mut world, mover, None);
    assert!(rewind(&world).kept > 0.0, "copies kept after delete");

    let steps_before = world.author_steps();
    let releases_before = world.author_releases();
    log.clear(&mut world);
    assert_eq!(
        world.author_steps(),
        steps_before,
        "releasing a log does not bump author_steps"
    );
    assert_eq!(
        world.author_releases(),
        releases_before + 1,
        "releasing vacated entities bumps author_releases"
    );
    assert!(!world.keeps_id(id), "vacated slot released");

    // Trying to rewind drops kept copies instead of stepping back across the release.
    tick(&mut world, mover, Some(true));
    assert_eq!(rewind(&world).kept, 0.0, "kept copies dropped on release");
    assert!(world.entity(id).is_none(), "freed ID stays gone");
}
