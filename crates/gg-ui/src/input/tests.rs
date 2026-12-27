//! What the player's input does, on trees whose places are put by hand.

use gg_core::math::Vec2;

use crate::allocations::counted;
use crate::host::{By, Edit, Input, Mods, UiEvent, UiValue, Way};
use crate::motion::bench::Bench;
use crate::node::{Dirty, Life, Node, Part, Role, States, Widget};
use crate::ui::{HeldBy, Open, UiInstance, UiState};

/// Every control with a sound for each event.
const SOUNDS: &str = "
style heard { sound.focus: focus; sound.press: press; sound.change: change; sound.back: back
              sound.deny: deny }
";

fn down(way: Way) -> Input<'static> {
    Input::Move { way, repeat: false }
}

fn again(way: Way) -> Input<'static> {
    Input::Move { way, repeat: true }
}

const CONFIRM: Input<'static> = Input::Confirm {
    down: true,
    by: By::Key,
};

const LET_GO: Input<'static> = Input::Confirm {
    down: false,
    by: By::Key,
};

fn click(down: bool) -> Input<'static> {
    Input::Click { down }
}

fn edit(edit: Edit) -> Input<'static> {
    Input::Edit(edit, Mods::default())
}

fn select(edit: Edit) -> Input<'static> {
    Input::Edit(edit, Mods { shift: true })
}

fn focused(name: &str) -> Option<UiEvent> {
    Some(UiEvent::Focused(name.into()))
}

fn pressed(name: &str) -> Option<UiEvent> {
    Some(UiEvent::Pressed(name.into()))
}

fn changed(name: &str, value: UiValue) -> Option<UiEvent> {
    Some(UiEvent::Changed(name.into(), value))
}

fn volume(event: Option<UiEvent>, wanted: f32) {
    match event {
        Some(UiEvent::Changed(name, UiValue::Number(value))) if &*name == "volume" => {
            near(value, wanted);
        }
        other => panic!("expected volume to change to {wanted}, got {other:?}"),
    }
}

fn near(got: f32, wanted: f32) {
    assert!((got - wanted).abs() < 1e-4, "{got}, not {wanted}");
}

impl Bench {
    /// The point `along` the node `name`'s width, halfway down it, where it draws.
    fn on(&self, name: &str, along: f32) -> Vec2 {
        let rect = self.ui.tree.rects[self.node(name) as usize];
        rect.at + rect.size * Vec2::new(along, 0.5)
    }

    fn point(&mut self, at: Vec2) -> Option<UiEvent> {
        self.send(Input::Pointer(Some(at)))
    }

    /// What a click at `at` does: the pointer coming there, the press and the release.
    fn click(&mut self, at: Vec2) -> [Option<UiEvent>; 3] {
        [
            self.point(at),
            self.send(click(true)),
            self.send(click(false)),
        ]
    }
}

/// Four buttons in a column, the third disabled, a row of two along the top, and a panel.
const MENU: &str = "
focus: play
column menu {
    button play \"PLAY\"
    button options
    button credits { disabled: true }
    button quit
}
row hud {
    button left
    stack room
    button right
}
stack corner { fill: #ffffff
    stack inside
}";

fn menu() -> Bench {
    Bench::at(
        MENU,
        &[
            ("menu", [760.0, 350.0, 400.0, 380.0]),
            ("play", [760.0, 350.0, 400.0, 80.0]),
            ("options", [760.0, 450.0, 400.0, 80.0]),
            ("credits", [760.0, 550.0, 400.0, 80.0]),
            ("quit", [760.0, 650.0, 400.0, 80.0]),
            ("hud", [40.0, 20.0, 1840.0, 60.0]),
            ("left", [40.0, 20.0, 100.0, 60.0]),
            ("room", [140.0, 20.0, 1640.0, 60.0]),
            ("right", [1780.0, 20.0, 100.0, 60.0]),
            ("corner", [1770.0, 960.0, 120.0, 90.0]),
            ("inside", [1780.0, 980.0, 100.0, 50.0]),
        ],
    )
}

/// Moves go to the nearest button their way, past a disabled one, those level with the focus first.
/// Tab goes in the file's order and round.
#[test]
fn the_focus_moves_spatially_and_by_tab() {
    let mut menu = menu();
    let tab = |back| Input::Tab { back };
    assert_eq!(menu.focused(), Some("play"), "the file's focus");
    assert_eq!(menu.send(down(Way::Down)), focused("options"));
    assert_eq!(menu.send(down(Way::Down)), focused("quit"));
    assert_eq!(menu.send(down(Way::Down)), None, "the last");
    assert_eq!(menu.send(down(Way::Up)), focused("options"));
    assert_eq!(menu.send(down(Way::Up)), focused("play"));
    // The row's two are equally near, and the first comes first. Then the other, because it's level
    // with it, though the menu is nearer.
    assert_eq!(menu.send(down(Way::Up)), focused("left"));
    assert_eq!(menu.send(down(Way::Right)), focused("right"));
    assert_eq!(menu.send(tab(false)), focused("play"), "round");
    assert_eq!(menu.send(tab(false)), focused("options"));
    assert_eq!(menu.send(tab(false)), focused("quit"));
    assert_eq!(menu.send(tab(true)), focused("options"));
}

/// With no focus, a move or a confirm gives it to the file's node if it can take it, else to the
/// first that can.
#[test]
fn a_move_with_no_focus_gives_it_to_the_first() {
    let mut menu = menu();
    menu.ui.focus = None;
    assert_eq!(menu.send(down(Way::Down)), focused("play"));
    menu.ui.focus = None;
    menu.disable("play", true);
    assert_eq!(menu.send(CONFIRM), focused("options"));
    menu.ui.focus = None;
    assert_eq!(menu.send(Input::Tab { back: true }), focused("right"));
}

/// Right in a column doesn't go to a wider entry below, whose middle is further right.
#[test]
fn a_column_of_uneven_widths_has_nothing_beside_it() {
    let mut menu = Bench::at(
        "focus: a\nbutton a\nbutton b\nbutton c",
        &[
            ("a", [0.0, 0.0, 100.0, 50.0]),
            ("b", [0.0, 60.0, 300.0, 50.0]),
            ("c", [200.0, 120.0, 100.0, 50.0]),
        ],
    );
    assert_eq!(
        menu.send(down(Way::Right)),
        focused("c"),
        "all of it is right"
    );
    menu.ui.focus = Some(menu.node("a"));
    menu.show("c", false);
    assert_eq!(menu.send(down(Way::Right)), None);
    menu.ui.focus = Some(menu.node("b"));
    assert_eq!(menu.send(down(Way::Left)), None, "nor a narrower one");
}

/// A click presses the button it went down on when let go over it. The pointer gives a button the
/// focus as it comes over it.
#[test]
fn a_click_or_a_confirm_presses_a_button_by_its_name() {
    let mut menu = menu();
    let over = menu.on("options", 0.5);
    assert_eq!(menu.point(over), focused("options"));
    assert_eq!(menu.point(over), None, "it has the focus");
    assert_eq!(menu.send(click(true)), None);
    menu.frame(0.016);
    let held = States::PRESS | States::FOCUS | States::HOVER;
    assert!(menu.states("options").has(held));
    assert_eq!(menu.send(click(false)), pressed("options"));
    menu.frame(0.016);
    assert!(!menu.states("options").has(States::PRESS));

    assert_eq!(menu.send(CONFIRM), pressed("options"), "as it goes down");
    menu.frame(0.016);
    assert!(menu.states("options").has(States::PRESS), "held");
    let pad = Input::Confirm {
        down: false,
        by: By::Pad,
    };
    menu.send(pad);
    assert!(menu.ui.held.is_some(), "the pad let go of nothing");
    assert_eq!(menu.send(LET_GO), None);
    assert_eq!(menu.ui.held, None);
    assert_eq!(menu.send(Input::Back), Some(UiEvent::Back));
    assert_eq!(menu.send(Input::Next(-1)), Some(UiEvent::Next(-1)));
    assert_eq!(menu.send(Input::Alt), Some(UiEvent::Alt));
}

/// A press let go off its control does nothing, and no other control takes the focus meanwhile.
#[test]
fn a_press_released_off_its_control_does_nothing() {
    let mut menu = menu();
    let (options, play) = (menu.on("options", 0.5), menu.on("play", 0.5));
    menu.point(options);
    menu.send(click(true));
    assert_eq!(menu.point(play), None);
    menu.frame(0.016);
    assert!(!menu.states("options").has(States::PRESS), "off it");
    assert_eq!(menu.send(click(false)), None);
    assert_eq!((menu.focused(), menu.ui.held), (Some("options"), None));
    menu.send(click(true));
    menu.send(Input::Pointer(None));
    assert_eq!(menu.send(click(false)), None, "outside the view");
}

/// A disabled button takes neither the focus nor a click, which it refuses aloud.
#[test]
fn a_disabled_button_refuses() {
    let text =
        format!("{SOUNDS}button a {{ style: heard }}\nbutton b {{ style: heard; disabled: true }}");
    let places = [
        ("a", [0.0, 0.0, 100.0, 50.0]),
        ("b", [0.0, 60.0, 100.0, 50.0]),
    ];
    let mut bench = Bench::at(&text, &places);
    let at = bench.on("b", 0.5);
    assert_eq!(bench.click(at), [None, None, None]);
    assert_eq!(bench.sounds(), ["deny"]);
    assert_eq!(
        bench.ui.hover,
        Some(bench.node("b")),
        "hovered all the same"
    );
    assert_eq!(bench.focused(), None);
}

/// A column of widgets, and a scroll of six buttons 80 high in 250, which reach 530.
const WIDGETS: &str = "
focus: volume
column options {
    slider volume { step: 0.1; value: 0.5 }
    toggle sound \"SOUND\"
    dropdown difficulty { options: [\"EASY\", \"NORMAL\", \"HARD\"]; choice: 1 }
    field player { hint: \"NAME\"; most: 8 }
    button done \"DONE\"
}
scroll saves {
    button save_0
    button save_1
    button save_2
    button save_3
    button save_4
    button save_5
}";

fn widgets() -> Bench {
    widgets_of(WIDGETS)
}

fn widgets_of(text: &str) -> Bench {
    let mut bench = Bench::at(
        text,
        &[
            ("options", [760.0, 356.0, 400.0, 368.0]),
            ("volume", [760.0, 356.0, 400.0, 48.0]),
            ("sound", [760.0, 424.0, 400.0, 60.0]),
            ("difficulty", [760.0, 504.0, 400.0, 60.0]),
            ("player", [760.0, 584.0, 400.0, 60.0]),
            ("done", [760.0, 664.0, 400.0, 60.0]),
            ("saves", [1620.0, 415.0, 300.0, 250.0]),
            ("save_0", [1620.0, 415.0, 300.0, 80.0]),
            ("save_1", [1620.0, 505.0, 300.0, 80.0]),
            ("save_2", [1620.0, 595.0, 300.0, 80.0]),
            ("save_3", [1620.0, 685.0, 300.0, 80.0]),
            ("save_4", [1620.0, 775.0, 300.0, 80.0]),
            ("save_5", [1620.0, 865.0, 300.0, 80.0]),
        ],
    );
    let track = bench.part("volume", Part::Track, 0);
    bench.put_node(track, [784.0, 378.0, 352.0, 4.0]);
    for part in [Part::Own, Part::Label] {
        let part = bench.part("player", part, 0);
        bench.put_node(part, [784.0, 594.0, 352.0, 40.0]);
    }
    bench.frame(0.0);
    bench
}

/// A slider steps with left and right, held or not, and its ends stop it. A click on its track sets
/// the nearest step, and a drag keeps setting it.
#[test]
fn a_slider_steps_by_moves_and_follows_the_pointer() {
    let mut bench = widgets();
    volume(bench.send(down(Way::Right)), 0.6);
    volume(bench.send(again(Way::Right)), 0.7);
    volume(bench.send(down(Way::Left)), 0.6);
    volume(bench.send(edit(Edit::End)), 1.0);
    assert_eq!(bench.send(down(Way::Right)), None, "its end");
    volume(bench.send(edit(Edit::Home)), 0.0);
    assert_eq!(bench.send(edit(Edit::Home)), None);
    // 73% along is nearest 0.7, a step.
    let at = Vec2::new(784.0 + 352.0 * 0.73, 380.0);
    bench.point(at);
    volume(bench.send(click(true)), 0.7);
    // Past its end and off it, it stays at its end and held.
    let past = at + Vec2::new(400.0, -200.0);
    volume(bench.point(past), 1.0);
    bench.frame(0.016);
    assert!(bench.states("volume").has(States::PRESS), "as it's dragged");
    let held = bench.ui.held.expect("held for the whole drag");
    assert_eq!(
        (held.node, held.by),
        (bench.node("volume"), HeldBy::Pointer)
    );
    assert_eq!(bench.point(past + 1.0), None);
    assert_eq!(bench.send(click(false)), None);
    bench.frame(0.016);
    assert!(!bench.states("volume").has(States::PRESS));
    // A drag ends if the slider is hidden or disabled, as when a page closes.
    for hides in [true, false] {
        bench.point(at);
        bench.send(click(true));
        match hides {
            true => bench.show("volume", false),
            false => bench.disable("volume", true),
        }
        assert_eq!(bench.point(Vec2::new(784.0, 380.0)), None);
        assert_eq!(bench.ui.held, None);
        bench.show("volume", true);
        bench.disable("volume", false);
    }
    assert_eq!(bench.send(down(Way::Down)), focused("sound"));
}

/// Off its steps, which count from `min`, a slider goes to the next one either way. Past the last,
/// moves and a drag both reach `max`.
#[test]
fn a_slider_steps_to_its_points_and_reaches_its_ends() {
    let text = WIDGETS.replace(
        "step: 0.1; value: 0.5",
        "min: 2; max: 4; step: 0.6; value: 4",
    );
    let mut bench = widgets_of(&text);
    for (way, wanted) in [
        (Way::Left, 3.8),
        (Way::Left, 3.2),
        (Way::Right, 3.8),
        (Way::Right, 4.0),
    ] {
        volume(bench.send(down(way)), wanted);
    }
    assert_eq!(bench.send(down(Way::Right)), None);
    let along = |share: f32| Vec2::new(784.0 + 352.0 * share, 380.0);
    bench.point(along(0.0));
    volume(bench.send(click(true)), 2.0);
    for (share, wanted) in [(0.5, 3.2), (0.97, 4.0), (0.92, 3.8), (1.0, 4.0)] {
        volume(bench.point(along(share)), wanted);
    }
    assert_eq!(bench.send(click(false)), None);
    volume(bench.send(edit(Edit::Home)), 2.0);
    volume(bench.send(edit(Edit::End)), 4.0);
}

/// A click on the label of a slider's row only gives it the focus.
#[test]
fn a_click_beside_a_slider_s_track_sets_nothing() {
    let mut bench = widgets();
    let track = bench.part("volume", Part::Track, 0);
    bench.put_node(track, [960.0, 378.0, 176.0, 4.0]);
    bench.send(down(Way::Down));
    bench.frame(0.0);
    let label = bench.on("volume", 0.1);
    assert_eq!(bench.click(label), [focused("volume"), None, None]);
    assert_eq!(*bench.widget("volume"), {
        Widget::Slider {
            min: 0.0,
            max: 1.0,
            step: 0.1,
            value: 0.5,
            by_code: false,
        }
    });
}

/// A toggle turns by a confirm and by a click let go over it.
///
/// Left and right move the focus as a button's do. With nothing that way, they turn it the way its
/// knob goes.
#[test]
fn a_toggle_turns_by_a_press_a_click_or_toward_its_side() {
    let mut bench = widgets();
    bench.send(down(Way::Down));
    let on = |on| changed("sound", UiValue::On(on));
    assert_eq!(bench.send(CONFIRM), on(true));
    bench.frame(0.016);
    assert!(bench.states("sound").has(States::PRESS | States::ON));
    bench.send(LET_GO);
    assert_eq!(bench.send(CONFIRM), on(false));
    let at = bench.on("sound", 0.5);
    assert_eq!(bench.click(at), [None, None, on(true)]);
    bench.send(click(true));
    let off = bench.on("done", 0.5);
    bench.point(off);
    assert_eq!(bench.send(click(false)), None, "let go off it");
    assert_eq!(
        bench.send(down(Way::Right)),
        focused("save_0"),
        "level with it"
    );

    bench.send(down(Way::Left));
    bench.show("saves", false);
    bench.ui.focus = Some(bench.node("sound"));
    assert_eq!(bench.send(down(Way::Right)), None, "on already");
    assert_eq!(bench.send(down(Way::Left)), on(false));
    assert_eq!(bench.send(again(Way::Right)), None, "a hold turns nothing");
    assert_eq!(bench.send(down(Way::Right)), on(true));
}

/// A control past a toggle's end but not level with it, as a page's corner has, doesn't take the
/// focus from it. A toggle that's that way already refuses.
#[test]
fn a_toggle_turns_though_a_control_is_far_up_at_its_side() {
    let text = format!(
        "{SOUNDS}focus: t\nbutton corner {{ style: heard }}\ntoggle t {{ style: heard }}\n\
         button below {{ style: heard }}"
    );
    let rects = [
        ("corner", [900.0, 0.0, 60.0, 60.0]),
        ("t", [0.0, 200.0, 800.0, 60.0]),
        ("below", [0.0, 300.0, 800.0, 60.0]),
    ];
    let mut bench = Bench::at(&text, &rects);
    let on = |on| changed("t", UiValue::On(on));
    assert_eq!(bench.send(down(Way::Right)), on(true));
    assert_eq!(bench.send(down(Way::Right)), None);
    assert_eq!(bench.sounds(), ["change", "deny"]);
    assert_eq!(bench.send(down(Way::Left)), on(false));
    assert_eq!(bench.send(down(Way::Down)), focused("below"));
    assert_eq!(bench.send(down(Way::Right)), focused("corner"), "a button");
}

/// A stepper's fresh press and its confirm go round its options. A held way stops at the end.
#[test]
fn a_stepper_goes_round_by_a_fresh_press_and_stops_by_a_held_one() {
    let text = format!(
        "{SOUNDS}focus: s\nstepper s {{ style: heard; options: [\"A\", \"B\", \"C\"]; choice: 1 }}"
    );
    let mut bench = Bench::at(&text, &[("s", [0.0, 0.0, 400.0, 60.0])]);
    let to = |choice| changed("s", UiValue::Choice(choice));
    assert_eq!(bench.send(down(Way::Right)), to(2));
    assert_eq!(bench.send(again(Way::Right)), None, "held at its end");
    assert_eq!(bench.sounds(), ["change", "deny"]);
    assert_eq!(bench.ui.input.repeating.map(|held| held.way), None, "once");
    assert_eq!(bench.send(down(Way::Right)), to(0), "round");
    assert_eq!(bench.send(down(Way::Left)), to(2));
    assert_eq!(bench.send(CONFIRM), to(0));
    // Its arrows and its value take clicks, and the rest of its row only gives it the focus.
    for (part, nth, x) in [
        (Part::Arrow, 0, 200.0),
        (Part::Value, 0, 250.0),
        (Part::Arrow, 1, 360.0),
    ] {
        let node = bench.part("s", part, nth);
        bench.put_node(node, [x, 10.0, 20.0, 40.0]);
    }
    bench.frame(0.0);
    let at = |x| Vec2::new(x, 30.0);
    assert_eq!(bench.click(at(210.0))[2], to(2));
    assert_eq!(bench.click(at(260.0))[2], to(0));
    assert_eq!(bench.click(at(370.0))[2], to(1));
    assert_eq!(bench.click(at(50.0))[2], None);
}

/// A step of a widget whose value is code's is heard as code answers it: as a change if the widget
/// shows another value, and as a refusal if it doesn't.
#[test]
fn a_step_for_code_is_heard_by_its_answer() {
    let text = format!(
        "{SOUNDS}focus: s
         slider s {{ style: heard; value: 0.5; adjust: code }}
         stepper t {{ style: heard; text: \"High\" }}"
    );
    let places = [
        ("s", [0.0, 0.0, 400.0, 60.0]),
        ("t", [0.0, 70.0, 400.0, 60.0]),
    ];
    let mut bench = Bench::at(&text, &places);
    let stepped = |name: &str, by, repeat| {
        let name = name.into();
        Some(UiEvent::Stepped { name, by, repeat })
    };
    let answer = |bench: &mut Bench, to: f32| {
        if let Widget::Slider { value, .. } = bench.widget("s") {
            *value = to;
        }
    };
    assert_eq!(bench.send(down(Way::Right)), stepped("s", 1, false));
    assert_eq!(bench.sounds(), [""; 0], "not yet");
    answer(&mut bench, 0.6);
    bench.frame(0.016);
    assert_eq!(bench.sounds(), ["change"]);
    assert_eq!(bench.send(again(Way::Right)), stepped("s", 1, true));
    bench.frame(0.016);
    assert_eq!(bench.sounds(), [""; 0], "code may answer a frame late");
    bench.frame(0.016);
    assert_eq!(bench.sounds(), ["deny"]);
    assert!(
        bench.ui.input.repeating.is_none(),
        "a held way asks no more"
    );
    bench.run(0.5, 60);
    assert_eq!(bench.sounds(), [""; 0], "once");
    // Frames so slow that the way is due before code's time is up.
    bench.send(down(Way::Left));
    bench.frame(0.05);
    assert_eq!(bench.send(again(Way::Left)), None);
    bench.run(0.5, 60);
    assert_eq!(bench.sounds(), ["deny"]);

    bench.send(down(Way::Down));
    bench.sounds();
    assert_eq!(bench.send(CONFIRM), stepped("t", 1, false));
    let value = bench.part("t", Part::Value, 0);
    crate::tree::put_text(&mut bench.ui, value, "Low");
    bench.frame(0.016);
    assert_eq!(bench.sounds(), ["change"]);
}

/// Makes the options of the drop-down that's open, each 60 high from `top`.
fn open_options(bench: &mut Bench, top: f32) {
    bench.build();
    let nodes = &bench.ui.tree.nodes;
    let options = (0..nodes.len() as u32).rev();
    let options = options.take_while(|&at| nodes[at as usize].role != Role::Part(Part::Options, 0));
    let options: Vec<u32> = options.collect();
    let count = options.len() as f32;
    for (nth, option) in options.iter().rev().enumerate() {
        bench.put_node(*option, [760.0, top + 60.0 * nth as f32, 400.0, 60.0]);
    }
    if let Some(first) = options.last() {
        bench.put_node(first - 1, [760.0, top, 400.0, 60.0 * count]);
    }
    bench.frame(0.016);
}

/// Left and right step a drop-down within its options. A confirm or a click opens them, and then
/// they take every input: moves light one, a confirm or a click over it chooses, and back or a
/// click outside closes them as they were.
#[test]
fn a_dropdown_steps_and_chooses_from_its_options() {
    let text = WIDGETS.replace("focus: volume", "focus: difficulty");
    let mut bench = widgets_of(&text);
    let to = |choice| changed("difficulty", UiValue::Choice(choice));
    assert_eq!(bench.send(down(Way::Right)), to(2));
    assert_eq!(bench.send(down(Way::Right)), None, "its last");
    assert_eq!(bench.send(down(Way::Left)), to(1));
    assert_eq!(bench.send(CONFIRM), None);
    let open = Open {
        node: bench.node("difficulty"),
        lit: 1,
        held: false,
    };
    assert_eq!(bench.ui.open, Some(open));
    assert!(bench.ui.stale, "its options are to be made");
    bench.frame(0.016);
    assert!(bench.states("difficulty").has(States::PRESS), "open");
    let lit = |bench: &Bench| bench.ui.open.map(|open| open.lit);
    assert_eq!(bench.send(down(Way::Up)), None);
    assert_eq!(lit(&bench), Some(0), "and the focus stays");
    bench.ui.stale = false;
    assert_eq!(bench.send(CONFIRM), to(0));
    assert_eq!((bench.ui.open, bench.ui.stale), (None, true));
    bench.send(CONFIRM);
    bench.send(down(Way::Down));
    assert_eq!(lit(&bench), Some(1));
    assert_eq!(bench.send(Input::Back), None, "it only closes");
    assert_eq!(bench.ui.open, None);

    let over = bench.on("difficulty", 0.5);
    assert_eq!(bench.click(over), [None, None, None]);
    assert_eq!(lit(&bench), Some(0), "a click opens it");
    // Above it, where layout puts them near the view's end.
    open_options(&mut bench, 300.0);
    let states = |bench: &Bench, nth| {
        let nodes = &bench.ui.tree.nodes;
        let is = |node: &&Node| node.role == Role::Part(Part::Option, nth);
        nodes.iter().find(is).expect("an option").states
    };
    let hard = Vec2::new(900.0, 450.0);
    bench.point(hard);
    assert_eq!(lit(&bench), Some(2), "under the pointer");
    bench.frame(0.016);
    let marks = [0, 1, 2].map(|nth| {
        let states = states(&bench, nth);
        [states.has(States::FOCUS), states.has(States::SELECTED)]
    });
    assert_eq!(marks, [[false, true], [false; 2], [true, false]]);
    assert_eq!(bench.ui.hover, None, "what's under the options");
    bench.send(click(true));
    assert_eq!(bench.send(click(false)), to(2));
    bench.send(CONFIRM);
    // The wheel lights the next at each line of 60 units, up to the first and the last.
    for (by, wanted) in [(-50.0, 2), (-20.0, 1), (-1e9, 0), (f32::NAN, 0), (130.0, 2)] {
        bench.send(Input::Wheel(Vec2::new(0.0, by)));
        assert_eq!(lit(&bench), Some(wanted), "{by}");
    }
    bench.point(Vec2::new(100.0, 100.0));
    assert_eq!(bench.send(click(true)), None);
    assert_eq!(bench.ui.open, None, "a click outside closes it");
    bench.send(CONFIRM);
    let next = bench.send(Input::Tab { back: false });
    assert_eq!((next, bench.ui.open), (focused("player"), None));
}

/// Hiding or disabling a drop-down closes it. The next input goes to the rest, and it takes no more
/// from what's below.
#[test]
fn an_open_dropdown_closes_as_it_is_hidden_or_disabled() {
    let text = WIDGETS.replace("focus: volume", "focus: difficulty");
    for hides in [true, false] {
        let mut bench = widgets_of(&text);
        bench.send(CONFIRM);
        let far = Vec2::new(100.0, 100.0);
        bench.point(far);
        assert!(super::takes(&bench.ui, &click(true)) && super::pointer_over(&bench.ui, far));
        assert!(super::takes(&bench.ui, &Input::Wheel(Vec2::Y)));
        match hides {
            true => bench.show("difficulty", false),
            false => bench.disable("difficulty", true),
        }
        assert!(!super::takes(&bench.ui, &click(true)) && !super::pointer_over(&bench.ui, far));
        assert_eq!(bench.send(Input::Back), Some(UiEvent::Back));
        assert_eq!(bench.ui.open, None);
    }
}

fn typed(text: &str) -> Option<UiEvent> {
    changed("player", UiValue::Text(text.to_owned()))
}

fn editing() -> Bench {
    let mut bench = widgets();
    let over = bench.on("player", 0.5);
    assert_eq!(bench.click(over), [None, focused("player"), None]);
    bench
}

fn caret(bench: &mut Bench) -> (u32, u32) {
    match bench.widget("player") {
        Widget::Field { caret, from, .. } => (*from, *caret),
        other => panic!("a field: {other:?}"),
    }
}

/// A text field takes the focus by a click, not by the pointer, and what's typed goes at its caret.
#[test]
fn a_text_field_takes_typed_text_at_its_caret() {
    let mut bench = widgets();
    let over = bench.on("player", 0.9);
    assert_eq!(bench.click(over), [None, focused("player"), None]);
    let done = bench.on("done", 0.5);
    assert_eq!(bench.point(done), None, "it keeps the focus");
    assert_eq!(bench.send(Input::Typed("ab")), typed("ab"));
    assert_eq!(
        bench.send(Input::Typed("\u{8}")),
        None,
        "no control character"
    );
    assert_eq!(bench.send(Input::Typed(" ")), typed("ab "));
    assert_eq!(
        bench.send(Input::Typed("cdefgh")),
        typed("ab cdefg"),
        "8 at most"
    );
    assert_eq!(bench.send(Input::Typed("i")), None, "full");
    bench.send(edit(Edit::Home));
    bench.send(edit(Edit::Right));
    assert_eq!(bench.send(edit(Edit::Delete)), typed("a cdefg"));
    assert_eq!(bench.send(edit(Edit::Backspace)), typed(" cdefg"));
    assert_eq!(bench.send(edit(Edit::Backspace)), None, "at its start");
    bench.send(select(Edit::Right));
    bench.send(select(Edit::End));
    assert_eq!(caret(&mut bench), (0, 6));
    assert_eq!(
        bench.send(Input::Typed("é")),
        typed("é"),
        "over the selection"
    );
    assert_eq!(caret(&mut bench), (2, 2), "after its two bytes");
    bench.send(Input::Typed("xy"));
    bench.send(edit(Edit::All));
    assert_eq!(bench.send(edit(Edit::Backspace)), typed(""));
    assert_eq!(bench.send(CONFIRM), pressed("player"));
    assert_eq!(bench.send(down(Way::Down)), focused("done"));
    assert_eq!(bench.send(Input::Typed("z")), None, "no focus");
    assert_eq!(bench.send(edit(Edit::Left)), None);
}

/// In a field whose text runs right to left, Left goes on through the text and Right goes back, as
/// the caret moves on the screen.
#[test]
fn arrows_move_a_right_to_left_fields_caret_as_it_shows() {
    let mut bench = editing();
    bench.send(Input::Typed("\u{5d0}\u{5d1}\u{5d2}"));
    // As layout measures it: the bench lays nothing out.
    let label = bench.part("player", Part::Label, 0);
    bench.ui.tree.measured[label as usize].rtl = true;
    bench.send(edit(Edit::Home));
    bench.send(edit(Edit::Left));
    assert_eq!(
        caret(&mut bench),
        (2, 2),
        "on, past its first letter's two bytes"
    );
    bench.send(edit(Edit::Right));
    assert_eq!(caret(&mut bench), (0, 0), "back");
    bench.send(select(Edit::Left));
    bench.send(select(Edit::Left));
    assert_eq!(caret(&mut bench), (0, 4));
}

/// A click puts the caret at the nearest character, and a drag selects to the pointer. The test's
/// letters are half an em of 28 units, so 14 wide.
#[test]
fn the_pointer_puts_the_caret_and_selects() {
    let mut bench = editing();
    bench.send(Input::Typed("abcdef"));
    let at = |letters: f32| Vec2::new(784.0 + 14.0 * letters, 614.0);
    bench.point(at(2.2));
    bench.send(click(true));
    assert_eq!(caret(&mut bench), (2, 2));
    bench.frame(0.0);
    bench.point(at(4.9));
    assert_eq!(caret(&mut bench), (2, 5));
    assert!(bench.ui.dirty.has(Dirty::LAYOUT), "layout puts the caret");
    bench.point(at(-9.0));
    assert_eq!(caret(&mut bench), (2, 0));
    bench.send(click(false));
    bench.point(at(3.0));
    assert_eq!(caret(&mut bench), (2, 0), "let go");
    let label = bench.part("player", Part::Label, 0);
    bench.put_node(label, [784.0 - 28.0, 594.0, 352.0, 40.0]);
    bench.frame(0.0);
    bench.send(click(true));
    assert_eq!(
        caret(&mut bench),
        (5, 5),
        "its text scrolled two letters on, or put elsewhere"
    );
}

/// A field takes a paste's first line without its control characters, up to its limit, and gives
/// what's copied or cut.
#[test]
fn a_text_field_pastes_at_its_caret_and_copies_its_selection() {
    let mut bench = editing();
    assert_eq!(bench.send(Input::Paste("ab\tc\r\nsecond")), typed("abc"));
    bench.send(select(Edit::Home));
    assert_eq!(bench.send(Input::Paste("0123456789")), typed("01234567"));
    bench.send(edit(Edit::Home));
    bench.send(down(Way::Right));
    bench.send(again(Way::Right));
    for _ in 0..3 {
        bench.send(select(Edit::Right));
    }
    assert_eq!(bench.send(edit(Edit::Copy)), None);
    assert_eq!(bench.ui.copied.take().as_deref(), Some("234"));
    assert_eq!(bench.send(edit(Edit::Cut)), typed("01567"));
    assert_eq!(bench.ui.copied.take().as_deref(), Some("234"));
    assert_eq!(bench.send(edit(Edit::Copy)), None);
    assert_eq!(bench.send(edit(Edit::Cut)), None);
    assert_eq!(bench.ui.copied, None, "nothing selected");
    // Three characters fit at the cut. The caret counts their bytes, before the suffix.
    assert_eq!(bench.send(Input::Paste("é日ab")), typed("01é日a567"));
    assert_eq!(caret(&mut bench), (8, 8));
}

#[test]
fn a_field_counts_the_letters_after_case_conversion() {
    let mut bench = widgets_of(&WIDGETS.replace("most: 8", "most: 3; text.case: upper"));
    let over = bench.on("player", 0.5);
    bench.click(over);
    assert_eq!(bench.send(Input::Paste("aßb")), typed("ASS"));
    bench.send(edit(Edit::Backspace));
    assert_eq!(bench.send(Input::Typed("ß")), None);
    assert_eq!(bench.send(Input::Typed("c")), typed("ASC"));
}

/// No edit splits a character, however many bytes it has, and a limit cuts none in half. A caret
/// that new text leaves behind is put back in it.
#[test]
fn editing_keeps_to_characters_of_many_bytes() {
    let mut bench = editing();
    let accent = "e\u{301}";
    let flag = "\u{1f1eb}\u{1f1f7}";
    let text = format!("日{accent}{flag}");
    assert_eq!(bench.send(Input::Typed(&text)), typed(&text));
    for stop in [6, 3, 0, 0] {
        bench.send(edit(Edit::Left));
        assert_eq!(caret(&mut bench), (stop, stop));
    }
    for stop in [3, 6, 14, 14] {
        bench.send(edit(Edit::Right));
        assert_eq!(caret(&mut bench), (stop, stop));
    }
    // Five of its eight characters are used, so the flag's second half doesn't fit, nor its first.
    assert_eq!(bench.send(Input::Typed("ab")), typed(&format!("{text}ab")));
    assert_eq!(bench.send(Input::Typed(flag)), None);
    bench.send(edit(Edit::Backspace));
    bench.send(edit(Edit::Backspace));
    assert_eq!(
        bench.send(edit(Edit::Backspace)),
        typed(&format!("日{accent}"))
    );
    assert_eq!(bench.send(edit(Edit::Backspace)), typed("日"));
    bench.send(Input::Typed("本語"));
    let label = bench.part("player", Part::Label, 0);
    for shorter in ["日é", "", "a"] {
        crate::tree::put_text(&mut bench.ui, label, shorter);
        bench.send(edit(Edit::Right));
        bench.send(select(Edit::Left));
    }
    assert_eq!(
        bench.send(Input::Typed("b")),
        typed("b"),
        "over the `a` selected"
    );
}

/// A text field takes keys and text until Back or a click outside lets go of the focus.
/// A pad's button still reaches what's below.
#[test]
fn a_text_field_takes_keys_until_back_or_a_click_outside() {
    let mut bench = widgets();
    let field = bench.on("player", 0.5);
    let nothing = Vec2::new(200.0, 900.0);
    let keys = [
        down(Way::Left),
        CONFIRM,
        Input::Typed("w"),
        Input::Paste("word"),
        edit(Edit::Backspace),
        Input::Alt,
        Input::Back,
    ];
    let pad = Input::Confirm {
        down: true,
        by: By::Pad,
    };
    let check = |bench: &Bench, typing| {
        assert_eq!(super::typing(&bench.ui).is_some(), typing);
        for key in &keys {
            assert_eq!(super::takes(&bench.ui, key), typing, "{key:?}");
        }
        assert!(!super::takes(&bench.ui, &pad));
    };
    check(&bench, false);
    for back in [true, false] {
        bench.click(field);
        check(&bench, true);
        if back {
            assert_eq!(bench.send(Input::Back), None, "it only lets go");
        } else {
            assert_eq!(bench.click(nothing), [None, None, None]);
        }
        bench.frame(0.0);
        check(&bench, false);
        assert_eq!(bench.focused(), None);
        assert_eq!(bench.send(Input::Back), Some(UiEvent::Back));
    }
    assert_eq!(bench.send(down(Way::Down)), focused("volume"));
    let done = bench.on("done", 0.5);
    bench.click(nothing);
    assert_eq!(bench.focused(), Some("volume"), "a button keeps it");
    assert!(bench.click(done).contains(&focused("done")));
}

/// The mouse is kept from what's below over a button, a widget or a scroll, disabled or not, and
/// while it holds one. Not over a panel.
#[test]
fn the_mouse_over_a_control_or_a_scroll_is_taken() {
    let mut menu = menu();
    let takes = |bench: &mut Bench, input: Input<'_>, at: Vec2| {
        bench.ui.pointer = Some(at);
        super::takes(&bench.ui, &input)
    };
    for name in ["play", "credits", "left"] {
        let at = menu.on(name, 0.5);
        assert!(takes(&mut menu, click(true), at), "{name}");
        assert!(takes(&mut menu, click(false), at), "{name}");
        assert!(super::pointer_over(&menu.ui, at), "{name}");
    }
    for name in ["room", "inside", "corner"] {
        let at = menu.on(name, 0.5);
        assert!(!takes(&mut menu, click(true), at), "{name}");
        assert!(!takes(&mut menu, Input::Wheel(Vec2::Y), at), "{name}");
    }
    let (play, room) = (menu.on("play", 0.5), menu.on("room", 0.5));
    menu.point(play);
    menu.send(click(true));
    assert!(takes(&mut menu, click(false), room), "held");
    menu.send(click(false));
    assert!(!takes(&mut menu, click(false), room), "let go");
    let mut bench = widgets();
    let saves = bench.on("saves", 0.5);
    assert!(takes(&mut bench, Input::Wheel(Vec2::Y), saves));
}

fn scrolled(bench: &mut Bench, name: &str) -> (f32, f32) {
    match bench.widget(name) {
        Widget::Scroll { at, to, .. } => (*at, *to),
        other => panic!("a scroll: {other:?}"),
    }
}

/// The wheel scrolls no further than the children reach. A move scrolls its control into view, and
/// the pointer doesn't. A hidden scroll keeps its place.
#[test]
fn a_scroll_goes_by_the_wheel_and_to_the_focus() {
    let mut bench = widgets();
    bench.point(Vec2::new(1700.0, 500.0));
    let wheel = |y| Input::Wheel(Vec2::new(0.0, y));
    assert_eq!(bench.send(wheel(120.0)), None);
    assert_eq!(scrolled(&mut bench, "saves"), (0.0, 120.0), "on its way");
    bench.run(1.0, 60);
    assert_eq!(scrolled(&mut bench, "saves"), (120.0, 120.0));
    bench.send(wheel(600.0));
    bench.run(1.0, 60);
    assert_eq!(
        scrolled(&mut bench, "saves").0,
        280.0,
        "as far as they reach"
    );
    bench.show("saves", false);
    bench.run(0.1, 60);
    bench.show("saves", true);
    bench.run(0.1, 60);
    assert_eq!(scrolled(&mut bench, "saves").0, 280.0);
    // Scrolled out, a button takes no click.
    let hidden = bench.on("save_0", 0.5);
    assert_eq!(bench.click(hidden), [None, None, None]);
    bench.point(Vec2::new(1700.0, 500.0));
    bench.send(wheel(-9000.0));
    bench.run(1.0, 60);
    assert_eq!(bench.point(Vec2::new(1700.0, 660.0)), focused("save_2"));
    assert_eq!(scrolled(&mut bench, "saves").1, 0.0, "half out of view");
    // Whole at its bottom: 250 high, from 270 to 350.
    assert_eq!(bench.send(down(Way::Down)), focused("save_3"));
    assert_eq!(scrolled(&mut bench, "saves").1, 100.0);
    // Faster than it scrolls, moves still go one at a time.
    assert_eq!(bench.send(down(Way::Down)), focused("save_4"));
    assert_eq!(bench.send(down(Way::Down)), focused("save_5"));
    assert_eq!(scrolled(&mut bench, "saves").1, 280.0);
    for name in ["save_4", "save_3", "save_2", "save_1", "save_0"] {
        assert_eq!(bench.send(down(Way::Up)), focused(name));
    }
    assert_eq!(scrolled(&mut bench, "saves").1, 0.0);
}

/// A focused row stays clear of the edge its scroll fades at, but for the first and the last.
#[test]
fn a_move_keeps_clear_of_a_scroll_s_fading_edges() {
    let text = WIDGETS.replace("scroll saves {", "scroll saves { fade: 40");
    let mut bench = widgets_of(&text);
    bench.ui.focus = Some(bench.node("save_0"));
    let to = [0.0, 50.0, 140.0, 230.0, 280.0];
    for (name, to) in ["save_1", "save_2", "save_3", "save_4", "save_5"]
        .into_iter()
        .zip(to)
    {
        assert_eq!(bench.send(down(Way::Down)), focused(name));
        assert_eq!(scrolled(&mut bench, "saves").1, to, "{name}");
    }
}

/// Page keys scroll what the focus is in, or the only scroll there is. A bar is dragged.
#[test]
fn a_scroll_pages_and_is_dragged_by_its_bar() {
    let mut bench = widgets();
    bench.send(Input::Page(100.0));
    assert_eq!(scrolled(&mut bench, "saves").1, 100.0, "the only one");
    bench.ui.focus = Some(bench.node("save_0"));
    bench.send(Input::Page(-40.0));
    bench.send(Input::Page(f32::NAN));
    assert_eq!(scrolled(&mut bench, "saves").1, 60.0);
    bench.run(1.0, 60);
    let bar = bench.part("saves", Part::Bar, 0);
    // Its test places it in the view, where a bar is, though scrolls move what they hold.
    bench.put_node(bar, [1910.0, 475.0, 6.0, 125.0]);
    bench.frame(0.0);
    bench.point(Vec2::new(1906.0, 470.0));
    assert_eq!(bench.send(click(true)), None, "just beside it");
    bench.point(Vec2::new(1800.0, 470.0 + 25.0));
    // 125 units of its way are 280 of the scroll's.
    let (at, to) = scrolled(&mut bench, "saves");
    near(at, 60.0 + 25.0 / 125.0 * 280.0);
    assert_eq!(at, to, "under the pointer at once");
    bench.frame(0.016);
    near(scrolled(&mut bench, "saves").0, at);
    bench.point(Vec2::new(1800.0, 9000.0));
    assert_eq!(scrolled(&mut bench, "saves").1, 280.0);
    bench.send(click(false));
    bench.point(Vec2::new(1800.0, 470.0));
    assert_eq!(scrolled(&mut bench, "saves").1, 280.0, "let go");
}

/// The wheel goes on to the scroll around one that's at its end, and takes one across if that's all
/// there is.
#[test]
fn the_wheel_goes_to_the_scroll_that_can_go() {
    let text = "scroll outer { scroll inner { stack a }\nscroll wide { axis: across; stack b } }";
    let mut bench = Bench::at(
        text,
        &[
            ("outer", [0.0, 0.0, 200.0, 200.0]),
            ("inner", [0.0, 0.0, 200.0, 100.0]),
            ("a", [0.0, 0.0, 200.0, 130.0]),
            ("wide", [0.0, 100.0, 200.0, 150.0]),
            ("b", [0.0, 100.0, 260.0, 150.0]),
        ],
    );
    bench.point(Vec2::new(50.0, 50.0));
    for wanted in [(30.0, 0.0), (30.0, 50.0)] {
        bench.send(Input::Wheel(Vec2::new(0.0, 90.0)));
        let got = (
            scrolled(&mut bench, "inner").1,
            scrolled(&mut bench, "outer").1,
        );
        assert_eq!(got, wanted);
    }
    bench.point(Vec2::new(50.0, 150.0));
    bench.send(Input::Wheel(Vec2::new(0.0, 90.0)));
    assert_eq!(
        scrolled(&mut bench, "wide").1,
        60.0,
        "the outer is at its end"
    );
}

/// A backing, two buttons, and a veil over all of `a` and part of `b`, with a button of its own.
const COVER: &str = "
focus: again
stack backing { fill: #000000 }
row hand {
    button a
    button b
}
stack veil { fill: #000000
    button again
}";

fn cover(text: &str) -> Bench {
    Bench::at(
        text,
        &[
            ("backing", [460.0, 340.0, 1000.0, 400.0]),
            ("hand", [750.0, 490.0, 420.0, 100.0]),
            ("a", [750.0, 490.0, 200.0, 100.0]),
            ("b", [970.0, 490.0, 200.0, 100.0]),
            ("veil", [0.0, 0.0, 1070.0, 1080.0]),
            ("again", [435.0, 510.0, 200.0, 60.0]),
        ],
    )
}

/// A panel, which is a container with a fill, keeps the pointer from what's drawn before it.
#[test]
fn a_panel_drawn_over_a_button_takes_the_pointer_there() {
    let mut bench = cover(COVER);
    let (a, edge, bare) = (bench.on("a", 0.5), bench.on("b", 0.2), bench.on("b", 0.9));
    assert_eq!(bench.click(a), [None, None, None], "covered whole");
    assert_eq!(bench.click(edge), [None, None, None], "covered in part");
    assert_eq!(bench.ui.hover, None);
    assert_eq!(bench.click(bare), [focused("b"), None, pressed("b")]);
    let again = bench.on("again", 0.5);
    assert_eq!(
        bench.click(again),
        [focused("again"), None, pressed("again")]
    );
    // What the veil keeps from `a` it keeps from what's below too.
    assert!(super::pointer_over(&bench.ui, a));
    assert!(
        !super::pointer_over(&bench.ui, Vec2::new(500.0, 100.0)),
        "a veil alone"
    );
    bench.show("veil", false);
    assert_eq!(bench.click(a), [focused("a"), None, pressed("a")]);
    // One that can't be seen covers nothing, nor does a text.
    let mut bench = cover(&COVER.replace("stack veil { fill: #000000", "stack veil { opacity: 0"));
    assert_eq!(bench.click(a), [focused("a"), None, pressed("a")]);
    let mut bench = cover(&COVER.replace("stack veil { fill: #000000", "stack veil {"));
    assert_eq!(bench.click(a), [focused("a"), None, pressed("a")]);
}

/// Moves, Tab and the file's focus pass a button that a panel covers whole. One it has stays.
#[test]
fn focus_moves_skip_a_button_a_panel_wholly_covers() {
    let mut bench = cover(COVER);
    let tab = |back| Input::Tab { back };
    assert_eq!(bench.send(tab(false)), focused("b"), "past a");
    assert_eq!(bench.send(tab(false)), focused("again"));
    assert_eq!(bench.send(tab(true)), focused("b"));
    assert_eq!(bench.send(down(Way::Left)), focused("again"));
    assert_eq!(bench.send(down(Way::Right)), focused("b"));
    let mut bench = cover(&COVER.replace("focus: again", "focus: a"));
    assert_eq!(bench.focused(), Some("a"), "the file says so");
    bench.ui.focus = None;
    assert_eq!(bench.send(down(Way::Down)), focused("b"));
    bench.show("veil", false);
    assert_eq!(bench.send(tab(true)), focused("a"));
}

/// The rows of a scroll may be panels: none covers the scroll, nor a row that has yet to be
/// scrolled to.
#[test]
fn panels_in_a_scroll_cover_neither_it_nor_each_other() {
    let rows: String = (0..6)
        .map(|row| format!("stack row_{row} {{ fill: #ffffff; button b_{row} }}\n"))
        .collect();
    let text = format!("focus: b_0\nscroll rows {{ {rows} }}");
    let mut bench = Bench::new(&text);
    bench.put(&[("rows", [0.0, 0.0, 300.0, 200.0])]);
    for row in 0..6 {
        let place = [0.0, 100.0 * row as f32, 300.0, 100.0];
        bench.put(&[(&format!("row_{row}"), place), (&format!("b_{row}"), place)]);
    }
    bench.frame(0.0);
    bench.point(Vec2::new(50.0, 50.0));
    bench.send(Input::Wheel(Vec2::new(0.0, 60.0)));
    assert_eq!(scrolled(&mut bench, "rows").1, 60.0);
    for row in 1..6 {
        assert_eq!(bench.send(down(Way::Down)), focused(&format!("b_{row}")));
    }
}

/// What's hovered goes with the pointer, and with what moves under it. It's the state `hover` only
/// while the pointer was used last.
#[test]
fn hover_goes_with_the_pointer() {
    let mut bench = cover(COVER);
    let bare = bench.on("b", 0.9);
    bench.point(bare);
    bench.disable("b", true);
    bench.frame(0.016);
    assert_eq!(bench.ui.hover, Some(bench.node("b")), "disabled too");
    assert!(bench.states("b").has(States::HOVER));
    bench.disable("b", false);
    bench.send(down(Way::Left));
    bench.frame(0.016);
    assert_eq!(bench.ui.hover, Some(bench.node("b")));
    assert!(!bench.states("b").has(States::HOVER), "keys were used last");
    assert_eq!(bench.point(bare), None, "it didn't move");
    assert_eq!(bench.focused(), Some("again"));
    assert_eq!(bench.point(bare + 1.0), focused("b"));
    bench.put(&[("b", [0.0, 0.0, 10.0, 10.0])]);
    bench.frame(0.016);
    bench.frame(0.016);
    assert_eq!(bench.ui.hover, None, "it went from under the pointer");
    bench.send(Input::Pointer(Some(Vec2::NAN)));
    assert_eq!(bench.ui.pointer, None);
}

/// A way that's held is due after 0.35 s, then every 0.09 s, quickening to 0.045 s over a second.
#[test]
fn a_held_way_repeats_and_quickens() {
    for rate in [60, 240, 1000] {
        let mut menu = menu();
        menu.send(down(Way::Down));
        let dt = 1.0 / rate as f32;
        let mut due = Vec::new();
        for step in 1..=2 * rate {
            if let Some(way) = super::repeat(&mut menu.ui, dt) {
                assert_eq!(way, Way::Down);
                due.push(step as f32 * dt);
            }
        }
        let about = |got: f32, wanted: f32| {
            assert!(
                (got - wanted).abs() <= dt + 1e-3,
                "{got}, not {wanted}, at {rate}"
            );
        };
        about(due[0], 0.35);
        about(due[1] - due[0], 0.09);
        let last = &due[due.len() - 11..];
        about((last[10] - last[0]) / 10.0, 0.045);
        assert!(last[0] > 1.35, "once it has quickened");
        menu.send(Input::Stop(Way::Up));
        assert!(
            super::repeat(&mut menu.ui, 0.1).is_some(),
            "another way's end"
        );
        menu.send(Input::Stop(Way::Down));
        assert_eq!(super::repeat(&mut menu.ui, 5.0), None);
    }
}

/// A stall isn't a hold: it gives at most one repeat, and none right after a press. Of two ways
/// held, the last pressed repeats, then the other.
#[test]
fn a_stall_gives_no_burst_and_ways_give_over_to_each_other() {
    let mut menu = menu();
    let count = |menu: &mut Bench, dt: f32| {
        let mut due = 0;
        let mut dt = dt;
        while super::repeat(&mut menu.ui, dt).is_some() {
            due += 1;
            dt = 0.0;
        }
        due
    };
    menu.send(down(Way::Down));
    assert_eq!(count(&mut menu, 3.0), 0, "just pressed");
    for _ in 0..3 {
        count(&mut menu, 0.1);
    }
    assert_eq!(count(&mut menu, 3.0), 1);
    for bad in [f32::NAN, -1.0, f32::NEG_INFINITY] {
        assert_eq!(count(&mut menu, bad), 0);
    }
    menu.send(down(Way::Right));
    let way = |menu: &Bench| menu.ui.input.repeating.map(|held| held.way);
    assert_eq!(way(&menu), Some(Way::Right));
    menu.send(Input::Stop(Way::Right));
    assert_eq!(way(&menu), Some(Way::Down));
    assert_eq!(count(&mut menu, 0.1), 0, "from its start");
    menu.send(Input::Stop(Way::Down));
    assert_eq!(way(&menu), None);
}

/// A list of three that wraps, between a button over it and one under it.
fn wrapping(rules: &str) -> Bench {
    let text = format!(
        "{SOUNDS}focus: a
         button over {{ style: heard }}
         column list {{ {rules}
             button a {{ style: heard }}
             button b {{ style: heard }}
             button c {{ style: heard }}
         }}
         button under {{ style: heard }}"
    );
    Bench::at(
        &text,
        &[
            ("over", [0.0, 0.0, 200.0, 50.0]),
            ("list", [0.0, 100.0, 200.0, 170.0]),
            ("a", [0.0, 100.0, 200.0, 50.0]),
            ("b", [0.0, 160.0, 200.0, 50.0]),
            ("c", [0.0, 220.0, 200.0, 50.0]),
            ("under", [0.0, 300.0, 200.0, 50.0]),
        ],
    )
}

/// A fresh press goes round at the end of a group that wraps. A held one stops there, says no once,
/// and repeats no more.
#[test]
fn a_fresh_press_wraps_and_a_held_one_stops() {
    let mut bench = wrapping("focus: group wrap");
    assert_eq!(bench.send(down(Way::Up)), focused("c"), "round");
    assert_eq!(bench.send(down(Way::Down)), focused("a"));
    assert_eq!(bench.send(down(Way::Down)), focused("b"));
    let due = |bench: &mut Bench| (0..4).find_map(|_| super::repeat(&mut bench.ui, 0.1));
    let way = due(&mut bench).expect("a held move");
    assert_eq!(bench.send(again(way)), focused("c"));
    bench.sounds();
    let way = due(&mut bench).expect("the next repeat reaches the end");
    assert_eq!(bench.send(again(way)), None);
    assert_eq!(bench.sounds(), ["deny"]);
    assert_eq!(due(&mut bench), None, "till the next press");
    assert_eq!(bench.focused(), Some("c"));
    assert_eq!(bench.send(down(Way::Right)), None);
    assert_eq!(
        bench.sounds(),
        [""; 0],
        "nothing is beside a list to refuse"
    );
}

/// A group without `wrap` is left at its end. One that traps never is, by moves or by Tab. At the
/// end of everything, a move is refused.
#[test]
fn a_group_is_left_at_its_end_unless_it_traps() {
    let mut bench = wrapping("focus: group");
    assert_eq!(bench.send(down(Way::Up)), focused("over"));
    bench.sounds();
    assert_eq!(bench.send(down(Way::Up)), None);
    assert_eq!(bench.sounds(), ["deny"]);

    let mut bench = wrapping("focus: group trap");
    assert_eq!(bench.send(down(Way::Up)), None);
    for name in ["b", "c"] {
        assert_eq!(bench.send(down(Way::Down)), focused(name));
    }
    assert_eq!(bench.send(down(Way::Down)), None);
    assert_eq!(bench.send(Input::Tab { back: false }), focused("a"));
    assert_eq!(bench.send(Input::Tab { back: true }), focused("c"));
    let mut bench = wrapping("focus: group wrap trap");
    assert_eq!(bench.send(down(Way::Up)), focused("c"));
}

/// A group gives the focus back to the child that had it, however that got it. Before one had, it
/// goes to its `first`, and without that to the nearest.
#[test]
fn a_group_remembers_its_child() {
    let mut bench = wrapping("focus: group");
    let at = bench.on("b", 0.5);
    bench.point(at);
    bench.send(down(Way::Up));
    bench.send(down(Way::Up));
    assert_eq!(bench.focused(), Some("over"));
    bench.send(down(Way::Down));
    assert_eq!(bench.focused(), Some("a"), "it was there last");
    bench.send(down(Way::Down));
    let under = bench.on("under", 0.5);
    bench.point(under);
    assert_eq!(
        bench.send(down(Way::Up)),
        focused("b"),
        "not `c`, the nearest"
    );
    bench.point(under + 1.0);
    bench.disable("b", true);
    assert_eq!(bench.send(down(Way::Up)), focused("c"), "it can't have it");

    for (rules, wanted) in [("focus: group first b", "b"), ("focus: group", "c")] {
        let mut bench = wrapping(rules);
        let under = bench.on("under", 0.5);
        bench.point(under + 1.0);
        assert_eq!(
            bench.send(down(Way::Up)),
            focused("a"),
            "the file's focus was there"
        );
        bench.ui.input.remembered.clear();
        bench.point(under);
        assert_eq!(bench.send(down(Way::Up)), focused(wanted), "{rules}");
    }
}

/// A move out of a group goes to the nearest control of any other, then where that one's group
/// says.
#[test]
fn a_move_across_groups_picks_the_nearest() {
    let text = "focus: a
        column one { focus: group; button a; button b }
        column two { focus: group; button c; button d }
        column three { focus: group; button e; button f }";
    let mut bench = Bench::at(
        text,
        &[
            ("a", [0.0, 0.0, 100.0, 50.0]),
            ("b", [0.0, 60.0, 100.0, 50.0]),
            ("c", [400.0, 0.0, 100.0, 50.0]),
            ("d", [400.0, 60.0, 100.0, 50.0]),
            ("e", [200.0, 0.0, 100.0, 50.0]),
            ("f", [200.0, 60.0, 100.0, 50.0]),
        ],
    );
    assert_eq!(
        bench.send(down(Way::Right)),
        focused("e"),
        "though it's last in the file"
    );
    assert_eq!(bench.send(down(Way::Down)), focused("f"));
    assert_eq!(bench.send(down(Way::Right)), focused("d"));
    assert_eq!(bench.send(down(Way::Up)), focused("c"));
    assert_eq!(bench.send(down(Way::Left)), focused("f"), "as it was left");
}

/// No move lands on a control that's hidden, disabled, or where its scroll can't bring it into
/// view.
#[test]
fn a_move_never_lands_where_the_player_can_t_see_it() {
    let text = "focus: a
        button a
        button hidden
        button off { disabled: true }
        scroll list { button b; stack deep { button past; button aside } }
        stack box { clip: true; button cut }
        button last";
    let mut bench = Bench::at(
        text,
        &[
            ("a", [0.0, 0.0, 100.0, 50.0]),
            ("hidden", [0.0, 60.0, 100.0, 20.0]),
            ("off", [0.0, 90.0, 100.0, 20.0]),
            ("list", [0.0, 120.0, 100.0, 100.0]),
            ("b", [0.0, 120.0, 100.0, 50.0]),
            // Its children are far past it, and so past what the scroll goes to, or beside it.
            ("deep", [0.0, 170.0, 100.0, 100.0]),
            ("past", [0.0, 500.0, 100.0, 50.0]),
            ("aside", [100.0, 180.0, 100.0, 50.0]),
            ("box", [0.0, 600.0, 100.0, 50.0]),
            ("cut", [0.0, 650.0, 100.0, 50.0]),
            ("last", [0.0, 800.0, 100.0, 50.0]),
        ],
    );
    bench.show("hidden", false);
    assert_eq!(bench.send(down(Way::Down)), focused("b"));
    assert_eq!(bench.send(down(Way::Down)), focused("last"));
    assert_eq!(bench.send(Input::Tab { back: false }), focused("a"));
    assert_eq!(bench.send(Input::Tab { back: true }), focused("last"));
    assert_eq!(bench.send(Input::Tab { back: true }), focused("b"));
}

/// Coming to a scroll from outside, a move goes to what's in view there, not to a row it hides.
#[test]
fn a_move_into_a_scroll_goes_to_what_is_in_view() {
    let mut bench = widgets();
    bench.put(&[("done", [1620.0, 700.0, 300.0, 60.0])]);
    bench.ui.focus = Some(bench.node("done"));
    bench.frame(0.0);
    // save_2 shows at the list's bottom. save_3, hidden, would be right behind `done`.
    assert_eq!(bench.send(down(Way::Up)), focused("save_2"));
}

/// A focus whose node is disabled or hidden goes to the next control in what it's in, else the one
/// before, and not back as the node can take it again.
#[test]
fn the_focus_goes_on_when_its_node_can_t_have_it() {
    let mut bench = wrapping("focus: group");
    bench.ui.focus = Some(bench.node("b"));
    bench.frame(0.016);
    bench.disable("b", true);
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("c"));
    bench.disable("b", false);
    bench.show("c", false);
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("b"), "in its list, not `under`");
    bench.show("list", false);
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("under"));
    bench.show("under", false);
    bench.show("over", false);
    bench.frame(0.016);
    assert_eq!(bench.focused(), None, "none is left");
    bench.show("over", true);
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("over"), "as soon as one is");
    assert_eq!(bench.sounds(), [""; 0]);
}

/// With a page that closed and the one before it that opened, the focus goes to that one's top, or
/// where it was left. A page that comes back alone gets its own focus back.
#[test]
fn the_focus_goes_to_the_page_that_opens() {
    let text = "focus: c
        column one { focus: group; button a; button b }
        column two { focus: group; button c; button d }";
    let mut bench = Bench::at(
        text,
        &[
            ("a", [0.0, 0.0, 100.0, 50.0]),
            ("b", [0.0, 60.0, 100.0, 50.0]),
            ("c", [0.0, 0.0, 100.0, 50.0]),
            ("d", [0.0, 60.0, 100.0, 50.0]),
        ],
    );
    let turn = |bench: &mut Bench, one, two| {
        bench.show("one", one);
        bench.show("two", two);
        bench.frame(0.016);
        bench.focused().map(str::to_owned)
    };
    bench.show("one", false);
    assert_eq!(bench.send(down(Way::Down)), focused("d"));
    assert_eq!(turn(&mut bench, true, false).as_deref(), Some("a"));
    assert_eq!(bench.send(down(Way::Down)), focused("b"));
    assert_eq!(
        turn(&mut bench, false, true).as_deref(),
        Some("d"),
        "as left"
    );
    assert_eq!(turn(&mut bench, false, false), None);
    assert_eq!(turn(&mut bench, false, true).as_deref(), Some("d"));
}

/// A list of buttons with these keys, in a page of its own, after a button.
fn list(keys: &[&str]) -> String {
    let items: String = keys
        .iter()
        .map(|key| format!("{{ key: {key} }} "))
        .collect();
    format!(
        "data {{ items: [ {items} ] }}
         button top
         column list {{ focus: group; for item in items {{ row {{ button i }} }} }}
         button end"
    )
}

/// A focus whose item goes from its list goes to the item that took its place, else to the one
/// before. An item that stays keeps it, wherever it moves.
#[test]
fn the_focus_stays_by_an_item_that_went() {
    let mut bench = Bench::new(&list(&["a", "b", "c", "d"]));
    bench.ui.focus = Some(bench.node("i:b"));
    bench.frame(0.016);
    bench.rebuild(&list(&["d", "c", "b", "a"]));
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("i:b"));
    bench.rebuild(&list(&["d", "c", "a"]));
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("i:a"));
    bench.rebuild(&list(&["d", "c"]));
    // Two rebuilds between frames, as input between them makes one.
    bench.rebuild(&list(&["d", "c"]));
    bench.frame(0.016);
    assert!(matches!(bench.focused(), Some("i:d" | "i:c")));
    bench.ui.focus = Some(bench.node("i:c"));
    bench.frame(0.016);
    bench.rebuild(&list(&["d"]));
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("i:d"), "in its list, not `end`");
    bench.rebuild("button top\nrow { button new }\nbutton end");
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("new"), "where its list was");
}

/// Input right after a rebuild works on what the player still sees: nodes where they last were.
#[test]
fn input_after_a_rebuild_finds_nodes_where_they_were() {
    let mut bench = Bench::new(&list(&["a", "b", "c"]));
    let places = [("i:a", 0.0), ("i:b", 60.0), ("i:c", 120.0)];
    for (name, y) in places {
        bench.put(&[(name, [0.0, y, 100.0, 50.0])]);
    }
    bench.ui.focus = Some(bench.node("i:a"));
    bench.frame(0.0);
    bench.rebuild(&list(&["a", "new", "c"]));
    assert_eq!(
        bench.send(down(Way::Down)),
        focused("i:c"),
        "the new one is nowhere yet"
    );
    assert_eq!(bench.point(Vec2::new(50.0, 20.0)), focused("i:a"));
}

/// The file's focus waits until its node can take it, unless something had the focus before.
#[test]
fn the_file_s_focus_waits_for_its_node() {
    let mut bench = Bench::new("focus: b\nbutton a\nbutton b");
    bench.show("b", false);
    bench.frame(0.016);
    assert_eq!(bench.focused(), None);
    bench.show("b", true);
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("b"));
    let mut bench = Bench::new("button a\nbutton b");
    bench.frame(0.016);
    assert_eq!(bench.focused(), None, "the file names none");
}

/// Code's focus makes no sound and no event, scrolls into view, and waits for a hidden node. The
/// player's next move is stronger.
#[test]
fn code_moves_the_focus_silently() {
    let mut bench = widgets_of(
        &format!("{SOUNDS}{WIDGETS}").replace("button save_5", "button save_5 { style: heard }"),
    );
    bench.focus("save_5");
    bench.run(1.0, 60);
    assert_eq!(bench.focused(), Some("save_5"));
    assert_eq!(bench.sounds(), [""; 0]);
    assert_eq!(scrolled(&mut bench, "saves"), (280.0, 280.0));
    bench.show("done", false);
    bench.focus("done");
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("save_5"), "till it shows");
    bench.show("done", true);
    bench.frame(0.016);
    assert_eq!(bench.focused(), Some("done"));
    bench.show("sound", false);
    bench.focus("sound");
    bench.frame(0.016);
    bench.send(Input::Tab { back: false });
    let moved = bench.focused().map(str::to_owned);
    bench.show("sound", true);
    bench.frame(0.016);
    assert_eq!(bench.focused().map(str::to_owned), moved);
    assert!(bench.ui.pulses.is_empty());
}

/// Each event asks for its sound once.
#[test]
fn each_event_sounds_once() {
    let text = format!(
        "{SOUNDS}focus: go
         button go {{ style: heard }}
         toggle sound {{ style: heard }}
         slider volume {{ style: heard; value: 0.5 }}
         dropdown list {{ style: heard; options: [\"A\", \"B\"] }}
         field name {{ style: heard }}"
    );
    let names = ["go", "sound", "volume", "list", "name"];
    let mut bench = Bench::new(&text);
    for (at, name) in names.into_iter().enumerate() {
        bench.put(&[(name, [0.0, 60.0 * at as f32, 400.0, 50.0])]);
    }
    let track = bench.part("volume", Part::Track, 0);
    bench.put_node(track, [100.0, 140.0, 200.0, 4.0]);
    bench.frame(0.0);
    assert_eq!(
        bench.sounds(),
        [""; 0],
        "the first focus isn't the player's"
    );
    let mut hear = |input: Input<'_>, wanted: &[&str]| {
        bench.send(input);
        bench.frame(0.016);
        assert_eq!(bench.sounds(), wanted, "{input:?}");
    };
    hear(CONFIRM, &["press"]);
    hear(LET_GO, &[]);
    hear(down(Way::Down), &["focus"]);
    hear(CONFIRM, &["change"]);
    hear(Input::Back, &["back"]);
    let at = |x, y| Input::Pointer(Some(Vec2::new(x, y)));
    hear(at(10.0, 10.0), &["focus"]);
    hear(at(12.0, 10.0), &[]);
    hear(click(true), &[]);
    hear(click(false), &["press"]);
    // A click that gives a slider the focus and a value is heard as the value.
    hear(at(291.0, 145.0), &["focus"]);
    hear(down(Way::Up), &["focus"]);
    hear(click(true), &["change"]);
    // A drag without steps is heard every twentieth of its way.
    hear(at(292.0, 145.0), &[]);
    hear(at(285.0, 145.0), &["change"]);
    hear(click(false), &[]);
    hear(down(Way::Down), &["focus"]);
    hear(CONFIRM, &["press"]);
    hear(down(Way::Down), &["focus"]);
    hear(down(Way::Down), &["deny"]);
    hear(CONFIRM, &["change"]);
    hear(CONFIRM, &["press"]);
    hear(Input::Back, &["back"]);
    hear(down(Way::Down), &["focus"]);
    hear(Input::Typed("a"), &["change"]);
    hear(edit(Edit::Left), &[]);
    hear(CONFIRM, &["press"]);
    hear(down(Way::Down), &["deny"]);
}

/// Going back is heard from a style around the focus, or of a top node without one.
#[test]
fn going_back_sounds_as_the_page_says() {
    let text = format!("{SOUNDS}focus: a\ncolumn page {{ style: heard; row {{ button a }} }}");
    let mut bench = Bench::at(&text, &[("a", [0.0, 0.0, 100.0, 50.0])]);
    bench.send(Input::Back);
    assert_eq!(bench.sounds(), ["back"]);
    bench.show("a", false);
    bench.send(Input::Back);
    assert_eq!(bench.sounds(), ["back"]);
}

/// A host that never takes the sounds doesn't pile them up.
#[test]
fn sounds_that_nobody_takes_are_bounded() {
    let mut bench = wrapping("focus: group wrap");
    for _ in 0..super::MOST_SOUNDS {
        bench.send(down(Way::Down));
    }
    bench.send(CONFIRM);
    assert_eq!(bench.sounds(), ["focus"; super::MOST_SOUNDS]);
    bench.send(LET_GO);
    bench.send(CONFIRM);
    assert_eq!(bench.sounds(), ["press"]);
}

/// Everything held is let go as a UI hides or stops taking input, and as the window loses the
/// focus.
#[test]
fn everything_held_is_let_go() {
    type Ends = fn(&mut UiInstance);
    let ends: [Ends; 2] = [|ui| ui.show(false), |ui| ui.set_input(false)];
    let text = WIDGETS.replace("focus: volume", "focus: difficulty");
    let hold = |input: &[Input<'_>]| {
        let mut bench = widgets_of(&text);
        for input in input {
            bench.send(*input);
        }
        bench
    };
    let track = Input::Pointer(Some(Vec2::new(900.0, 380.0)));
    let cases: [(&str, &[Input<'_>]); 4] = [
        ("volume", &[track, click(true)]),
        ("done", &[down(Way::Down), down(Way::Down), CONFIRM]),
        ("difficulty", &[down(Way::Left)]),
        ("difficulty", &[CONFIRM]),
    ];
    for (focus, case) in cases {
        let released = |ui: &UiState| {
            assert_eq!(ui.held, None, "{case:?}");
            assert!(
                ui.input.repeating.is_none() && ui.input.drag.is_none(),
                "{case:?}"
            );
            assert_eq!(ui.input.down, [false; 4], "{case:?}");
            assert_eq!(ui.focus, Some(ui.find(focus).unwrap()), "{case:?}");
        };
        for ends in ends {
            let mut ui = UiInstance(hold(case).ui);
            ends(&mut ui);
            released(&ui.0);
            assert_eq!(ui.0.open, None, "{case:?}");
        }
        let mut bench = hold(case);
        let open = if matches!(case, [Input::Confirm { .. }]) {
            open_options(&mut bench, 300.0);
            bench.point(Vec2::new(900.0, 450.0));
            bench.send(click(true));
            let mut option = bench.ui.open.expect("an open dropdown");
            assert!(option.held);
            option.held = false;
            Some(option)
        } else {
            None
        };
        bench.send(Input::Released);
        released(&bench.ui);
        assert_eq!(bench.ui.open, open, "the options stay open");
        assert_eq!(bench.send(click(false)), None, "a late release");
    }
}

/// A hidden UI keeps its focus, though none of its nodes shows.
#[test]
fn a_hidden_ui_keeps_its_focus() {
    let mut bench = menu();
    bench.send(down(Way::Down));
    bench.ui.shown = false;
    for name in ["menu", "hud", "corner"] {
        bench.show(name, false);
    }
    bench.run(0.2, 60);
    assert_eq!(bench.focused(), Some("options"));
}

/// A node has its control's states, a part its widget's flags too, and every node the device's.
/// Only a node whose style heeds a change is styled again.
#[test]
fn nodes_have_their_control_s_states() {
    let text = "data { low: true }
        focus: t
        style minds { focus { opacity: 0.5 } }
        toggle t { flag low: {low}; on: true; selected: true
            row { text label \"A\" { style: minds } }
            button inner
        }
        text out \"B\" { style: minds }
        bar b { value: 1; flag low: {low} }";
    let mut bench = Bench::new(text);
    bench.frame(0.016);
    let of = States::FOCUS | States::ON | States::SELECTED | States::KEYS;
    assert_eq!(bench.states("label"), of);
    assert_eq!(bench.shown("label").opacity, 0.5);
    assert_eq!(bench.states("t"), of | States::flag(0));
    assert_eq!(bench.states("inner"), States::KEYS, "a control of its own");
    assert_eq!(bench.states("out"), States::KEYS);
    let part = |bench: &Bench, name, part| {
        let node = bench.part(name, part, 0) as usize;
        bench.ui.tree.nodes[node].states
    };
    assert_eq!(part(&bench, "t", Part::Knob), of | States::flag(0));
    assert_eq!(
        part(&bench, "b", Part::Fill),
        States::KEYS | States::flag(0)
    );
    bench.pad();
    bench.ui.focus = Some(bench.node("inner"));
    bench.ui.ambient = bench.ambient;
    super::states(&mut bench.ui);
    let restyled = [bench.node("label")];
    assert_eq!(
        bench.ui.motions.restyled, restyled,
        "nothing else heeds these"
    );
    assert_eq!(bench.states("out"), States::PAD);
}

/// A highlight is at the focused control in its container, or the selected one. Of two around one
/// control, the inner one is.
#[test]
fn a_highlight_follows_its_child() {
    let text = "focus: a
        component Mark() { stack { stack } }
        column outer { highlight: Mark
            button a
            column inner { highlight: Mark; button b }
        }
        row tabs { highlight: Mark follows selected
            button one { selected: true }
            button two
        }";
    let mut bench = Bench::new(text);
    let at = |bench: &Bench| {
        let highlights = bench.ui.tree.highlights.iter();
        let name = |child: Option<u32>| bench.ui.name_of(child?).map(ToString::to_string);
        highlights
            .map(|highlight| name(highlight.child))
            .collect::<Vec<_>>()
    };
    let named = |names: [&str; 3]| {
        names
            .map(|name| (!name.is_empty()).then(|| name.to_owned()))
            .to_vec()
    };
    bench.frame(0.016);
    assert_eq!(at(&bench), named(["a", "", "one"]));
    let top = bench.ui.tree.highlights[0].node as usize;
    let nodes = &bench.ui.tree.nodes[top..bench.ui.tree.nodes[top].end as usize];
    assert!(
        nodes.iter().all(|node| node.states.has(States::FOCUS)),
        "its child's"
    );
    bench.ui.focus = Some(bench.node("b"));
    bench.hold("one", States::SELECTED, false);
    bench.hold("two", States::SELECTED, true);
    bench.frame(0.016);
    assert_eq!(
        at(&bench),
        named(["a", "b", "two"]),
        "the outer stays and fades"
    );
}

/// No input, time or place breaks a UI. Whatever comes and goes, what's shown stays a look, and a
/// UI that had a focus has one while a control can take it.
#[test]
fn nothing_the_player_or_the_data_does_breaks_a_ui() {
    let files = [
        include_str!("../../tests/files/menu.ui"),
        include_str!("../../tests/files/settings.ui"),
        include_str!("../../tests/files/shop.ui"),
        include_str!("../../tests/files/hud.ui"),
        WIDGETS,
        COVER,
    ];
    let mut seed = 11u64;
    let mut random = move |below: u64| {
        seed = crate::node::mix(seed, 3);
        seed % below
    };
    for (nth, text) in files.into_iter().enumerate() {
        let mut bench = Bench::new(text);
        let count = bench.ui.tree.nodes.len() as u32;
        let mut had = false;
        for step in 0..1500 {
            let mut place = |most: u64| random(most) as f32;
            if step % 50 == 0 {
                for node in 0..count {
                    let rect = [place(1900), place(1000), place(400), place(200)];
                    bench.put_node(node, rect);
                }
            }
            let at = Vec2::new(place(2000) - 40.0, place(1100) - 10.0);
            let ways = [Way::Left, Way::Right, Way::Up, Way::Down];
            let way = ways[random(4) as usize];
            let yes = random(2) == 0;
            let edits = [
                Edit::Left,
                Edit::Right,
                Edit::Home,
                Edit::End,
                Edit::Backspace,
                Edit::Delete,
                Edit::All,
                Edit::Copy,
                Edit::Cut,
            ];
            let by = if yes { By::Key } else { By::Pad };
            let inputs = [
                Input::Move { way, repeat: yes },
                Input::Stop(way),
                Input::Confirm { down: true, by },
                Input::Confirm { down: false, by },
                Input::Back,
                Input::Tab { back: yes },
                Input::Page(at.y - 500.0),
                Input::Pointer(Some(at)),
                Input::Pointer(None),
                click(true),
                click(false),
                Input::Wheel(at - 500.0),
                Input::Typed(if yes { "é\u{301}" } else { "\u{1f1eb}" }),
                Input::Paste("a\u{200d}\tb\nc"),
                Input::Edit(edits[random(9) as usize], Mods { shift: yes }),
                Input::Released,
            ];
            let _ = bench.send(inputs[random(inputs.len() as u64) as usize]);
            super::repeat(&mut bench.ui, 0.1);
            let node = random(u64::from(count)) as usize;
            let nodes = &mut bench.ui.tree.nodes;
            match random(12) {
                0 => nodes[node].disabled = yes,
                1 => {
                    let end = nodes[node].end as usize;
                    nodes[node..end]
                        .iter_mut()
                        .for_each(|node| node.shows = yes);
                }
                _ => {}
            }
            // A drop-down's options are the tree's to make, which the bench has none of.
            bench.ui.stale = false;
            bench.ambient.reduce_motion = step % 400 > 300;
            bench.frame([0.0, 0.004, 0.016, 0.1, 5.0][random(5) as usize]);

            let ui = &bench.ui;
            for look in &ui.tree.shown {
                let finite = look.offset.is_finite() && look.fill.iter().all(|c| c.is_finite());
                let seen = (-1e-4..=1.0001).contains(&look.opacity);
                assert!(
                    finite && seen && look.text_size > 0.0,
                    "file {nth}: {look:?}"
                );
            }
            for highlight in &ui.tree.highlights {
                let rect = highlight.rect;
                assert!(
                    rect.at.is_finite() && rect.size.min_element() > -0.1,
                    "{rect:?}"
                );
            }
            had |= ui.focus.is_some();
            let takes = (0..count).any(|node| super::takes_focus(&ui.tree, node));
            let kept = had && takes && !ui.input.loose;
            assert_eq!(super::focused(ui).is_some(), kept, "file {nth}");
        }
        assert!(had || nth == 3, "file {nth} has controls");
    }
}

/// Once warm, moves of the focus, held ways, hovering and scrolling allocate nothing, nor do a
/// caret's moves. Typing allocates its event's text, and room only as the text grows.
#[test]
fn warm_input_allocates_nothing() {
    let mut bench = widgets_of(&format!("{SOUNDS}{WIDGETS}"));
    let over = [
        bench.on("sound", 0.5),
        bench.on("save_1", 0.5),
        bench.on("done", 0.5),
    ];
    let round = |bench: &mut Bench, at: usize| {
        for way in [Way::Down, Way::Up, Way::Right, Way::Down, Way::Left] {
            bench.send(down(way));
            bench.frame(0.016);
            if let Some(way) = super::repeat(&mut bench.ui, 0.1) {
                bench.send(again(way));
            }
            bench.send(Input::Stop(way));
        }
        bench.point(over[at % 3]);
        bench.send(Input::Wheel(Vec2::new(
            0.0,
            if at.is_multiple_of(2) { 90.0 } else { -90.0 },
        )));
        bench.send(click(true));
        bench.send(click(false));
        bench.frame(0.016);
        bench.ui.sounds.clear();
    };
    for at in 0..20 {
        round(&mut bench, at);
    }
    for at in 0..20 {
        assert_eq!(counted(|| round(&mut bench, at)).0, 0, "round {at}");
    }

    let over = bench.on("player", 0.5);
    bench.click(over);
    bench.send(Input::Typed("abcdefgh"));
    let mut moves = || {
        for step in [Edit::Home, Edit::Right, Edit::End, Edit::Left, Edit::All] {
            bench.send(select(step));
            bench.send(edit(step));
        }
    };
    moves();
    assert_eq!(counted(&mut moves).0, 0);
    let typed = |bench: &mut Bench| {
        bench.send(edit(Edit::End));
        bench.send(edit(Edit::Backspace));
        bench.send(Input::Typed("i"));
        bench.frame(0.016);
    };
    typed(&mut bench);
    bench.ui.tree.text.reserve(4096);
    assert_eq!(counted(|| typed(&mut bench)).0, 2, "a text for each change");
    assert_eq!(bench.life("player"), Life::Alive);
}
