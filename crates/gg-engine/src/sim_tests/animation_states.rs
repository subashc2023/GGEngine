//! Animation state machines' tests: parameters, transitions, blends, the clips they play on a
//! model a context adds, and their reference hash.

use std::path::Path;

use ParamTest::{Above, Below, False, True};
use ParamValue::{Bool, Float, Trigger};
use Playback::{Loop, Once};
use gg_core::Result;
use gg_core::math::DVec3;

use super::animation_player::{at, clips, node, spawned, weights};
use crate::animation::*;
use crate::model::tests::added;
use crate::reflect::Value;
use crate::skeleton::Clip;
use crate::{Context, Entity, Model, Transform, World, WorldAnimation};

/// A state `name` playing `clip` at its own speed.
fn state(name: &str, clip: &str, playback: Playback) -> AnimationState {
    AnimationState {
        name: name.to_owned(),
        motion: StateMotion::Clip(clip.to_owned()),
        speed: 1.0,
        playback,
    }
}

/// A looping state `name` blending `points` (clip, point) along `param`.
fn blend(name: &str, param: &str, points: &[(&str, f32)]) -> AnimationState {
    let points = points.iter().map(|&(clip, at)| BlendPoint {
        clip: clip.to_owned(),
        at,
    });
    AnimationState {
        name: name.to_owned(),
        motion: StateMotion::Blend {
            param: param.to_owned(),
            points: points.collect(),
        },
        speed: 1.0,
        playback: Loop,
    }
}

fn param(name: &str, value: ParamValue) -> AnimationParam {
    AnimationParam {
        name: name.to_owned(),
        value,
    }
}

/// A cutting transition from `from` (any state if `None`) to `to` once `conditions` (parameter,
/// test) hold.
fn transition(from: Option<&str>, to: &str, conditions: &[(&str, ParamTest)]) -> StateTransition {
    let conditions = conditions.iter().map(|&(param, test)| ParamCondition {
        param: param.to_owned(),
        test,
    });
    StateTransition {
        from: from.map(str::to_owned),
        to: to.to_owned(),
        conditions: conditions.collect(),
        exit_time: None,
        fade: 0.0,
    }
}

/// `transition` fading over `fade` seconds, after `exit` of its state if given.
fn faded(fade: f32, exit: Option<f32>, transition: StateTransition) -> StateTransition {
    StateTransition {
        fade,
        exit_time: exit,
        ..transition
    }
}

/// A root of the player tests' model with `machine`, and its context.
fn driven(machine: AnimationStates) -> (Context, Entity) {
    let (mut cx, root) = spawned();
    cx.world_mut().insert(root, machine).expect("alive");
    (cx, root)
}

fn machine_of(world: &World, root: Entity) -> &AnimationStates {
    world.get::<AnimationStates>(root).expect("a state machine")
}

fn plays_of(world: &World, root: Entity) -> &[Play] {
    &world
        .get::<AnimationPlayer>(root)
        .expect("an animation player")
        .0
}

fn run(world: &mut World, ticks: usize) {
    for _ in 0..ticks {
        step_animation(world);
    }
}

/// A rest that slides, a move blending slide and lift by speed, and a swing played once at a
/// trigger from any state, then back to moving.
fn moving() -> AnimationStates {
    AnimationStates {
        params: vec![param("speed", Float(0.0)), param("go", Trigger(false))],
        states: vec![
            state("Rest", "Slide", Loop),
            blend("Move", "speed", &[("Slide", 1.0), ("Lift", 3.0)]),
            state("Swing", "Swing", Once),
        ],
        transitions: vec![
            faded(
                0.25,
                None,
                transition(Some("Rest"), "Move", &[("speed", Above(0.5))]),
            ),
            faded(
                0.25,
                None,
                transition(Some("Move"), "Rest", &[("speed", Below(0.5))]),
            ),
            faded(0.2, None, transition(None, "Swing", &[("go", True)])),
            faded(0.25, Some(1.0), transition(Some("Swing"), "Move", &[])),
        ],
        ..AnimationStates::default()
    }
}

/// A transition fires at the first tick after entry that finds all its conditions hold, for
/// each kind of test. It doesn't fire while one condition doesn't hold.
#[test]
fn a_transition_fires_once_its_conditions_all_hold() {
    let cases = [
        (Float(1.0), Above(0.5), true),
        (Float(0.5), Above(0.5), false),
        (Float(0.2), Below(0.5), true),
        (Float(1.0), Below(0.5), false),
        (Bool(true), True, true),
        (Bool(false), True, false),
        (Bool(false), False, true),
        (Bool(true), False, false),
        (Trigger(true), True, true),
        (Trigger(false), True, false),
        (Trigger(false), False, true),
    ];
    for (on, value, test, fires) in (cases.iter().map(|&(v, t, f)| (true, v, t, f))).chain([(
        false,
        Float(1.0),
        Above(0.5),
        false,
    )]) {
        let machine = AnimationStates {
            params: vec![param("p", value), param("on", Bool(on))],
            states: vec![state("A", "Slide", Loop), state("B", "Lift", Loop)],
            transitions: vec![transition(Some("A"), "B", &[("on", True), ("p", test)])],
            ..AnimationStates::default()
        };
        let (mut cx, root) = driven(machine);
        run(cx.world_mut(), 1);
        assert_eq!(machine_of(cx.world(), root).state, "A", "entered first");
        run(cx.world_mut(), 1);
        let world = cx.world();
        let (state, clip) = if fires { ("B", "Lift") } else { ("A", "Slide") };
        let what = format!("{value:?} {test:?}, on {on}");
        assert_eq!(machine_of(world, root).state, state, "{what}");
        assert_eq!(weights(world, root), [(clip.to_owned(), 1.0)], "{what}");
    }
}

/// A trigger fires a transition testing it once and is consumed, so the next tick stays.
///
/// A trigger set in the state a from-any transition enters waits until that state is left,
/// because such a transition skips the state it enters. Tools set a trigger through its fields.
#[test]
fn a_trigger_fires_once_and_is_consumed() {
    let (mut cx, root) = driven(moving());
    let world = cx.world_mut();
    run(world, 1);
    let pull = Value::Variant("Trigger".into(), vec![("0".into(), Value::Bool(true))]);
    world
        .set_field(root, "AnimationStates", "params[1].value", &pull)
        .expect("a trigger, set as tools set it");
    run(world, 1);
    let machine = machine_of(world, root);
    assert_eq!(machine.state, "Swing");
    assert_eq!(machine.param("go"), Some(Trigger(false)), "consumed");
    // So the move it returns to stays.
    world.set_param(root, "speed", 2.0).expect("a float");
    run(world, 10);
    let machine = machine_of(world, root);
    assert_eq!(
        (machine.state.as_str(), machine.time),
        ("Swing", 11.0 / 64.0)
    );
    world.set_param(root, "go", true).expect("a trigger");
    run(world, 1);
    let machine = machine_of(world, root);
    assert_eq!(
        (machine.state.as_str(), machine.time),
        ("Swing", 12.0 / 64.0)
    );
    assert_eq!(machine.param("go"), Some(Trigger(true)), "waiting");
    // Swing's one-second clip is played at its 64th tick. Then the waiting trigger fires.
    run(world, 52);
    assert_eq!(machine_of(world, root).state, "Swing");
    run(world, 1);
    assert_eq!(machine_of(world, root).state, "Move");
    run(world, 1);
    let machine = machine_of(world, root);
    assert_eq!(machine.state, "Swing");
    assert_eq!(machine.param("go"), Some(Trigger(false)));
}

/// An exit time waits until the state has played that share of its motion, at its speed. The
/// transition cross-fades like `World::play`, and then the entered state plays alone.
#[test]
fn an_exit_time_waits_for_its_share_and_a_fade_cross_fades() {
    let lift = AnimationState {
        speed: 2.0,
        ..state("A", "Lift", Loop)
    };
    let machine = AnimationStates {
        states: vec![lift, state("B", "Slide", Loop)],
        transitions: vec![faded(0.25, Some(0.5), transition(Some("A"), "B", &[]))],
        ..AnimationStates::default()
    };
    let (mut cx, root) = driven(machine);
    let world = cx.world_mut();
    // Half of Lift's two seconds at double speed: 0.5 s, 32 ticks after the first.
    run(world, 32);
    assert_eq!(machine_of(world, root).state, "A");
    assert_eq!(plays_of(world, root)[0].speed, 2.0);
    run(world, 1);
    assert_eq!(machine_of(world, root).state, "B");
    let eased = [
        ("Lift".to_owned(), 1.0 - 4.0 / 64.0),
        ("Slide".to_owned(), 4.0 / 64.0),
    ];
    assert_eq!(weights(world, root), eased);
    run(world, 15);
    assert_eq!(weights(world, root), [("Slide".to_owned(), 1.0)]);
    assert_eq!(plays_of(world, root)[0].fade, 0.25);
    run(world, 1);
    assert_eq!(plays_of(world, root)[0].fade, 0.0, "its fade done");
}

/// A blend weights the two clips its parameter falls between by nearness, at speeds that keep
/// them at the same fraction of their lengths. Past the last point only that clip plays. A
/// clip that comes back joins where the others are.
#[test]
fn a_blend_weights_its_nearest_clips_and_keeps_them_in_step() {
    let machine = AnimationStates {
        params: vec![param("speed", Float(1.5))],
        states: vec![blend(
            "Move",
            "speed",
            &[("Slide", 1.0), ("Lift", 3.0), ("Swing", 5.0)],
        )],
        ..AnimationStates::default()
    };
    let (mut cx, root) = driven(machine);
    let world = cx.world_mut();
    run(world, 1);
    let blended = [("Slide".to_owned(), 0.75), ("Lift".to_owned(), 0.25)];
    assert_eq!(weights(world, root), blended);
    // Length 1.25 s: Slide's 1 s and Lift's 2 s, weighted.
    let speeds: Vec<f32> = plays_of(world, root)
        .iter()
        .map(|play| play.speed)
        .collect();
    assert_eq!(speeds, [0.8, 1.6]);
    let in_step = |world: &World| {
        let plays = plays_of(world, root);
        let (first, second) = (&plays[0], &plays[1]);
        let lengths = |play: &Play| if play.clip == "Lift" { 2.0 } else { 1.0 };
        let phases = [first.time / lengths(first), second.time / lengths(second)];
        assert!((phases[0] - phases[1]).abs() < 1e-6, "{phases:?}");
        assert!(phases[0] > 0.0, "played: {phases:?}");
    };
    run(world, 100);
    in_step(world);
    world.set_param(root, "speed", 6.0).expect("a float");
    run(world, 1);
    assert_eq!(weights(world, root), [("Swing".to_owned(), 1.0)]);
    world.set_param(root, "speed", 4.0).expect("a float");
    run(world, 1);
    let joined = [("Swing".to_owned(), 0.5), ("Lift".to_owned(), 0.5)];
    assert_eq!(weights(world, root), joined);
    in_step(world);
}

/// A blend clip its model lacks, or one of no length (a still pose), has no share of the
/// blend's length. The other clip plays at its own speed, and an exit time measures the other
/// clip's length.
#[test]
fn a_blend_s_length_leaves_out_clips_without_one() {
    for still in ["Pose", "Tango"] {
        let mut cx = Context::seeded(1);
        let mut imported = clips();
        imported
            .clips
            .push(Clip::new("Pose".to_owned(), 0.0, Vec::new()));
        let (model, _) = added(&mut cx, "m", imported);
        let world = cx.world_mut();
        let root = Model::spawn(model, world, Transform::IDENTITY);
        let machine = AnimationStates {
            params: vec![param("speed", Float(0.2))],
            states: vec![
                blend("Move", "speed", &[(still, 0.0), ("Lift", 2.0)]),
                state("Rest", "Slide", Loop),
            ],
            transitions: vec![faded(0.0, Some(0.5), transition(Some("Move"), "Rest", &[]))],
            ..AnimationStates::default()
        };
        world.insert(root, machine).expect("alive");
        run(world, 1);
        let plays = plays_of(world, root);
        let lift = plays.iter().find(|play| play.clip == "Lift").expect("Lift");
        assert_eq!((lift.weight, lift.speed), (0.1, 1.0), "{still}");
        // Half of Lift's two seconds at its own speed: 1 s, 64 ticks after the first.
        run(world, 63);
        assert_eq!(machine_of(world, root).state, "Move", "{still}");
        run(world, 1);
        assert_eq!(machine_of(world, root).state, "Rest", "{still}");
    }
}

/// A state played once backward starts its clip at the end and plays to the first pose. It
/// reaches the first pose as its exit time (at the size of its speed) comes.
#[test]
fn a_one_shot_played_backward_goes_from_its_end_to_its_start() {
    let back = AnimationState {
        speed: -1.0,
        ..state("Back", "Slide", Once)
    };
    let machine = AnimationStates {
        states: vec![back, state("Rest", "Swing", Loop)],
        transitions: vec![faded(0.0, Some(1.0), transition(Some("Back"), "Rest", &[]))],
        ..AnimationStates::default()
    };
    let (mut cx, root) = driven(machine);
    let world = cx.world_mut();
    // Slide's root goes 0 to 2 along X in a second.
    let x = |world: &World| at(world, node(world, root, 0)).translation.x;
    run(world, 1);
    assert_eq!(x(world), 2.0 * 63.0 / 64.0, "from its end");
    run(world, 31);
    assert_eq!(x(world), 1.0);
    run(world, 32);
    let machine = machine_of(world, root);
    assert_eq!((machine.state.as_str(), x(world)), ("Back", 0.0));
    run(world, 1);
    assert_eq!(machine_of(world, root).state, "Rest");
}

/// A blend entered while the animation player holds its clips at different phases takes the
/// heaviest clip's phase.
///
/// Phases differ as a fading-out clip drifts. The heaviest clip goes on where it was, and the
/// others are brought to it.
#[test]
fn a_blend_takes_its_phase_from_its_heaviest_held_clip() {
    let machine = AnimationStates {
        params: vec![param("speed", Float(2.0))],
        states: vec![blend("Move", "speed", &[("Slide", 1.0), ("Lift", 3.0)])],
        ..AnimationStates::default()
    };
    let (mut cx, root) = driven(machine);
    let world = cx.world_mut();
    let held = |clip, time, weight| Play {
        time,
        weight,
        target: weight,
        ..Play::new(clip)
    };
    let plays = vec![held("Slide", 0.1, 0.2), held("Lift", 1.0, 0.8)];
    world.insert(root, AnimationPlayer(plays)).expect("alive");
    run(world, 1);
    // Halfway round Lift's two seconds, plus a tick at the blend's 1.5.
    let phase = 0.5 + 1.0 / 64.0 / 1.5;
    let plays = plays_of(world, root);
    let phases = [plays[0].time, plays[1].time / 2.0];
    for of in phases {
        assert!((of - phase).abs() < 1e-6, "{phases:?}, not {phase}");
    }
}

/// A missing state, parameter or clip, and a test of a parameter of another kind, are each
/// warned of once.
///
/// The warning comes once at any number of ticks that find the name. A machine in a current
/// state it lacks leaves for the first state, and a transition to a missing state never fires.
/// Code is refused when it sets a missing parameter, one of another kind, or one of an entity
/// without a machine.
#[test]
fn what_it_names_and_hasnt_is_warned_of_once() {
    let logged = crate::testing::logged();
    let machine = AnimationStates {
        params: vec![param("flag", Bool(true))],
        states: vec![
            state("Rest", "Slide", Loop),
            blend("Dance", "tempo", &[("Tango", 0.0)]),
        ],
        transitions: vec![
            transition(Some("Rest"), "Gone", &[]),
            transition(Some("Rest"), "Dance", &[("missing", Above(0.0))]),
            transition(Some("Rest"), "Dance", &[("flag", Above(0.0))]),
            transition(Some("Nowhere"), "Dance", &[]),
        ],
        state: "Lost".to_owned(),
        ..AnimationStates::default()
    };
    let (mut cx, root) = driven(machine);
    let world = cx.world_mut();
    run(world, 10);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let warned = [
        "animation.no_state",
        "animation.no_state",
        "animation.no_param",
        "animation.wrong_param",
        "animation.no_state",
    ];
    assert_eq!(codes, warned);
    assert_eq!(machine_of(world, root).state, "Rest");
    assert_eq!(weights(world, root), [("Slide".to_owned(), 1.0)]);
    // A tool enters a state blending a missing clip along a missing parameter: what played
    // leaves, and the clip is left out.
    let dance = Value::String("Dance".to_owned());
    let set = world.set_field(root, "AnimationStates", "state", &dance);
    set.expect("a string");
    run(world, 4);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["animation.no_param", "animation.no_clip"]);
    assert!(weights(world, root).is_empty());
    let refused = |result: Result<()>| result.expect_err("refused").code();
    assert_eq!(
        refused(world.set_param(root, "missing", 1.0)),
        "animation.no_param"
    );
    assert_eq!(
        refused(world.set_param(root, "flag", 1.0)),
        "animation.wrong_param"
    );
    let bare = world.spawn(Transform::IDENTITY);
    assert_eq!(
        refused(world.set_param(bare, "flag", true)),
        "reflect.missing_component"
    );
}

/// A world restored from a snapshot taken mid-cross-fade goes on like the original did, tick
/// for tick, with the same state, time, fade and parameters.
#[test]
fn a_state_machine_restored_from_a_snapshot_goes_on_exactly() {
    let (mut cx, root) = driven(moving());
    let world = cx.world_mut();
    world.set_param(root, "speed", 2.0).expect("a float");
    run(world, 40);
    world.set_param(root, "go", true).expect("a trigger");
    run(world, 3);
    assert_eq!(machine_of(world, root).state, "Swing");
    assert_eq!(
        plays_of(world, root).len(),
        3,
        "Swing fading in over a blend"
    );
    let snapshot = world.clone();
    let go_on = |world: &mut World| -> Vec<u64> {
        (0..120)
            .map(|tick| {
                if tick == 90 {
                    world.set_param(root, "speed", 0.25).expect("a float");
                }
                step_animation(world);
                world.hash().content
            })
            .collect()
    };
    let went = go_on(world);
    assert_eq!(machine_of(world, root).state, "Rest", "it went on");
    world.clone_from(&snapshot);
    assert_eq!(go_on(world), went);
}

/// The showcase's Fox states: surveying while standing, walking and running blended by speed,
/// and a look about at a trigger from any state before going on.
fn fox() -> AnimationStates {
    let look = AnimationState {
        speed: 1.5,
        ..state("Look", "Survey", Once)
    };
    AnimationStates {
        params: vec![param("speed", Float(0.0)), param("look", Trigger(false))],
        states: vec![
            state("Idle", "Survey", Loop),
            blend("Move", "speed", &[("Walk", 1.6), ("Run", 5.0)]),
            look,
        ],
        transitions: vec![
            faded(
                0.25,
                None,
                transition(Some("Idle"), "Move", &[("speed", Above(0.2))]),
            ),
            faded(
                0.3,
                None,
                transition(Some("Move"), "Idle", &[("speed", Below(0.2))]),
            ),
            faded(0.2, None, transition(None, "Look", &[("look", True)])),
            faded(
                0.3,
                Some(0.9),
                transition(Some("Look"), "Move", &[("speed", Above(0.2))]),
            ),
            faded(0.3, Some(0.9), transition(Some("Look"), "Idle", &[])),
        ],
        ..AnimationStates::default()
    }
}

/// The world's hash after eight seconds of four skinned Khronos Foxes.
///
/// Each fox is a little behind the one before. Each is driven from standing to a run and back,
/// with blend clips in step and a look at a trigger from the move. The hash is a reference CI
/// checks on every platform, because lockstep peers and replays need it. A difference on only
/// some platforms is a determinism bug, not a value to change.
#[test]
fn state_machines_hash_as_their_reference_says() {
    let logged = crate::testing::logged();
    // The Fox's files without its ID file, under their own root. The hash reads the model's
    // name, then its path from the root, with `dev` and without, wherever the checkout is.
    let scratch = crate::dirs::tests::Scratch::new("states-hash");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let files = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    for file in ["Fox.gltf", "Fox.bin", "Texture.png"] {
        std::fs::copy(files.join(file), scratch.0.join(file)).expect("copied");
    }
    let mut cx = Context::seeded(7).root(scratch.0.clone());
    let model = (cx.add_model("fox", scratch.0.join("Fox.gltf"))).expect("the Fox reads");
    // A development build's scan warns of files without ID files (`asset.no_id`).
    let _ = logged.codes.try_iter().count();
    let world = cx.world_mut();
    let foxes: Vec<Entity> = (0..4)
        .map(|i| {
            let at = Transform {
                translation: DVec3::new(f64::from(2.0 * i as f32), 0.0, 0.0),
                ..Transform::IDENTITY
            };
            let root = model.spawn(world, at);
            world.insert(root, fox()).expect("alive");
            root
        })
        .collect();
    let mut looked = [false; 4];
    for tick in 0..512 {
        for (i, &root) in foxes.iter().enumerate() {
            // Up toward a run and back to standing, each fox 16 ticks behind.
            let seconds = (tick as f32 - 16.0 * i as f32) / 64.0;
            let speed = (1.5 * seconds).min(1.5 * (7.0 - seconds)).max(0.0);
            world.set_param(root, "speed", speed).expect("a float");
            if tick == 100 + 60 * i {
                world.set_param(root, "look", true).expect("a trigger");
            }
        }
        step_animation(world);
        for (looked, &root) in looked.iter_mut().zip(&foxes) {
            *looked |= machine_of(world, root).state == "Look";
        }
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "every name found: {codes:?}");
    assert_eq!(looked, [true; 4], "each looked about");
    let states: Vec<&str> = (foxes.iter())
        .map(|&root| machine_of(world, root).state.as_str())
        .collect();
    assert_eq!(states, ["Idle"; 4], "each stands again");
    let content = world.hash().content;
    assert_eq!(content, 0x0e66_869f_ef2a_7322, "{content:#018x}");
}
