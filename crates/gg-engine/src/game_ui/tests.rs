use std::cell::RefCell;

use gg_renderer::Textures;

use super::file::parse;
use super::layout::Rect;
use super::*;
use crate::{Key, MouseButton, PadButton, Stick};

thread_local! {
    /// The fonts tests measure text with, Inter baked once a thread.
    static FONTS: RefCell<Fonts> = RefCell::new(Fonts::new(&mut Textures::default()));
}

impl State {
    /// Calls [`State::event`] with the thread's fonts, after laying out for a view 1,920 units
    /// across, like [`GameUi::event`] does.
    fn send(&mut self, event: &Event<'_>, cursor: Option<Vec2>, input: &Input) -> Option<UiEvent> {
        FONTS.with_borrow_mut(|fonts| {
            self.lay_out(fonts, Vec2::new(1920.0, 1080.0));
            self.event(event, cursor, input, fonts)
        })
    }

    /// Lays it out again for a view `view` units across and 1,080 down.
    fn lay_out_again(&mut self, view: f32) {
        self.laid_for = None;
        FONTS.with_borrow_mut(|fonts| self.lay_out(fonts, Vec2::new(view, 1080.0)));
    }
}

/// A menu UI whose sizes are all fixed, so each position is known.
///
/// - Four buttons, the third disabled, in a column in the view's middle.
/// - A row along the top with a button at each end and room between.
/// - A panel in the bottom right corner, padded round a fixed stack.
const MENU: &str = r#"(
    focus: "play",
    nodes: [
        Column(
            name: "menu",
            gap: 20.0,
            children: [
                Button(name: "play", text: "PLAY", width: Fixed(400.0), height: Fixed(80.0)),
                Button(name: "options", width: Fixed(400.0), height: Fixed(80.0)),
                Button(
                    name: "credits",
                    width: Fixed(400.0),
                    height: Fixed(80.0),
                    disabled: true,
                ),
                Button(name: "quit", width: Fixed(400.0), height: Fixed(80.0)),
            ],
        ),
        Row(
            name: "hud",
            anchor: (Center, Start),
            width: Fill(1.0),
            margin: (40.0, 20.0),
            children: [
                Button(name: "left", width: Fixed(100.0), height: Fixed(60.0)),
                Stack(name: "room", width: Fill(1.0)),
                Button(name: "right", width: Fixed(100.0), height: Fixed(60.0)),
            ],
        ),
        Panel(
            name: "corner",
            anchor: (End, End),
            margin: (30.0, 30.0),
            padding: (10.0, 20.0),
            children: [Stack(name: "inside", width: Fixed(100.0), height: Fixed(50.0))],
        ),
    ],
)"#;

/// A UI of file `text`, laid out for a view `view` units across and 1,080 down.
fn laid(text: &str, view: f32) -> State {
    let document = parse(text).unwrap_or_else(|error| panic!("{error:#}"));
    let mut state = State::new(0, "menu", &document);
    state.lay_out_again(view);
    state
}

/// Node `name`'s rectangle, `[x, y, width, height]`.
fn rect(state: &State, name: &str) -> [f32; 4] {
    let found = state
        .named(name)
        .unwrap_or_else(|| panic!("a node `{name}`"));
    let Rect { at, size } = state.laid.rects[found];
    [at.x, at.y, size.x, size.y]
}

/// A file reads as its nodes, each after its parent with its subtree's end.
///
/// Omitted fields take their kind's defaults. An optional field reads written bare or as `Some`.
/// The focus lands on the button the file names.
#[test]
fn a_ui_file_reads_as_its_tree_of_nodes() {
    let document = parse(MENU).unwrap_or_else(|error| panic!("{error:#}"));
    let names: Vec<_> = (document.nodes.iter())
        .map(|node| (node.name.as_deref(), node.kind, node.parent, node.end))
        .collect();
    let expected = [
        (Some("menu"), Kind::Column, None, 5),
        (Some("play"), Kind::Button, Some(0), 2),
        (Some("options"), Kind::Button, Some(0), 3),
        (Some("credits"), Kind::Button, Some(0), 4),
        (Some("quit"), Kind::Button, Some(0), 5),
        (Some("hud"), Kind::Row, None, 9),
        (Some("left"), Kind::Button, Some(5), 7),
        (Some("room"), Kind::Stack, Some(5), 8),
        (Some("right"), Kind::Button, Some(5), 9),
        (Some("corner"), Kind::Panel, None, 11),
        (Some("inside"), Kind::Stack, Some(9), 11),
    ];
    assert_eq!(names, expected);
    assert_eq!(document.focus, Some(1));
    let play = &document.nodes[1];
    assert_eq!(play.text, "PLAY");
    assert_eq!(play.padding, Vec2::new(32.0, 14.0), "a button's padding");
    assert_eq!((play.radius, play.text_size), (10.0, 34.0));
    assert!(document.nodes[3].disabled);
    assert_eq!(document.nodes[0].align, [Align::Center; 2]);
    assert_eq!(
        document.nodes[5].anchor,
        Some([Align::Center, Align::Start])
    );
    let explicit = r#"(focus: Some("b"), nodes: [Button(name: Some("b"), looks: (
        normal: (texture: "frame.png", color: (1.0, 0.0, 0.0, 1.0)),
        focused: (text_color: (0.0, 1.0, 0.0, 1.0)),
    ))])"#;
    let document = parse(explicit).unwrap_or_else(|error| panic!("{error:#}"));
    let looks = &document.nodes[0].looks;
    assert_eq!(looks[0].color, Vec4::new(1.0, 0.0, 0.0, 1.0));
    assert_eq!(looks[1].text, Vec4::new(0.0, 1.0, 0.0, 1.0));
    let textures: Vec<_> = (looks.iter())
        .map(|look| look.texture.as_ref().map(|texture| &*texture.name))
        .collect();
    assert_eq!(
        textures,
        [Some("frame.png"); 4],
        "each look the normal one's texture"
    );
}

/// A bad file is refused with its code, at the line and column of the refusal.
///
/// A bad name is refused at the name itself. Bad fields are refused at the node's end.
#[test]
fn a_malformed_ui_file_is_refused_with_its_line() {
    for (text, code, at) in [
        ("(nodes: [\n    Text(text: \"a\"\n])", "ui.syntax", "3:1"),
        (
            "(nodes: [\n    Text(colour: (1.0, 1.0, 1.0, 1.0)),\n])",
            "ui.syntax",
            "2:",
        ),
        (
            "(nodes: [Text(name: \"a\"),\n    Text(name: \"a\")])",
            "ui.duplicate_name",
            "2:19",
        ),
        ("(nodes: [\n    Text(name: \"a b\")])", "ui.bad_name", "2:"),
        (
            "(nodes: [\n    Row(),\n    Text(children: []),\n])",
            "ui.bad_field",
            "3:",
        ),
        (
            "(nodes: [\n    Button(text: \"go\"),\n])",
            "ui.unnamed_button",
            "2:",
        ),
        ("(nodes: [\n    Image()])", "ui.bad_field", "2:"),
        ("(nodes: [\n    Row(gap: -1.0)])", "ui.bad_value", "2:"),
        (
            "(nodes: [\n    Row(width: Fill(0.0))])",
            "ui.bad_value",
            "2:",
        ),
        ("(nodes: [\n    Text(size: 0.0)])", "ui.bad_value", "2:"),
        (
            "(nodes: [\n    Panel(slice: (0.6, 4.0))])",
            "ui.bad_value",
            "2:",
        ),
        // Out of bounds: refused at the number, not the node's end.
        ("(nodes: [Text(\n    size: 1e38,\n)])", "ui.bad_value", "2:"),
        (
            "(nodes: [Row(children: [Stack(\n    width: Fixed(3e38),\n)])])",
            "ui.bad_value",
            "2:",
        ),
        ("(nodes: [Row(\n    gap: 1e7,\n)])", "ui.bad_value", "2:"),
        (
            "(nodes: [Row(\n    margin: (0.0, inf),\n)])",
            "ui.bad_value",
            "2:",
        ),
    ] {
        let error = parse(text)
            .err()
            .unwrap_or_else(|| panic!("{text} is refused"));
        assert_eq!(error.code(), code, "{text}: {error:#}");
        assert!(error.to_string().starts_with(at), "{text}: {error:#}");
    }
    let focus = "(focus: \"a\", nodes: [Text(name: \"a\")])";
    let error = parse(focus).expect_err("a text takes no focus");
    assert_eq!(error.code(), "ui.no_node", "{error:#}");
    // A parse doesn't see the names of the one before.
    parse("(nodes: [Text(name: \"a\")])").expect("a name of its own");
}

/// Nodes lie where their sizes (fixed, fit, fill), padding, gaps, margins, alignment and anchors
/// put them.
///
/// This holds in a 1,920-unit view and again in a 1,440 one. Anchored nodes keep to their edges.
#[test]
fn nodes_lie_where_their_sizes_and_alignment_put_them() {
    let state = laid(MENU, 1920.0);
    // Four buttons and three gaps, 380 high, centered.
    assert_eq!(rect(&state, "menu"), [760.0, 350.0, 400.0, 380.0]);
    assert_eq!(rect(&state, "play"), [760.0, 350.0, 400.0, 80.0]);
    assert_eq!(rect(&state, "quit"), [760.0, 650.0, 400.0, 80.0]);
    // Along the top inside its margin, the room between its buttons filled.
    assert_eq!(rect(&state, "hud"), [40.0, 20.0, 1840.0, 60.0]);
    assert_eq!(rect(&state, "left"), [40.0, 20.0, 100.0, 60.0]);
    assert_eq!(rect(&state, "room"), [140.0, 50.0, 1640.0, 0.0]);
    assert_eq!(rect(&state, "right"), [1780.0, 20.0, 100.0, 60.0]);
    // Bottom right, padded round its content.
    assert_eq!(rect(&state, "corner"), [1770.0, 960.0, 120.0, 90.0]);
    assert_eq!(rect(&state, "inside"), [1780.0, 980.0, 100.0, 50.0]);

    let narrower = laid(MENU, 1440.0);
    assert_eq!(rect(&narrower, "menu"), [520.0, 350.0, 400.0, 380.0]);
    assert_eq!(rect(&narrower, "right"), [1300.0, 20.0, 100.0, 60.0]);
    assert_eq!(rect(&narrower, "corner"), [1290.0, 960.0, 120.0, 90.0]);

    // Fills share what's left by share, none below its fit. Without a fill, the rest goes where
    // the parent's alignment puts it. Children are placed across by their anchor or its alignment.
    let row = r#"(nodes: [
        Row(name: "shared", width: Fixed(600.0), gap: 10.0, anchor: (Start, Start), children: [
            Stack(name: "one", width: Fill(1.0)),
            Stack(name: "two", width: Fill(2.0)),
            Stack(name: "fixed", width: Fixed(100.0)),
        ]),
        Row(name: "held", width: Fixed(300.0), anchor: (Start, End), children: [
            Stack(name: "wide", width: Fill(1.0), children: [Stack(width: Fixed(250.0))]),
            Stack(name: "narrow", width: Fill(1.0)),
        ]),
        Panel(
            name: "aligned",
            width: Fixed(300.0),
            height: Fixed(200.0),
            padding: (10.0, 20.0),
            align: (End, End),
            anchor: (End, Start),
            children: [
                Stack(name: "end", width: Fixed(100.0), height: Fixed(50.0)),
                Stack(
                    name: "start",
                    anchor: (Start, Start),
                    width: Fixed(20.0),
                    height: Fixed(20.0),
                ),
                Stack(name: "filled", width: Fill(1.0), height: Fill(1.0)),
            ],
        ),
        Row(
            name: "short",
            height: Fixed(50.0),
            anchor: (Start, Center),
            children: [
                Stack(
                    name: "tall",
                    height: Fill(1.0),
                    children: [Stack(width: Fixed(10.0), height: Fixed(100.0))],
                ),
            ],
        ),
        Panel(
            name: "small",
            width: Fixed(40.0),
            height: Fixed(40.0),
            anchor: (Center, End),
            children: [
                Stack(
                    name: "big",
                    width: Fill(1.0),
                    height: Fill(1.0),
                    children: [Stack(width: Fixed(60.0), height: Fixed(20.0))],
                ),
            ],
        ),
    ])"#;
    let state = laid(row, 1920.0);
    assert_eq!(rect(&state, "one"), [0.0, 0.0, 160.0, 0.0]);
    assert_eq!(rect(&state, "two"), [170.0, 0.0, 320.0, 0.0]);
    assert_eq!(rect(&state, "fixed"), [500.0, 0.0, 100.0, 0.0]);
    assert_eq!(rect(&state, "wide"), [0.0, 1080.0, 250.0, 0.0]);
    assert_eq!(rect(&state, "narrow"), [250.0, 1080.0, 50.0, 0.0]);
    assert_eq!(rect(&state, "aligned"), [1620.0, 0.0, 300.0, 200.0]);
    assert_eq!(rect(&state, "end"), [1810.0, 130.0, 100.0, 50.0]);
    assert_eq!(rect(&state, "start"), [1630.0, 20.0, 20.0, 20.0]);
    assert_eq!(rect(&state, "filled"), [1630.0, 20.0, 280.0, 160.0]);
    // A fill is at least its fit, across a row and in a panel, overflowing round its anchor.
    assert_eq!(rect(&state, "short"), [0.0, 515.0, 10.0, 50.0]);
    assert_eq!(rect(&state, "tall"), [0.0, 490.0, 10.0, 100.0]);
    assert_eq!(rect(&state, "small"), [940.0, 1040.0, 40.0, 40.0]);
    assert_eq!(rect(&state, "big"), [930.0, 1040.0, 60.0, 40.0]);
}

/// One node over the limit is refused, and the limit reads.
///
/// A row of many nodes at the largest sizes, margins, gaps and padding lays out finite, like the
/// tool API lists it.
#[test]
fn a_ui_is_bounded_in_its_nodes_and_numbers() {
    let stacks = |count: usize| format!("(nodes: [{}])", "Stack(),".repeat(count));
    let error = parse(&stacks(10_001)).expect_err("one too many");
    assert_eq!(error.code(), "ui.too_many_nodes", "{error:#}");
    let held = parse(&stacks(10_000)).expect("as many as a UI holds");
    assert_eq!(held.nodes.len(), 10_000);
    let large = "Stack(width: Fixed(1e6), height: Fixed(1e6), margin: (1e6, 1e6)),";
    let row = format!(
        "(nodes: [Row(gap: 1e6, padding: (1e6, 1e6), children: [{}])])",
        large.repeat(1_000)
    );
    let state = laid(&row, 1920.0);
    let finite = (state.laid.rects.iter()).all(|rect| rect.at.is_finite() && rect.size.is_finite());
    assert!(finite, "every rectangle finite");
}

/// A hidden node and what's under it take no room and show nothing; shown again, they do.
#[test]
fn a_hidden_node_takes_no_room() {
    let mut state = laid(MENU, 1920.0);
    let mut fonts = Fonts::new(&mut Textures::default());
    let options = state.named("options").expect("a node");
    state.nodes[options].visible = false;
    let corner = state.named("corner").expect("a node");
    state.nodes[corner].visible = false;
    state.laid_for = None;
    state.lay_out(&mut fonts, Vec2::new(1920.0, 1080.0));
    // Three buttons and two gaps, 280 high.
    assert_eq!(rect(&state, "menu"), [760.0, 400.0, 400.0, 280.0]);
    assert_eq!(rect(&state, "credits"), [760.0, 500.0, 400.0, 80.0]);
    assert_eq!(rect(&state, "options")[2..], [0.0, 0.0]);
    assert_eq!(rect(&state, "inside")[2..], [0.0, 0.0]);
    let inside = state.named("inside").expect("a node");
    assert!(!state.laid.shown[inside] && !state.laid.shown[options]);
    assert!(state.laid.shown[0]);
}

/// A hidden node with `keep_room` takes the room it would take shown, so nothing beside it moves.
///
/// It and what's under it show nothing and take no focus.
#[test]
fn a_hidden_node_may_keep_its_room() {
    let kept = MENU
        .replace(
            r#"Button(name: "options","#,
            r#"Button(name: "options", keep_room: true,"#,
        )
        .replace(r#"name: "corner","#, r#"name: "corner", keep_room: true,"#);
    let mut state = laid(&kept, 1920.0);
    let shown = ["menu", "options", "credits", "corner"].map(|name| rect(&state, name));
    let mut fonts = Fonts::new(&mut Textures::default());
    for name in ["options", "corner"] {
        let node = state.named(name).expect("a node");
        state.nodes[node].visible = false;
    }
    state.laid_for = None;
    state.lay_out(&mut fonts, Vec2::new(1920.0, 1080.0));
    assert_eq!(
        ["menu", "options", "credits", "corner"].map(|name| rect(&state, name)),
        shown,
        "where they were shown"
    );
    let [x, y, ..] = shown[3];
    assert_eq!(rect(&state, "inside"), [x, y, 0.0, 0.0]);
    let [options, inside] = ["options", "inside"].map(|name| state.named(name).expect("a node"));
    assert!(!state.laid.shown[options] && !state.laid.shown[inside]);
    let down = Event::key(Key::ArrowDown, true, false);
    let focused = state.send(&down, None, &Input::default());
    assert_eq!(focused, Some(UiEvent::Focused("quit".into())), "past it");
}

/// Arrows move the focus to the nearest focusable button their way, and stop at the last.
///
/// They pass a disabled button and prefer level ones. Tab goes in file order, wrapping, and
/// Shift+Tab goes back. A hidden button takes the focus no more.
#[test]
fn the_focus_moves_spatially_and_by_tab() {
    let mut state = laid(MENU, 1920.0);
    let input = Input::default();
    let pressed = |state: &mut State, key: Key, input: &Input| state.send(&press(key), None, input);
    let focused = |name: &str| Some(UiEvent::Focused(name.into()));
    assert_eq!(state.focused(), state.named("play"), "the file's focus");
    assert_eq!(
        pressed(&mut state, Key::ArrowDown, &input),
        focused("options")
    );
    assert_eq!(pressed(&mut state, Key::ArrowDown, &input), focused("quit"));
    assert_eq!(
        pressed(&mut state, Key::ArrowDown, &input),
        None,
        "the last"
    );
    assert_eq!(
        pressed(&mut state, Key::ArrowUp, &input),
        focused("options")
    );
    assert_eq!(pressed(&mut state, Key::ArrowUp, &input), focused("play"));
    // The row's left and right buttons are equally near, and the left comes first. Then comes the
    // right, because it's level with the left, though the menu's top is nearer.
    assert_eq!(pressed(&mut state, Key::ArrowUp, &input), focused("left"));
    assert_eq!(
        pressed(&mut state, Key::ArrowRight, &input),
        focused("right")
    );

    assert_eq!(
        pressed(&mut state, Key::Tab, &input),
        focused("play"),
        "round"
    );
    assert_eq!(pressed(&mut state, Key::Tab, &input), focused("options"));
    assert_eq!(pressed(&mut state, Key::Tab, &input), focused("quit"));
    let mut shifted = Input::default();
    shifted.record(&press(Key::ShiftLeft));
    assert_eq!(pressed(&mut state, Key::Tab, &shifted), focused("options"));

    let options = state.named("options").expect("a node");
    state.nodes[options].visible = false;
    assert_eq!(state.focused(), None, "hidden");
    // With none focused, a move focuses the file's focus, here the first focusable.
    assert_eq!(pressed(&mut state, Key::ArrowDown, &input), focused("play"));
    assert_eq!(pressed(&mut state, Key::Tab, &input), focused("quit"));
}

/// A click presses the button it went down on when let go over it.
///
/// The cursor focuses a button it comes over. Enter, Space and pad South press the focused button,
/// not on key repeat. A disabled button takes neither. Escape and pad East ask for back. A stick
/// steps once per push, however it wavers, and again only after returning near rest.
#[test]
fn a_click_or_a_key_presses_a_button_by_its_name() {
    let mut state = laid(MENU, 1920.0);
    let input = Input::default();
    let at = |state: &State, name: &str| {
        let [x, y, width, height] = rect(state, name);
        Some(Vec2::new(x + width / 2.0, y + height / 2.0))
    };
    let moved = Event::CursorMoved { x: 0.0, y: 0.0 };
    let button = |pressed| Event::MouseButton {
        button: MouseButton::Left,
        pressed,
    };
    let over = at(&state, "options");
    let event = state.send(&moved, over, &input);
    assert_eq!(event, Some(UiEvent::Focused("options".into())));
    assert_eq!(state.send(&button(true), over, &input), None);
    let options = state.named("options").expect("a node");
    assert_eq!(state.look(options), PRESSED);
    let event = state.send(&button(false), over, &input);
    assert_eq!(event, Some(UiEvent::Pressed("options".into())));
    assert_eq!(state.look(options), FOCUSED);
    // Let go over another button, a click presses nothing.
    state.send(&button(true), over, &input);
    assert_eq!(state.send(&button(false), at(&state, "play"), &input), None);
    // A disabled button takes neither focus nor click.
    let credits = at(&state, "credits");
    assert_eq!(state.send(&moved, credits, &input), None);
    assert_eq!(state.send(&button(true), credits, &input), None);
    assert_eq!(state.send(&button(false), credits, &input), None);

    let enter = state.send(&Event::key(Key::Enter, true, false), None, &input);
    assert_eq!(enter, Some(UiEvent::Pressed("options".into())));
    assert_eq!(state.look(options), PRESSED, "held");
    assert_eq!(
        state.send(&Event::key(Key::Enter, false, false), None, &input),
        None
    );
    assert_eq!(state.look(options), FOCUSED, "let go");
    assert_eq!(
        state.send(&Event::key(Key::Space, true, true), None, &input),
        None
    );
    let back = state.send(&Event::key(Key::Escape, true, false), None, &input);
    assert_eq!(back, Some(UiEvent::Back));

    let pad = |button, pressed| Event::PadButton {
        pad: crate::Pad(0),
        button,
        pressed,
    };
    let down = state.send(&pad(PadButton::DPadDown, true), None, &input);
    assert_eq!(down, Some(UiEvent::Focused("quit".into())));
    let south = state.send(&pad(PadButton::South, true), None, &input);
    assert_eq!(south, Some(UiEvent::Pressed("quit".into())));
    assert_eq!(
        state.send(&pad(PadButton::East, true), None, &input),
        Some(UiEvent::Back)
    );
    let stick = |x: f32, y: f32| Event::PadStick {
        pad: crate::Pad(0),
        stick: Stick::Left,
        value: Vec2::new(x, y),
    };
    let up = state.send(&stick(0.0, 0.8), None, &input);
    assert_eq!(up, Some(UiEvent::Focused("options".into())));
    // Held near the diagonal, wavering across it, it doesn't step again.
    for (x, y) in [(0.45, 0.62), (0.62, 0.45), (0.45, 0.62), (0.7, 0.68)] {
        assert_eq!(
            state.send(&stick(x, y), None, &input),
            None,
            "held at {x}, {y}"
        );
    }
    assert_eq!(
        state.send(&stick(0.2, 0.1), None, &input),
        None,
        "near rest"
    );
    let again = state.send(&stick(0.1, 0.8), None, &input);
    assert_eq!(again, Some(UiEvent::Focused("play".into())));
}

/// On reload, a node keeps the text and visibility code set, where the same-named node still has
/// text.
///
/// The focus stays on its button by name wherever the button moved, else goes to the file's focus.
#[test]
fn a_reload_keeps_the_focus_and_what_code_set_by_name() {
    let menu = r#"(focus: "play", nodes: [Column(children: [
        Button(name: "play", text: "PLAY"),
        Button(name: "options", text: "OPTIONS"),
        Text(name: "score", text: "0"),
        Text(name: "title", text: "MENU"),
    ])])"#;
    let mut uis = Uis::default();
    let file = uis.add_file(
        "menu".into(),
        "ui/menu.ui".into(),
        parse(menu).unwrap(),
        None,
    );
    let ui = uis.add(file, "menu");
    let state = uis.state(ui);
    let options = state.named("options").expect("a node");
    state.focus = Some(options);
    let score = state.named("score").expect("a node");
    state.nodes[score].text = "120".to_owned();
    state.set[score].text = true;
    let title = state.named("title").expect("a node");
    state.nodes[title].visible = false;
    state.set[title].visible = true;
    // Reordered, with the score and title texts changed and a button added.
    let edited = r#"(focus: "play", nodes: [Column(children: [
        Text(name: "title", text: "MAIN MENU"),
        Button(name: "play", text: "PLAY"),
        Button(name: "quit", text: "QUIT"),
        Button(name: "options", text: "SETTINGS"),
        Text(name: "score", text: "SCORE"),
    ])])"#;
    uis.reload(file, parse(edited).unwrap());
    let state = uis.state(ui);
    assert_eq!(state.focus, state.named("options"), "by its name");
    let score = state.named("score").expect("a node");
    assert_eq!(state.nodes[score].text, "120", "what code set");
    let options = state.named("options").expect("a node");
    assert_eq!(
        state.nodes[options].text, "SETTINGS",
        "what code didn't set"
    );
    let title = state.named("title").expect("a node");
    assert!(!state.nodes[title].visible);
    assert_eq!(state.nodes[title].text, "MAIN MENU");
    // With the focused button gone, the focus goes to the file's focus.
    let without = r#"(focus: "play", nodes: [Button(name: "play")])"#;
    uis.reload(file, parse(without).unwrap());
    assert_eq!(uis.state(ui).focus, Some(0));
}

/// The tool API's `ui` lists each UI's nodes laid out, in canvas units and view pixels, with
/// visibility, text and button state.
#[cfg(feature = "dev")]
#[test]
fn the_tool_api_lists_each_uis_nodes() {
    let mut uis = Uis::default();
    let file = uis.add_file(
        "5f3c9a1e07b2d846".into(),
        "ui/menu.ui".into(),
        parse(MENU).unwrap(),
        None,
    );
    let ui = uis.add(file, "menu");
    let state = uis.state(ui);
    let quit = state.named("quit").expect("a node");
    state.pressed = Some((quit, Press::Key));
    state.focus = Some(quit);
    let mut fonts = Fonts::new(&mut Textures::default());
    // 720 pixels high: two thirds of a pixel a unit.
    let view = Viewport {
        origin: [10, 20],
        size: [1280, 720],
    };
    let listed = uis.listed(&mut fonts, Some(view));
    assert_eq!(listed.view, [1280, 720]);
    let [ui] = &listed.uis[..] else {
        panic!("one UI: {listed:?}");
    };
    assert_eq!(
        (&*ui.name, &*ui.asset, &*ui.path),
        ("menu", "5f3c9a1e07b2d846", "ui/menu.ui")
    );
    assert!(ui.input && !ui.drawn);
    assert_eq!(ui.focus.as_deref(), Some("quit"));
    let node = |name: &str| {
        let found = ui
            .nodes
            .iter()
            .find(|node| node.name.as_deref() == Some(name));
        found.unwrap_or_else(|| panic!("a node `{name}`"))
    };
    let play = node("play");
    assert_eq!(play.kind, gg_api::UiKind::Button);
    assert_eq!(play.parent, Some(0));
    assert_eq!(play.rect, [760.0, 350.0, 400.0, 80.0]);
    let pixels = [760.0, 350.0, 400.0, 80.0].map(|units: f32| units * (720.0 / 1080.0));
    assert_eq!(play.pixels, pixels);
    assert_eq!(play.text.as_deref(), Some("PLAY"));
    assert!(play.visible && !play.focused && !play.pressed && !play.disabled);
    let quit = node("quit");
    assert!(quit.focused && quit.pressed);
    assert!(node("credits").disabled);
    assert_eq!(node("room").text, None);
    let json = serde_json::to_value(&listed).expect("JSON");
    assert_eq!(json["uis"][0]["nodes"][1]["kind"], "button");
}

/// A widgets UI whose sizes are all fixed, so each position is known.
///
/// - A centered column of a slider, toggle, drop-down, text field and button, each 400 wide.
/// - A list of six buttons on the right edge, 250 high, reaching 530 down.
const WIDGETS: &str = r#"(
    focus: "volume",
    nodes: [
        Column(
            name: "options",
            gap: 20.0,
            children: [
                Slider(name: "volume", step: 0.1, value: 0.5),
                Toggle(name: "sound", text: "SOUND", width: Fixed(400.0), height: Fixed(60.0)),
                Dropdown(
                    name: "difficulty",
                    options: ["EASY", "NORMAL", "HARD"],
                    choice: 1,
                    width: Fixed(400.0),
                    height: Fixed(60.0),
                ),
                Field(
                    name: "player",
                    hint: "NAME",
                    most: 8,
                    width: Fixed(400.0),
                    height: Fixed(60.0),
                ),
                Button(name: "done", text: "DONE", width: Fixed(400.0), height: Fixed(60.0)),
            ],
        ),
        List(
            name: "saves",
            anchor: (End, Center),
            width: Fixed(300.0),
            height: Fixed(250.0),
            gap: 10.0,
            children: [
                Button(name: "save_0", width: Fixed(300.0), height: Fixed(80.0)),
                Button(name: "save_1", width: Fixed(300.0), height: Fixed(80.0)),
                Button(name: "save_2", width: Fixed(300.0), height: Fixed(80.0)),
                Button(name: "save_3", width: Fixed(300.0), height: Fixed(80.0)),
                Button(name: "save_4", width: Fixed(300.0), height: Fixed(80.0)),
                Button(name: "save_5", width: Fixed(300.0), height: Fixed(80.0)),
            ],
        ),
    ],
)"#;

fn press(key: Key) -> Event<'static> {
    Event::key(key, true, false)
}

fn pad(button: PadButton) -> Event<'static> {
    Event::PadButton {
        pad: crate::Pad(0),
        button,
        pressed: true,
    }
}

fn click(pressed: bool) -> Event<'static> {
    Event::MouseButton {
        button: MouseButton::Left,
        pressed,
    }
}

/// The point `along` node `name`'s width, halfway down it.
fn on(state: &State, name: &str, along: f32) -> Option<Vec2> {
    let [x, y, width, height] = rect(state, name);
    Some(Vec2::new(x + width * along, y + height / 2.0))
}

fn number(event: Option<UiEvent>) -> f32 {
    match event {
        Some(UiEvent::Changed(_, UiValue::Number(number))) => number,
        other => panic!("a slider's change: {other:?}"),
    }
}

fn changed(name: &str, value: UiValue) -> Option<UiEvent> {
    Some(UiEvent::Changed(name.into(), value))
}

/// Widgets read with their kinds' defaults. A list filling its parent takes the room it's given.
///
/// These are refused with their codes: a widget without a name, a field its kind doesn't take, bad
/// slider bounds or value, a drop-down without options or with a bad choice, an over-full text
/// field.
#[test]
fn widgets_read_from_their_file_and_are_refused_with_their_codes() {
    let state = laid(WIDGETS, 1920.0);
    assert_eq!(
        rect(&state, "volume"),
        [760.0, 356.0, 400.0, 48.0],
        "a slider's size"
    );
    assert_eq!(rect(&state, "player"), [760.0, 584.0, 400.0, 60.0]);
    assert_eq!(rect(&state, "saves"), [1620.0, 415.0, 300.0, 250.0]);
    let volume = &state.nodes[state.named("volume").expect("a node")];
    let slider = Widget::Slider {
        min: 0.0,
        max: 1.0,
        step: 0.1,
        value: 0.5,
    };
    assert_eq!(volume.widget, slider);
    let player = &state.nodes[state.named("player").expect("a node")];
    assert_eq!(
        player.align,
        [Align::Start, Align::Center],
        "a field's text from its left"
    );
    assert!(
        state.nodes[state.named("saves").expect("a node")].clips,
        "a list clips"
    );
    assert_eq!(state.focused(), state.named("volume"), "the file's focus");
    // A list filling its parent takes the room given, however much it holds.
    let filled = r#"(nodes: [Column(height: Fixed(300.0), children: [
        Stack(height: Fixed(100.0)),
        List(name: "filled", height: Fill(1.0), children: [
            Stack(width: Fixed(50.0), height: Fixed(500.0)),
        ]),
    ])])"#;
    assert_eq!(rect(&laid(filled, 1920.0), "filled")[2..], [50.0, 200.0]);
    for (text, code) in [
        ("(nodes: [Slider()])", "ui.unnamed_widget"),
        (
            "(nodes: [Field(name: \"a\", options: [\"b\"])])",
            "ui.bad_field",
        ),
        ("(nodes: [Text(clip: true)])", "ui.bad_field"),
        (
            "(nodes: [Slider(name: \"a\", min: 1.0, max: 1.0)])",
            "ui.bad_value",
        ),
        ("(nodes: [Slider(name: \"a\", value: 2.0)])", "ui.bad_value"),
        ("(nodes: [Slider(name: \"a\", max: 1e7)])", "ui.bad_value"),
        ("(nodes: [Dropdown(name: \"a\")])", "ui.bad_field"),
        (
            "(nodes: [Dropdown(name: \"a\", options: [])])",
            "ui.bad_field",
        ),
        (
            "(nodes: [Dropdown(name: \"a\", options: [\"b\"], choice: 1)])",
            "ui.bad_value",
        ),
        ("(nodes: [Field(name: \"a\", most: 0)])", "ui.bad_value"),
        (
            "(nodes: [Field(name: \"a\", most: 2, text: \"abc\")])",
            "ui.bad_value",
        ),
        (
            "(nodes: [Field(name: \"a\", text: \"a\\nb\")])",
            "ui.bad_value",
        ),
    ] {
        let error = parse(text)
            .err()
            .unwrap_or_else(|| panic!("{text} is refused"));
        assert_eq!(error.code(), code, "{text}: {error:#}");
    }
    let focus = "(focus: \"a\", nodes: [Toggle(name: \"a\")])";
    parse(focus).expect("a toggle takes the focus");
}

/// A slider steps by its step with the left and right arrows (also on repeat), the D-pad and the
/// stick (once per push).
///
/// Home and End take it to its ends, no further. A click on its track sets the nearest step. A drag
/// keeps setting it, and the slider stays pressed until let go. Each change gives its new value,
/// and nothing changing gives none. Up and down arrows move the focus.
#[test]
fn a_slider_steps_by_keys_and_a_pad_and_follows_the_mouse() {
    let mut state = laid(WIDGETS, 1920.0);
    let input = Input::default();
    let near = |got: f32, want: f32| assert!((got - want).abs() < 1e-5, "{got}, not {want}");
    near(
        number(state.send(&press(Key::ArrowRight), None, &input)),
        0.6,
    );
    let repeat = Event::key(Key::ArrowRight, true, true);
    near(number(state.send(&repeat, None, &input)), 0.7);
    near(
        number(state.send(&pad(PadButton::DPadLeft), None, &input)),
        0.6,
    );
    let stick = |x: f32| Event::PadStick {
        pad: crate::Pad(0),
        stick: Stick::Left,
        value: Vec2::new(x, 0.0),
    };
    near(number(state.send(&stick(0.9), None, &input)), 0.7);
    assert_eq!(state.send(&stick(0.95), None, &input), None, "once a push");
    near(number(state.send(&press(Key::End), None, &input)), 1.0);
    assert_eq!(
        state.send(&press(Key::ArrowRight), None, &input),
        None,
        "its end"
    );
    near(number(state.send(&press(Key::Home), None, &input)), 0.0);
    // The track runs from 784 to 1136, inside its padding: 73% along is 0.7, a step.
    let moved = Event::CursorMoved { x: 0.0, y: 0.0 };
    let at = on(&state, "volume", 0.0).map(|at| at + Vec2::new(24.0 + 352.0 * 0.73, 0.0));
    state.send(&moved, at, &input);
    near(number(state.send(&click(true), at, &input)), 0.7);
    let volume = state.named("volume").expect("a node");
    assert_eq!(state.look(volume), PRESSED, "held as it's dragged");
    // Dragged past its end and off it vertically, it stays at its end.
    let past = at.map(|at| at + Vec2::new(400.0, -200.0));
    near(number(state.send(&moved, past, &input)), 1.0);
    assert_eq!(state.send(&moved, past, &input), None);
    assert_eq!(state.send(&click(false), past, &input), None);
    assert_eq!(state.look(volume), FOCUSED, "let go");
    // A drag ends if the slider is hidden or disabled, like when a menu page closes.
    for hide in [true, false] {
        state.send(&click(true), at, &input);
        match hide {
            true => state.nodes[volume].visible = false,
            false => state.nodes[volume].disabled = true,
        }
        let start = on(&state, "volume", 0.0);
        assert_eq!(state.send(&moved, start, &input), None, "hidden: {hide}");
        assert_eq!(state.pressed, None, "hidden: {hide}");
        (state.nodes[volume].visible, state.nodes[volume].disabled) = (true, false);
    }
    near(
        number(state.send(&press(Key::ArrowLeft), None, &input)),
        0.6,
    );
    let event = state.send(&press(Key::ArrowDown), None, &input);
    assert_eq!(event, Some(UiEvent::Focused("sound".into())));
}

/// A slider off its step grid (from `min`) steps to the next grid point either way. Keys and a
/// drag reach `max` past the last point, like they reach `min`.
#[test]
fn a_slider_steps_to_its_grid_and_reaches_its_ends() {
    let text = r#"(focus: "coarse", nodes: [
        Slider(name: "coarse", step: 0.3, value: 1.0),
    ])"#;
    let mut state = laid(text, 1920.0);
    let input = Input::default();
    let near = |got: f32, want: f32| assert!((got - want).abs() < 1e-5, "{got}, not {want}");
    let send = |state: &mut State, key| number(state.send(&press(key), None, &input));
    near(send(&mut state, Key::ArrowLeft), 0.9);
    near(send(&mut state, Key::ArrowLeft), 0.6);
    near(send(&mut state, Key::ArrowRight), 0.9);
    near(send(&mut state, Key::ArrowRight), 1.0);
    assert_eq!(
        state.send(&press(Key::ArrowRight), None, &input),
        None,
        "its max"
    );
    // The track runs from 784 to 1136. Its end is `max`, 97% along is nearer `max` than 0.9, and
    // its start is `min`.
    let moved = Event::CursorMoved { x: 0.0, y: 0.0 };
    let along = |state: &State, share: f32| {
        on(state, "coarse", 0.0).map(|at| at + Vec2::new(24.0 + 352.0 * share, 0.0))
    };
    near(
        number(state.send(&click(true), along(&state, 0.0), &input)),
        0.0,
    );
    near(number(state.send(&moved, along(&state, 0.5), &input)), 0.6);
    near(number(state.send(&moved, along(&state, 0.97), &input)), 1.0);
    near(number(state.send(&moved, along(&state, 0.92), &input)), 0.9);
    near(number(state.send(&moved, along(&state, 1.0), &input)), 1.0);
}

/// A toggle flips by Enter, Space and pad South, held pressed until let go.
///
/// A click flips it when let go over it, not off it. Left and right arrows move the focus, like a
/// button's do.
#[test]
fn a_toggle_flips_by_a_press_or_a_click() {
    let mut state = laid(WIDGETS, 1920.0);
    let input = Input::default();
    state.send(&press(Key::ArrowDown), None, &input);
    assert_eq!(state.focused(), state.named("sound"));
    let event = state.send(&press(Key::Enter), None, &input);
    assert_eq!(event, changed("sound", UiValue::On(true)));
    let sound = state.named("sound").expect("a node");
    assert_eq!(state.look(sound), PRESSED);
    let up = Event::key(Key::Enter, false, false);
    state.send(&up, None, &input);
    assert_eq!(state.look(sound), FOCUSED);
    let event = state.send(&press(Key::Space), None, &input);
    assert_eq!(event, changed("sound", UiValue::On(false)));
    let event = state.send(&pad(PadButton::South), None, &input);
    assert_eq!(event, changed("sound", UiValue::On(true)));
    let over = on(&state, "sound", 0.5);
    assert_eq!(state.send(&click(true), over, &input), None);
    let event = state.send(&click(false), over, &input);
    assert_eq!(event, changed("sound", UiValue::On(false)));
    state.send(&click(true), over, &input);
    let off = on(&state, "done", 0.5);
    assert_eq!(
        state.send(&click(false), off, &input),
        None,
        "let go off it"
    );
    // To the list's first button, level with it.
    let event = state.send(&press(Key::ArrowRight), None, &input);
    assert_eq!(event, Some(UiEvent::Focused("save_0".into())));
}

/// Left and right arrows step a drop-down's choice within its options.
///
/// Enter or a click opens the options with the choice lit, and the open options take every event.
/// The arrows and the stick light another option. Enter, or letting go of a click over an option,
/// chooses it and closes the options with a change. Escape, pad East or a click outside closes
/// them unchanged.
#[test]
fn a_dropdown_steps_and_chooses_from_its_options() {
    let mut state = laid(WIDGETS, 1920.0);
    let input = Input::default();
    let dropdown = state.named("difficulty").expect("a node");
    state.focus = Some(dropdown);
    let event = state.send(&press(Key::ArrowRight), None, &input);
    assert_eq!(event, changed("difficulty", UiValue::Choice(2)));
    assert_eq!(
        state.send(&press(Key::ArrowRight), None, &input),
        None,
        "its last"
    );
    let event = state.send(&press(Key::ArrowLeft), None, &input);
    assert_eq!(event, changed("difficulty", UiValue::Choice(1)));
    assert_eq!(state.send(&press(Key::Enter), None, &input), None);
    let open = Open {
        node: dropdown,
        lit: 1,
        held: false,
    };
    assert_eq!(state.open, Some(open));
    assert_eq!(state.look(dropdown), PRESSED, "open");
    // The arrows light options and no longer move the focus.
    assert_eq!(state.send(&press(Key::ArrowUp), None, &input), None);
    assert_eq!(state.open.map(|open| open.lit), Some(0));
    let event = state.send(&press(Key::Enter), None, &input);
    assert_eq!(event, changed("difficulty", UiValue::Choice(0)));
    assert_eq!(state.open, None, "closed by its choice");
    state.send(&pad(PadButton::South), None, &input);
    let stick = Event::PadStick {
        pad: crate::Pad(0),
        stick: Stick::Left,
        value: Vec2::new(0.0, -0.9),
    };
    state.send(&stick, None, &input);
    assert_eq!(state.open.map(|open| open.lit), Some(1));
    assert_eq!(state.send(&press(Key::Escape), None, &input), None);
    assert_eq!(state.open, None, "closed as it was, without back");
    // Options open below, each as tall as the drop-down. HARD is the third.
    let over = on(&state, "difficulty", 0.5);
    state.send(&click(true), over, &input);
    assert_eq!(state.send(&click(false), over, &input), None);
    assert!(state.open.is_some(), "a click opens it");
    let hard = over.map(|at| at + Vec2::new(0.0, 60.0 * 3.0));
    state.send(&Event::CursorMoved { x: 0.0, y: 0.0 }, hard, &input);
    assert_eq!(
        state.open.map(|open| open.lit),
        Some(2),
        "lit under the cursor"
    );
    state.send(&click(true), hard, &input);
    let event = state.send(&click(false), hard, &input);
    assert_eq!(event, changed("difficulty", UiValue::Choice(2)));
    state.send(&press(Key::Enter), None, &input);
    let outside = Some(Vec2::new(100.0, 100.0));
    assert_eq!(state.send(&click(true), outside, &input), None);
    assert_eq!(state.open, None, "a click outside closes it");
    state.send(&press(Key::Enter), None, &input);
    assert_eq!(state.send(&pad(PadButton::East), None, &input), None);
    assert_eq!(state.open, None);
}

/// Hiding or disabling a drop-down, or reloading its file, closes its open options.
///
/// The next event goes to the rest as if the options never opened.
#[test]
fn an_open_dropdown_closes_as_its_hidden_disabled_or_read_again() {
    let mut uis = Uis::default();
    let document = parse(WIDGETS).unwrap_or_else(|error| panic!("{error:#}"));
    let file = uis.add_file("widgets".into(), "widgets.ui".into(), document, None);
    let ui = uis.add(file, "widgets");
    let input = Input::default();
    let state = uis.state(ui);
    let dropdown = state.named("difficulty").expect("a node");
    let open = |state: &mut State| {
        state.focus = Some(dropdown);
        state.send(&press(Key::Enter), None, &input);
        assert!(state.open.is_some(), "open");
    };
    open(state);
    state.nodes[dropdown].visible = false;
    state.laid_for = None;
    // Hidden, the down arrow moves the focus instead of lighting an option.
    let event = state.send(&press(Key::ArrowDown), None, &input);
    assert_eq!(
        event,
        Some(UiEvent::Focused("volume".into())),
        "the file's focus"
    );
    assert_eq!(state.open, None);
    state.nodes[dropdown].visible = true;
    state.laid_for = None;
    open(state);
    state.nodes[dropdown].disabled = true;
    assert_eq!(
        state.send(&press(Key::Escape), None, &input),
        Some(UiEvent::Back)
    );
    assert_eq!(state.open, None);
    state.nodes[dropdown].disabled = false;
    open(state);
    uis.reload(
        file,
        parse(WIDGETS).unwrap_or_else(|error| panic!("{error:#}")),
    );
    assert_eq!(uis.state(ui).open, None, "read again");
}

/// A text field takes the focus by a click (not hover), with the caret where clicked.
///
/// It takes typed text at the caret, up to its limit, with no control characters. Arrows, Home and
/// End move the caret. Shift selects and Ctrl+A (Cmd+A on macOS) selects all. Typing or Backspace
/// replaces the selection. Backspace and Delete cut a character either side. Space types without
/// pressing. Enter presses. The down arrow moves the focus on.
#[test]
fn a_text_field_takes_typed_text_at_its_caret() {
    let mut state = laid(WIDGETS, 1920.0);
    let mut input = Input::default();
    let field = state.named("player").expect("a node");
    let moved = Event::CursorMoved { x: 0.0, y: 0.0 };
    let over = on(&state, "player", 0.9);
    assert_eq!(
        state.send(&moved, over, &input),
        None,
        "hovered, not focused"
    );
    let event = state.send(&click(true), over, &input);
    assert_eq!(event, Some(UiEvent::Focused("player".into())));
    state.send(&click(false), over, &input);
    let text = |state: &State| state.nodes[field].text.clone();
    let typed = |text: &str| changed("player", UiValue::Text(text.to_owned()));
    // The cursor passing over a button leaves the focus on the field.
    let done = on(&state, "done", 0.5);
    assert_eq!(
        state.send(&moved, done, &input),
        None,
        "the field keeps the focus"
    );
    assert_eq!(state.focused(), Some(field));
    assert_eq!(state.send(&Event::Text("ab"), None, &input), typed("ab"));
    assert_eq!(
        state.send(&Event::Text("\u{8}"), None, &input),
        None,
        "no control character"
    );
    // Space types, because its text event follows. It presses nothing.
    assert_eq!(state.send(&press(Key::Space), None, &input), None);
    assert_eq!(state.send(&Event::Text(" "), None, &input), typed("ab "));
    assert_eq!(
        state.send(&Event::Text("cdefgh"), None, &input),
        typed("ab cdefg"),
        "8 at most"
    );
    assert_eq!(state.send(&Event::Text("i"), None, &input), None, "full");
    state.send(&press(Key::Home), None, &input);
    state.send(&press(Key::ArrowRight), None, &input);
    assert_eq!(
        state.send(&press(Key::Delete), None, &input),
        typed("a cdefg")
    );
    assert_eq!(
        state.send(&press(Key::Backspace), None, &input),
        typed(" cdefg")
    );
    assert_eq!(
        state.send(&press(Key::Backspace), None, &input),
        None,
        "at its start"
    );
    // Shift+End selects to the end, and typing replaces the selection.
    input.record(&press(Key::ShiftLeft));
    state.send(&press(Key::ArrowRight), None, &input);
    state.send(&press(Key::End), None, &input);
    assert_eq!((state.caret.from, state.caret.at), (0, 6));
    input.record(&Event::key(Key::ShiftLeft, false, false));
    assert_eq!(state.send(&Event::Text("é"), None, &input), typed("é"));
    assert_eq!(state.caret.at, 2, "after its two bytes");
    // Ctrl+A (Cmd+A on macOS) selects all, and Backspace cuts it.
    state.send(&Event::Text("xy"), None, &input);
    input.record(&press(if cfg!(target_os = "macos") {
        Key::SuperLeft
    } else {
        Key::ControlLeft
    }));
    state.send(&press(Key::KeyA), None, &input);
    assert_eq!(state.send(&press(Key::Backspace), None, &input), typed(""));
    assert_eq!(text(&state), "");
    let event = state.send(&press(Key::Enter), None, &input);
    assert_eq!(event, Some(UiEvent::Pressed("player".into())));
    let event = state.send(&press(Key::ArrowDown), None, &input);
    assert_eq!(event, Some(UiEvent::Focused("done".into())));
    assert_eq!(
        state.send(&Event::Text("z"), None, &input),
        None,
        "not focused"
    );
    // A click puts the caret at the nearest boundary.
    state.nodes[field].text = "iiiiwwww".to_owned();
    let start = on(&state, "player", 0.0).map(|at| at + Vec2::new(24.0, 0.0));
    state.send(&click(true), start, &input);
    assert_eq!(state.caret.at, 0, "at its start");
    let end = on(&state, "player", 0.99);
    state.send(&click(true), end, &input);
    assert_eq!(state.caret.at, 8, "past its end");
}

/// A text field takes a paste at the caret, over the selection.
///
/// It takes the paste's first line minus control characters, up to its limit. Ctrl+C copies the
/// selection and Ctrl+X cuts it (Cmd on macOS), nothing if the selection is empty. Ctrl+V types
/// nothing itself. The paste follows.
#[test]
fn a_text_field_pastes_at_its_caret_and_copies_its_selection() {
    let mut state = laid(WIDGETS, 1920.0);
    let mut input = Input::default();
    let over = on(&state, "player", 0.9);
    state.send(&click(true), over, &input);
    state.send(&click(false), over, &input);
    let typed = |text: &str| changed("player", UiValue::Text(text.to_owned()));
    let paste = |text| Event::Paste(text);
    assert_eq!(
        state.send(&paste("ab\tc\r\nsecond"), None, &input),
        typed("abc")
    );
    // Shift+Home selects it all, and the paste replaces it, 8 at most.
    input.record(&press(Key::ShiftLeft));
    state.send(&press(Key::Home), None, &input);
    input.record(&Event::key(Key::ShiftLeft, false, false));
    assert_eq!(
        state.send(&paste("0123456789"), None, &input),
        typed("01234567")
    );
    // 234 selected.
    state.send(&press(Key::Home), None, &input);
    state.send(&press(Key::ArrowRight), None, &input);
    state.send(&press(Key::ArrowRight), None, &input);
    input.record(&press(Key::ShiftLeft));
    for _ in 0..3 {
        state.send(&press(Key::ArrowRight), None, &input);
    }
    input.record(&Event::key(Key::ShiftLeft, false, false));
    let command = if cfg!(target_os = "macos") {
        Key::SuperLeft
    } else {
        Key::ControlLeft
    };
    input.record(&press(command));
    assert_eq!(state.send(&press(Key::KeyC), None, &input), None);
    assert_eq!(state.copied.take().as_deref(), Some("234"));
    assert_eq!(state.send(&press(Key::KeyX), None, &input), typed("01567"));
    assert_eq!(state.copied.take().as_deref(), Some("234"));
    assert_eq!(state.send(&press(Key::KeyC), None, &input), None);
    assert_eq!(state.copied, None, "nothing selected");
    assert_eq!(state.send(&press(Key::KeyV), None, &input), None);
    assert_eq!(
        state.nodes[state.named("player").expect("a node")].text,
        "01567"
    );
}

/// A shortcut in a text field acts once, sent as a windowed run sends it: the key, the clipboard's
/// text after V, then winit's text for the key unless [`crate::event::typed`] keeps it out.
///
/// Outside macOS, Ctrl+Alt is AltGr and types, as Polish's ą and ć: Windows takes left Ctrl+Alt as
/// it, and gives right Alt without Ctrl, as German's @. macOS has no AltGr, and Ctrl types nothing
/// there.
#[test]
fn a_shortcut_in_a_text_field_types_nothing() {
    let macos = cfg!(target_os = "macos");
    let mut state = laid(WIDGETS, 1920.0);
    let over = on(&state, "player", 0.9);
    state.send(&click(true), over, &Input::default());
    state.send(&click(false), over, &Input::default());
    let field = state.named("player").expect("a node");
    let mut clipboard = String::new();
    // A press of `key` while `held` are, for which winit gives `text`: the field's text and its
    // selection after.
    let mut press_with = |state: &mut State, held: &[Key], key: Key, text: &str| {
        let mut input = Input::default();
        for &held in held {
            input.record(&press(held));
        }
        let modifiers = (held.iter())
            .filter_map(|&held| crate::input::modifier_bit(held))
            .fold(0, |bits, bit| bits | bit);
        state.send(&press(key), None, &input);
        if let Some(copied) = state.copied.take() {
            clipboard = copied;
        }
        if key == Key::KeyV && input.shortcut_down() {
            state.send(&Event::Paste(&clipboard), None, &input);
        }
        if let Some(text) = crate::event::typed(Some(text), modifiers, macos) {
            state.send(&Event::Text(text), None, &input);
        }
        let selected = (state.caret.from, state.caret.at);
        (state.nodes[field].text.clone(), selected)
    };
    let command = if macos {
        Key::SuperLeft
    } else {
        Key::ControlLeft
    };
    state.send(&Event::Text("abc"), None, &Input::default());
    let after = |text: &str, selected| (text.to_owned(), selected);
    let all = press_with(&mut state, &[command], Key::KeyA, "a");
    assert_eq!(all, after("abc", (0, 3)), "selected all");
    let copied = press_with(&mut state, &[command], Key::KeyC, "c");
    assert_eq!(copied, after("abc", (0, 3)), "copied");
    let cut = press_with(&mut state, &[command], Key::KeyX, "x");
    assert_eq!(cut, after("", (0, 0)), "cut");
    let pasted = press_with(&mut state, &[command], Key::KeyV, "v");
    assert_eq!(pasted, after("abc", (3, 3)), "pasted");
    let typing: [(&[Key], Key, &str, &str); 3] = if macos {
        [
            (&[Key::ControlLeft], Key::KeyA, "a", "abc"),
            (&[Key::ControlLeft, Key::AltLeft], Key::KeyA, "å", "abc"),
            (&[Key::AltLeft], Key::KeyA, "å", "abcå"),
        ]
    } else {
        [
            (&[Key::ControlLeft, Key::AltLeft], Key::KeyA, "ą", "abcą"),
            (&[Key::ControlLeft, Key::AltLeft], Key::KeyC, "ć", "abcąć"),
            (&[Key::AltRight], Key::KeyQ, "@", "abcąć@"),
        ]
    };
    for (held, key, text, typed) in typing {
        let (field, _) = press_with(&mut state, held, key, text);
        assert_eq!(field, typed, "{held:?} {key:?} typing {text:?}");
    }
}

/// A copy from a layer's UI goes to the context, for the window to put on the OS clipboard. A paste
/// reaches the field.
#[test]
fn a_ui_s_copies_go_to_the_context() {
    let scratch = crate::dirs::tests::Scratch::new("ui-copies");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("widgets.ui");
    std::fs::write(&path, WIDGETS).expect("a UI");
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    let ui = cx.add_ui("widgets", &path).expect("added");
    ui.set_focus(&mut cx, "player").expect("focused");
    let pasted = ui.event(&mut cx, &Event::Paste("code"));
    assert_eq!(pasted, changed("player", UiValue::Text("code".to_owned())));
    let command = if cfg!(target_os = "macos") {
        Key::SuperLeft
    } else {
        Key::ControlLeft
    };
    for key in [command, Key::ShiftLeft] {
        cx.record_input(&press(key));
    }
    assert_eq!(ui.event(&mut cx, &press(Key::Home)), None);
    ui.event(&mut cx, &press(Key::KeyC));
    assert_eq!(cx.copied.as_deref(), Some("code"));
}

/// Each press and change a UI gives its layer is queued too, by the UI's name, for the next tick.
/// A move of the focus and Back aren't.
#[test]
fn a_uis_presses_and_changes_are_queued_for_the_next_tick() {
    let scratch = crate::dirs::tests::Scratch::new("ui-input");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("widgets.ui");
    std::fs::write(&path, WIDGETS).expect("a UI");
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    let ui = cx.add_ui("options", &path).expect("added");
    ui.set_focus(&mut cx, "player").expect("focused");
    for event in [
        Event::Paste("code"),
        press(Key::Enter),
        press(Key::Tab),
        press(Key::Escape),
    ] {
        ui.event(&mut cx, &event);
    }
    let named = || ("options".to_owned(), "player".to_owned());
    let ((ui, node), (pressed_ui, pressed_node)) = (named(), named());
    let expected = [
        PlayerInput::Text {
            player: 0,
            ui,
            node,
            value: "code".to_owned(),
        },
        PlayerInput::Pressed {
            player: 0,
            ui: pressed_ui,
            node: pressed_node,
        },
    ];
    assert_eq!(*cx.player_input(), expected);
}

/// A list's children lie down from its top, clipped to it.
///
/// The wheel scrolls them no further than they reach, and a relayout keeps the scroll. A child
/// scrolled out takes no click. The focus moving to a child by keys scrolls it into view. The
/// cursor coming over a child at the edge doesn't.
#[test]
fn a_list_scrolls_by_the_wheel_and_to_the_focus() {
    let mut state = laid(WIDGETS, 1920.0);
    let input = Input::default();
    assert_eq!(rect(&state, "save_0"), [1620.0, 415.0, 300.0, 80.0]);
    assert_eq!(rect(&state, "save_5"), [1620.0, 865.0, 300.0, 80.0]);
    let list = state.named("saves").expect("a node");
    let save_0 = state.named("save_0").expect("a node");
    let room = Rect {
        at: Vec2::new(1620.0, 415.0),
        size: Vec2::new(300.0, 250.0),
    };
    assert_eq!(state.laid.clips[save_0], Some(room));
    assert_eq!(state.laid.clips[list], None);
    let over = Some(Vec2::new(1700.0, 500.0));
    let wheel = |y: f32| Event::Scroll(crate::Scroll::Lines { x: 0.0, y });
    assert_eq!(state.send(&wheel(-2.0), over, &input), None);
    state.lay_out_again(1920.0);
    assert_eq!(rect(&state, "save_0")[1], 415.0 - 120.0, "two lines down");
    state.send(&wheel(-10.0), over, &input);
    state.lay_out_again(1920.0);
    // Hidden, like a menu page, then shown again, it keeps its scroll.
    state.nodes[list].visible = false;
    state.lay_out_again(1920.0);
    state.nodes[list].visible = true;
    state.lay_out_again(1920.0);
    assert_eq!(
        state.nodes[list].scroll, 280.0,
        "as far as they reach past it"
    );
    assert_eq!(rect(&state, "save_5")[1], 865.0 - 280.0);
    // save_0, scrolled out, takes no click.
    let hidden = on(&state, "save_0", 0.5);
    state.send(&click(true), hidden, &input);
    assert_eq!(state.send(&click(false), hidden, &input), None);
    state.send(&wheel(20.0), over, &input);
    state.lay_out_again(1920.0);
    assert_eq!(state.nodes[list].scroll, 0.0, "back at its top");
    // The cursor over save_2, half out of view at the bottom, focuses it without scrolling.
    let edge = Some(Vec2::new(1700.0, 660.0));
    let event = state.send(&Event::CursorMoved { x: 0.0, y: 0.0 }, edge, &input);
    assert_eq!(event, Some(UiEvent::Focused("save_2".into())));
    assert_eq!(state.nodes[list].scroll, 0.0);
    // Down by keys to save_3 scrolls it whole into view at the bottom.
    let event = state.send(&press(Key::ArrowDown), None, &input);
    assert_eq!(event, Some(UiEvent::Focused("save_3".into())));
    state.lay_out_again(1920.0);
    let [_, y, _, height] = rect(&state, "save_3");
    assert_eq!(y + height, 415.0 + 250.0, "at its bottom");
    // Tab round past save_5 to the first widget, then Shift+Tab back to save_0, scrolls it into
    // view at the top.
    for _ in 0..2 {
        state.send(&press(Key::Tab), None, &input);
    }
    let event = state.send(&press(Key::Tab), None, &input);
    assert_eq!(event, Some(UiEvent::Focused("volume".into())));
    let mut shifted = Input::default();
    shifted.record(&press(Key::ShiftLeft));
    for _ in 0..6 {
        state.send(&press(Key::Tab), None, &shifted);
    }
    assert_eq!(state.focused(), Some(save_0));
    state.lay_out_again(1920.0);
    assert_eq!(rect(&state, "save_0")[1], 415.0, "at its top");
}

/// Code reads and sets widget values by name, and sets the focus by name, scrolling it into view.
///
/// A slider's value is clamped, and another widget's kind of value is refused. A value set by code
/// or input survives a reload, a slider's clamped to its new bounds. A drop-down's choice past its
/// new options reverts to the file's. A list keeps its scroll.
#[test]
fn values_are_read_and_set_by_name_and_kept_through_a_reload() {
    let scratch = crate::dirs::tests::Scratch::new("ui-widgets");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("widgets.ui");
    std::fs::write(&path, WIDGETS).expect("a UI");
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    let ui = cx.add_ui("widgets", &path).expect("added");
    let value = |cx: &mut Context, name: &str| ui.value(cx, name).expect("a widget");
    assert_eq!(value(&mut cx, "volume"), UiValue::Number(0.5));
    assert_eq!(value(&mut cx, "difficulty"), UiValue::Choice(1));
    ui.set_value(&mut cx, "volume", UiValue::Number(3.0))
        .expect("set");
    assert_eq!(
        value(&mut cx, "volume"),
        UiValue::Number(1.0),
        "within its bounds"
    );
    ui.set_value(&mut cx, "sound", UiValue::On(true))
        .expect("set");
    ui.set_value(&mut cx, "difficulty", UiValue::Choice(2))
        .expect("set");
    let long = UiValue::Text("a name too long\nfor it".to_owned());
    ui.set_value(&mut cx, "player", long).expect("set");
    assert_eq!(
        value(&mut cx, "player"),
        UiValue::Text("a name t".to_owned())
    );
    for (name, wrong, code) in [
        ("volume", UiValue::On(true), "ui.bad_value"),
        ("volume", UiValue::Number(f32::NAN), "ui.bad_value"),
        ("difficulty", UiValue::Choice(3), "ui.bad_value"),
        ("done", UiValue::On(true), "ui.wrong_kind"),
        ("nobody", UiValue::On(true), "ui.no_node"),
    ] {
        let error = ui.set_value(&mut cx, name, wrong).expect_err("refused");
        assert_eq!(error.code(), code, "{name}: {error:#}");
    }
    ui.set_focus(&mut cx, "save_5").expect("focused");
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("save_5"));
    let error = ui.set_focus(&mut cx, "options").expect_err("a column");
    assert_eq!(error.code(), "ui.wrong_kind");
    let parts = cx.ui_parts();
    let state = parts.uis.state(ui);
    state.lay_out_again(1920.0);
    let list = state.named("saves").expect("a node");
    assert_eq!(state.nodes[list].scroll, 280.0, "scrolled to its last");
    // Reloaded with the slider's bounds narrowed and the drop-down's options fewer.
    let edited = WIDGETS
        .replace("step: 0.1, value: 0.5", "max: 0.5")
        .replace("[\"EASY\", \"NORMAL\", \"HARD\"]", "[\"EASY\", \"HARD\"]");
    let document = parse(&edited).unwrap_or_else(|error| panic!("{error:#}"));
    let uis = cx.ui_parts().uis;
    uis.reload(0, document);
    assert_eq!(
        value(&mut cx, "volume"),
        UiValue::Number(0.5),
        "its new max"
    );
    assert_eq!(value(&mut cx, "sound"), UiValue::On(true));
    assert_eq!(
        value(&mut cx, "difficulty"),
        UiValue::Choice(1),
        "the file's"
    );
    assert_eq!(
        value(&mut cx, "player"),
        UiValue::Text("a name t".to_owned())
    );
    let state = cx.ui_parts().uis.state(ui);
    let list = state.named("saves").expect("a node");
    assert_eq!(state.nodes[list].scroll, 280.0, "kept");
}

/// [`State::takes`] takes these events from the layers below.
///
/// - Mouse buttons and wheel over a button, widget (disabled too) or list, not over a panel, stack
///   or nothing.
/// - A release after a press it holds, anywhere.
/// - Everything anywhere while options are open.
/// - Nothing while it takes no input.
#[test]
fn the_mouse_over_a_button_a_widget_or_a_list_is_taken_from_the_layers_below() {
    let mut menu = laid(MENU, 1920.0);
    menu.drawn = Some(0);
    let scroll = Event::Scroll(crate::Scroll::Lines { x: 0.0, y: -1.0 });
    let takes = |state: &State, event: &Event<'_>, at: Option<Vec2>| state.takes(event, at, 0);
    for name in ["play", "credits", "left"] {
        let at = on(&menu, name, 0.5);
        assert!(takes(&menu, &click(true), at), "a press on {name}");
        assert!(takes(&menu, &click(false), at), "a release on {name}");
        assert!(menu.pointer_over(at.expect("a point")), "over {name}");
    }
    for name in ["room", "inside", "corner"] {
        let at = on(&menu, name, 0.5);
        assert!(!takes(&menu, &click(true), at), "a press on {name}");
        assert!(!takes(&menu, &scroll, at), "the wheel over {name}");
    }
    assert!(
        !takes(&menu, &click(true), None),
        "a press outside the view"
    );
    // Held: a release away from the press, like a slider's drag that ends outside it.
    let _ = menu.send(&click(true), on(&menu, "play", 0.5), &Input::default());
    assert!(takes(&menu, &click(false), on(&menu, "room", 0.5)), "held");
    let _ = menu.send(&click(false), on(&menu, "room", 0.5), &Input::default());
    assert!(
        !takes(&menu, &click(false), on(&menu, "room", 0.5)),
        "let go"
    );
    menu.input = false;
    assert!(
        !takes(&menu, &click(true), on(&menu, "play", 0.5)),
        "no input"
    );

    let mut widgets = laid(WIDGETS, 1920.0);
    widgets.drawn = Some(0);
    assert!(
        takes(&widgets, &scroll, on(&widgets, "saves", 0.5)),
        "a list"
    );
    assert!(!takes(&widgets, &scroll, Some(Vec2::new(100.0, 100.0))));
    let at = on(&widgets, "difficulty", 0.5);
    let _ = widgets.send(&click(true), at, &Input::default());
    let _ = widgets.send(&click(false), at, &Input::default());
    assert!(widgets.open.is_some(), "the options are open");
    let far = Some(Vec2::new(100.0, 100.0));
    assert!(
        takes(&widgets, &click(true), far),
        "a click outside the options"
    );
    assert!(takes(&widgets, &scroll, far), "the wheel");
}

/// Open options take the mouse everywhere only while the drop-down shows and isn't disabled, so a
/// game that hides or disables it with options open doesn't lose its clicks.
#[test]
fn options_left_open_under_a_hidden_or_disabled_drop_down_take_nothing() {
    let mut state = laid(WIDGETS, 1920.0);
    state.drawn = Some(0);
    let at = on(&state, "difficulty", 0.5);
    let _ = state.send(&click(true), at, &Input::default());
    let _ = state.send(&click(false), at, &Input::default());
    let far = Some(Vec2::new(100.0, 100.0));
    assert!(state.takes(&click(true), far, 0), "open");
    assert!(state.pointer_over(Vec2::new(100.0, 100.0)));
    let difficulty = state.named("difficulty").expect("a node");
    state.nodes[difficulty].disabled = true;
    assert!(!state.takes(&click(true), far, 0), "disabled");
    assert!(!state.pointer_over(Vec2::new(100.0, 100.0)));
    state.nodes[difficulty].disabled = false;
    state.nodes[difficulty].visible = false;
    assert!(!state.takes(&click(true), far, 0), "hidden");
    assert!(!state.pointer_over(Vec2::new(100.0, 100.0)));
}

/// A UI that didn't draw in the last frame, or takes no input, takes nothing. So a menu no longer
/// drawn doesn't swallow clicks over its invisible buttons.
#[test]
fn a_ui_that_didnt_draw_in_the_last_frame_takes_nothing() {
    let mut state = laid(MENU, 1920.0);
    let at = on(&state, "play", 0.5);
    assert!(!state.takes(&click(true), at, 0), "never drawn");
    state.drawn = Some(3);
    assert!(state.takes(&click(true), at, 3), "drawn this frame");
    assert!(state.takes(&click(true), at, 4), "drawn in the last");
    assert!(!state.takes(&click(true), at, 5), "not for two frames");
}

/// While a text field has the focus, keys and typed text are taken from the layers below.
///
/// So a typed name doesn't walk the player. Pad buttons aren't taken. Without the focus, keys
/// aren't taken.
#[test]
fn keys_and_text_are_taken_while_a_text_field_has_the_focus() {
    let mut state = laid(WIDGETS, 1920.0);
    state.drawn = Some(0);
    let typed = Event::Text("w");
    assert!(
        !state.takes(&press(Key::KeyW), None, 0),
        "the slider's focus"
    );
    assert!(!state.takes(&typed, None, 0));
    let at = on(&state, "player", 0.5);
    let _ = state.send(&click(true), at, &Input::default());
    let _ = state.send(&click(false), at, &Input::default());
    assert!(state.typing().is_some(), "the field has the focus");
    assert!(state.takes(&press(Key::KeyW), None, 0), "a key");
    assert!(state.takes(&typed, None, 0), "text");
    assert!(
        !state.takes(&pad(PadButton::South), None, 0),
        "a pad's button"
    );
}

/// A UI of cards and a list, in a view 1,920 across.
///
/// - Three cards in a row, 200 by 100 with 20 between. The middle one is at x 860 to 1060 and y 490
///   to 590.
/// - A list of two buttons at the top left, 150 high, reaching 200.
const CARDS: &str = r#"(
    nodes: [
        Row(
            name: "hand",
            gap: 20.0,
            children: [
                Button(name: "c0", width: Fixed(200.0), height: Fixed(100.0)),
                Button(name: "c1", width: Fixed(200.0), height: Fixed(100.0)),
                Button(name: "c2", width: Fixed(200.0), height: Fixed(100.0)),
            ],
        ),
        List(
            name: "shelf",
            anchor: (Start, Start),
            width: Fixed(300.0),
            height: Fixed(150.0),
            children: [
                Button(name: "s0", width: Fixed(300.0), height: Fixed(100.0)),
                Button(name: "s1", width: Fixed(300.0), height: Fixed(100.0)),
            ],
        ),
    ],
)"#;

/// A UI with a veil drawn over buttons, in file order:
///
/// - A backing panel.
/// - Two buttons in a row, y 490 to 590: `a` at x 750 to 950, `b` at 970 to 1170.
/// - A veil over the left 1,070 units of the view. It holds `again`, at x 435 to 635.
///
/// The veil covers `a` wholly and `b` in part.
const COVER: &str = r#"(
    focus: "again",
    nodes: [
        Panel(name: "backing", width: Fixed(1000.0), height: Fixed(400.0)),
        Row(
            name: "hand",
            gap: 20.0,
            children: [
                Button(name: "a", width: Fixed(200.0), height: Fixed(100.0)),
                Button(name: "b", width: Fixed(200.0), height: Fixed(100.0)),
            ],
        ),
        Panel(
            name: "veil",
            anchor: (Start, Center),
            width: Fixed(1070.0),
            height: Fill(1.0),
            children: [Button(name: "again", width: Fixed(200.0), height: Fixed(60.0))],
        ),
    ],
)"#;

/// What a click on `name` at `along` its width does: its press and its release.
fn clicked(state: &mut State, name: &str, along: f32) -> [Option<UiEvent>; 2] {
    let at = on(state, name, along);
    let input = Input::default();
    [true, false].map(|down| state.send(&click(down), at, &input))
}

/// A panel drawn over a button takes the pointer there.
///
/// Under the panel, the cursor focuses nothing and a click presses nothing. The veil's own button
/// and the part of a button the veil leaves bare still work. Panels drawn before a button, like its
/// backing, don't block it. A text doesn't cover. A hidden panel covers nothing.
#[test]
fn a_panel_drawn_over_a_button_takes_the_pointer_there() {
    let mut state = laid(COVER, 1920.0);
    state.drawn = Some(0);
    let input = Input::default();
    let moved = Event::CursorMoved { x: 0.0, y: 0.0 };
    assert_eq!(
        state.send(&moved, on(&state, "a", 0.5), &input),
        None,
        "no focus by the cursor"
    );
    assert_eq!(state.focus, state.named("again"));
    assert_eq!(clicked(&mut state, "a", 0.5), [None, None], "covered whole");
    assert_eq!(
        clicked(&mut state, "b", 0.2),
        [None, None],
        "covered in part"
    );
    assert_eq!(state.hovered, None);
    let pressed = |name: &str| Some(UiEvent::Pressed(name.into()));
    let focused = |name: &str| Some(UiEvent::Focused(name.into()));
    assert_eq!(
        clicked(&mut state, "b", 0.9),
        [focused("b"), pressed("b")],
        "bare, though the backing is drawn before it"
    );
    assert_eq!(
        clicked(&mut state, "again", 0.5),
        [focused("again"), pressed("again")],
        "the veil's own"
    );

    // Taken from the layers below like a click on a button is, where a button is covered. Not
    // taken over a veil with nothing under it.
    let covered = on(&state, "a", 0.5).expect("a point");
    assert!(state.pointer_over(covered));
    assert!(state.takes(&click(true), Some(covered), 0));
    assert!(!state.pointer_over(Vec2::new(500.0, 100.0)), "a veil alone");

    // A text, drawn after a button, covers nothing.
    let mut texts = laid(
        r#"(nodes: [
            Button(name: "a", width: Fixed(200.0), height: Fixed(100.0)),
            Text(name: "label", text: "x", width: Fixed(600.0), height: Fixed(600.0)),
        ])"#,
        1920.0,
    );
    let pressed_a = clicked(&mut texts, "a", 0.5);
    assert_eq!(pressed_a, [focused("a"), pressed("a")]);

    let veil = state.named("veil").expect("a node");
    state.nodes[veil].visible = false;
    state.lay_out_again(1920.0);
    assert_eq!(
        clicked(&mut state, "a", 0.5),
        [focused("a"), pressed("a")],
        "the veil hidden"
    );
}

/// A list's own panels don't cover it: the wheel over a panel row scrolls the list.
#[test]
fn a_list_of_panels_scrolls_by_the_wheel_over_them() {
    let mut state = laid(
        r#"(nodes: [
            List(
                name: "rows",
                width: Fixed(300.0),
                height: Fixed(200.0),
                children: [
                    Panel(name: "row_0", width: Fixed(300.0), height: Fixed(150.0)),
                    Panel(name: "row_1", width: Fixed(300.0), height: Fixed(150.0)),
                ],
            ),
        ])"#,
        1920.0,
    );
    let input = Input::default();
    let over = on(&state, "row_0", 0.5);
    let wheel = Event::Scroll(crate::Scroll::Lines { x: 0.0, y: -1.0 });
    state.send(&wheel, over, &input);
    state.lay_out_again(1920.0);
    let rows = state.named("rows").expect("a node");
    assert!(state.nodes[rows].scroll > 0.0, "scrolled over a row");
}

/// A panel covering a node wholly takes it out of the focus's moves by key or pad, Tab and the
/// file's focus.
///
/// A panel covering the node in part leaves it in. The focus the node already has stays.
#[test]
fn focus_moves_skip_a_button_a_panel_wholly_covers() {
    let mut state = laid(COVER, 1920.0);
    let input = Input::default();
    let focused = |name: &str| Some(UiEvent::Focused(name.into()));
    let key = |state: &mut State, key: Key, input: &Input| state.send(&press(key), None, input);
    assert_eq!(key(&mut state, Key::Tab, &input), focused("b"), "past a");
    assert_eq!(key(&mut state, Key::Tab, &input), focused("again"));
    let mut shifted = Input::default();
    shifted.record(&press(Key::ShiftLeft));
    assert_eq!(key(&mut state, Key::Tab, &shifted), focused("b"));
    assert_eq!(
        key(&mut state, Key::ArrowLeft, &input),
        focused("again"),
        "a is nearer, and covered"
    );
    assert_eq!(key(&mut state, Key::ArrowRight, &input), focused("b"));
    assert_eq!(
        state.send(&pad(PadButton::DPadLeft), None, &input),
        focused("again")
    );

    // With none focused, the file's focus if it's reachable, else the first that is.
    state.focus = None;
    assert_eq!(key(&mut state, Key::ArrowDown, &input), focused("again"));
    let edited = COVER.replace("focus: \"again\"", "focus: \"a\"");
    let mut state = laid(&edited, 1920.0);
    state.focus = None;
    assert_eq!(key(&mut state, Key::ArrowDown, &input), focused("b"));

    let a = state.named("a").expect("a node");
    state.focus = Some(a);
    assert_eq!(state.focused(), Some(a), "the focus it has stays");

    let veil = state.named("veil").expect("a node");
    state.nodes[veil].visible = false;
    state.lay_out_again(1920.0);
    assert_eq!(key(&mut state, Key::Tab, &input), focused("b"));
    assert_eq!(key(&mut state, Key::Tab, &input), focused("a"), "round");
}

/// Writes `files` (name and text) to a scratch directory and gives a context with the first added
/// as UI `name`.
///
/// Its view is 1,280 by 720 from (100, 50), so the cursor's pixels are in a scale of two thirds.
fn viewed(scratch: &str, name: &str, text: &str) -> (Context, GameUi) {
    let scratch = crate::dirs::tests::Scratch::new(scratch);
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join(format!("{name}.ui"));
    std::fs::write(&path, text).expect("a UI");
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    let ui = cx.add_ui(name, &path).expect("added");
    let view = Viewport {
        origin: [100, 50],
        size: [1280, 720],
    };
    cx.extract(&mut crate::render_thread::Extracted::default(), view);
    (cx, ui)
}

/// Moves the cursor to canvas point `(x, y)` of the view [`viewed`] makes.
fn point_at(cx: &mut Context, x: f64, y: f64) {
    let event = Event::CursorMoved {
        x: 100.0 + x * 2.0 / 3.0,
        y: 50.0 + y * 2.0 / 3.0,
    };
    cx.record_input(&event);
}

/// `hovered` names the button or widget under the cursor now, disabled or not.
///
/// It doesn't name what a panel covers. It names nothing once the cursor is off all of them,
/// outside the view or gone. There, `focused` stays on the last one the cursor came over.
#[test]
fn hovered_goes_with_the_cursor() {
    let (mut cx, ui) = viewed("ui-hovered", "cover", COVER);
    let hovered = |cx: &mut Context| ui.hovered(cx).map(|name| name.to_string());
    assert_eq!(hovered(&mut cx), None, "no cursor yet");
    point_at(&mut cx, 1150.0, 540.0);
    assert_eq!(hovered(&mut cx).as_deref(), Some("b"));
    point_at(&mut cx, 1010.0, 540.0);
    assert_eq!(hovered(&mut cx), None, "under the veil");
    point_at(&mut cx, 850.0, 540.0);
    assert_eq!(hovered(&mut cx), None, "under the veil");
    point_at(&mut cx, 535.0, 540.0);
    assert_eq!(hovered(&mut cx).as_deref(), Some("again"));
    point_at(&mut cx, 1150.0, 540.0);
    ui.set_disabled(&mut cx, "b", true).expect("disabled");
    assert_eq!(hovered(&mut cx).as_deref(), Some("b"), "disabled too");
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("again"));
    point_at(&mut cx, 1500.0, 100.0);
    assert_eq!(hovered(&mut cx), None, "over nothing");
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("again"), "focus stays");
    point_at(&mut cx, 1150.0, 540.0);
    cx.record_input(&Event::CursorLeft);
    assert_eq!(hovered(&mut cx), None, "the cursor left");
    cx.record_input(&Event::CursorMoved { x: 20.0, y: 20.0 });
    assert_eq!(hovered(&mut cx), None, "outside the view");
    // Hidden, a button is hovered no more.
    point_at(&mut cx, 1150.0, 540.0);
    ui.set_visible(&mut cx, "hand", false).expect("hidden");
    assert_eq!(hovered(&mut cx), None);
}

/// Settles `state`'s layout for a view 1,920 across if it isn't already.
fn settled(state: &mut State) {
    FONTS.with_borrow_mut(|fonts| state.lay_out(fonts, Vec2::new(1920.0, 1080.0)));
}

/// An offset moves a node and its subtree where they draw and where the pointer finds them.
///
/// - It moves no other node or layout.
/// - Offsets add down the tree.
/// - A list's clip moves with it.
/// - An offset takes no new layout.
/// - Code refuses a name no node has and an offset that isn't finite.
/// - A reload keeps it.
#[test]
fn an_offset_moves_where_a_node_draws_and_is_found_and_nothing_else() {
    let (mut cx, ui) = viewed("ui-offset", "cards", CARDS);
    let state = cx.ui_parts().uis.state(ui);
    settled(state);
    let before: Vec<_> = ["hand", "c0", "c1", "c2", "shelf", "s0", "s1"]
        .map(|name| rect(state, name))
        .into();
    assert_eq!(rect(state, "c1"), [860.0, 490.0, 200.0, 100.0]);

    ui.set_offset(&mut cx, "c1", Vec2::new(0.0, -40.0))
        .expect("set");
    let state = cx.ui_parts().uis.state(ui);
    assert_eq!(state.laid_for, Some(Vec2::new(1920.0, 1080.0)), "no layout");
    settled(state);
    let after: Vec<_> = ["hand", "c0", "c1", "c2", "shelf", "s0", "s1"]
        .map(|name| rect(state, name))
        .into();
    for (i, name) in ["hand", "c0", "c1", "c2", "shelf", "s0", "s1"]
        .iter()
        .enumerate()
    {
        if *name == "c1" {
            assert_eq!(after[i], [860.0, 450.0, 200.0, 100.0], "lifted");
        } else {
            assert_eq!(after[i], before[i], "{name} stays");
        }
    }
    // The pointer finds c1 where it draws. Its old bottom strip is bare, and its new top is c1.
    let (middle, strip, top) = (
        Vec2::new(960.0, 500.0),
        Vec2::new(960.0, 580.0),
        Vec2::new(960.0, 455.0),
    );
    assert_eq!(state.pointed_at(middle), state.named("c1"));
    assert_eq!(state.pointed_at(strip), None);
    assert_eq!(state.pointed_at(top), state.named("c1"));
    assert_eq!(
        state.pointed_at(Vec2::new(740.0, 540.0)),
        state.named("c0"),
        "its neighbors stay"
    );

    // The row's offset moves the cards with it, over the lift: they add.
    ui.set_offset(&mut cx, "hand", Vec2::new(10.0, 100.0))
        .expect("set");
    let state = cx.ui_parts().uis.state(ui);
    settled(state);
    assert_eq!(rect(state, "hand")[..2], [640.0 + 10.0, 490.0 + 100.0]);
    assert_eq!(rect(state, "c0")[..2], [650.0, 590.0]);
    assert_eq!(rect(state, "c1")[..2], [870.0, 550.0]);
    ui.set_offset(&mut cx, "hand", Vec2::ZERO).expect("set");
    let state = cx.ui_parts().uis.state(ui);
    settled(state);
    assert_eq!(rect(state, "c0"), before[1], "put back");

    // A list's clip moves with the list. s1 reaches past the list's 150 high, and shows to there.
    let state = cx.ui_parts().uis.state(ui);
    assert_eq!(state.pointed_at(Vec2::new(150.0, 130.0)), state.named("s1"));
    assert_eq!(state.pointed_at(Vec2::new(150.0, 170.0)), None, "clipped");
    ui.set_offset(&mut cx, "shelf", Vec2::new(500.0, 20.0))
        .expect("set");
    let state = cx.ui_parts().uis.state(ui);
    settled(state);
    assert_eq!(state.pointed_at(Vec2::new(150.0, 130.0)), None, "moved");
    assert_eq!(state.pointed_at(Vec2::new(650.0, 40.0)), state.named("s0"));
    assert_eq!(state.pointed_at(Vec2::new(650.0, 150.0)), state.named("s1"));
    assert_eq!(state.pointed_at(Vec2::new(650.0, 190.0)), None, "clipped");

    for (name, offset, code) in [
        ("nobody", Vec2::ZERO, "ui.no_node"),
        ("c0", Vec2::new(f32::NAN, 0.0), "ui.bad_value"),
        ("c0", Vec2::new(0.0, f32::INFINITY), "ui.bad_value"),
    ] {
        let error = ui.set_offset(&mut cx, name, offset).expect_err("refused");
        assert_eq!(error.code(), code, "{name}: {error:#}");
    }

    // Kept by name through a reload, with nodes added.
    let edited = CARDS.replace("name: \"c0\"", "name: \"c9\"");
    let document = parse(&edited).unwrap_or_else(|error| panic!("{error:#}"));
    cx.ui_parts().uis.reload(0, document);
    let state = cx.ui_parts().uis.state(ui);
    settled(state);
    assert_eq!(rect(state, "c1")[..2], [860.0, 450.0], "kept");
    assert_eq!(
        rect(state, "c9")[..2],
        [640.0, 490.0],
        "a renamed node's not"
    );
    assert_eq!(rect(state, "s0")[..2], [500.0, 20.0]);
}

/// The tool API lists a node's own offset where it isn't zero, beside its rectangle as moved.
#[cfg(feature = "dev")]
#[test]
fn the_tool_api_lists_a_nodes_offset_when_it_has_one() {
    let mut uis = Uis::default();
    let file = uis.add_file(
        "5f3c9a1e07b2d846".into(),
        "ui/cards.ui".into(),
        parse(CARDS).unwrap(),
        None,
    );
    let ui = uis.add(file, "cards");
    let state = uis.state(ui);
    let hand = state.named("hand").expect("a node");
    state.nodes[hand].offset = Vec2::new(0.0, -30.0);
    state.unsettled = true;
    let mut fonts = Fonts::new(&mut Textures::default());
    let view = Viewport {
        origin: [0, 0],
        size: [1920, 1080],
    };
    let listed = uis.listed(&mut fonts, Some(view));
    let nodes = &listed.uis[0].nodes;
    let node = |name: &str| {
        let found = nodes.iter().find(|node| node.name.as_deref() == Some(name));
        found.unwrap_or_else(|| panic!("a node `{name}`"))
    };
    assert_eq!(node("hand").offset, [0.0, -30.0]);
    assert_eq!(node("c1").offset, [0.0, 0.0], "its own, not its parent's");
    assert_eq!(node("c1").rect, [860.0, 460.0, 200.0, 100.0], "moved");
    let json = serde_json::to_value(&listed).expect("JSON");
    assert_eq!(
        json["uis"][0]["nodes"][0]["offset"],
        serde_json::json!([0.0, -30.0])
    );
    assert!(
        json["uis"][0]["nodes"][1].get("offset").is_none(),
        "left out"
    );
}

/// A refused set warns once per node and code, and later refusals allocate nothing for their
/// message. A reload that drops a node code set warns once, and the old refusals warn again.
#[test]
fn a_refused_set_warns_once_per_node_and_code() {
    let logged = crate::testing::logged();
    let (mut cx, ui) = viewed("ui-refused", "cover", COVER);
    let codes = || {
        let codes = logged.codes.try_iter();
        codes
            .filter(|code| code.starts_with("ui."))
            .collect::<Vec<_>>()
    };
    let first = ui
        .set_text(&mut cx, "renamed", "GONE")
        .expect_err("no node");
    assert!(first.to_string().contains("`renamed`"), "{first}");
    let again = ui
        .set_text(&mut cx, "renamed", "GONE")
        .expect_err("no node");
    assert_eq!(again.code(), "ui.no_node");
    assert_eq!(again.to_string(), REFUSED_AGAIN);
    let offset = ui.set_offset(&mut cx, "renamed", Vec2::ZERO);
    assert_eq!(offset.expect_err("no node").to_string(), REFUSED_AGAIN);
    let kind = ui
        .set_text(&mut cx, "backing", "X")
        .expect_err("a panel says nothing");
    assert_eq!(kind.code(), "ui.wrong_kind");
    assert!(ui.value(&mut cx, "backing").is_err());
    assert_eq!(codes(), ["ui.no_node", "ui.wrong_kind"]);

    ui.set_visible(&mut cx, "a", false).expect("a node");
    let edited = COVER.replace("name: \"a\"", "name: \"z\"");
    cx.ui_parts().uis.reload(0, parse(&edited).unwrap());
    let gone = ui.set_visible(&mut cx, "a", true).expect_err("gone");
    assert_eq!(gone.to_string(), REFUSED_AGAIN, "the reload warned");
    let renamed = ui
        .set_text(&mut cx, "renamed", "GONE")
        .expect_err("no node");
    assert!(renamed.to_string().contains("`renamed`"), "warned again");
    assert_eq!(codes(), ["ui.no_node", "ui.no_node"]);
}

/// A HUD of a bar, an icon, a label and a button.
const BARS: &str = r#"(
    nodes: [
        Column(
            children: [
                Panel(name: "health", width: Fixed(400.0), height: Fixed(40.0)),
                Image(name: "icon", texture: "icons/heart.png"),
                Text(name: "label", text: "HP"),
                Button(name: "go", text: "GO"),
            ],
        ),
    ],
)"#;

/// A panel's or image's fill, a node's color and a texture are set by name and kept through a
/// reload. Kinds that take none, values that aren't finite and textures that don't load are
/// refused.
#[test]
fn a_node_s_fill_color_and_image_are_set_by_name_and_kept_through_a_reload() {
    let scratch = crate::dirs::tests::Scratch::new("ui-looks");
    let icons = scratch.0.join("icons");
    std::fs::create_dir_all(&icons).expect("a directory");
    let png = |width: u32| {
        let pixels = vec![255; width as usize * 4];
        let (color, depth) = (png::ColorType::Rgba, png::BitDepth::Eight);
        crate::image::tests::png(color, depth, width, &pixels, None)
    };
    std::fs::write(icons.join("heart.png"), png(2)).expect("written");
    std::fs::write(icons.join("star.png"), png(4)).expect("written");
    let path = scratch.0.join("bars.ui");
    std::fs::write(&path, BARS).expect("written");
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    let ui = cx.add_ui("bars", &path).expect("added");

    ui.set_fill(&mut cx, "health", Vec2::new(0.25, 2.0))
        .expect("a panel");
    let red = Vec4::new(1.0, 0.0, 0.0, 0.5);
    ui.set_color(&mut cx, "label", red).expect("a text");
    let state = cx.ui_parts().uis.state(ui);
    settled(state);
    ui.set_image(&mut cx, "icon", "icons/star.png")
        .expect("an image");
    let state = cx.ui_parts().uis.state(ui);
    assert_eq!(state.laid_for, None, "laid out again for its size");
    let looks = |state: &State| {
        let [health, label, icon] = ["health", "label", "icon"].map(|name| {
            let found = state.named(name);
            found.unwrap_or_else(|| panic!("a node `{name}`"))
        });
        let shown = state.nodes[icon].looks[0].texture.clone();
        let shown = shown.map(|shown| (shown.name.to_string(), shown.handle.is_some()));
        (
            state.set[health].fill,
            state.nodes[label].looks[0].text,
            shown,
            state.nodes[icon].natural,
        )
    };
    let set = (
        Some(Vec2::new(0.25, 1.0)),
        red,
        Some(("icons/star.png".to_owned(), true)),
        Some(Vec2::new(4.0, 1.0)),
    );
    assert_eq!(looks(state), set, "the fill clamped");
    ui.set_image(&mut cx, "icon", "icons/star.png")
        .expect("the same");

    for (at, (refused, code)) in [
        (ui.set_fill(&mut cx, "label", Vec2::ONE), "ui.wrong_kind"),
        (ui.set_fill(&mut cx, "health", Vec2::NAN), "ui.bad_value"),
        (ui.set_color(&mut cx, "go", red), "ui.wrong_kind"),
        (
            ui.set_color(&mut cx, "label", Vec4::INFINITY),
            "ui.bad_value",
        ),
        (
            ui.set_image(&mut cx, "label", "icons/star.png"),
            "ui.wrong_kind",
        ),
        (
            ui.set_image(&mut cx, "icon", "icons/none.png"),
            "asset.no_texture",
        ),
        (
            ui.set_image(&mut cx, "icon", "icons/none.png"),
            "asset.no_texture",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let error = refused.expect_err("refused");
        assert_eq!(error.code(), code, "refusal {at}: {error:#}");
    }

    let document = parse(BARS).unwrap_or_else(|error| panic!("{error:#}"));
    cx.ui_parts().uis.reload(0, document);
    assert_eq!(looks(cx.ui_parts().uis.state(ui)), set, "kept");
    ui.set_fill(&mut cx, "health", Vec2::ONE).expect("whole");
    let state = cx.ui_parts().uis.state(ui);
    assert_eq!(looks(state).0, None, "whole again");

    // A fill keeps the left of a rectangle and its bottom.
    let rect = Rect {
        at: Vec2::new(10.0, 20.0),
        size: Vec2::new(100.0, 40.0),
    };
    let kept = draw::filled(rect, Vec2::new(0.25, 0.5));
    assert_eq!(
        (kept.at, kept.size),
        (Vec2::new(10.0, 40.0), Vec2::new(25.0, 20.0))
    );
}

/// A layer sets its UI through the UIs the context lends while it reads the world.
#[test]
fn a_layer_sets_its_ui_while_it_reads_the_world() {
    let (mut cx, ui) = viewed("ui-and-world", "cover", COVER);
    cx.world_mut().spawn(crate::Transform::IDENTITY);
    let (mut uis, world) = cx.uis_and_world();
    for transform in world.query::<&crate::Transform>() {
        let lifted = transform.translation.y as f32 - 30.0;
        ui.set_offset(&mut uis, "a", Vec2::new(0.0, lifted))
            .expect("a node");
        ui.set_disabled(&mut uis, "b", true).expect("a button");
    }
    assert_eq!(ui.focused(&mut uis).as_deref(), Some("again"));
    let state = cx.ui_parts().uis.state(ui);
    let [a, b] = ["a", "b"].map(|name| state.named(name).expect("a node"));
    assert_eq!(state.nodes[a].offset, Vec2::new(0.0, -30.0));
    assert!(state.nodes[b].disabled);
}

/// A color is linear as a tuple, or sRGB as a hex string, as a design gives it.
///
/// A hex color that isn't one is refused at its line, with `ui.bad_value`.
#[test]
fn ui_files_take_colors_in_srgb_hex() {
    let text = r##"(nodes: [Panel(color: "#ffd933"), Panel(color: (1.0, 0.85, 0.2, 1.0)),
        Button(name: Some("b"), looks: (normal: (color: "#00000080", text_color: "#fff")))])"##;
    let document = parse(text).unwrap_or_else(|error| panic!("{error:#}"));
    let color = |node: usize| document.nodes[node].looks[0].color;
    let yellow = gg_core::math::srgb(1.0, 217.0 / 255.0, 51.0 / 255.0, 1.0);
    assert_eq!(color(0), yellow);
    assert_eq!(color(1), Vec4::new(1.0, 0.85, 0.2, 1.0), "linear as given");
    assert_eq!(color(2), Vec4::new(0.0, 0.0, 0.0, 128.0 / 255.0));
    assert_eq!(document.nodes[2].looks[0].text, Vec4::ONE);
    for bad in [
        "(nodes: [\n    Panel(color: \"ffd933\")])",
        "(nodes: [\n    Panel(color: \"#ffd93\")])",
        "(nodes: [\n    Panel(color: (1.0, 1.0, 1.0))])",
    ] {
        let error = parse(bad)
            .err()
            .unwrap_or_else(|| panic!("{bad} is refused"));
        assert!(error.to_string().starts_with("2:"), "{bad}: {error:#}");
    }
    let error = parse("(nodes: [Panel(color: \"red\")])").expect_err("not hex");
    assert_eq!(error.code(), "ui.bad_value", "{error:#}");
}

/// A box of dialogue: a text that wraps at 600 units, and a label that doesn't.
const SAYS: &str = r#"(
    nodes: [
        Column(
            children: [
                Text(name: "line", text: "", size: 32.0, wrap: 600.0, align: (Start, Start)),
                Text(name: "who", text: "MIRA"),
            ],
        ),
    ],
)"#;

/// A wrapping text breaks its lines to its width and fits to them. A text's reveal is set by name
/// and kept through a reload and a new text; another kind, or a width of 0, is refused.
#[test]
fn a_text_wraps_to_its_width_and_reveals_its_start() {
    let scratch = crate::dirs::tests::Scratch::new("ui-says");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("says.ui");
    std::fs::write(&path, SAYS).expect("written");
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    let ui = cx.add_ui("says", &path).expect("added");
    let said = "Welcome to my stall, traveller! Everything here came in on this morning's cart, \
                and none of it is cheap.";
    ui.set_text(&mut cx, "line", said).expect("a text");
    let state = cx.ui_parts().uis.state(ui);
    state.lay_out_again(1920.0);
    let line = state.named("line").expect("a node");
    let lines = &state.nodes[line].lines;
    assert_eq!(lines.len(), said.len(), "the same bytes");
    assert!(lines.matches('\n').count() >= 2, "{lines:?}");
    let [_, _, width, height] = rect(state, "line");
    assert!(width <= 600.0 && width > 400.0, "{width}");
    assert!(height > 32.0 * 2.0, "three lines or more: {height}");
    assert_eq!(state.nodes[line].text, said, "what it says is unbroken");

    ui.set_reveal(&mut cx, "line", Some(12)).expect("a text");
    ui.set_text(&mut cx, "line", "Come again!").expect("a text");
    let reveal = |cx: &mut Context| {
        let state = cx.ui_parts().uis.state(ui);
        state.set[state.named("line").expect("a node")].reveal
    };
    assert_eq!(reveal(&mut cx), Some(12), "kept through a new text");
    let document = parse(SAYS).unwrap_or_else(|error| panic!("{error:#}"));
    cx.ui_parts().uis.reload(0, document);
    assert_eq!(reveal(&mut cx), Some(12), "kept through a reload");
    ui.set_reveal(&mut cx, "line", None).expect("all");
    assert_eq!(reveal(&mut cx), None);

    let refused = ui.set_reveal(&mut cx, "missing", Some(1));
    assert_eq!(refused.expect_err("no node").code(), "ui.no_node");
    let column = SAYS.replace("Column(", r#"Column(name: "box","#);
    let document = parse(&column).unwrap_or_else(|error| panic!("{error:#}"));
    cx.ui_parts().uis.reload(0, document);
    let refused = ui.set_reveal(&mut cx, "box", Some(1));
    assert_eq!(refused.expect_err("a column").code(), "ui.wrong_kind");
    let error = parse(&SAYS.replace("wrap: 600.0", "wrap: 0.0")).expect_err("no width");
    assert!(format!("{error:#}").contains("wrap"), "{error:#}");
    let error = parse(r#"(nodes: [Button(name: "b", wrap: 9.0)])"#).err();
    let code = error.map(|error| error.code().to_owned());
    assert_eq!(code.as_deref(), Some("ui.bad_field"), "a text alone wraps");
}
