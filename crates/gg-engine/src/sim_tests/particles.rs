//! Particle emitters' tests: what they emit as the world draws, and their particles' lives.

use gg_core::math::{DVec3, Mat4};
use gg_renderer::{Draws, Particles, Shaders, Textures};

use crate::draw::particles::{Clock, Emitters};
use crate::draw::{self, Scratch};
use crate::font::Fonts;
use crate::interpolation::Past;
use crate::particles::*;
use crate::placed::Placements;
use crate::{EntityId, Transform, World};

/// An emitter of `rate` particles a second, each living a second.
fn at_rate(rate: f32) -> ParticleEmitter {
    ParticleEmitter {
        rate,
        lifetime: [1.0, 1.0],
        ..ParticleEmitter::default()
    }
}

/// Each birth's number and tick time from `Emitters::emit` over `frames` (ticks run, time).
fn born(emitter: &ParticleEmitter, frames: &[(u64, f64)]) -> Vec<(u64, f64)> {
    let mut emitters = Emitters::default();
    let id = EntityId::new(7).expect("not 0");
    let mut born = Vec::new();
    let mut previous = f64::NEG_INFINITY;
    for &(ticked, drawn) in frames {
        emitters.begin(DVec3::ZERO, 0);
        let clock = Clock { ticked, drawn };
        let particles = emitters.emit(id, emitter, Mat4::IDENTITY, Mat4::IDENTITY, clock);
        let births = particles.births;
        for i in 0..births.count {
            let n = births.first + u64::from(i);
            let time = births.time + f64::from(i) * births.every;
            assert!(
                previous < time && time <= drawn,
                "birth {n} at {time} in ({previous}, {drawn}]"
            );
            born.push((n, time));
        }
        previous = drawn;
    }
    born
}

/// At 16 a second, birth `n` is born `4n` ticks after the latest tick's end at first draw.
///
/// That is a birth every 4 of 64 ticks a second. Each birth comes in the first frame reaching
/// it, at any frames. Births past the most alive at once drop, a long frame's oldest first.
#[test]
fn births_are_due_by_the_frames_time_whatever_the_frames() {
    let emitter = at_rate(16.0);
    // First drawn after 10 ticks, at 9.5: the first birth is due at 10.
    let even: Vec<_> = (0..40)
        .map(|frame| (10 + frame, 9.5 + frame as f64))
        .collect();
    let uneven = [
        (10, 9.5),
        (11, 10.0),
        (14, 13.9),
        (20, 19.0),
        (30, 29.5),
        (49, 48.5),
    ];
    let want: Vec<_> = (0..10).map(|n| (n, 10.0 + 4.0 * n as f64)).collect();
    assert_eq!(born(&emitter, &even), want);
    assert_eq!(born(&emitter, &uneven), want);
    // 16 alive at most, with a second's life: a frame 200 ticks on has only the newest 16.
    let late = born(&emitter, &[(10, 10.0), (210, 210.0)]);
    assert_eq!(late[0], (0, 10.0));
    let newest: Vec<_> = (35..51).map(|n| (n, 10.0 + 4.0 * n as f64)).collect();
    assert_eq!(late[1..], newest);
}

/// A changed rate continues from the next birth's old due time.
///
/// Time going back a tick, like a pause's end draws it, holds births until time passes them.
/// Time going further back restarts births.
#[test]
fn rates_go_on_and_time_back_holds_them() {
    let mut emitters = Emitters::default();
    let id = EntityId::new(7).expect("not 0");
    let mut at = |emitter: &ParticleEmitter, ticked: u64, drawn: f64| {
        emitters.begin(DVec3::ZERO, 0);
        let clock = Clock { ticked, drawn };
        emitters.emit(id, emitter, Mat4::IDENTITY, Mat4::IDENTITY, clock)
    };
    let first = at(&at_rate(16.0), 0, 0.0);
    assert!(first.fresh);
    assert_eq!((first.births.count, first.births.time), (1, 0.0));
    // Births at 0 and 4 so far. At 32 a second, births go every 2 ticks from 8, the next due.
    assert_eq!(at(&at_rate(16.0), 5, 5.0).births.count, 1);
    let faster = at(&at_rate(32.0), 12, 12.0).births;
    assert_eq!((faster.first, faster.count, faster.time), (2, 3, 8.0));
    assert_eq!(faster.every, 2.0);
    // Back to 11.5, like a resumed pause draws: nothing until past 12.
    assert_eq!(at(&at_rate(32.0), 12, 11.5).births.count, 0);
    let past = at(&at_rate(32.0), 14, 14.0);
    assert!(!past.fresh);
    assert_eq!((past.births.first, past.births.count), (5, 1));
    // Back 10 ticks, like `stop` takes it: births start again, at the latest tick's end.
    let again = at(&at_rate(32.0), 5, 4.0);
    assert!(again.fresh);
    assert_eq!(again.births.count, 0);
    let restarted = at(&at_rate(32.0), 5, 5.0).births;
    assert_eq!(
        (restarted.first, restarted.count, restarted.time),
        (0, 1, 5.0)
    );
}

/// A still emitter births at its place when the origin moves.
///
/// Its births go between two draws that are both relative to the new origin. So they don't go
/// along a line from its old-origin position.
#[test]
fn births_come_from_where_the_emitter_was_as_the_origin_moves() {
    let mut emitters = Emitters::default();
    let id = EntityId::new(7).expect("not 0");
    let emitter = at_rate(16.0);
    let stands = DVec3::new(1_000_000.25, 2.0, -999_999.5);
    let mut frame = |origin: DVec3, ticked: u64| {
        emitters.begin(origin, 0);
        let drawn = Mat4::from_translation((stands - origin).as_vec3());
        let clock = Clock {
            ticked,
            drawn: ticked as f64,
        };
        emitters.emit(id, &emitter, drawn, drawn, clock).births
    };
    let first = DVec3::new(1_000_448.0, 0.0, -1_000_448.0);
    frame(first, 0);
    let origin = first + DVec3::new(1024.0, 0.0, 0.0);
    let moved = frame(origin, 8);
    assert_eq!(moved.count, 2);
    assert_eq!(moved.to.w_axis.truncate(), (stands - origin).as_vec3());
    assert_eq!(moved.from, moved.to);
}

/// The particles `world`'s emitters give the frame drawn after `ticks` ticks.
fn drawn(world: &World, ticks: u64, scratch: &mut Scratch) -> Vec<Particles> {
    let mut draws = Draws::default();
    let past = Past::default();
    draw::draw_world(
        world,
        &past,
        &Placements::of(world, &past, 1.0),
        (1.0, DVec3::ZERO),
        None,
        gg_core::math::Quat::IDENTITY,
        ticks,
        &mut draws,
        &mut Shaders::default(),
        &mut Fonts::new(&mut Textures::default()),
        scratch,
    );
    draws.particles().to_vec()
}

/// Raising `burst_count` in a tick bursts once in the next frame.
///
/// The burst is at the tick's end, where the tick left the emitter. A rollback rerunning the
/// tick, or a correction lowering the count, bursts no more. Raising the count again does. A
/// spawned emitter with a raised count bursts on first draw: the newest bursts that fit beside
/// its births.
#[test]
fn a_burst_is_born_once_however_often_its_tick_runs() {
    let mut world = World::default();
    let emitter = ParticleEmitter {
        rate: 0.0,
        burst_size: 12,
        ..ParticleEmitter::default()
    };
    let at = Transform {
        translation: DVec3::new(1.0, 2.0, 0.0),
        ..Transform::IDENTITY
    };
    let entity = world.spawn((at, emitter));
    let mut scratch = Scratch::default();
    let bursts = |particles: &[Particles]| {
        let bursts = particles[0].bursts;
        (bursts.first, bursts.count, bursts.particles())
    };
    assert_eq!(bursts(&drawn(&world, 3, &mut scratch)), (0, 0, 0));
    let before = world.clone();
    // The tick raises the count and moves the emitter.
    let tick = |world: &mut World| {
        world
            .get_mut::<ParticleEmitter>(entity)
            .expect("alive")
            .burst_count += 1;
        world
            .get_mut::<Transform>(entity)
            .expect("alive")
            .translation
            .x = 5.0;
    };
    tick(&mut world);
    let particles = drawn(&world, 4, &mut scratch);
    assert_eq!(bursts(&particles), (0, 1, 12));
    let burst = particles[0].bursts;
    assert_eq!((burst.time, burst.at.w_axis.x), (4.0, 5.0));
    // Rolled back and run again: the same count, so no burst.
    world.clone_from(&before);
    tick(&mut world);
    assert_eq!(bursts(&drawn(&world, 4, &mut scratch)), (0, 0, 0));
    // Corrected: the tick didn't burst after all.
    world.clone_from(&before);
    assert_eq!(bursts(&drawn(&world, 4, &mut scratch)), (0, 0, 0));
    tick(&mut world);
    assert_eq!(bursts(&drawn(&world, 5, &mut scratch)), (0, 1, 12));
    // Spawned with two bursts counted. There is room for one beside its births, so the newest.
    let counted = ParticleEmitter {
        burst_count: 2,
        ..emitter
    };
    world.spawn((at, counted));
    let particles = drawn(&world, 6, &mut scratch);
    let spawned = particles.iter().find(|particles| particles.fresh);
    let spawned = spawned.expect("the new emitter's");
    assert_eq!(bursts(std::slice::from_ref(spawned)), (1, 1, 12));
}

/// A despawned emitter's particles draw on, with no births, until the last could have died.
///
/// They draw where the emitter last drew, after the other emitters' particles. Then the
/// emitter is let go of, and a frame draws no particles.
#[test]
fn particles_outlive_their_emitter() {
    let mut world = World::default();
    // A second's life: 64 ticks.
    let at = Transform::from_xyz(3.0, 2.0, 0.0);
    let gone = world.spawn((at, at_rate(64.0)));
    let stays = world.spawn((Transform::IDENTITY, at_rate(16.0)));
    let id = world.id(gone).expect("alive").get();
    let live = world.id(stays).expect("alive").get();
    let mut scratch = Scratch::default();
    let first = drawn(&world, 10, &mut scratch);
    assert_eq!(first.len(), 2);
    world.despawn(gone).expect("alive");
    for ticks in [11, 40, 73] {
        let particles = drawn(&world, ticks, &mut scratch);
        assert_eq!(particles.len(), 2, "at {ticks} ticks");
        assert_eq!(particles[0].id, live);
        let lingering = particles[1];
        assert_eq!((lingering.id, lingering.fresh), (id, false));
        assert_eq!((lingering.births.count, lingering.bursts.count), (0, 0));
        assert_eq!(lingering.most, 64);
        assert_eq!(lingering.births.from, at.matrix_from(DVec3::ZERO));
        assert_eq!(lingering.now, ticks as f64);
    }
    // The last birth was at tick 10, so by 74 it has lived its second.
    let particles = drawn(&world, 74, &mut scratch);
    assert_eq!(particles.len(), 1);
    assert_eq!(particles[0].id, live);
    world.despawn(stays).expect("alive");
    assert_eq!(drawn(&world, 75, &mut scratch).len(), 1);
    // World time going back further than a tick lets go of what lingers.
    assert!(drawn(&world, 20, &mut scratch).is_empty());
}

/// A scene that changes in has none of the last one's particles. An emitter it has under the
/// same ID, as a level restarted does, starts afresh.
#[test]
fn particles_go_with_their_scene() {
    let scene = "(\n    entities: {},\n)\n";
    let mut world = World::default();
    world.spawn((Transform::IDENTITY, at_rate(64.0)));
    let mut scratch = Scratch::default();
    assert_eq!(drawn(&world, 10, &mut scratch).len(), 1);
    world
        .change_entities("scenes/a.ron", scene)
        .expect("changed");
    assert!(drawn(&world, 11, &mut scratch).is_empty());
    let emitter = world.spawn((Transform::IDENTITY, at_rate(64.0)));
    let id = world.id(emitter).expect("alive").get();
    let saved = world.save_scene(&[emitter]).expect("saved");
    let mut frame = |world: &World, ticks| {
        let particles = drawn(world, ticks, &mut scratch);
        assert_eq!(particles.len(), 1);
        assert_eq!(particles[0].id, id);
        particles[0]
    };
    assert!(frame(&world, 12).fresh);
    assert!(!frame(&world, 13).fresh);
    world
        .change_entities("scenes/a.ron", &saved)
        .expect("changed");
    let restarted = frame(&world, 14);
    assert!(restarted.fresh);
    assert_eq!((restarted.births.first, restarted.births.count), (0, 1));
}

/// An effect that despawns when done goes a tick past its most lifetime after its last burst.
///
/// Each burst, and each tick of births, starts the count again. An emitter without
/// [`DespawnWhenDone`] stays.
#[test]
fn a_one_shot_effect_despawns_when_done() {
    let mut world = World::default();
    let once = ParticleEmitter {
        rate: 0.0,
        burst_size: 8,
        burst_count: 1,
        lifetime: [0.25, 0.5],
        ..ParticleEmitter::default()
    };
    let finish = DespawnWhenDone::default();
    let one_shot = world.spawn((Transform::IDENTITY, once, finish));
    let child = world.spawn(Transform::IDENTITY);
    world.set_parent(child, Some(one_shot)).expect("alive");
    let kept = world.spawn((Transform::IDENTITY, once));
    // Half a second is 32 ticks. The first tick sees the burst, and 33 more go quietly.
    for _ in 0..33 {
        crate::step_animation(&mut world);
    }
    assert!(world.contains(one_shot));
    // Another burst starts the count again.
    world
        .get_mut::<ParticleEmitter>(one_shot)
        .expect("alive")
        .burst_count += 1;
    for _ in 0..34 {
        crate::step_animation(&mut world);
    }
    let finish = world.get::<DespawnWhenDone>(one_shot).expect("alive");
    assert_eq!((finish.quiet, finish.bursts), (33, 2));
    crate::step_animation(&mut world);
    assert!(!world.contains(one_shot));
    assert!(!world.contains(child));
    assert!(world.contains(kept));
}

/// A paused world's time stands still.
///
/// Its frames bear no new particles, and draw existing ones at their ages by that time. A step
/// bears a tick's particles.
#[test]
fn a_paused_world_freezes_its_particles() {
    let mut world = World::default();
    world.spawn((Transform::IDENTITY, at_rate(64.0)));
    let mut scratch = Scratch::default();
    let first = drawn(&world, 20, &mut scratch);
    assert_eq!((first[0].births.count, first[0].now), (1, 20.0));
    for _ in 0..10 {
        let paused = drawn(&world, 20, &mut scratch);
        assert_eq!((paused[0].births.count, paused[0].now), (0, 20.0));
    }
    let stepped = drawn(&world, 21, &mut scratch);
    assert_eq!((stepped[0].births.count, stepped[0].now), (1, 21.0));
}
