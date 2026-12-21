//! Animation players' tests: clips sampled, plays moving a model's parts, blends and cross-fades,
//! and their reference hash. They play a model read as glTF is, which a context adds.

use gg_core::math::{DVec3, Quat, Vec4};

use crate::animation::*;
use crate::ecs::node_id;
use crate::gltf::{Imported, Part};
use crate::model::tests::added;
use crate::skeleton::{Channel, Clip, Interpolation, Path};
use crate::{Context, Entity, Model, Transform, World, WorldAnimation};

/// A model of a root part and its child, with three clips.
///
/// - "Slide": the root along X from 0 to 2 in a second, linearly, and the child a quarter turn
///   about Z.
/// - "Lift": the root along Y to 4 in two seconds, in steps of a second.
/// - "Swing": the child about Z on a cubic spline with 0 tangents, so it eases in and out.
pub(crate) fn clips() -> Imported {
    let part = |parent| Part {
        name: None,
        transform: Transform::IDENTITY,
        parent,
        primitive: None,
        light: None,
        skin: None,
    };
    let channel = |part, path, interpolation, times: &[f32], values: &[f32]| Channel {
        part,
        path,
        interpolation,
        times: times.to_vec(),
        values: values.to_vec(),
    };
    let quarter = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2).to_array();
    let still = Quat::IDENTITY.to_array();
    let linear = Interpolation::Linear;
    let slide = [0.0, 0.0, 0.0, 2.0, 0.0, 0.0];
    let turn = [still, quarter].concat();
    let swing = [[0.0; 4], still, [0.0; 4], [0.0; 4], quarter, [0.0; 4]].concat();
    let lift = [0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 4.0, 0.0];
    Imported {
        parts: vec![part(None), part(Some(0))],
        clips: vec![
            Clip::new(
                "Slide".to_owned(),
                1.0,
                vec![
                    channel(0, Path::Translation, linear, &[0.0, 1.0], &slide),
                    channel(1, Path::Rotation, linear, &[0.0, 1.0], &turn),
                ],
            ),
            Clip::new(
                "Lift".to_owned(),
                2.0,
                vec![channel(
                    0,
                    Path::Translation,
                    Interpolation::Step,
                    &[0.0, 1.0, 2.0],
                    &lift,
                )],
            ),
            Clip::new(
                "Swing".to_owned(),
                1.0,
                vec![channel(
                    1,
                    Path::Rotation,
                    Interpolation::CubicSpline,
                    &[0.0, 1.0],
                    &swing,
                )],
            ),
        ],
        ..Imported::default()
    }
}

/// The node of part `part` of `root`'s model.
pub(crate) fn node(world: &World, root: Entity, part: usize) -> Entity {
    let id = world.id(root).expect("alive");
    world
        .entity(node_id(id, part).expect("an ID"))
        .expect("spawned")
}

/// A context with the model of [`clips`], and the root it spawns.
pub(crate) fn spawned() -> (Context, Entity) {
    let mut cx = Context::seeded(1);
    let (model, _) = added(&mut cx, "m", clips());
    let root = Model::spawn(model, cx.world_mut(), Transform::IDENTITY);
    (cx, root)
}

/// `entity`'s transform in `world`.
pub(crate) fn at(world: &World, entity: Entity) -> Transform {
    *world.get::<Transform>(entity).expect("placed")
}

pub(super) fn run(world: &mut World, ticks: usize) {
    for _ in 0..ticks {
        step_animation(world);
    }
}

pub(super) fn plays_of(world: &World, root: Entity) -> &[Play] {
    &world
        .get::<AnimationPlayer>(root)
        .expect("an animation player")
        .0
}

pub(super) fn weights(world: &World, root: Entity) -> Vec<(&str, f32)> {
    plays_of(world, root)
        .iter()
        .map(|play| (play.clip.as_str(), play.weight))
        .collect()
}

/// A clip finds the first channel that moves a part's path, whatever order its channels come
/// in, and none for a part or path none moves.
#[test]
fn a_clip_finds_the_first_channel_moving_a_parts_path() {
    let channel = |part, path, value: f32| Channel {
        part,
        path,
        interpolation: Interpolation::Step,
        times: vec![0.0],
        values: vec![value; if path == Path::Rotation { 4 } else { 3 }],
    };
    let channels = vec![
        channel(7, Path::Scale, 1.0),
        channel(2, Path::Rotation, 2.0),
        channel(7, Path::Translation, 3.0),
        channel(2, Path::Rotation, 4.0),
        channel(0, Path::Translation, 5.0),
        channel(7, Path::Translation, 6.0),
    ];
    let clip = Clip::new("Mixed".to_owned(), 1.0, channels);
    let found = |part, path| clip.moving(part, path).map(|channel| channel.values[0]);
    assert_eq!(found(7, Path::Scale), Some(1.0));
    assert_eq!(found(2, Path::Rotation), Some(2.0));
    assert_eq!(found(7, Path::Translation), Some(3.0));
    assert_eq!(found(0, Path::Translation), Some(5.0));
    assert_eq!(found(0, Path::Rotation), None);
    assert_eq!(found(1, Path::Translation), None);
    assert_eq!(found(9, Path::Scale), None);
    let empty = Clip::new("Empty".to_owned(), 0.0, Vec::new());
    assert!(empty.moving(0, Path::Translation).is_none());
}

/// A line turns the shorter way. A step holds until the next key. A cubic spline uses each
/// key's tangents and the span between keys.
#[test]
fn channels_sample_along_their_keys() {
    let clips = clips().clips;
    let [slide, lift, swing] = &clips[..] else {
        panic!("three clips");
    };
    let x = |time| slide.channels[0].sample(time).x;
    assert_eq!(
        [x(-1.0), x(0.25), x(0.5), x(1.0), x(5.0)],
        [0.0, 0.5, 1.0, 2.0, 2.0]
    );
    // Negating the second quaternion leaves the turn and its rate unchanged.
    let turn = &slide.channels[1];
    let mut negated = turn.clone();
    for component in &mut negated.values[4..] {
        *component = -*component;
    }
    for channel in [turn, &negated] {
        let turned = Quat::from_vec4(channel.sample(0.25));
        let want = Quat::from_rotation_z(std::f32::consts::FRAC_PI_8);
        assert!(turned.abs_diff_eq(want, 1e-6), "{turned}");
    }
    let y = |time| lift.channels[0].sample(time).y;
    assert_eq!(
        [y(0.0), y(0.99), y(1.0), y(1.5), y(2.0)],
        [0.0, 0.0, 2.0, 2.0, 4.0]
    );
    // Eased in and out: under a quarter round at a quarter of the time, halfway at half.
    let angle = |time| {
        let (axis, angle) = Quat::from_vec4(swing.channels[0].sample(time)).to_axis_angle();
        angle * axis.z.signum()
    };
    let quarter = std::f32::consts::FRAC_PI_2;
    assert!(angle(0.25) < quarter / 4.0, "{}", angle(0.25));
    assert!((angle(0.5) - quarter / 2.0).abs() < 1e-5, "{}", angle(0.5));
    assert!((angle(1.0) - quarter).abs() < 1e-5, "{}", angle(1.0));

    // X = 4t - t² and Y = t², so the outgoing and incoming tangents affect different axes.
    let arc = Channel {
        part: 0,
        path: Path::Translation,
        interpolation: Interpolation::CubicSpline,
        times: vec![0.0, 2.0],
        values: [
            [0.0; 3],
            [0.0; 3],
            [4.0, 0.0, 0.0],
            [0.0, 4.0, 0.0],
            [4.0, 4.0, 0.0],
            [0.0; 3],
        ]
        .concat(),
    };
    assert_eq!(arc.sample(1.0), Vec4::new(3.0, 1.0, 0.0, 0.0));
}

/// A play moves its model's parts as its clip samples at the play's time.
///
/// Looping restarts, once holds the last pose, and a ping-pong comes back. A part the play
/// doesn't move keeps its transform.
#[test]
fn a_play_moves_its_parts_through_its_clip_as_its_playback_says() {
    for (playback, poses) in [
        (Playback::Loop, &[(16, 0.5), (64, 0.0), (80, 0.5)][..]),
        (Playback::Once, &[(64, 2.0), (80, 2.0)]),
        (
            Playback::PingPong,
            &[(64, 2.0), (80, 1.5), (128, 0.0), (144, 0.5)],
        ),
    ] {
        let (mut cx, root) = spawned();
        let world = cx.world_mut();
        let slide = Play {
            playback,
            ..Play::new("Slide")
        };
        world
            .insert(root, AnimationPlayer(vec![slide]))
            .expect("alive");
        let mut last = 0;
        for &(tick, x) in poses {
            run(world, tick - last);
            last = tick;
            let moved = at(world, node(world, root, 0)).translation;
            assert_eq!(
                moved,
                DVec3::new(x, 0.0, 0.0),
                "{playback:?} at tick {tick}"
            );
            let turned = at(world, node(world, root, 1)).rotation;
            let want = Quat::from_rotation_z(std::f32::consts::FRAC_PI_4 * x as f32);
            assert!(
                turned.abs_diff_eq(want, 1e-6),
                "{playback:?} at tick {tick}: {turned}"
            );
        }
    }
    // Lift moves only the root, so the child keeps its spawned transform.
    let (mut cx, root) = spawned();
    let world = cx.world_mut();
    world
        .insert(root, AnimationPlayer(vec![Play::new("Lift")]))
        .expect("alive");
    let child = node(world, root, 1);
    let rest = at(world, child);
    run(world, 70);
    assert_eq!(
        at(world, node(world, root, 0)).translation,
        DVec3::new(0.0, 2.0, 0.0)
    );
    assert_eq!(at(world, child), rest);
}

/// Plays on the same part blend by weight, and a play eased to 0 leaves.
///
/// `World::play` cross-fades: its clip eases to 1 as the others ease to 0, then plays alone.
/// A clip not playing joins at 0, from its start.
#[test]
fn plays_blend_by_their_weights_and_cross_fade() {
    let (mut cx, root) = spawned();
    let world = cx.world_mut();
    let slide = Play {
        playback: Playback::Once,
        ..Play::new("Slide")
    };
    let lift = Play {
        weight: 3.0,
        target: 3.0,
        playback: Playback::Once,
        ..Play::new("Lift")
    };
    world
        .insert(root, AnimationPlayer(vec![slide, lift]))
        .expect("alive");
    run(world, 128);
    // A quarter of Slide's (2, 0, 0) and three quarters of Lift's (0, 4, 0).
    let root_node = node(world, root, 0);
    assert_eq!(at(world, root_node).translation, DVec3::new(0.5, 3.0, 0.0));
    world.play(root, "Slide", 0.25).expect("its clip");
    // Slide is at 1 already; Lift eases from 3 toward 0 at 4 a second.
    step_animation(world);
    let eased = [("Slide", 1.0), ("Lift", 3.0 - 4.0 / 64.0)];
    assert_eq!(weights(world, root), eased);
    run(world, 47);
    assert_eq!(weights(world, root), [("Slide", 1.0)]);
    assert_eq!(at(world, root_node).translation, DVec3::new(2.0, 0.0, 0.0));
    world.play(root, "Swing", 0.5).expect("its clip");
    step_animation(world);
    let joined = [("Slide", 31.0 / 32.0), ("Swing", 1.0 / 32.0)];
    assert_eq!(weights(world, root), joined);
    assert_eq!(plays_of(world, root)[1].time, 1.0 / 64.0);
    run(world, 31);
    assert_eq!(weights(world, root), [("Swing", 1.0)]);
}

/// A play of a clip its model lacks leaves with a warning, and the others go on.
/// `World::play` refuses such a clip, a root without a model, and a fade under 0 or NaN.
#[test]
fn a_clip_its_model_hasnt_is_refused_or_left_out() {
    let logged = crate::testing::logged();
    let (mut cx, root) = spawned();
    let world = cx.world_mut();
    let plays = vec![Play::new("Dance"), Play::new("Slide")];
    world.insert(root, AnimationPlayer(plays)).expect("alive");
    step_animation(world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["animation.no_clip"]);
    assert_eq!(weights(world, root), [("Slide", 1.0)]);
    let playing = plays_of(world, root).to_vec();
    let refused = world.play(root, "Dance", 0.0).expect_err("no such clip");
    assert_eq!(refused.code(), "animation.no_clip");
    let named = refused.to_string();
    assert!(
        named.contains("[\"Slide\", \"Lift\", \"Swing\"]"),
        "{named}"
    );
    let bare = world.spawn(Transform::IDENTITY);
    let unmodeled = world.play(bare, "Slide", 0.0).expect_err("no model");
    assert_eq!(unmodeled.code(), "animation.no_clip");
    assert!(world.get::<AnimationPlayer>(bare).is_none());
    for fade in [-0.25, f32::NAN] {
        let error = world.play(root, "Lift", fade).expect_err("invalid fade");
        assert_eq!(error.code(), "reflect.out_of_range", "{fade}");
    }
    assert_eq!(plays_of(world, root), playing, "refusals leave plays alone");
}

/// A play adds to the world's measure no more than a mod's `gg.play` counts before it: the
/// play and its clip's name, and an `AnimationPlayer` if its root had none, with the table it
/// moves the root to.
#[test]
fn a_play_measures_what_scripts_count_for_it() {
    let (mut cx, root) = spawned();
    let world = cx.world_mut();
    let measured = |world: &World| world.measure(&mut crate::ecs::Measured::default());
    let before = measured(world);
    let table = world.table_bytes_gaining(root, world.component::<AnimationPlayer>());
    world.play(root, "Slide", 0.0).expect("plays");
    let played = measured(world) - before;
    assert!(played <= PLAYER_BYTES + PLAY_BYTES + 5 + table, "{played}");
    let before = measured(world);
    world.play(root, "Swing", 0.5).expect("plays");
    let played = measured(world) - before;
    assert!(played <= PLAY_BYTES + 5, "{played}");
}

/// The world's hash after roots play each clip, blended and cross-faded midway.
///
/// The roots play looping, once and ping-pong, at their own speeds. The hash is a reference CI
/// checks on every platform, because sampled and blended clips must match for lockstep peers
/// and replays.
#[test]
fn skeletal_animation_hashes_as_its_reference_says() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(7);
    let (model, _) = added(&mut cx, "m", clips());
    let world = cx.world_mut();
    let playbacks = [Playback::Once, Playback::Loop, Playback::PingPong];
    let mut roots = Vec::new();
    for (i, clip) in ["Slide", "Lift", "Swing"].into_iter().enumerate() {
        for (j, playback) in playbacks.into_iter().enumerate() {
            let root = Model::spawn(model, world, Transform::IDENTITY);
            let play = Play {
                playback,
                speed: 0.6 + 0.35 * j as f32,
                delay: 0.05 * i as f32,
                ..Play::new(clip)
            };
            let swing = Play {
                weight: 0.3 + 0.2 * i as f32,
                target: 0.3 + 0.2 * i as f32,
                ..Play::new("Swing")
            };
            world
                .insert(root, AnimationPlayer(vec![play, swing]))
                .expect("alive");
            roots.push(root);
        }
    }
    for tick in 0..256 {
        if tick == 100 {
            for (i, &root) in roots.iter().enumerate() {
                world
                    .play(root, ["Lift", "Swing", "Slide"][i % 3], 0.4)
                    .expect("a clip");
            }
        }
        step_animation(world);
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "every clip played: {codes:?}");
    let content = world.hash().content;
    assert_eq!(content, 0x0ca1_6d02_542c_4065, "{content:#018x}");
}
