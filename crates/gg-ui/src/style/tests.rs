//! What a style gives: the order of precedence, rule by rule, and what comes of it.

use gg_core::math::{Vec2, Vec3, Vec4, hex};

use super::{Cue, Event, Moved, Sheet, StyleId, Styling};
use crate::allocations::counted;
use crate::host::{Align, Ambient, FontId};
use crate::node::{Box_, Case, Kind, Look, Part, Size, States};
use crate::testing::{Defaults, grow};
use crate::ui::UiState;
use crate::value::{Curve, LANES, Motion, Prop};

fn color(text: &str) -> Vec4 {
    hex(text).expect("a color")
}

fn styling<'a>(ui: &'a UiState, ambient: &'a Ambient) -> Styling<'a> {
    Styling {
        sheet: &ui.compiled.sheet,
        handles: &ui.handles,
        ambient,
    }
}

/// What the node named `it` in `text` looks like in `states`.
fn look_in(text: &str, states: States) -> (Look, Box_) {
    let ui = grow(text);
    let node = &ui.tree.nodes[ui.find("it").expect("a node named `it`") as usize];
    let template = &ui.compiled.template;
    let mut own = Vec::new();
    let from = template.node(node.from);
    template.own(from, false, &Defaults(template), node.item, &mut own);
    styling(&ui, &Ambient::default()).resolve(node.kind, node.style, &own, states)
}

fn opacity(text: &str, states: States) -> f32 {
    look_in(text, states).0.opacity
}

/// Rule 1: what a node writes itself beats every state, written out or read from data.
#[test]
fn a_node_s_own_beats_its_style_s_states() {
    let style = "style a { opacity: 0.1; focus { opacity: 0.2 } }\n";
    let written = format!("{style}row it {{ style: a; opacity: 0.9 }}");
    assert_eq!(opacity(&written, States::FOCUS), 0.9);
    let read = format!("data {{ o: 0.7 }}\n{style}row it {{ style: a; opacity: {{o}} }}");
    assert_eq!(opacity(&read, States::FOCUS), 0.7);
}

/// Rule 2: states' blocks by strength, whatever order they're written in, then flags' as written.
#[test]
fn states_have_an_order_and_flags_go_as_written() {
    let text = "data { f: true }
        style a {
            opacity: 0.01
            first { opacity: 0.07 }
            selected { opacity: 0.02 }
            on { opacity: 0.03 }
            pad { opacity: 0.08 }
            second { opacity: 0.09 }
            hover { opacity: 0.04 }
            focus { opacity: 0.05 }
            press { opacity: 0.06 }
            disabled { opacity: 0.1 }
        }
        row it { style: a; flag second: {f}; flag first: {f} }";
    // The nodes' order numbers the flags. The style's ranks them.
    let flags = [States::flag(1), States::PAD, States::flag(0)];
    let strongest_last = [
        (flags[2], 0.09),
        (flags[1], 0.08),
        (flags[0], 0.07),
        (States::SELECTED, 0.02),
        (States::ON, 0.03),
        (States::HOVER, 0.04),
        (States::FOCUS, 0.05),
        (States::PRESS, 0.06),
        (States::DISABLED, 0.1),
    ];
    let mut holding = States::NONE;
    assert_eq!(opacity(text, holding), 0.01);
    for (state, given) in strongest_last {
        holding |= state;
        assert_eq!(opacity(text, holding), given, "{state:?}");
        assert_eq!(opacity(text, state), given, "{state:?} alone");
    }
}

/// Rule 3: a style's own properties beat those of the style it extends. Rule 2: the states of
/// either beat both, the stronger state first, and of one state the style's own.
#[test]
fn a_style_beats_the_one_it_extends_but_not_its_states() {
    let text = "style a { opacity: 0.1; scale: 1; gap: 1
            focus { opacity: 0.2; scale: 2 } press { scale: 4 } }
        style b: a { opacity: 0.3; gap: 2; focus { gap: 3; scale: 3 } }
        style c: b { }
        row it { style: c }";
    let looks = |states| {
        let (look, boxed) = look_in(text, states);
        (look.opacity, look.scale, boxed.gap)
    };
    assert_eq!(looks(States::NONE), (0.3, 1.0, 2.0));
    assert_eq!(looks(States::FOCUS), (0.2, 3.0, 3.0));
    let pressed = States::FOCUS.with(States::PRESS, true);
    assert_eq!(looks(pressed), (0.2, 4.0, 3.0));
}

/// Rule 4: the theme's tokens for plain text, and each kind's own alignment.
#[test]
fn what_nothing_gives_has_a_default() {
    let (look, boxed) = look_in("row it", States::NONE);
    assert_eq!(look.text_color, color("#ffffff"));
    assert_eq!(look.text_size, 28.0);
    assert_eq!((look.opacity, look.scale, look.reveal), (1.0, 1.0, 1.0));
    // The test's host gives names fonts as they come, and `inter` came first.
    assert_eq!(boxed.font, FontId(1));
    assert_eq!(
        (boxed.align, boxed.size),
        ([Align::Start; 2], [Size::Fit; 2])
    );
    let (_, boxed) = look_in("stack it", States::NONE);
    assert_eq!(boxed.align, [Align::Center; 2]);
    let (_, boxed) = look_in("scroll it", States::NONE);
    assert!(boxed.clips);
}

/// Without `style`, a node takes the style named after its kind: the file's, else the library's.
#[test]
fn a_node_takes_the_style_named_after_its_kind() {
    let text = "style row { opacity: 0.5 }\nrow it";
    assert_eq!(opacity(text, States::NONE), 0.5);
    let text = "style title: title { opacity: 0.5 }\ntext it \"x\" { style: title }";
    let (look, _) = look_in(text, States::NONE);
    assert_eq!((look.opacity, look.text_size), (0.5, 112.0));
}

#[test]
fn values_are_read_as_written() {
    let text = "style a {
            fill: across #f00 $color.black@0.5
            border: 2 #0f0
            radius: 4
            shadow: 1 -2 3 #00f
            offset: -24 8
            shine: 0.5 0.1 #fff
            padding: 1 2 3 4
            margin: 5 6
            anchor: end center
            width: 62%
            height: fill 2
            min_width: 10
            max_height: 20
            text.case: upper
            text.align: end
            text.outline: 0.05 #f00
            text.shadow: 0.1 0.2 0.08 #0f0
            text.glow: 12 #00f
            text.tracking: 0.14
            text.line: 1.5
        }
        text it \"x\" { style: a }";
    let (look, boxed) = look_in(text, States::NONE);
    let (red, dark) = (color("#f00"), Vec4::new(0.0, 0.0, 0.0, 0.5));
    assert_eq!(look.fill, [red, dark, red, dark]);
    assert_eq!((look.border, look.border_color), (2.0, color("#0f0")));
    assert_eq!(
        (look.shadow, look.shadow_color),
        (Vec3::new(1.0, -2.0, 3.0), color("#00f"))
    );
    assert_eq!((look.radius, look.offset), (4.0, Vec2::new(-24.0, 8.0)));
    assert_eq!(
        (look.shine, look.shine_color),
        (Vec2::new(0.5, 0.1), Vec4::ONE)
    );
    assert_eq!((look.text.outline, look.text.outline_color), (0.05, red));
    assert_eq!(
        (look.text.shadow, look.text.shadow_softness),
        (Vec2::new(0.1, 0.2), 0.08)
    );
    assert_eq!((look.glow, look.glow_color), (12.0, color("#00f")));
    assert_eq!((look.text.tracking, look.text.line), (0.14, 1.5));
    assert_eq!(
        (boxed.padding, boxed.margin),
        ([1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 5.0, 6.0])
    );
    assert_eq!(boxed.anchor, Some([Align::End, Align::Center]));
    assert_eq!(boxed.size, [Size::Of(0.62), Size::Fill(2.0)]);
    assert_eq!((boxed.min, boxed.max), ([10.0, 0.0], [f32::INFINITY, 20.0]));
    assert_eq!((boxed.case, boxed.text_align), (Case::Upper, Align::End));
}

/// An image as a fill takes the place of colors, and colors of an image. One that doesn't load
/// draws nothing.
#[test]
fn an_image_as_a_fill_replaces_its_colors() {
    let text = "style a { fill: #fff; focus { fill: image \"a.png\" slice 0.3 24 } }
        style b { fill: image \"none.png\"; focus { fill: #fff } }
        row it { style: a }
        row other { style: b }";
    let (look, boxed) = look_in(text, States::FOCUS);
    let picture = boxed.picture.expect("an image");
    assert_eq!(
        (look.fill[0], picture.slice, picture.width),
        (Vec4::ZERO, 0.3, 24.0)
    );
    let (look, boxed) = look_in(text, States::NONE);
    assert_eq!((look.fill[0], boxed.picture), (Vec4::ONE, None));
    let other = text
        .replace("row it", "row x")
        .replace("row other", "row it");
    assert_eq!(look_in(&other, States::NONE).1.picture, None);
}

/// Ems are of the node's own text size, the player's setting and its states' sizes in it.
#[test]
fn ems_follow_the_node_s_text_size() {
    let text = "style a { text.size: 20; padding: 1em 2; width: 3em; focus { text.size: 40 } }
        text it \"x\" { style: a }";
    let ui = grow(text);
    let node = &ui.tree.nodes[0];
    let ambient = Ambient {
        text_scale: 1.5,
        ..Ambient::default()
    };
    let resolve = |states| styling(&ui, &ambient).resolve(Kind::Text, node.style, &[], states);
    let (look, boxed) = resolve(States::NONE);
    assert_eq!(
        (look.text_size, boxed.padding),
        (30.0, [30.0, 2.0, 30.0, 2.0])
    );
    assert_eq!(boxed.size[0], Size::Fixed(90.0));
    let (look, boxed) = resolve(States::FOCUS);
    assert_eq!((look.text_size, boxed.padding[0]), (60.0, 60.0));
}

fn sheet_of(text: &str) -> (UiState, StyleId) {
    let ui = grow(text);
    let style = ui.tree.nodes[ui.find("it").expect("a node named `it`") as usize].style;
    (ui, style)
}

const fn ease(seconds: f32) -> Motion {
    Motion::Ease {
        seconds,
        curve: Curve::Smooth,
    }
}

/// `transition` is for every property but the place. One property's beats it in the same layer,
/// and a stronger layer's beats both.
#[test]
fn transitions_go_by_layer_then_by_property() {
    let (ui, style) = sheet_of(
        "style a { transition: ease 1; transition.offset: spring 22; transition.place: ease 3
                   focus { transition: none } }
         style b: a { transition.fill: ease 2 arrive }
         row it { style: b }",
    );
    let sheet = &ui.compiled.sheet;
    let moves = |states, moved| sheet.transition(style, states, moved);
    assert_eq!(moves(States::NONE, Moved::One(Prop::Opacity)), ease(1.0));
    assert_eq!(moves(States::NONE, Moved::All), ease(1.0));
    let spring = Motion::Spring { rate: 22.0 };
    assert_eq!(moves(States::NONE, Moved::One(Prop::Offset)), spring);
    assert_eq!(moves(States::NONE, Moved::Place), ease(3.0));
    let arrives = Motion::Ease {
        seconds: 2.0,
        curve: Curve::Arrive,
    };
    assert_eq!(moves(States::NONE, Moved::One(Prop::Fill)), arrives);
    assert_eq!(moves(States::FOCUS, Moved::One(Prop::Fill)), Motion::None);
    assert_eq!(moves(States::FOCUS, Moved::One(Prop::Offset)), Motion::None);
    assert_eq!(moves(States::FOCUS, Moved::Place), ease(3.0));
    assert_eq!(
        sheet.transition(StyleId::PLAIN, States::NONE, Moved::All),
        Motion::None
    );
}

/// What a style comes from, goes to and answers with. A block replaces its parent's whole.
#[test]
fn shifts_give_values_over_a_look() {
    let (ui, style) = sheet_of(
        "style a {
            opacity: 0.8
            enter { opacity: 0; offset: -1em 0; motion: ease 0.3 }
            leave { opacity: 0.1 }
            pulse press { scale: 1.2; sweep: 0.35 }
            loop { opacity: 0.4; period: 3 }
         }
         style b: a { enter { scale: 0.5; motion: none } }
         style c: b { leave { offset: 0 9; motion: ease 1 } }
         text other \"x\" { style: a }
         text it \"x\" { style: c }",
    );
    let ambient = Ambient::default();
    let (styling, sheet) = (styling(&ui, &ambient), &ui.compiled.sheet);
    let (rest, _) = styling.resolve(Kind::Text, style, &[], States::NONE);
    let enter = sheet.enter(style).expect("an enter");
    let mut from = rest;
    styling.shift(enter, &mut from);
    assert_eq!(
        (from.scale, from.opacity, from.offset),
        (0.5, 0.8, Vec2::ZERO)
    );
    assert_eq!(
        (enter.motion, enter.props.iter().collect()),
        (Motion::None, vec![Prop::Scale])
    );
    let pulse = sheet.pulse(style, Event::Press).expect("a pulse");
    assert_eq!((pulse.sweep, pulse.motion), (0.35, ease(0.2)));
    assert!(sheet.pulse(style, Event::Deny).is_none());
    assert_eq!(sheet.looped(style).map(|looped| looped.period), Some(3.0));
    let going = styling.going(style, &rest);
    assert_eq!(
        (going.to.offset, going.motion),
        (Vec2::new(0.0, 9.0), ease(1.0))
    );
    let other = ui.tree.nodes[0].style;
    let mut from = rest;
    styling.shift(sheet.enter(other).expect("an enter"), &mut from);
    assert_eq!((from.offset, from.opacity), (Vec2::new(-28.0, 0.0), 0.0));
    assert_eq!(styling.going(StyleId::PLAIN, &rest).motion, Motion::None);
}

#[test]
fn sounds_go_by_state() {
    let (ui, style) = sheet_of(
        "style a { sound.press: gg:go; disabled { sound.press: gg:no } }\nrow it { style: a }",
    );
    let sheet = &ui.compiled.sheet;
    let sound = |states, cue| {
        let name = sheet.sound(style, states, cue)?;
        let name = name.expect("a sound, not silence");
        assert!(ui.handles.sound(name).is_some());
        Some(&*sheet.names[name.0 as usize].1)
    };
    assert_eq!(sound(States::NONE, Cue::Press), Some("gg:go"));
    assert_eq!(sound(States::DISABLED, Cue::Press), Some("gg:no"));
    assert_eq!(sound(States::NONE, Cue::Back), None);
}

/// A part's style is its blocks', each over the same part's of the style extended.
#[test]
fn parts_extend_parts() {
    let (ui, style) = sheet_of(
        "data { h: 1 }
         style a { part knob { width: 18; radius: 9; focus { scale: 1.2 } } }
         style b: a { part knob { width: 20; low { radius: 2 } } }
         slider it { style: b; value: {h}; flag low: {h < 2} }",
    );
    let ambient = Ambient::default();
    let (styling, sheet) = (styling(&ui, &ambient), &ui.compiled.sheet);
    let knob = sheet.part(style, Part::Knob);
    let states = States::FOCUS | States::flag(0);
    assert_eq!(sheet.heeds(knob), states);
    let (look, boxed) = styling.resolve(Kind::Stack, knob, &[], states);
    assert_eq!(
        (boxed.size[0], look.radius, look.scale),
        (Size::Fixed(20.0), 2.0, 1.2)
    );
    assert_eq!(sheet.part(style, Part::Track), StyleId::PLAIN);
    let built = ui
        .tree
        .nodes
        .iter()
        .find(|node| node.style == knob)
        .expect("a knob");
    assert!(
        built.states.has(States::flag(0)),
        "a part has its widget's flags"
    );
}

/// A control's own text takes its `text` properties, states' and pulses' too, and nothing else.
#[test]
fn a_control_s_text_takes_only_text_properties() {
    let ui = grow(
        "data { c: #0f0 }
         style a { fill: #fff; opacity: 0.5; text.size: 40; text.case: upper; transition: ease 1
                   focus { scale: 2; text.size: 50 }
                   pulse press { fill: #000; text.color: #f00; sweep: 1 }
                   enter { opacity: 0 } }
         button it \"go\" { style: a; text.color: {c}; text.tracking: 0.2; radius: 4 }",
    );
    let label = &ui.tree.nodes[1];
    let (look, boxed) = (&ui.tree.target[1], &ui.tree.boxes[1]);
    assert_eq!(&ui.tree.text[..2], "GO");
    assert_eq!(
        (look.fill[0], look.opacity, look.radius),
        (Vec4::ZERO, 1.0, 0.0)
    );
    assert_eq!((look.text_size, look.text_color), (40.0, color("#0f0")));
    assert_eq!((look.text.tracking, boxed.case), (0.2, Case::Upper));
    let sheet = &ui.compiled.sheet;
    let ambient = Ambient::default();
    let focused = styling(&ui, &ambient)
        .resolve(Kind::Text, label.style, &[], States::FOCUS)
        .0;
    assert_eq!((focused.scale, focused.text_size), (1.0, 50.0));
    assert!(sheet.enter(label.style).is_none());
    let pulse = sheet.pulse(label.style, Event::Press).expect("a pulse");
    assert_eq!(
        (pulse.sweep, pulse.props.iter().collect()),
        (0.0, vec![Prop::TextColor])
    );
    let moves = sheet.transition(label.style, States::NONE, Moved::One(Prop::TextColor));
    assert_eq!(moves, ease(1.0));
    assert_eq!(sheet.name(label.style), "a");
}

/// Every property that moves gives its numbers and takes them back, and touches no other.
#[test]
fn a_look_s_properties_are_numbers() {
    for &prop in Prop::ALL {
        let mut look = Look::default();
        let (lanes, count) = look.lanes(prop);
        assert_eq!(count > 0, prop.animates(), "{prop:?}");
        let mut other = lanes;
        for (at, lane) in other.iter_mut().enumerate() {
            *lane = if at < count { at as f32 + 0.25 } else { 0.0 };
        }
        look.set_lanes(prop, &other);
        assert_eq!(look.lanes(prop), (other, count), "{prop:?}");
        for &rest in Prop::ALL.iter().filter(|&&rest| rest != prop) {
            assert_eq!(
                look.lanes(rest),
                Look::default().lanes(rest),
                "{prop:?} {rest:?}"
            );
        }
        assert!(count <= LANES);
    }
}

/// Resolving any node of any example, in any states, and what moves it, allocates nothing.
#[test]
fn resolving_allocates_nothing() {
    for text in [
        include_str!("../../tests/files/menu.ui"),
        include_str!("../../tests/files/settings.ui"),
        include_str!("../../tests/files/hud.ui"),
        include_str!("../../tests/files/shop.ui"),
    ] {
        let ui = grow(text);
        let template = &ui.compiled.template;
        let sheet: &Sheet = &ui.compiled.sheet;
        let mut own = Vec::with_capacity(Prop::ALL.len());
        let ambient = Ambient::default();
        let styling = styling(&ui, &ambient);
        let mut total = 0.0;
        let (allocations, ()) = counted(|| {
            for node in &ui.tree.nodes {
                let from = template.node(node.from);
                template.own(from, false, &Defaults(template), node.item, &mut own);
                for states in (0..=u16::MAX).step_by(257) {
                    let states = States(states);
                    let (mut look, boxed) = styling.resolve(node.kind, node.style, &own, states);
                    if let Some(enter) = sheet.enter(node.style) {
                        styling.shift(enter, &mut look);
                    }
                    sheet.transition(node.style, states, Moved::One(Prop::Offset));
                    sheet.sound(node.style, states, Cue::Focus);
                    total += look.opacity + boxed.gap;
                }
            }
        });
        assert_eq!(allocations, 0);
        assert!(total > 0.0);
    }
}

/// Multi-state style blocks combine states with `&`, outrank fewer-state blocks regardless of
/// single-state priority, tie-break cleanly across declarations and inheritance, and reject
/// duplicate or misspelled headers.
#[test]
fn multi_state_blocks_resolve_order_and_reject_duplicates() {
    let ui = grow(
        "data { a: false; b: false }
         style base {
             opacity: 0.1
             disabled { opacity: 0.2 }
             focus { opacity: 0.3 }
             selected { opacity: 0.4 }
             focus selected { opacity: 0.8 }
             focus a { opacity: 0.7 }
             selected b { opacity: 0.6 }
             a b { opacity: 0.5 }
             b a_other { opacity: 0.9 }
         }
         style child: base {
             selected focus { opacity: 0.95 }
         }
         button b1 { style: base; flag a: {a}; flag b: {b} }
         button b2 { style: child; flag a: {a}; flag b: {b} }",
    );
    let ambient = Ambient::default();
    let s = styling(&ui, &ambient);
    let b1 = ui.tree.nodes[ui.find("b1").expect("b1") as usize].style;
    let b2 = ui.tree.nodes[ui.find("b2").expect("b2") as usize].style;
    let flag_a = ui
        .compiled
        .sheet
        .flags
        .iter()
        .position(|f| &**f == "a")
        .unwrap();
    let flag_b = ui
        .compiled
        .sheet
        .flags
        .iter()
        .position(|f| &**f == "b")
        .unwrap();
    let fa = States::flag(flag_a);
    let fb = States::flag(flag_b);

    let op = |style, states| s.resolve(Kind::Button, style, &[], states).0.opacity;
    assert_eq!(op(b1, States::NONE), 0.1);
    assert_eq!(op(b1, States::FOCUS), 0.3);
    assert_eq!(op(b1, States::SELECTED), 0.4);
    // Two-state `focus selected` beats single-state `disabled`, `focus` and `selected`.
    assert_eq!(op(b1, States::FOCUS | States::SELECTED), 0.8);
    assert_eq!(
        op(b1, States::DISABLED | States::FOCUS | States::SELECTED),
        0.8
    );
    // Same count (2): `focus a` outranks `selected b`, which outranks `a b`.
    assert_eq!(op(b1, States::FOCUS | States::SELECTED | fa | fb), 0.8);
    assert_eq!(op(b1, States::FOCUS | fa | fb), 0.7);
    assert_eq!(op(b1, States::SELECTED | fa | fb), 0.6);
    assert_eq!(op(b1, fa | fb), 0.5);
    // Child's reordered `selected focus` overrides parent's `focus selected`.
    assert_eq!(op(b2, States::FOCUS | States::SELECTED), 0.95);

    // Intra-header duplicate (`focus focus`) and reordered duplicate (`focus selected` +
    // `selected focus`) both report `UI_DUPLICATE_NAME`.
    let mut lib = crate::Library::new();
    let err = lib
        .load(
            "dup.ui",
            "style s { focus focus { opacity: 0.5 } }\nbutton b { style: s }",
            &mut crate::testing::NoFiles,
        )
        .expect_err("intra-header duplicate");
    assert!(
        err.iter()
            .any(|d| d.code == crate::codes::UI_DUPLICATE_NAME)
    );

    let err = lib
        .load(
            "dup2.ui",
            "style s { focus selected { opacity: 0.5 }\nselected focus { opacity: 0.6 } }\n\
             button b { style: s }",
            &mut crate::testing::NoFiles,
        )
        .expect_err("reordered duplicate");
    assert!(
        err.iter()
            .any(|d| d.code == crate::codes::UI_DUPLICATE_NAME)
    );

    // Colon after multi-state header reports syntax error and recovers.
    let err = lib
        .load(
            "colon.ui",
            "style s { focus selected: { opacity: 0.5 } }\nbutton b { style: s }",
            &mut crate::testing::NoFiles,
        )
        .expect_err("colon syntax error");
    assert!(err.iter().any(|d| d.code == crate::codes::UI_SYNTAX));

    // Typo in a multi-state header still diagnoses the typo AND validates the block body.
    let err = lib
        .load(
            "typo.ui",
            "style s { focuz selectd { not_a_prop: 1 } }\nbutton b { style: s }",
            &mut crate::testing::NoFiles,
        )
        .expect_err("typos and bad property");
    assert_eq!(
        err.iter()
            .filter(|d| d.code == crate::codes::UI_BAD_PROPERTY)
            .count(),
        3,
        "{err:?}"
    );
}
