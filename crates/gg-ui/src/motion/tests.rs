//! What moves, and how: at any frame rate, from where it is, and calmly where the player asks.

use gg_core::math::{Vec2, Vec4, hex};

use super::bench::{Bench, rect};
use super::run::{Run, Step, along};
use crate::allocations::counted;
use crate::host::{Input, Rect, Way};
use crate::node::{Dirty, Life, Part, States, Widget};
use crate::style::Event;
use crate::ui::{Held, HeldBy};
use crate::value::{Curve, Motion};

fn near(got: f32, wanted: f32, by: f32) {
    assert!((got - wanted).abs() <= by, "{got}, not {wanted}");
}

fn ease(seconds: f32, curve: Curve) -> Motion {
    Motion::Ease { seconds, curve }
}

/// One of each kind of motion, as files write them.
const MOTIONS: [(&str, Motion); 5] = [
    (
        "ease 0.2",
        Motion::Ease {
            seconds: 0.2,
            curve: Curve::Smooth,
        },
    ),
    (
        "ease 0.28 arrive",
        Motion::Ease {
            seconds: 0.28,
            curve: Curve::Arrive,
        },
    ),
    (
        "ease 0.15 linear",
        Motion::Ease {
            seconds: 0.15,
            curve: Curve::Linear,
        },
    ),
    ("spring 22", Motion::Spring { rate: 22.0 }),
    ("spring 60", Motion::Spring { rate: 60.0 }),
];

/// A button whose offset and opacity move as it's selected.
fn moving(motion: &str) -> Bench {
    Bench::new(&format!(
        "style a {{ transition: {motion}; opacity: 0.2
                    selected {{ offset: 100 -40; opacity: 1 }} }}
         button it {{ style: a }}"
    ))
}

/// A property is in the same place at 30, 60 and 240 frames a second, all the way and at its end.
#[test]
fn a_transition_is_the_same_at_any_frame_rate() {
    for (motion, _) in MOTIONS {
        let run = |rate: u32| {
            let mut bench = moving(motion);
            bench.frame(0.0);
            bench.hold("it", States::SELECTED, true);
            let mut seen = Vec::new();
            for _ in 0..30 {
                bench.run(1.0 / 30.0, rate);
                let look = bench.shown("it");
                seen.push([look.offset.x, look.offset.y, look.opacity * 100.0]);
            }
            let look = bench.shown("it");
            let end = (look.offset, look.opacity);
            assert_eq!(end, (Vec2::new(100.0, -40.0), 1.0), "{motion} at {rate}");
            assert!(bench.ui.motions.actors.is_empty(), "it's at rest");
            seen
        };
        let slow = run(30);
        assert!(slow[0][0] > 1.0, "it answers in its first frame: {motion}");
        for rate in [60, 240] {
            for (slow, fast) in slow.iter().zip(run(rate)) {
                for lane in 0..3 {
                    near(fast[lane], slow[lane], 0.05);
                }
            }
        }
    }
}

/// A frame of seconds lands a motion that runs, and no time that isn't one breaks it. What begins
/// in a long frame still has its way to go.
#[test]
fn a_stall_lands_and_never_goes_past() {
    for (motion, _) in MOTIONS {
        let mut bench = moving(motion);
        bench.frame(0.0);
        bench.hold("it", States::SELECTED, true);
        bench.frame(8.0);
        let x = bench.shown("it").offset.x;
        assert!((1.0..99.0).contains(&x), "{motion}: {x} in its first frame");
        for bad in [f32::NAN, -5.0, f32::NEG_INFINITY] {
            bench.frame(bad);
            assert_eq!(
                bench.shown("it").offset.x,
                x,
                "{motion}: {bad} moves nothing"
            );
        }
        for long in [8.0, f32::INFINITY, f32::MAX] {
            bench.frame(long);
            assert_eq!(bench.shown("it").offset.x, 100.0, "{motion}");
            let on = bench.states("it").has(States::SELECTED);
            bench.hold("it", States::SELECTED, !on);
            bench.frame(0.01);
            bench.frame(long);
            assert_eq!(bench.shown("it").offset.x, if on { 0.0 } else { 100.0 });
            bench.hold("it", States::SELECTED, true);
            bench.frame(0.01);
        }
    }
}

fn run_for(run: &mut Run<1>, seconds: f32) {
    for _ in 0..(seconds * 1000.0).round() as u32 {
        run.step(Step::new(0.001));
    }
}

/// A target changed on the way is gone to from where the number is. A motion that starts gently
/// takes its speed over, and one that starts at once is no slower for it.
#[test]
fn a_new_target_is_gone_to_from_there_with_the_speed_so_far() {
    for (name, motion) in MOTIONS {
        for to in [250.0, 120.0, -50.0] {
            let mut run = Run::new([0.0], [100.0], motion);
            run_for(&mut run, 0.05);
            let before = run.at()[0];
            let fast = run.speed()[0];
            let turned = run.turned(run.at(), [to], motion);
            near(turned.at()[0], before, 1e-3);
            let after = turned.speed()[0];
            match motion {
                Motion::Ease {
                    curve: Curve::Arrive | Curve::Linear,
                    ..
                } => assert_eq!(after >= fast * 0.999, to > 100.0, "{name}: {fast} {after}"),
                _ => near(after, fast, 0.1),
            }
            let mut turned = turned;
            run_for(&mut turned, 1.0);
            assert!(
                turned.over() && (turned.at()[0] - to).abs() < 0.05,
                "{name}"
            );
        }
    }
}

/// However often a number is sent elsewhere, by whatever motion, it never goes past where it's been
/// sent, and ends where it was sent last.
#[test]
fn turns_never_go_past_where_anything_was_sent() {
    let mut seed = 7u64;
    let mut random = |below: u64| {
        seed = crate::node::mix(seed, 1);
        seed % below
    };
    let motions = [
        MOTIONS[0].1,
        MOTIONS[1].1,
        MOTIONS[2].1,
        MOTIONS[3].1,
        MOTIONS[4].1,
        ease(2.0, Curve::Smooth),
        ease(0.01, Curve::Arrive),
        ease(0.0, Curve::Linear),
        Motion::Spring { rate: 2.0 },
    ];
    for _ in 0..2000 {
        let pick = random(motions.len() as u64) as usize;
        let mut run = Run::new([0.0], [1.0], motions[pick]);
        let (mut to, mut before) = (1.0, 1.0);
        for _ in 0..8 {
            // Turned back, it may swing on, but not past where it was going before.
            let from = run.at()[0];
            let low = from.min(to).min(before) - 0.01;
            let high = from.max(to).max(before) + 0.01;
            let check = |run: &Run<1>| {
                let at = run.at()[0];
                assert!(
                    (low..=high).contains(&at),
                    "{at} of {low} to {high}: {run:?}"
                );
            };
            let mut end = run;
            for _ in 0..100 {
                end.step(Step::new(0.01));
                check(&end);
            }
            end.step(Step::new(100.0));
            assert!(end.over() && (end.at()[0] - to).abs() < 0.01);
            for _ in 0..random(12) {
                run.step(Step::new(random(40) as f32 / 1000.0));
                check(&run);
            }
            before = to;
            to = random(5) as f32 / 4.0;
            let pick = random(motions.len() as u64) as usize;
            run = run.turned(run.at(), [to], motions[pick]);
        }
    }
}

/// A state that comes and goes turns a transition back from where it is, with no jump.
#[test]
fn a_transition_turns_back_without_a_jump() {
    for (motion, _) in MOTIONS {
        let mut bench = moving(motion);
        bench.frame(0.0);
        let mut last = 0.0;
        for step in 0..600 {
            if step % 7 == 0 && step < 300 {
                let on = bench.states("it").has(States::SELECTED);
                bench.hold("it", States::SELECTED, !on);
            }
            bench.frame(1.0 / 240.0);
            let x = bench.shown("it").offset.x;
            assert!((-0.01..=100.01).contains(&x), "{motion}: {x}");
            assert!((x - last).abs() < 35.0, "{motion}: from {last} to {x}");
            last = x;
        }
        let on = bench.states("it").has(States::SELECTED);
        assert_eq!(last, if on { 100.0 } else { 0.0 });
    }
}

/// Only what has a transition moves. The strongest state's is the one that counts, and one property
/// may have its own.
#[test]
fn each_property_moves_by_its_own_transition() {
    let mut bench = Bench::new(
        "style a { transition.offset: ease 0.2
                   selected { offset: 100 0; radius: 10; transition.opacity: ease 1; opacity: 0 } }
         button it { style: a }",
    );
    bench.frame(0.0);
    bench.hold("it", States::SELECTED, true);
    bench.run(0.1, 60);
    let look = *bench.shown("it");
    near(look.offset.x, 50.0, 1.0);
    assert_eq!(look.radius, 10.0, "at once");
    assert!(look.opacity > 0.9, "a second long as it's selected");
    bench.hold("it", States::SELECTED, false);
    bench.frame(0.001);
    assert_eq!(bench.shown("it").opacity, 1.0, "at once as it isn't");
    assert!(bench.shown("it").offset.x > 45.0);
}

/// A color comes out of nothing in its own hue, not through black, and goes the same way.
#[test]
fn a_fill_fades_in_its_own_hue() {
    let mut bench = Bench::new(
        "style a { transition: ease 0.2 linear; selected { fill: #ffffff } }
         style b { enter { fill: #00000000; motion: ease 0.2 linear }; fill: #ffffff }
         button it { style: a }\nstack other { style: b }",
    );
    let other = bench.node("other") as usize;
    bench.ui.tree.nodes[other].life = Life::Gone;
    bench.frame(0.0);
    bench.hold("it", States::SELECTED, true);
    let half = |fill: Vec4| {
        assert!((fill.truncate() - 1.0).abs().max_element() < 1e-5, "{fill}");
        near(fill.w, 0.5, 0.02);
    };
    bench.run(0.1, 60);
    half(bench.shown("it").fill[0]);
    half(bench.shown("other").fill[0]);
    bench.run(0.2, 60);
    bench.hold("it", States::SELECTED, false);
    bench.run(0.1, 60);
    half(bench.shown("it").fill[0]);
    bench.run(0.2, 60);
    assert_eq!(bench.shown("it").fill[0], Vec4::ZERO, "its target exactly");
}

/// A page of three rows that come one after another, each with a label of its own.
const PAGE: &str = "
style row { enter { opacity: 0; offset: -24 0; motion: ease 0.2 linear }
            leave { opacity: 0; offset: 50 0; motion: ease 0.1 linear } }
style late { enter { scale: 0; motion: ease 0.1 linear } }
column page { stagger: 0.05
    stack one { style: row; stack inner { style: late } }
    stack two { style: row }
    stack three { style: row }
    stack plain { fill: #ffffff }
}";

/// Every node of `bench` as if it had yet to come.
fn gone(bench: &mut Bench) {
    for node in &mut bench.ui.tree.nodes {
        node.life = Life::Gone;
    }
}

fn page() -> Bench {
    let mut bench = Bench::new(PAGE);
    gone(&mut bench);
    bench
}

/// A node that comes starts at its `enter` and is at its own look when that's over. The stagger
/// holds each child, and what's in it, for its place among those that come.
#[test]
fn nodes_enter_one_after_another() {
    let mut bench = page();
    let at = |bench: &mut Bench, wanted: [f32; 3]| {
        for (name, wanted) in ["one", "two", "three"].into_iter().zip(wanted) {
            let look = bench.shown(name);
            near(look.opacity, wanted, 0.01);
            near(look.offset.x, -24.0 * (1.0 - wanted), 0.3);
        }
    };
    bench.frame(0.0);
    at(&mut bench, [0.0; 3]);
    bench.run(0.05, 100);
    at(&mut bench, [0.25, 0.0, 0.0]);
    bench.run(0.05, 100);
    at(&mut bench, [0.5, 0.25, 0.0]);
    near(bench.shown("inner").scale, 1.0, 0.01);
    assert_eq!(bench.life("plain"), Life::Alive, "nothing to wait for");
    assert!(matches!(bench.life("three"), Life::Entering { .. }));
    bench.run(0.1, 100);
    at(&mut bench, [1.0, 0.75, 0.5]);
    assert_eq!(bench.life("one"), Life::Alive, "0.2 s");
    bench.run(0.11, 100);
    at(&mut bench, [1.0; 3]);
    assert_eq!(bench.life("three"), Life::Alive, "0.3 s");
    assert!(bench.ui.motions.actors.is_empty());

    // Alone, a child doesn't wait for those that are there.
    bench.show("three", false);
    bench.run(0.2, 100);
    bench.show("three", true);
    bench.run(0.1, 100);
    near(bench.shown("three").opacity, 0.5, 0.01);
}

/// A frame that took long to load a page doesn't eat its `enter`.
#[test]
fn a_page_that_took_long_to_load_still_enters() {
    let mut bench = page();
    bench.frame(3.0);
    near(bench.shown("one").opacity, (1.0 / 30.0) / 0.2, 0.01);
    assert_eq!(bench.shown("two").opacity, 0.0);
}

/// A long list isn't still arriving after its first rows are there.
#[test]
fn a_stagger_has_an_end() {
    let items: String = (0..60).map(|key| format!("{{ key: {key} }} ")).collect();
    let text = format!(
        "data {{ rows: [ {items} ] }}
         style row {{ enter {{ opacity: 0; motion: ease 0.1 }} }}
         column list {{ stagger: 0.05; for row in rows {{ stack row {{ style: row }} }} }}"
    );
    let mut bench = Bench::new(&text);
    gone(&mut bench);
    bench.run(0.8, 60);
    assert_eq!(bench.shown("row:59").opacity, bench.shown("row:17").opacity);
    bench.run(0.12, 60);
    assert_eq!(bench.shown("row:59").opacity, 1.0);
}

/// A hidden node goes to its `leave`, then draws nothing. One without a `leave` in the same subtree
/// waits for the rest, so a page doesn't go from under its rows.
#[test]
fn nodes_leave_and_those_around_them_wait() {
    let mut bench = Bench::new(PAGE);
    bench.frame(0.0);
    bench.show("page", false);
    bench.run(0.05, 100);
    near(bench.shown("one").opacity, 0.5, 0.01);
    near(bench.shown("one").offset.x, 25.0, 0.5);
    for name in ["page", "one", "inner", "plain"] {
        assert!(matches!(bench.life(name), Life::Leaving { .. }), "{name}");
    }
    assert_eq!(bench.shown("plain").opacity, 1.0);
    bench.run(0.06, 100);
    for name in ["page", "one", "inner", "plain"] {
        assert_eq!(bench.life(name), Life::Gone, "{name}");
    }
    bench.show("page", true);
    bench.run(0.5, 100);
    bench.show("plain", false);
    bench.frame(0.01);
    assert_eq!(bench.life("plain"), Life::Gone, "nothing to wait for");
}

/// Of a UI that code hid, each top node goes by the leaves in it, so a shade that goes slowly keeps
/// nothing on it. One with no `leave` in it waits for them all.
#[test]
fn a_hidden_ui_s_top_nodes_go_by_their_own_leaves() {
    let slow = "style slow { leave { opacity: 0; motion: ease 0.3 } }
                stack shade { style: slow }
                stack dim { fill: #000000 }";
    let mut bench = Bench::new(&format!("{slow}\n{PAGE}"));
    bench.frame(0.0);
    bench.ui.shown = false;
    for name in ["shade", "dim", "page"] {
        bench.show(name, false);
    }
    bench.run(0.11, 100);
    for name in ["page", "one", "plain"] {
        assert_eq!(bench.life(name), Life::Gone, "{name}");
    }
    for name in ["shade", "dim"] {
        assert!(matches!(bench.life(name), Life::Leaving { .. }), "{name}");
    }
    bench.run(0.21, 100);
    assert_eq!(
        (bench.life("shade"), bench.life("dim")),
        (Life::Gone, Life::Gone)
    );
}

/// A panel that has no `leave` waits for what's on it, though code hid the whole UI.
#[test]
fn a_panel_doesnt_go_from_under_a_hidden_ui() {
    let text = format!("stack dim {{ fill: #000000 }}\n{PAGE}");
    let mut bench = Bench::new(&text);
    bench.frame(0.0);
    bench.ui.shown = false;
    bench.show("page", false);
    bench.show("dim", false);
    bench.run(0.05, 100);
    assert!(matches!(bench.life("dim"), Life::Leaving { .. }));
    bench.run(0.06, 100);
    assert_eq!(
        (bench.life("dim"), bench.life("one")),
        (Life::Gone, Life::Gone)
    );
}

/// A node shown again as it leaves turns around from where it is, and so does one hidden as it
/// enters.
#[test]
fn a_node_turns_around_from_where_it_is() {
    let mut bench = Bench::new(PAGE);
    bench.frame(0.0);
    let mut last = [1.0, 0.0];
    let mut steps = |bench: &mut Bench, seconds: f32| {
        for _ in 0..(seconds * 240.0) as u32 {
            bench.frame(1.0 / 240.0);
            let look = bench.shown("one");
            let now = [look.opacity, look.offset.x];
            near(now[0], last[0], 0.08);
            near(now[1], last[1], 4.0);
            last = now;
        }
        last
    };
    bench.show("page", false);
    let left = steps(&mut bench, 0.05);
    near(left[0], 0.5, 0.05);
    bench.show("page", true);
    let [opacity, x] = steps(&mut bench, 0.05);
    assert!(
        opacity > left[0] && x < left[1],
        "back, by its `enter`'s motion"
    );
    assert!(matches!(bench.life("one"), Life::Entering { .. }));
    bench.show("page", false);
    steps(&mut bench, 0.02);
    bench.show("page", true);
    assert_eq!(steps(&mut bench, 0.3), [1.0, 0.0]);
    assert_eq!(bench.life("one"), Life::Alive);

    // Hidden before its turn in the stagger came, it's never seen.
    let mut bench = page();
    bench.run(0.06, 100);
    bench.show("page", false);
    for _ in 0..20 {
        bench.frame(0.01);
        assert_eq!(bench.shown("three").opacity, 0.0);
    }
    assert_eq!(bench.life("three"), Life::Gone);
}

/// A state that changes as a node enters moves it too, and both land.
#[test]
fn a_node_moves_on_as_it_enters() {
    let mut bench = Bench::new(
        "style a { transition: ease 0.1; focus { offset: 14 0 }
                   enter { opacity: 0; offset: -24 0; motion: ease 0.2 } }
         button it { style: a }",
    );
    gone(&mut bench);
    bench.frame(0.0);
    assert_eq!(bench.shown("it").offset.x, -24.0);
    bench.ui.focus = Some(bench.node("it"));
    let mut last = -24.0;
    for _ in 0..60 {
        bench.frame(1.0 / 240.0);
        let x = bench.shown("it").offset.x;
        assert!(x >= last - 1e-3 && x <= 14.0, "{last} to {x}");
        last = x;
    }
    bench.run(0.1, 60);
    assert_eq!(bench.shown("it").offset.x, 14.0);
}

/// A loop goes to its values and back for as long as its node shows.
#[test]
fn a_loop_goes_there_and_back() {
    let mut bench = Bench::new(
        "style a { loop { opacity: 0.4; offset: 10 0; period: 2 }
                   leave { opacity: 0; motion: ease 0.1 } }
         stack it { style: a }",
    );
    for _ in 0..2 {
        for (wanted, x) in [(0.7, 5.0), (0.4, 10.0), (0.7, 5.0), (1.0, 0.0)] {
            bench.run(0.5, 100);
            near(bench.shown("it").opacity, wanted, 0.02);
            near(bench.shown("it").offset.x, x, 0.3);
        }
    }
    bench.ambient.reduce_motion = true;
    bench.run(1.0, 100);
    near(bench.shown("it").opacity, 0.4, 0.01);
    assert_eq!(
        bench.shown("it").offset.x,
        0.0,
        "only its colors and its opacity"
    );
    bench.show("it", false);
    bench.run(0.12, 100);
    assert_eq!(bench.life("it"), Life::Gone);
    assert!(bench.ui.motions.actors.is_empty());
}

/// A pulse jumps to its values and moves back, on every node of the control and its highlight.
/// Another starts it again.
#[test]
fn a_pulse_jumps_and_moves_back() {
    let mut bench = Bench::new(
        "focus: it
         style mark { pulse press { fill: #ffffff; sweep: 0.4; motion: ease 0.2 linear } }
         style said { pulse press { scale: 2; motion: ease 0.2 linear } }
         component Mark() { stack { style: mark } }
         column list { highlight: Mark
             button it { text label \"A\" { style: said } }
             button other { text elsewhere \"B\" { style: said } }
         }",
    );
    let name = "it";
    bench.put(&[(name, [0.0, 0.0, 100.0, 50.0])]);
    bench.run(0.5, 60);
    let mark = bench.ui.tree.highlights[0].node as usize;
    let confirm = Input::Confirm {
        down: true,
        by: crate::By::Pad,
    };
    bench.send(confirm);
    bench.frame(0.02);
    near(bench.shown("label").scale, 1.9, 0.01);
    assert_eq!(bench.shown("elsewhere").scale, 1.0);
    let look = bench.ui.tree.shown[mark];
    near(look.fill[0].w, 0.9, 0.01);
    assert!(look.shine.x < 0.0 && look.shine_color.w > 0.0, "{look:?}");
    bench.run(0.1, 50);
    near(bench.shown("label").scale, 1.4, 0.02);
    let across = bench.ui.tree.shown[mark].shine.x;
    assert!((0.0..1.0).contains(&across), "{across}");
    bench.send(confirm);
    bench.frame(0.02);
    near(bench.shown("label").scale, 1.9, 0.01);
    bench.run(0.2, 50);
    assert_eq!(bench.shown("label").scale, 1.0);
    assert!(
        bench.ui.tree.shown[mark].shine.y > 0.0,
        "the light is still on its way"
    );
    bench.run(0.2, 50);
    assert_eq!(bench.ui.tree.shown[mark], bench.ui.tree.target[mark]);
    assert!(bench.ui.motions.actors.is_empty());
}

/// What changes outside every control pulses itself and its parts.
#[test]
fn a_change_outside_controls_pulses_its_node_and_parts() {
    let mut bench = Bench::new(
        "style a { pulse change { scale: 2; motion: ease 0.2 linear }
                   part fill { pulse change { opacity: 0; motion: ease 0.2 linear } } }
         bar it { style: a; value: 0.5 }
         text other \"1\" { style: a }",
    );
    bench.frame(0.0);
    let node = bench.node("it");
    bench.ui.pulses.push((node, Event::Change));
    bench.ui.pulses.push((9999, Event::Change));
    bench.run(0.1, 50);
    let fill = bench.part("it", Part::Fill, 0) as usize;
    near(bench.ui.tree.shown[fill].opacity, 0.5, 0.01);
    near(bench.shown("it").scale, 1.5, 0.01);
    assert_eq!(bench.shown("other").scale, 1.0);
}

fn share(bench: &Bench, name: &str, part: Part) -> f32 {
    match bench.ui.tree.nodes[bench.part(name, part, 0) as usize].widget {
        Widget::Share(share) => share,
        ref other => panic!("a share: {other:?}"),
    }
}

/// A bar's fill and trail each go to its value by their own transition. A part without one is there
/// at once, and so is the knob that the pointer drags.
#[test]
fn shares_go_to_their_widget_s_value() {
    let mut bench = Bench::new(
        "style health { part fill { transition: ease 0.1 linear }
                        part trail { transition: ease 0.4 linear } }
         style volume { part knob { transition: ease 0.2 linear } }
         bar it { style: health; value: 1 }
         slider s { style: volume; value: 0 }",
    );
    bench.frame(0.0);
    *bench.widget("it") = Widget::Bar { value: 0.0 };
    bench.run(0.05, 100);
    near(share(&bench, "it", Part::Fill), 0.5, 0.01);
    near(share(&bench, "it", Part::Trail), 0.875, 0.01);
    *bench.widget("it") = Widget::Bar { value: 0.5 };
    bench.run(0.41, 100);
    let both = [Part::Fill, Part::Trail].map(|part| share(&bench, "it", part));
    assert_eq!(both, [0.5; 2]);

    let slide = |bench: &mut Bench, to: f32| match bench.widget("s") {
        Widget::Slider { value, .. } => *value = to,
        other => panic!("a slider: {other:?}"),
    };
    slide(&mut bench, 1.0);
    bench.run(0.1, 100);
    near(share(&bench, "s", Part::Knob), 0.5, 0.01);
    assert_eq!(
        share(&bench, "s", Part::Filled),
        1.0,
        "it has no transition"
    );
    bench.ui.held = Some(Held {
        node: bench.node("s"),
        by: HeldBy::Pointer,
    });
    slide(&mut bench, 0.7);
    bench.frame(0.01);
    assert_eq!(share(&bench, "s", Part::Knob), 0.7, "under the pointer");
}

/// A column of three buttons with a highlight that slides on a spring.
const LIST: &str = "
focus: a
style mark { fill: #ffffff; transition.place: spring 22 }
component Mark() { stack { style: mark } }
button top
column list { focus: group; highlight: Mark
    button a
    button b
    button c
}";

fn list(text: &str) -> Bench {
    let mut bench = Bench::new(text);
    bench.put(&[
        ("top", [0.0, -100.0, 200.0, 40.0]),
        ("list", [0.0, 0.0, 200.0, 300.0]),
        ("a", [0.0, 0.0, 200.0, 50.0]),
        ("b", [0.0, 100.0, 300.0, 50.0]),
        ("c", [0.0, 200.0, 200.0, 80.0]),
    ]);
    bench.run(1.0, 60);
    bench
}

fn mark(bench: &Bench) -> Rect {
    bench.ui.tree.highlights[0].rect
}

fn mark_seen(bench: &Bench) -> f32 {
    bench.ui.tree.shown[bench.ui.tree.highlights[0].node as usize].opacity
}

/// A highlight goes to the new child's place and size, and never past either. It's the same at any
/// frame rate.
#[test]
fn a_highlight_reaches_its_child_and_never_goes_past() {
    let run = |rate: u32| {
        let mut bench = list(LIST);
        assert_eq!(mark(&bench), rect([0.0, 0.0, 200.0, 50.0]));
        bench.ui.focus = Some(bench.node("b"));
        let mut last = mark(&bench);
        let mut half = 0.0;
        for step in 1..=rate {
            bench.frame(1.0 / rate as f32);
            let now = mark(&bench);
            assert!(now.at.y >= last.at.y && now.at.y <= 100.0, "{now:?}");
            assert!(now.size.x >= last.size.x && now.size.x <= 300.0, "{now:?}");
            if step == 1 {
                assert!(now.at.y > 0.0, "it answers in its first frame");
            }
            if step * 10 == rate {
                half = now.at.y;
            }
            last = now;
        }
        assert_eq!(last, rect([0.0, 100.0, 300.0, 50.0]));
        half
    };
    let slow = run(30);
    assert!(slow > 60.0, "most of the way in 3 / 22 s: {slow}");
    for rate in [60, 240] {
        near(run(rate), slow, 0.05);
    }
}

/// A move while the highlight is on its way sends it on from there, without a jump, and not past
/// where it's sent.
#[test]
fn a_highlight_on_its_way_is_sent_on() {
    let mut bench = list(LIST);
    let mut seen = vec![0.0];
    let mut go = |bench: &mut Bench, name: &str, seconds: f32| {
        bench.ui.focus = Some(bench.node(name));
        for _ in 0..(seconds * 240.0) as u32 {
            bench.frame(1.0 / 240.0);
            let y = mark(bench).at.y;
            near(y, *seen.last().expect("the first"), 8.0);
            seen.push(y);
        }
        seen[seen.len() - 1]
    };
    let on = go(&mut bench, "c", 0.04);
    assert!((20.0..60.0).contains(&on), "{on}");
    let at = go(&mut bench, "b", 0.1);
    assert!(
        (on..100.0).contains(&at),
        "short of b, though it was fast: {at}"
    );
    assert_eq!(go(&mut bench, "b", 1.0), 100.0);
    go(&mut bench, "c", 0.04);
    let back = go(&mut bench, "a", 0.1);
    assert!(back < 100.0, "{back}");
    assert_eq!(go(&mut bench, "a", 1.0), 0.0);
    assert!(seen.iter().all(|y| (0.0..200.0).contains(y)));
}

/// A highlight fades out as the focus leaves its container, and where it was. Coming back, it's at
/// its child from the first, and doesn't slide there from where it faded.
#[test]
fn a_highlight_fades_and_appears_at_its_child() {
    let mut bench = list(LIST);
    assert_eq!(mark_seen(&bench), 1.0);
    bench.ui.focus = Some(bench.node("top"));
    bench.run(0.06, 100);
    near(mark_seen(&bench), 0.5, 0.01);
    assert_eq!(mark(&bench).at.y, 0.0);
    bench.run(0.07, 100);
    assert_eq!(mark_seen(&bench), 0.0);
    bench.ui.focus = Some(bench.node("c"));
    bench.frame(0.01);
    assert_eq!(mark(&bench), rect([0.0, 200.0, 200.0, 80.0]));
    assert!(mark_seen(&bench) > 0.0);
    bench.run(0.13, 100);
    assert_eq!(mark_seen(&bench), 1.0);
}

/// A UI that's hidden is gone before its highlight has faded. Shown again with the focus elsewhere,
/// the highlight is there from the first too.
#[test]
fn a_highlight_shown_again_is_at_its_child() {
    let mut bench = list(LIST);
    for shown in [false, true] {
        bench.ui.shown = shown;
        bench.show("list", shown);
        bench.ui.focus = Some(bench.node("c"));
        bench.frame(0.01);
    }
    assert_eq!(mark(&bench), rect([0.0, 200.0, 200.0, 80.0]));
    assert!(mark_seen(&bench) < 0.5);
}

/// A highlight stays on a child that layout moves, as it does on one that glides there.
#[test]
fn a_highlight_stays_on_a_child_that_moves() {
    let glides = LIST.replace("button a\n", "button a { style: glides }\n");
    let glides = format!("style glides {{ transition.place: ease 0.2 linear }}{glides}");
    for (text, halfway) in [(LIST, 60.0), (&*glides, 30.0)] {
        let mut bench = list(text);
        bench.put(&[("a", [0.0, 60.0, 200.0, 50.0])]);
        bench.run(0.1, 100);
        near(mark(&bench).at.y, halfway, 1.0);
        let a = bench.node("a") as usize;
        assert_eq!(mark(&bench).at.y, bench.ui.tree.rects[a].at.y);
        bench.run(0.2, 100);
        assert_eq!(mark(&bench).at.y, 60.0);
    }
}

/// A highlight stays on a child in a scroll of its own, as that scrolls.
#[test]
fn a_highlight_stays_on_a_child_that_scrolls() {
    let text = LIST.replace("button a\n", "scroll inner { button a }\n");
    let mut bench = list(&text);
    bench.put(&[
        ("inner", [0.0, 0.0, 200.0, 60.0]),
        ("a", [0.0, 0.0, 200.0, 90.0]),
    ]);
    bench.frame(0.0);
    if let Widget::Scroll { to, .. } = bench.widget("inner") {
        *to = 30.0;
    }
    for _ in 0..60 {
        bench.frame(0.02);
        near(mark(&bench).at.y, at(&bench, "a").y, 1e-3);
    }
    assert_eq!(mark(&bench).at.y, -30.0);
}

/// The one that's seen in a highlight may be inside its top node, as a line under a tab is. Its
/// `transition.place` counts then, and it doesn't glide by itself as well.
#[test]
fn a_highlight_takes_the_motion_of_what_is_in_it() {
    let text = LIST.replace(
        "stack { style: mark }",
        "stack { stack { style: mark; height: 3 } }",
    );
    let mut bench = list(&text);
    bench.ui.focus = Some(bench.node("b"));
    let inner = bench.ui.tree.highlights[0].node + 1;
    bench.put_node(inner, [0.0, 147.0, 200.0, 3.0]);
    bench.run(0.05, 60);
    let y = mark(&bench).at.y;
    assert!((10.0..90.0).contains(&y), "{y}");
    assert_eq!(bench.ui.tree.glide[inner as usize], Vec2::ZERO);
}

/// Four rows that glide to where layout puts them.
const ROWS: &str = "
style row { transition.place: ease 0.2 linear }
column list { style: row
    stack a { style: row }
    stack b { style: row }
    stack c
}";

fn rows() -> Bench {
    let mut bench = Bench::new(ROWS);
    bench.put(&[
        ("list", [0.0, 0.0, 100.0, 300.0]),
        ("a", [0.0, 0.0, 100.0, 50.0]),
        ("b", [0.0, 100.0, 100.0, 50.0]),
        ("c", [0.0, 200.0, 100.0, 50.0]),
    ]);
    bench.run(0.5, 100);
    bench
}

fn at(bench: &Bench, name: &str) -> Vec2 {
    bench.ui.tree.rects[bench.node(name) as usize].at
}

/// A node that layout moved goes there from where it was seen. One without `transition.place` is
/// there at once, and so is every node the first time.
#[test]
fn a_node_glides_to_where_layout_puts_it() {
    let mut bench = rows();
    assert!(bench.ui.motions.glides.is_empty(), "it came from nowhere");
    bench.put(&[
        ("b", [0.0, 0.0, 100.0, 50.0]),
        ("c", [0.0, 100.0, 100.0, 50.0]),
    ]);
    bench.run(0.1, 100);
    assert_eq!(at(&bench, "c").y, 100.0);
    near(at(&bench, "b").y, 50.0, 0.5);
    // Sent back on its way, it goes on from there.
    bench.put(&[("b", [0.0, 100.0, 100.0, 50.0])]);
    bench.frame(0.001);
    near(at(&bench, "b").y, 50.0, 1.0);
    bench.run(0.21, 100);
    assert_eq!(at(&bench, "b").y, 100.0);
    assert!(bench.ui.motions.glides.is_empty());
}

/// What's in a container that glides goes with it once, not twice. What stays put in one that
/// layout moved at once glides for itself.
#[test]
fn a_glide_takes_what_is_in_it_along() {
    let mut bench = rows();
    let down = |bench: &mut Bench, by: f32| {
        bench.put(&[
            ("list", [0.0, by, 100.0, 300.0]),
            ("a", [0.0, by, 100.0, 50.0]),
            ("b", [0.0, 100.0 + by, 100.0, 50.0]),
            ("c", [0.0, 200.0 + by, 100.0, 50.0]),
        ]);
    };
    down(&mut bench, 80.0);
    bench.run(0.1, 100);
    for (name, y) in [("list", 0.0), ("a", 0.0), ("b", 100.0), ("c", 200.0)] {
        near(at(&bench, name).y, y + 40.0, 0.5);
    }
    assert_eq!(bench.ui.motions.glides.len(), 1);
    // As `list` glides, `a` is sent down in it: it's seen to start from where it is.
    let before = at(&bench, "a").y;
    bench.put(&[("a", [0.0, 130.0, 100.0, 50.0])]);
    bench.frame(0.001);
    near(at(&bench, "a").y, before, 1.5);
    bench.run(0.5, 100);
    assert_eq!(at(&bench, "a").y, 130.0);

    let mut bench = Bench::new(&ROWS.replace("column list { style: row", "column list {"));
    down(&mut bench, 0.0);
    bench.run(0.5, 100);
    down(&mut bench, 80.0);
    bench.run(0.1, 100);
    near(at(&bench, "a").y, 40.0, 0.5);
    assert_eq!(at(&bench, "c").y, 280.0);
}

/// A window of another size moves everything at once.
#[test]
fn a_view_of_another_size_glides_nothing() {
    let mut bench = rows();
    bench.ui.view = Vec2::new(1440.0, 1080.0);
    bench.put(&[("b", [0.0, 0.0, 100.0, 50.0])]);
    bench.frame(0.01);
    assert_eq!(at(&bench, "b").y, 0.0);
}

/// A node that's shown again comes where it's put, and not from where it was before.
#[test]
fn a_node_shown_again_glides_from_nowhere() {
    let mut bench = rows();
    bench.show("b", false);
    bench.run(0.1, 100);
    bench.show("b", true);
    bench.put(&[("b", [0.0, 250.0, 100.0, 50.0])]);
    bench.frame(0.01);
    assert_eq!(at(&bench, "b").y, 250.0);
}

/// A scroll goes to where it's sent, by the theme's `motion.slide` or its own transition. One that
/// just came is there.
#[test]
fn a_scroll_goes_to_where_it_is_sent() {
    let text = "style quick { transition: ease 0.2 linear }
        scroll it { stack a }\nscroll other { style: quick; stack b }";
    let mut bench = Bench::new(text);
    for (scroll, held) in [("it", "a"), ("other", "b")] {
        bench.put(&[
            (scroll, [0.0, 0.0, 100.0, 100.0]),
            (held, [0.0, 0.0, 100.0, 500.0]),
        ]);
    }
    bench.frame(0.0);
    let send = |bench: &mut Bench, name: &str, sent: f32| match bench.widget(name) {
        Widget::Scroll { to, .. } => *to = sent,
        other => panic!("a scroll: {other:?}"),
    };
    let is = |bench: &mut Bench, name: &str| match bench.widget(name) {
        Widget::Scroll { at, .. } => *at,
        other => panic!("a scroll: {other:?}"),
    };
    send(&mut bench, "it", 100.0);
    send(&mut bench, "other", 100.0);
    bench.run(0.1, 100);
    let (share, _) = along(Motion::Spring { rate: 24.0 }, 0.1);
    near(is(&mut bench, "it"), share * 100.0, 0.1);
    near(is(&mut bench, "other"), 50.0, 0.1);
    bench.run(1.0, 100);
    assert_eq!(is(&mut bench, "it"), 100.0);
    // What shrank under it takes it along.
    bench.put(&[("a", [0.0, 0.0, 100.0, 150.0])]);
    bench.run(1.0, 100);
    assert_eq!(is(&mut bench, "it"), 50.0);
    bench.show("other", false);
    bench.frame(0.01);
    send(&mut bench, "other", 300.0);
    bench.show("other", true);
    bench.frame(0.01);
    assert_eq!(is(&mut bench, "other"), 300.0);
}

/// Rows of a list that leave as their items go.
fn items(keys: &[&str], extra: &str) -> String {
    let items: String = keys
        .iter()
        .map(|key| format!("{{ key: {key} }} "))
        .collect();
    format!(
        "data {{ items: [ {items} ] }}
         style row {{ transition: ease 0.2 linear; selected {{ offset: 100 0 }}
                      enter {{ opacity: 0; motion: ease 0.2 linear }}
                      leave {{ opacity: 0; offset: 50 0; motion: ease 0.1 linear }} {extra} }}
         column list {{ for item in items {{
             button row {{ style: row; stack bare; stack late {{ style: row }} }} }} }}"
    )
}

/// A row gone from the tree goes to its `leave` from the look it had, and is done as the last
/// `leave` in it ends. A new row enters.
#[test]
fn a_node_gone_from_the_tree_leaves_from_where_it_was() {
    let mut bench = Bench::new(&items(&["a", "b"], ""));
    bench.frame(0.0);
    bench.hold("row:b", States::SELECTED, true);
    bench.run(0.1, 100);
    near(bench.shown("row:b").offset.x, 50.0, 0.5);
    let late = bench.node("late:b") as usize;
    bench.ui.tree.nodes[late].life = Life::Gone;
    bench.ui.tree.nodes[late].shows = false;
    bench.rebuild(&items(&["a", "c"], ""));
    assert_eq!(bench.ui.departures.len(), 1);
    bench.run(0.05, 100);
    let leaving = &bench.ui.leaving;
    near(leaving.shown[0].opacity, 0.5, 0.01);
    near(leaving.shown[0].offset.x, 50.0, 0.5);
    assert_eq!(
        leaving.shown[1], leaving.target[1],
        "it has no `leave`, and waits"
    );
    assert_eq!(leaving.nodes[2].life, Life::Gone, "hidden, it stays so");
    near(bench.shown("row:c").opacity, 0.25, 0.01);
    assert_eq!(bench.shown("row:a").opacity, 1.0);
    bench.run(0.04, 100);
    assert_eq!(bench.ui.departures.len(), 1);
    bench.run(0.02, 100);
    assert!(bench.ui.departures.is_empty(), "0.1 s");
}

/// What's on its way goes on across a rebuild, though its node has another index. A style that
/// changed sends its nodes on from where they are.
#[test]
fn motion_goes_on_across_a_rebuild() {
    let mut bench = Bench::new(&items(&["a", "b"], ""));
    bench.frame(0.0);
    bench.hold("row:b", States::SELECTED, true);
    bench.run(0.1, 100);
    let before = bench.shown("row:b").offset.x;
    bench.rebuild(&items(&["c", "b", "a"], ""));
    bench.hold("row:b", States::SELECTED, true);
    bench.frame(0.01);
    near(bench.shown("row:b").offset.x, before + 5.0, 0.5);
    assert_eq!(bench.shown("row:a").opacity, 1.0, "it was there");
    bench.run(0.2, 100);
    assert_eq!(bench.shown("row:b").offset.x, 100.0);
    bench.rebuild(&items(
        &["c", "b", "a"],
        "scale: 3; loop { radius: 8; period: 0.4 }",
    ));
    bench.hold("row:b", States::SELECTED, true);
    bench.run(0.1, 100);
    near(bench.shown("row:a").scale, 2.0, 0.05);
    near(bench.shown("row:a").radius, 4.0, 0.3);
    assert_eq!(bench.shown("row:b").offset.x, 100.0);
}

/// A highlight goes on across a rebuild, with its child at another index.
#[test]
fn a_highlight_goes_on_across_a_rebuild() {
    let mut bench = list(LIST);
    bench.ui.focus = Some(bench.node("b"));
    bench.run(0.05, 100);
    let before = mark(&bench).at.y;
    assert!((20.0..80.0).contains(&before));
    bench.rebuild(&LIST.replace("button top", "button top\nbutton more"));
    assert_eq!(mark(&bench).at.y, before);
    bench.frame(0.01);
    let after = mark(&bench).at.y;
    assert!(
        (before..before + 15.0).contains(&after),
        "{before} to {after}"
    );
    assert_eq!(mark_seen(&bench), 1.0);
    bench.run(1.0, 100);
    assert_eq!(mark(&bench).at.y, 100.0);
}

/// A text that grows on its way asks for a layout each step. What moves asks only to be placed, and
/// what changes color for nothing.
#[test]
fn only_what_takes_room_asks_for_a_layout() {
    let mut bench = Bench::new(
        "style a { transition: ease 0.2; text.size: 20; selected { text.size: 40 }
                   on { text.color: #ff0000 } }
         button it { style: a }",
    );
    bench.frame(0.0);
    let step = |bench: &mut Bench, state: States| {
        bench.hold("it", state, true);
        crate::input::states(&mut bench.ui);
        let compiled = bench.ui.compiled.clone();
        (bench.ui).style_all(&crate::testing::Defaults(&compiled.template));
        super::step(&mut bench.ui, 0.05)
    };
    assert!(step(&mut bench, States::SELECTED).has(Dirty::LAYOUT));
    let size = bench.shown("it").text_size;
    assert!(size > 20.0 && size < 40.0);
    bench.run(0.5, 100);
    for (look, asks) in [
        ("offset: 9 0", Dirty::PLACE),
        ("scale: 2", Dirty::PLACE),
        ("opacity: 0.5", Dirty::PLACE),
        ("text.color: #ff0000", Dirty::NONE),
    ] {
        let mut bench = Bench::new(&format!(
            "style a {{ transition: ease 0.2; selected {{ {look} }} }}
             button it {{ style: a }}"
        ));
        bench.frame(0.0);
        assert_eq!(step(&mut bench, States::SELECTED), asks, "{look}");
        bench.run(0.5, 100);
        let rests = super::step(&mut bench.ui, 0.05);
        assert_eq!(rests, Dirty::NONE, "{look}, at rest");
    }
}

/// A highlight with nothing to follow, and a loop of colors, leave every node where it is.
#[test]
fn what_stays_in_place_asks_for_no_placing() {
    let mut bench = Bench::new(
        "style mark { fill: #ffffff; loop { fill: #000000; period: 1 } }
         component Mark() { stack { style: mark } }
         column { highlight: Mark; button a \"A\"; button b \"B\" }
         stack { style: mark; width: 9; height: 9 }",
    );
    bench.run(1.0, 100);
    for _ in 0..10 {
        assert_eq!(super::step(&mut bench.ui, 0.05), Dirty::NONE);
    }
}

/// Less motion, rule by rule. Each case is calm from the start.
fn calm(text: &str) -> Bench {
    let mut bench = Bench::new(text);
    bench.ambient.reduce_motion = true;
    bench
}

/// Offsets, scales and text sizes change at once. Colors and opacity still ease.
#[test]
fn calm_transitions_only_fade() {
    let mut bench = calm(
        "style a { transition: ease 0.2 linear; opacity: 0; fill: #000000; text.size: 20
                   selected { offset: 100 0; scale: 2; text.size: 40; opacity: 1; fill: #ffffff } }
         button it { style: a }",
    );
    bench.frame(0.0);
    bench.hold("it", States::SELECTED, true);
    bench.run(0.1, 100);
    let look = bench.shown("it");
    let moved = (look.offset, look.scale, look.text_size);
    assert_eq!(moved, (Vec2::new(100.0, 0.0), 2.0, 40.0));
    near(look.opacity, 0.5, 0.01);
    near(look.fill[0].x, 0.5, 0.01);
}

/// Asked for as things move, calm has what travels land at once.
#[test]
fn calm_lands_what_is_on_its_way() {
    let mut bench = moving("ease 0.2 linear");
    bench.frame(0.0);
    bench.hold("it", States::SELECTED, true);
    bench.run(0.1, 100);
    near(bench.shown("it").offset.x, 50.0, 0.5);
    bench.ambient.reduce_motion = true;
    bench.frame(0.01);
    assert_eq!(bench.shown("it").offset.x, 100.0);
    near(bench.shown("it").opacity, 0.2 + 0.8 * 0.55, 0.01);
}

/// Places change at once: a glide's, a highlight's, a scroll's, a knob's.
#[test]
fn calm_places_change_at_once() {
    let mut bench = rows();
    bench.ambient.reduce_motion = true;
    bench.put(&[("b", [0.0, 0.0, 100.0, 50.0])]);
    bench.frame(0.01);
    assert_eq!(at(&bench, "b").y, 0.0);
    let mut bench = list(LIST);
    bench.ambient.reduce_motion = true;
    bench.ui.focus = Some(bench.node("b"));
    bench.frame(0.01);
    assert_eq!(mark(&bench), rect([0.0, 100.0, 300.0, 50.0]));
    let mut bench = calm(
        "style a { part knob { transition: ease 1 } }
         slider s { style: a; value: 0 }\nscroll it { stack a }",
    );
    bench.put(&[
        ("it", [0.0, 0.0, 100.0, 100.0]),
        ("a", [0.0, 0.0, 100.0, 500.0]),
    ]);
    bench.frame(0.0);
    if let Widget::Slider { value, .. } = bench.widget("s") {
        *value = 1.0;
    }
    if let Widget::Scroll { to, .. } = bench.widget("it") {
        *to = 200.0;
    }
    bench.frame(0.01);
    assert_eq!(share(&bench, "s", Part::Knob), 1.0);
    assert!(matches!(
        bench.widget("it"),
        Widget::Scroll { at: 200.0, .. }
    ));
}

/// An `enter` or a `leave` keeps only its opacity. One without fades in 0.12 s.
#[test]
fn a_calm_enter_or_leave_only_fades() {
    let text = "style fades { enter { opacity: 0.5; offset: -24 0; motion: ease 0.2 linear }
                              leave { opacity: 0; scale: 2; motion: ease 0.2 linear } }
        style moves { enter { offset: -24 0; motion: ease 1 }
                      leave { offset: 24 0; motion: ease 1 } }
        data { items: [ { key: a } ] }
        for item in items { stack one { style: fades }\nstack two { style: moves } }";
    let seen = |look: &crate::node::Look, opacity: f32| {
        near(look.opacity, opacity, 0.01);
        assert_eq!((look.offset, look.scale), (Vec2::ZERO, 1.0));
    };
    let mut bench = calm(text);
    gone(&mut bench);
    bench.run(0.06, 100);
    seen(bench.shown("one:a"), 0.5 + 0.5 * 0.3);
    seen(bench.shown("two:a"), 0.5);
    bench.run(0.07, 100);
    assert_eq!(bench.life("two:a"), Life::Alive, "0.12 s, not its 1 s");
    bench.run(0.5, 100);
    // Gone from the tree, then hidden in it.
    bench.rebuild(&text.replace("key: a", "key: b"));
    bench.run(0.06, 100);
    seen(&bench.ui.leaving.shown[0], 0.7);
    seen(&bench.ui.leaving.shown[1], 0.5);
    bench.run(0.5, 100);
    bench.show("one:b", false);
    bench.show("two:b", false);
    bench.run(0.06, 100);
    seen(bench.shown("one:b"), 0.7);
    seen(bench.shown("two:b"), 0.5);
    bench.run(0.07, 100);
    assert_eq!(bench.life("two:b"), Life::Gone);
}

/// A calm pulse keeps its colors. Nothing sweeps, moves or grows.
#[test]
fn a_calm_pulse_neither_moves_nor_sweeps() {
    let mut bench = calm(
        "style a { fill: #000000
                   pulse press { fill: #ffffff; scale: 2; offset: 9 0; sweep: 1
                                 motion: ease 0.2 } }
         button it { style: a }",
    );
    bench.frame(0.0);
    bench.ui.pulses.push((bench.node("it"), Event::Press));
    bench.run(0.1, 100);
    let look = *bench.shown("it");
    near(look.fill[0].x, 0.5, 0.01);
    assert_eq!(
        (look.scale, look.offset, look.shine.y),
        (1.0, Vec2::ZERO, 0.0)
    );
    bench.run(0.11, 100);
    assert!(bench.ui.motions.actors.is_empty(), "no light is on its way");
}

/// A sweep's light is the node's own `shine` where it has one.
#[test]
fn a_sweep_takes_the_node_s_shine() {
    let mut bench = Bench::new(
        "style a { pulse press { shine: 0 0.3 #ff0000; sweep: 1; motion: ease 0.2 } }
         button it { style: a }",
    );
    bench.frame(0.0);
    bench.ui.pulses.push((bench.node("it"), Event::Press));
    bench.run(0.5, 100);
    let look = bench.shown("it");
    assert_eq!(Some(look.shine_color), hex("#ff0000"));
    near(look.shine.x, 0.5, 0.01);
    assert_eq!(look.shine.y, 0.3);
}

/// Once warm, frames in which everything moves allocate nothing, and neither do frames at rest.
#[test]
fn warm_motion_allocates_nothing() {
    let text = "
        focus: a
        style mark { fill: #ffffff; transition.place: spring 22
                     pulse press { fill: #ff0000; sweep: 0.2; motion: ease 0.1 } }
        component Mark() { stack { style: mark } }
        style item { transition: ease 0.1; transition.offset: spring 22; transition.place: spring 22
                     focus { offset: 14 0; text.size: 40; fill: #ffffff }
                     enter { opacity: 0; motion: ease 0.1 }
                     leave { opacity: 0; motion: ease 0.1 } }
        style breathes { loop { opacity: 0.4; period: 0.5 } }
        style health { part fill { transition: ease 0.1 } part trail { transition: ease 0.3 } }
        column list { focus: group wrap; highlight: Mark; stagger: 0.03
            button a { style: item; text \"A\" { style: item } }
            button b { style: item; text \"B\" { style: item } }
            button c { style: item; text \"C\" { style: item } }
        }
        text prompt \"PRESS\" { style: breathes }
        bar health { style: health; value: 1 }";
    let text = text.replace(
        "part fill { transition: ease 0.1 } part",
        "part fill { transition: ease 0.1 }\npart",
    );
    let mut bench = list(&format!("button top\n{text}"));
    let mut tick = 0u32;
    let mut round = |bench: &mut Bench| {
        for _ in 0..40 {
            tick += 1;
            if tick.is_multiple_of(5) {
                bench.send(Input::Move {
                    way: Way::Down,
                    repeat: false,
                });
                bench.send(Input::Confirm {
                    down: true,
                    by: crate::By::Key,
                });
                let value = (tick % 3) as f32 / 2.0;
                *bench.widget("health") = Widget::Bar { value };
            }
            if tick.is_multiple_of(13) {
                let y = (tick % 26) as f32;
                bench.put(&[("b", [0.0, 100.0 + y, 300.0, 50.0])]);
            }
            match tick % 40 {
                10 => bench.show("list", false),
                20 => bench.show("list", true),
                _ => {}
            }
            bench.frame(1.0 / 60.0);
            bench.ui.sounds.clear();
        }
    };
    for _ in 0..12 {
        round(&mut bench);
    }
    for _ in 0..6 {
        assert_eq!(counted(|| round(&mut bench)).0, 0);
    }
    assert!(!bench.ui.motions.actors.is_empty(), "things move");
}
