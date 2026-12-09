//! Time rewound, tested: what's kept, playing back, holding still, the present kept, and the ring.

use gg_core::math::{DVec3, Vec2};

use super::*;
use crate::codes;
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

/// The ring's bytes are those of the copies it keeps, as it counted each: a tick played back or a
/// ring forgotten, as a joiner joins, leaves no bytes for copies it no longer keeps, and a ring
/// let go of holds none.
#[test]
fn the_ring_counts_the_bytes_of_the_copies_it_keeps() {
    let (mut world, mover) = rewinding(5);
    for _ in 0..12 {
        tick(&mut world, mover, None);
    }
    let copy = bytes_of(&world);
    assert_eq!(held(&world), (5, 5 * copy));
    let counted: u64 = kept(&world).into_iter().map(bytes_of).sum();
    assert_eq!(counted, 5 * copy, "as a fresh measure counts each");
    tick(&mut world, mover, Some(true));
    assert_eq!(held(&world), (4, 4 * copy), "played back");
    let mut joined = world.clone();
    forget(&mut joined);
    assert_eq!(held(&joined), (0, 0), "forgotten");
    let rewinds: Vec<Entity> = world.query::<(Entity, &Rewind)>().map(|(e, _)| e).collect();
    for rewind in rewinds {
        world.despawn(rewind).expect("alive");
    }
    tick(&mut world, mover, Some(false));
    assert_eq!(held(&world), (0, 0), "let go of");
    assert_eq!(copies(&world).count(), 0);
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
    let (ticks, bytes) = held(&world);
    assert!(
        (2..10).contains(&ticks) && bytes <= most,
        "{ticks} ticks of {bytes} bytes in {most}"
    );
    assert_eq!(
        copies(&world).count(),
        ticks,
        "the slots it dropped went with them"
    );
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
    let (mut other, ..) = named();
    let most = 8 * bytes_of(&world);
    for _ in 0..32 {
        tick(&mut world, mover, None);
    }
    forget(&mut world);
    for world in [&mut world, &mut other] {
        limit(world, most);
    }
    for step in 0..96 {
        for world in [&mut world, &mut other] {
            // Names that grow and shrink, so the copies' bytes change as they go.
            let length = (step * 37 % 64) * 256;
            world.get_mut::<crate::Name>(name).expect("named").0 = "y".repeat(length);
            tick(world, mover, None);
        }
        assert_eq!(rewind(&world).kept, rewind(&other).kept, "step {step}");
        assert_eq!(held(&world), held(&other), "step {step}");
        assert!(held(&world).1 <= most, "step {step}");
    }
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
    let most = 8 * bytes_of(&host);
    for world in [&mut host, &mut joiner] {
        limit(world, most);
    }
    for step in 0..96 {
        for world in [&mut host, &mut joiner] {
            // A name that grows and shrinks, so the copies' bytes change as they go.
            let length = (step * 37 % 64) * 256;
            world.get_mut::<crate::Name>(name).expect("named").0 = "y".repeat(length);
            tick(world, mover, None);
        }
        assert_eq!(held(&host), held(&joiner), "step {step}");
        assert_eq!(rewind(&host).kept, rewind(&joiner).kept, "step {step}");
    }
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
/// a table of their own each tick, leaving the last empty, leave each copy's room within 5 times
/// its bytes: 4 times for the room the slot kept, and once for the copy. Copied into its memory,
/// each slot of 4 would keep the room of every table it held, 64 in 256 ticks.
#[test]
fn the_ring_lets_go_of_the_room_rows_left() {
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
