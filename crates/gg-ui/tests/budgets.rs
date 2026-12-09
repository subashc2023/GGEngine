//! Frames of three large UIs and one of bound widgets allocate nothing: at rest, as values change,
//! and as the player and motion move things.
//!
//! Time is never checked. `cargo test -p gg-ui --release --test budgets -- --ignored --nocapture`
//! prints how long each kind of frame takes, to compare on one machine.

// Counting allocations takes a global allocator, which is unsafe code.
#![allow(unsafe_code)]

#[path = "../src/allocations.rs"]
mod allocations;
mod stage;

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use allocations::counted;
use gg_core::math::Vec2;
use gg_ui::{Input, Way};
use stage::{BRUTAL, DT, Stage};

struct Case {
    name: &'static str,
    /// The least nodes that its file writes. Widgets' own parts come on top.
    nodes: usize,
    /// How many frames of each kind warm it, and as many are then counted.
    frames: u32,
    text: &'static LazyLock<String>,
    /// Gives it other items than it had, so its tree is built again.
    other: fn(&mut Stage, u32),
    kinds: &'static [Kind],
}

/// A kind of frame: its name, and what it does before it draws. Frames count from 0.
type Kind = (&'static str, fn(&mut Stage, u32));

const CASES: [Case; 4] = [
    Case {
        name: "settings of 30 rows",
        nodes: 100,
        frames: 70,
        text: &SETTINGS,
        other: |stage, frame| settings(stage, 30 - frame % 2, 0),
        kinds: &[
            ("at rest", |_, _| {}),
            ("the same data again", |stage, _| settings(stage, 30, 0)),
            ("values that change", |stage, frame| {
                settings(stage, 30, frame)
            }),
            ("the focus held down", hold),
            ("a slider dragged", drag),
            ("the wheel", wheel),
        ],
    },
    Case {
        name: "a list of 1,000 rows",
        nodes: 4_000,
        frames: 20,
        text: &LIST,
        other: |stage, frame| list(stage, 1_000 - frame % 2, 0),
        kinds: &[
            ("at rest", |_, _| {}),
            ("the same data again", |stage, _| list(stage, 1_000, 0)),
            ("every row changes", |stage, frame| {
                list(stage, 1_000, frame)
            }),
            ("the focus held down", hold),
            ("the wheel", wheel),
        ],
    },
    Case {
        name: "a HUD of 60 values and 20 marks",
        nodes: 80,
        frames: 70,
        text: &HUD,
        other: |stage, frame| stage.ui.set("labels", frame.is_multiple_of(2)),
        kinds: &[("at rest", |_, _| {}), ("every value changes", hud)],
    },
    Case {
        name: "widgets that write their data",
        nodes: 8,
        frames: 70,
        text: &BOUND,
        other: |stage, frame| stage.ui.set("labels", frame.is_multiple_of(2)),
        kinds: &[
            ("at rest", |_, _| {}),
            ("a slider held on its way", step),
            ("a slider dragged", slide),
        ],
    },
];

static BOUND: LazyLock<String> = LazyLock::new(|| {
    r#"data { volume: 0.5; labels: true; slots: empty [ { key: 1 } ] }
    focus: volume
    style jolt { pulse change { offset: 9 0 } }
    column { width: 600; style: jolt; watch: {volume}
        slider volume { width: fill; value: {volume}; step: 0.01 }
        slider same { width: fill; value: {volume} }
        bar { value: {volume}; max: 2 }
        text "{volume:%} of {slots.count}"
        toggle loud { on: {volume > 0.5} }
        if labels { text "LABELS" { style: hud.label } }
        text "Loud" { show: {volume > 0.5}; keep_room: true }
    }"#
    .to_owned()
});

/// Holds right, then left, twenty frames each.
fn step(stage: &mut Stage, frame: u32) {
    if frame.is_multiple_of(20) {
        let way = [Way::Right, Way::Left][(frame / 20 % 2) as usize];
        stage.send(Input::Released);
        stage.send(Input::Move { way, repeat: false });
    }
}

/// Drags the slider to and fro, with no code between it and what reads its data.
fn slide(stage: &mut Stage, frame: u32) {
    let row = stage.rect("volume");
    let along = 30.0 + (frame * 7 % 170) as f32;
    stage.point(Vec2::new(row.at.x + along, row.middle().y));
    if frame == 0 {
        stage.send(Input::Click { down: true });
    }
}

/// The example's, with numbers for keys.
static SETTINGS: LazyLock<String> = LazyLock::new(|| {
    let text = include_str!("files/settings.ui");
    text.replace("key: vsync", "key: 0")
        .replace("key: volume", "key: 1")
});

/// Rows of three shapes, whose numbers follow `frame`.
fn settings(stage: &mut Stage, count: u32, frame: u32) {
    const SHAPES: [&str; 3] = ["slider", "choice", "toggle"];
    let mut rows = stage.ui.list("rows");
    for at in 0..count {
        let value = (at * 7 + frame) % 101;
        (rows.item(at).set("label", "A setting's name"))
            .set("shape", SHAPES[at as usize % 3])
            .set_fmt("text", format_args!("{value}%"))
            .set("fraction", value as f32 / 100.0)
            .set("on", value > 50);
    }
}

static LIST: LazyLock<String> = LazyLock::new(|| {
    r#"data { rows: [ { key: 0, label: "", count: 0, share: 0 } ] }
    scroll rows {
        width: 900; height: 800; gap: $space.xs; fade: 48
        focus: group wrap; highlight: MenuHighlight
        for row in rows {
            button row { style: list.item
                text "{row.label}" { width: fill }
                bar { width: 120; value: {row.share} }
                text "{row.count}"
            }
        }
    }"#
    .to_owned()
});

fn list(stage: &mut Stage, count: u32, frame: u32) {
    let mut rows = stage.ui.list("rows");
    for at in 0..count {
        let value = (at * 7 + frame) % 101;
        (rows.item(at))
            .set_fmt("label", format_args!("Row {at} of {count}"))
            .set("count", value * value)
            .set("share", value as f32 / 100.0);
    }
}

/// The data's names: 40 numbers, 20 bars' values and 20 marks' places.
static NAMES: LazyLock<[Vec<String>; 3]> = LazyLock::new(|| {
    [("number", 40), ("share", 20), ("place", 20)]
        .map(|(name, count)| (0..count).map(|at| format!("{name}{at}")).collect())
});

static HUD: LazyLock<String> = LazyLock::new(|| {
    let [numbers, shares, places] = &*NAMES;
    let each = |names: &[String], write: &dyn Fn(&str) -> String| -> String {
        names.iter().map(|name| write(name) + "\n").collect()
    };
    let data = each(&NAMES.concat(), &|name| format!("{name}: 0"));
    format!(
        "data {{ labels: true; {data} }}
        style mark {{ width: 8; height: 8; fill: $color.accent; transition: ease 0.2 }}
        row {{ anchor: start start; gap: 4
            {} }}
        column {{ anchor: start end; gap: 4
            {} }}
        stack {{ anchor: end end; width: 400; height: 400
            {} }}
        if labels {{ text \"LABELS\" {{ style: hud.label }} }}",
        each(numbers, &|name| format!(
            "text \"{{{name}}}\" {{ style: hud.value }}"
        )),
        each(shares, &|name| format!("bar {{ value: {{{name}}} }}")),
        each(places, &|name| format!(
            "stack {{ style: mark; offset: {{{name}}} 0 }}"
        )),
    )
});

fn hud(stage: &mut Stage, frame: u32) {
    let [numbers, shares, places] = &*NAMES;
    for (at, name) in (0..).zip(numbers) {
        stage.ui.set(name, (at * 13 + frame * 3) % 1_000 * 977);
    }
    for (at, name) in (0..).zip(shares) {
        stage.ui.set(name, ((at * 5 + frame) % 100) as f32 / 100.0);
    }
    for (at, name) in (0..).zip(places) {
        stage.ui.set(name, (at + frame / 5) % 100 * 3);
    }
}

/// Holds down, then up, twenty frames each.
fn hold(stage: &mut Stage, frame: u32) {
    if frame.is_multiple_of(20) {
        let way = [Way::Down, Way::Up][(frame / 20 % 2) as usize];
        stage.send(Input::Released);
        stage.send(Input::Move { way, repeat: false });
    }
}

/// Drags the first slider to and fro, while code writes every row.
fn drag(stage: &mut Stage, frame: u32) {
    settings(stage, 30, 0);
    let row = stage.rect("row:0");
    let along = 40.0 + (frame * 3 % 150) as f32;
    stage.point(Vec2::new(row.end().x - along, row.middle().y));
    if frame == 0 {
        stage.send(Input::Click { down: true });
    }
}

fn wheel(stage: &mut Stage, frame: u32) {
    stage.point(stage.rect("rows").middle());
    let by = if frame % 60 < 30 { 60.0 } else { -60.0 };
    stage.send(Input::Wheel(Vec2::new(0.0, by)));
}

/// `case` in `theme`, once it has run a while.
fn warm(case: &Case, theme: Option<(&str, &str)>) -> Stage {
    let mut stage = Stage::new(theme, case.text);
    for frame in [1, 0] {
        (case.other)(&mut stage, frame);
        stage.run(20);
    }
    let count = stage.ui.inspect().nodes.len();
    assert!(count >= case.nodes, "{}: {count} nodes", case.name);
    stage
}

/// A frame of `kind`, and how many sounds it asked for.
fn frame((_, act): &Kind, stage: &mut Stage, frame: u32) -> usize {
    act(stage, frame);
    stage.frame();
    stage.ui.sounds().count()
}

#[test]
fn frames_allocate_nothing() {
    for theme in [None, Some(BRUTAL)] {
        for case in &CASES {
            let mut stage = warm(case, theme);
            for kind in case.kinds {
                stage.send(Input::Released);
                for at in 0..case.frames {
                    frame(kind, &mut stage, at);
                }
                let before = stage.paint.clone();
                for at in case.frames..2 * case.frames {
                    let (allocations, _) = counted(|| frame(kind, &mut stage, at));
                    assert_eq!(allocations, 0, "{}: {}, frame {at}", case.name, kind.0);
                }
                let still = matches!(kind.0, "at rest" | "the same data again");
                assert_eq!(stage.paint == before, still, "{}: {}", case.name, kind.0);
            }
            stage.assert_no_warnings();
        }
    }
}

/// Prints the mean and the longest time of each kind of frame, its data and input included.
#[test]
#[ignore = "it measures and checks nothing"]
fn how_long_frames_take() {
    const FRAMES: u32 = 1_000;
    for case in &CASES {
        let mut stage = warm(case, None);
        println!("{}, {} nodes", case.name, stage.ui.inspect().nodes.len());
        let rebuild: Kind = ("a rebuild each frame", case.other);
        for kind in case.kinds.iter().chain([&rebuild]) {
            stage.send(Input::Released);
            for at in 0..100 {
                frame(kind, &mut stage, at);
            }
            let (mut all, mut longest) = (Duration::ZERO, Duration::ZERO);
            for at in 100..100 + FRAMES {
                let start = Instant::now();
                frame(kind, &mut stage, at);
                let took = start.elapsed();
                (all, longest) = (all + took, longest.max(took));
            }
            println!("    {:24} {:>9.1?} {longest:>9.1?}", kind.0, all / FRAMES);
        }
    }
    println!("at {:.0} frames a second", 1.0 / DT);
}
