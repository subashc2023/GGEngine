//! The host's tests: files, data, input, sounds and time, through a context as layers have it.
//!
//! gg-ui's own tests hold what a UI does with them. `tests/ui.rs` draws one.

use std::cell::RefCell;
use std::fs;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gg_core::math::{Vec2, Vec3};
use gg_renderer::Viewport;
use gg_ui::{Diagnostic, Legend, Piece};

use super::files::{Disk, Part, Reads, Saved};
use super::{GameUi, UiEvent, UiValue, host, key_of};
use crate::actions::PlayerBindings;
use crate::allocations::counted;
use crate::dirs::tests::Scratch;
use crate::font::icons;
use crate::layer::Stack;
use crate::main_loop::{Stepper, run_frame};
use crate::package::{Files, Kind, Package, Writer};
use crate::player_input::PlayerInput;
use crate::reflect::Reflect;
use crate::render_thread::Extracted;
use crate::testing::{Logged, logged};
use crate::{
    Context, Event, Key, Layer, MouseButton, Pad, PadButton, Scroll, Stick, Tick, Ticks, WorldInput,
};

/// A frame at 50 a second.
const FRAME: Duration = Duration::from_millis(20);

/// A menu with a list, a slider that code steps, a widget of its own value, a scroll and a field.
/// Its rows are 60 units high, from the view's top left, so tests know where they are.
const MENU: &str = r#"
data {
    title: "MENU"
    fraction: 0.5
    slots: [ { key: 1, label: "One" }, { key: 2, label: "Two" } ]
}
focus: play
style row { width: 400; height: 60; padding: 0 }
column {
    anchor: start start
    button play "PLAY" { style: row }
    for slot in slots { button slot "{slot.label}" { style: row } }
    slider volume { style: row; value: {fraction}; adjust: code }
    toggle sound "SOUND" { style: row; on: true }
    field chat { style: row; most: 12 }
    text "{title}" { height: 60 }
    scroll list { width: 400; height: 120
        for slot in slots { text "{slot.label}" { height: 120 } }
    }
}
"#;

/// A context over a folder of files, and a layer that gives its UI every event.
struct Game {
    cx: Context,
    stack: Stack,
    stepper: Stepper,
    frame: Extracted,
    /// What the UI gave the layer, until it's read.
    heard: Rc<RefCell<Vec<UiEvent>>>,
    _scratch: Scratch,
}

/// Passes its UI its events, and draws it.
struct Sends {
    ui: GameUi,
    heard: Rc<RefCell<Vec<UiEvent>>>,
}

impl Layer for Sends {
    fn update(&mut self, cx: &mut Context, _: Duration) {
        self.ui.draw(cx);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        self.heard.borrow_mut().extend(self.ui.event(cx, event));
        ControlFlow::Continue(())
    }
}

/// `files` under a folder of their own, by their paths from it.
fn written(name: &str, files: &[(&str, &str)]) -> Scratch {
    let scratch = Scratch::new(name);
    for (path, text) in files {
        let path = scratch.0.join(path);
        fs::create_dir_all(path.parent().expect("a folder")).expect("made");
        fs::write(path, text).expect("written");
    }
    scratch
}

/// A context whose asset root holds `files`.
fn context(name: &str, files: &[(&str, &str)]) -> (Context, Scratch) {
    let scratch = written(name, files);
    (Context::seeded(1).root(&scratch.0), scratch)
}

impl Game {
    /// A run whose one layer drives a UI of `text`.
    fn new(name: &str, text: &str) -> (Self, GameUi) {
        let (mut cx, scratch) = context(name, &[("ui/menu.ui", text)]);
        let ui = cx.add_ui("menu", "ui/menu.ui").expect("added");
        let heard = Rc::default();
        let mut stack = Stack::default();
        stack.push_layer(Sends {
            ui,
            heard: Rc::clone(&heard),
        });
        let mut game = Self {
            cx,
            stack,
            stepper: Stepper::default(),
            frame: Extracted::default(),
            heard,
            _scratch: scratch,
        };
        // The first frame knows no view yet.
        game.frames(2);
        (game, ui)
    }

    /// Runs `count` frames of [`FRAME`], handed off to a view of 1,920 by 1,080.
    fn frames(&mut self, count: u32) {
        for _ in 0..count {
            run_frame(
                &mut self.stack,
                &mut self.cx,
                FRAME,
                &mut self.stepper,
                None,
            );
            self.hand_off();
        }
    }

    fn hand_off(&mut self) {
        self.cx.extract(&mut self.frame, VIEW);
    }

    /// Sends `events` down the stack. Gives what the UI gave the layer since the last time.
    fn send(&mut self, events: &[Event<'_>]) -> Vec<UiEvent> {
        for event in events {
            let _ = self.stack.event(&mut self.cx, event);
        }
        self.heard.take()
    }
}

/// A pixel to a canvas unit.
const VIEW: Viewport = Viewport {
    origin: [0, 0],
    size: [1920, 1080],
};

fn down(key: Key) -> Event<'static> {
    Event::key(key, true, false)
}

fn up(key: Key) -> Event<'static> {
    Event::key(key, false, false)
}

fn pad(button: PadButton, pressed: bool) -> Event<'static> {
    Event::PadButton {
        pad: Pad(0),
        button,
        pressed,
    }
}

fn stick(by: usize, stick: Stick, x: f32, y: f32) -> Event<'static> {
    Event::PadStick {
        pad: Pad(by),
        stick,
        value: Vec2::new(x, y),
    }
}

fn cursor(x: f64, y: f64) -> Event<'static> {
    Event::CursorMoved { x, y }
}

fn click(pressed: bool) -> Event<'static> {
    Event::MouseButton {
        button: MouseButton::Left,
        pressed,
    }
}

fn focused(name: &str) -> UiEvent {
    UiEvent::Focused(name.into())
}

fn pressed(name: &str) -> UiEvent {
    UiEvent::Pressed(name.into())
}

/// The codes of UIs, and of the assets they miss, logged since the last time.
fn told(logged: &Logged) -> Vec<String> {
    let codes = logged.codes.try_iter();
    let kinds = ["asset.no_font", "asset.no_texture", "asset.no_sound"];
    let ours = |code: &String| code.starts_with("ui.") || kinds.contains(&&**code);
    codes.filter(ours).collect()
}

/// The texts that the UI last drawn painted, in order.
fn painted(cx: &Context) -> Vec<&str> {
    let paint = &cx.uis().paint;
    let texts = paint.pieces.iter().filter_map(|piece| match piece {
        Piece::Text { text, .. } => Some(&paint.text[text.start as usize..text.end as usize]),
        _ => None,
    });
    texts.collect()
}

/// Code sets data by name, from the context or beside the world, and the file shows it. What's set
/// wrongly warns once, with the frame it's set in, and changes nothing.
#[test]
fn a_game_sets_data_and_the_file_shows_it() {
    let logged = logged();
    let (mut game, ui) = Game::new("ui-data", MENU);
    let cx = &mut game.cx;
    assert!(painted(cx).contains(&"MENU") && painted(cx).contains(&"Two"));
    ui.set(cx, "title", "PAUSED");
    let mut slots = ui.list(cx, "slots");
    for (key, label) in [(7_u32, "Seven"), (1, "One")] {
        slots.item(key).set("label", label);
    }
    drop(slots);
    ui.draw(cx);
    assert!(painted(cx).contains(&"PAUSED") && painted(cx).contains(&"Seven"));
    assert!(!painted(cx).contains(&"Two"));
    let (mut uis, _world) = cx.uis_and_world();
    ui.set_fmt(&mut uis, "title", format_args!("{}:{:02}", 2, 5));
    ui.draw(cx);
    assert!(painted(cx).contains(&"2:05"));
    assert!(told(&logged).is_empty());

    for _ in 0..2 {
        ui.set(&mut game.cx, "titel", "MENU");
        ui.set(&mut game.cx, "title", 3);
        game.frames(1);
    }
    assert_eq!(told(&logged), ["ui.unbound", "ui.wrong_type"], "once each");
    assert!(painted(&game.cx).contains(&"2:05"));
}

/// A struct sets what the file declares of it: numbers, flags, text, enums, options, colors and
/// lists of structs, keyed by a field. The rest is passed over. Setting it again allocates nothing.
#[test]
fn a_struct_sets_what_the_file_declares_of_it() {
    #[derive(Reflect)]
    enum Outcome {
        Fighting,
        Won { by: u32 },
    }
    #[derive(Reflect)]
    struct Id(u64);
    #[derive(Reflect)]
    struct Card {
        id: Id,
        title: String,
        cost: Option<u8>,
        played: Vec<u32>,
    }
    #[derive(Reflect)]
    struct Fight {
        turn: u32,
        health: f32,
        over: bool,
        outcome: Outcome,
        target: Option<String>,
        at: Vec2,
        #[reflect(color)]
        tint: Vec3,
        hand: Vec<Card>,
        log: Vec<String>,
        seed: u64,
    }
    const FIGHT: &str = r##"
        data {
            turn: 0; health: 1; over: false; outcome: ""; target: "Nobody"; tint: #ffffff; at: 0
            hand: [ { key: 1, title: "", cost: 9 } ]
            shown: 5
        }
        column {
            text "{turn} {health} {over} {outcome} {target} {shown}" { text.color: {tint} }
            for card in hand { button card "{card.title} {card.cost}" { text.case: as_written } }
        }
    "##;
    let logged = logged();
    let (mut game, ui) = Game::new("ui-set-all", FIGHT);
    let card = |id, title: &str, cost| Card {
        id: Id(id),
        title: title.to_owned(),
        cost,
        played: vec![1],
    };
    // Past 2^53, two that are one as an `f64`.
    let far = (1_u64 << 60) + 1;
    let mut fight = Fight {
        turn: 3,
        health: 0.5,
        over: true,
        outcome: Outcome::Won { by: 2 },
        target: Some("Rat".to_owned()),
        at: Vec2::ONE,
        tint: Vec3::X,
        hand: vec![card(far, "Strike", Some(1)), card(far - 1, "Defend", None)],
        log: vec!["a line".to_owned()],
        seed: 7,
    };
    let Outcome::Won { by } = fight.outcome else {
        unreachable!("it's won");
    };
    assert_eq!(by, 2);
    ui.set_all(&mut game.cx, &fight);
    game.frames(1);
    let wanted = ["3 0.5 true Won Rat 5", "Strike 1", "Defend 9"];
    assert_eq!(painted(&game.cx), wanted);
    for key in [far, far - 1] {
        let card = format!("card:{key}");
        ui.focus(&mut game.cx, &card).expect("its own key");
    }
    assert_eq!(told(&logged), ["ui.wrong_type"], "`at` is a Vec2");

    let (allocations, ()) = counted(|| {
        let (mut uis, _) = game.cx.uis_and_world();
        ui.set_all(&mut uis, &fight);
    });
    assert_eq!(allocations, 0);
    (fight.outcome, fight.target) = (Outcome::Fighting, None);
    fight.hand.remove(0);
    ui.set_all(&mut game.cx, &fight);
    game.frames(1);
    let wanted = ["3 0.5 true Fighting Nobody 5", "Defend 9"];
    assert_eq!(painted(&game.cx), wanted);

    ui.set_all(&mut game.cx, &Outcome::Fighting);
    game.frames(1);
    assert_eq!(told(&logged), ["ui.wrong_type"], "an enum has no fields");
}

/// Code asks what a stepper's option says, as the player chose it.
#[test]
fn an_option_says_its_text() {
    let text = "focus: level\nstepper level { options: [\"Easy\", \"Hard\"] }";
    let (mut game, ui) = Game::new("ui-option", text);
    let changed = game.send(&[down(Key::ArrowRight), up(Key::ArrowRight)]);
    let [UiEvent::Changed(name, UiValue::Choice(choice))] = &changed[..] else {
        panic!("{changed:?}");
    };
    assert_eq!(ui.option(&mut game.cx, name, *choice), Some("Hard"));
    assert_eq!(ui.option(&mut game.cx, name, 2), None);
    assert_eq!(ui.option(&mut game.cx, "nothing", 0), None);
}

/// Each key and button does what the table in [`events`](super::events) says, once.
#[test]
fn keys_and_a_pad_drive_a_ui() {
    let (mut game, ui) = Game::new("ui-keys", MENU);
    let keys = [
        (Key::ArrowDown, vec![focused("slot:1")]),
        (Key::Enter, vec![pressed("slot:1")]),
        (Key::Space, vec![pressed("slot:1")]),
        (Key::Tab, vec![focused("slot:2")]),
        (Key::ArrowUp, vec![focused("slot:1")]),
        (Key::KeyQ, vec![UiEvent::Next(-1)]),
        (Key::KeyE, vec![UiEvent::Next(1)]),
        (Key::KeyR, vec![UiEvent::Alt]),
        (Key::Escape, vec![UiEvent::Back]),
        // The file doesn't say `wasd`.
        (Key::KeyS, vec![]),
    ];
    for (key, gives) in keys {
        assert_eq!(game.send(&[down(key)]), gives, "{key:?}");
        // The OS's repeats of a held key do nothing more.
        let repeats = [Event::key(key, true, true); 3];
        assert_eq!(game.send(&repeats), [], "{key:?} held");
        assert_eq!(game.send(&[up(key)]), [], "{key:?} let go");
        game.frames(1);
    }
    assert_eq!(key_of("slot:1"), Some("1"));
    let buttons = [
        (PadButton::DPadDown, vec![focused("slot:2")]),
        (PadButton::South, vec![pressed("slot:2")]),
        (PadButton::LeftShoulder, vec![UiEvent::Next(-1)]),
        (PadButton::RightShoulder, vec![UiEvent::Next(1)]),
        (PadButton::North, vec![UiEvent::Alt]),
        (PadButton::East, vec![UiEvent::Back]),
        (PadButton::West, vec![]),
        (PadButton::DPadDown, vec![focused("volume")]),
    ];
    for (button, gives) in buttons {
        assert_eq!(game.send(&[pad(button, true)]), gives, "{button:?}");
        assert_eq!(game.send(&[pad(button, false)]), [], "{button:?} let go");
        game.frames(1);
    }
    // A value that's code's is stepped, and the widget waits for the code.
    let stepped = |by| UiEvent::Stepped {
        name: "volume".into(),
        by,
        repeat: false,
    };
    let right = game.send(&[down(Key::ArrowRight), up(Key::ArrowRight)]);
    assert_eq!(right, [stepped(1)]);
    ui.set(&mut game.cx, "fraction", 0.6);
    game.frames(1);
    let value = ui.value(&mut game.cx, "volume").expect("a slider");
    assert_eq!(value, UiValue::Number(0.6));
    let no_node = ui.value(&mut game.cx, "nope").expect_err("no such node");
    assert_eq!(no_node.code(), "ui.no_node");
    // Shortcuts are someone else's, and Alt+Enter the window's.
    let shortcut = if cfg!(target_os = "macos") {
        Key::SuperLeft
    } else {
        Key::ControlLeft
    };
    assert_eq!(game.send(&[down(shortcut), down(Key::KeyR)]), []);
    assert_eq!(game.send(&[up(shortcut), down(Key::AltLeft)]), []);
    assert_eq!(game.send(&[down(Key::Enter)]), []);
}

/// The pointer takes the focus along, clicks on release, drags past the view's edge and scrolls.
#[test]
fn the_mouse_drives_a_ui() {
    let (mut game, ui) = Game::new("ui-mouse", MENU);
    assert_eq!(game.send(&[cursor(100.0, 90.0)]), [focused("slot:1")]);
    assert_eq!(ui.hovered(&mut game.cx).as_deref(), Some("slot:1"));
    assert!(ui.pointer_over(&mut game.cx));
    assert_eq!(game.send(&[click(true)]), []);
    assert_eq!(game.send(&[click(false)]), [pressed("slot:1")]);
    // Let go elsewhere, it presses nothing.
    let dragged = [click(true), cursor(100.0, 20.0), click(false)];
    assert!(!game.send(&dragged).contains(&pressed("slot:1")));

    let on = |on| UiEvent::Changed("sound".into(), UiValue::On(on));
    game.frames(1);
    let flipped = game.send(&[cursor(100.0, 270.0), click(true), click(false)]);
    assert_eq!(flipped, [focused("sound"), on(false)]);

    // The wheel's lines are 60 units each, and a touchpad's pixels a unit here.
    let list = ui.rect(&mut game.cx, "list").expect("a scroll");
    let over = list.middle();
    game.send(&[cursor(f64::from(over.x), f64::from(over.y))]);
    let wheel = Event::Scroll(Scroll::Lines { x: 0.0, y: -1.0 });
    assert!(game.send(&[wheel]).is_empty());
    game.frames(30);
    assert!(painted(&game.cx).contains(&"Two"), "scrolled to the second");

    // Off the view, the pointer is over nothing.
    game.send(&[Event::CursorLeft]);
    assert_eq!(ui.hovered(&mut game.cx), None);
    assert!(!ui.pointer_over(&mut game.cx));
}

/// A slider dragged past the view's edge follows the pointer to its end.
#[test]
fn a_drag_follows_the_pointer_past_the_views_edge() {
    let text = "slider volume { width: fill; height: 60; anchor: center start; value: 0.5 }";
    let (mut game, ui) = Game::new("ui-drag", text);
    let slid = game.send(&[cursor(80.0, 30.0), click(true)]);
    assert!(
        matches!(slid.last(), Some(UiEvent::Changed(..))),
        "{slid:?}"
    );
    game.send(&[cursor(2500.0, 30.0)]);
    let value = |game: &mut Game| ui.value(&mut game.cx, "volume").expect("a slider");
    assert_eq!(value(&mut game), UiValue::Number(1.0));
    // The window's edge may say that the cursor left. It comes back as it's let go.
    game.send(&[Event::CursorLeft, cursor(-50.0, 30.0), click(false)]);
    assert_eq!(value(&mut game), UiValue::Number(0.0));
    assert_eq!(ui.hovered(&mut game.cx), None, "outside the view");
}

/// A held way repeats by the engine's clock, as [`Event::UiRepeat`]s that a layer passes on, until
/// it's let go, by every key and stick that holds it.
#[test]
fn a_held_way_repeats_until_it_s_let_go() {
    let rows: String = (0..60)
        .map(|i| format!("button b{i} {{ width: 200; height: 10; padding: 0 }}\n"))
        .collect();
    let (mut game, ui) = Game::new("ui-repeat", &format!("column {{ {rows} }}"));
    assert_eq!(game.send(&[down(Key::ArrowDown)]), [focused("b0")]);
    // 0.34 s, then past 0.35 s.
    game.frames(17);
    assert!(game.heard.take().is_empty(), "not yet");
    game.frames(2);
    assert_eq!(game.heard.take(), [focused("b1")]);
    game.frames(50);
    let many = game.heard.take().len();
    assert!((10..=25).contains(&many), "{many} in a second");
    // The D-pad holds it too, so letting go of the key doesn't stop it.
    game.send(&[pad(PadButton::DPadDown, true), up(Key::ArrowDown)]);
    game.frames(25);
    assert!(!game.heard.take().is_empty(), "held by the D-pad");
    game.send(&[pad(PadButton::DPadDown, false)]);
    game.frames(50);
    assert!(game.heard.take().is_empty(), "let go");
    // Losing the focus lets go as well.
    game.send(&[down(Key::ArrowUp), Event::Focused(false)]);
    game.frames(50);
    assert!(game.heard.take().is_empty(), "the window lost the focus");
    // So does a UI that isn't drawn any more, when it's drawn again.
    game.send(&[down(Key::ArrowUp)]);
    for _ in 0..3 {
        game.hand_off();
    }
    game.frames(50);
    assert!(game.heard.take().is_empty(), "held before it was away");
    assert!(ui.focused(&mut game.cx).is_some());
}

/// A push of the stick moves once, however it wavers, and holds until it rests or leans well
/// another way. A second player's resting stick lets go of nothing. The right stick scrolls.
#[test]
fn a_stick_moves_once_a_push() {
    let (mut game, ui) = Game::new("ui-stick", MENU);
    let left = |x, y| stick(0, Stick::Left, x, y);
    assert_eq!(game.send(&[left(0.0, -0.5)]), [], "not far enough");
    assert_eq!(game.send(&[left(0.1, -0.7)]), [focused("slot:1")]);
    // Nearer a diagonal, then not quite at rest, then pushed on.
    let wavers = [left(0.55, -0.5), left(0.0, -0.4), left(0.0, -1.0)];
    assert_eq!(game.send(&wavers), []);
    assert_eq!(game.send(&[stick(1, Stick::Left, 0.1, 0.0)]), []);
    // Round to up without resting.
    assert_eq!(game.send(&[left(0.0, 0.9)]), [focused("play")]);
    assert_eq!(
        game.send(&[left(0.0, 0.0), left(0.0, -0.9)]),
        [focused("slot:1")]
    );
    // Held, it repeats like a key.
    game.frames(30);
    assert!(!game.heard.take().is_empty());
    game.send(&[left(0.0, 0.0)]);

    assert!(painted(&game.cx).contains(&"One"));
    game.send(&[stick(0, Stick::Right, 0.0, -1.0)]);
    game.frames(30);
    assert!(painted(&game.cx).contains(&"Two"), "scrolled down");
    assert!(ui.focused(&mut game.cx).is_some());
}

/// A field types what keys write, and nothing else of them acts. The OS's repeats go on editing.
#[test]
fn a_field_takes_the_keys_while_it_has_the_focus() {
    let (mut game, ui) = Game::new("ui-typing", MENU);
    ui.focus(&mut game.cx, "chat").expect("a field");
    let space = [down(Key::Space), Event::Text(" "), up(Key::Space)];
    let typed = |text: &str| UiEvent::Changed("chat".into(), UiValue::Text(text.to_owned()));
    let word = [down(Key::KeyE), Event::Text("e"), up(Key::KeyE)];
    assert_eq!(game.send(&word), [typed("e")], "and no next tab");
    assert_eq!(game.send(&space), [typed("e ")], "and no press");
    assert_eq!(game.send(&[Event::Paste("tea\nmilk")]), [typed("e tea")]);
    let held = [down(Key::Backspace), Event::key(Key::Backspace, true, true)];
    assert_eq!(game.send(&held), [typed("e te"), typed("e t")]);
    assert_eq!(game.send(&[down(Key::Enter)]), [pressed("chat")]);
    // It keeps the keys from the layers below, and not the pad.
    let taken = game.stack.event(&mut game.cx, &down(Key::KeyW));
    assert_eq!(taken, ControlFlow::Break(()));
    let goes_on = game.stack.event(&mut game.cx, &pad(PadButton::West, true));
    assert_eq!(goes_on, ControlFlow::Continue(()));
    // Escape takes the focus from it, so the next Escape reaches the layers below, as a pause
    // menu needs.
    let escape = game.stack.event(&mut game.cx, &down(Key::Escape));
    assert_eq!(escape, ControlFlow::Break(()));
    game.frames(1);
    assert_eq!(ui.focused(&mut game.cx), None);
    let escape = game.stack.event(&mut game.cx, &down(Key::Escape));
    assert_eq!(escape, ControlFlow::Continue(()));
}

/// The key that opens a chat isn't typed in it: its text comes after the layer gave the field the
/// focus.
#[test]
fn the_key_that_opens_a_field_isnt_typed_in_it() {
    struct Chat(GameUi);

    impl Layer for Chat {
        fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
            if *event == down(Key::KeyT) {
                self.0.focus(cx, "chat").expect("a field");
            }
            self.0.event(cx, event);
            ControlFlow::Continue(())
        }
    }

    let (mut game, ui) = Game::new("ui-opens", MENU);
    let mut stack = Stack::default();
    stack.push_layer(Chat(ui));
    let holds = |game: &mut Game| ui.value(&mut game.cx, "chat").expect("a field");
    let mut press = |game: &mut Game, text: &'static str| {
        for event in [down(Key::KeyT), Event::Text(text), up(Key::KeyT)] {
            let _ = stack.event(&mut game.cx, &event);
        }
    };
    press(&mut game, "t");
    assert_eq!(holds(&mut game), UiValue::Text(String::new()));
    press(&mut game, "t");
    assert_eq!(holds(&mut game), UiValue::Text("t".to_owned()));
    // A tool's text comes with no key, or after one that types nothing.
    let _ = stack.event(&mut game.cx, &Event::Text("ea"));
    assert_eq!(holds(&mut game), UiValue::Text("tea".to_owned()));
    ui.focus(&mut game.cx, "play").expect("a button");
    let _ = stack.event(&mut game.cx, &down(Key::F5));
    ui.focus(&mut game.cx, "chat").expect("a field");
    let _ = stack.event(&mut game.cx, &Event::Text("!"));
    assert_eq!(holds(&mut game), UiValue::Text("tea!".to_owned()));
}

/// What players press and change is the next tick's input, as it always was. Where the focus goes,
/// steps and tabs are the layer's alone.
#[test]
fn presses_and_changes_reach_the_next_tick() {
    let (mut game, _) = Game::new("ui-input", MENU);
    let events = [
        down(Key::ArrowDown),
        down(Key::Enter),
        down(Key::KeyE),
        down(Key::Escape),
        cursor(100.0, 270.0),
        click(true),
        click(false),
    ];
    assert_eq!(game.send(&events).len(), 6);
    let (player, menu) = (0, "menu".to_owned());
    let expected = [
        PlayerInput::Pressed {
            player,
            ui: menu.clone(),
            node: "slot:1".to_owned(),
        },
        PlayerInput::On {
            player,
            ui: menu,
            node: "sound".to_owned(),
            value: false,
        },
    ];
    assert_eq!(game.cx.player.queued, expected);

    /// Notes what each tick read of the menu's slot.
    #[derive(Default)]
    struct Reads(Arc<Mutex<Vec<Option<u8>>>>);

    impl Layer for Reads {
        fn ticks(&mut self) -> Option<Ticks> {
            let reads = Arc::clone(&self.0);
            Some(Ticks::each(move |world, _| {
                let mut reads = reads.lock().expect("unpoisoned");
                reads.push(world.ui_pressed("menu", "slot:1"));
                let changed = world.ui_changed("menu", "sound");
                assert_eq!(changed.is_some(), reads.len() == 1);
            }))
        }
    }

    let mut reads = Reads::default();
    let mut ticks = reads.ticks().expect("it ticks");
    for number in 0..2 {
        game.cx.tick_with(&mut ticks, Tick { number });
    }
    assert_eq!(
        *reads.0.lock().expect("unpoisoned"),
        [Some(0), None],
        "in one tick"
    );
}

/// A UI moves by real time, whether the world holds or runs slowly. A long frame moves it by no
/// more than a tenth of a second.
#[test]
fn a_ui_moves_while_the_world_holds() {
    let text = "
        style page { leave { opacity: 0; motion: ease 0.5 linear } }
        stack page { style: page; width: 100; height: 100; fill: #ffffff }
    ";
    for (held, scale) in [(true, 1.0), (false, 0.05)] {
        let (mut game, ui) = Game::new("ui-real-time", text);
        game.cx.hold_world(held);
        game.cx.world_mut().set_time_scale(scale);
        let ticks = game.stepper.ticks;
        ui.show(&mut game.cx, false);
        assert!(ui.showing(&mut game.cx), "it's still to leave");
        game.frames(20);
        assert!(ui.showing(&mut game.cx), "leaving, after 0.4 s");
        game.frames(8);
        assert!(!ui.showing(&mut game.cx), "gone, after 0.56 s");
        assert!(game.stepper.ticks - ticks <= 2, "the world hardly moved");
        // Hidden and gone, it draws nothing. Shown again, it's there.
        ui.show(&mut game.cx, true);
        assert!(ui.showing(&mut game.cx));
        game.frames(1);
        assert!(!game.cx.uis().paint.pieces.is_empty());
    }
    let (mut game, ui) = Game::new("ui-long-frame", text);
    ui.show(&mut game.cx, false);
    let long = Duration::from_secs(5);
    run_frame(&mut game.stack, &mut game.cx, long, &mut game.stepper, None);
    assert!(ui.showing(&mut game.cx), "seen to leave");
}

/// A hidden UI, and one told to take no input, hears nothing and takes nothing from the layers
/// below. Each keeps its focus.
#[test]
fn a_hidden_ui_hears_nothing() {
    let (mut game, ui) = Game::new("ui-hidden", MENU);
    game.send(&[down(Key::ArrowDown), up(Key::ArrowDown)]);
    for turn in [
        (|ui: GameUi, cx: &mut Context, on| ui.show(cx, on)) as fn(GameUi, &mut Context, bool),
        |ui, cx, on| ui.set_input(cx, on),
    ] {
        turn(ui, &mut game.cx, false);
        assert_eq!(game.send(&[down(Key::ArrowDown), down(Key::Enter)]), []);
        let over = game.stack.event(&mut game.cx, &cursor(100.0, 90.0));
        assert_eq!(over, ControlFlow::Continue(()));
        let clicked = game.stack.event(&mut game.cx, &click(true));
        assert_eq!(clicked, ControlFlow::Continue(()));
        assert!(!ui.pointer_over(&mut game.cx));
        turn(ui, &mut game.cx, true);
        game.frames(1);
        assert_eq!(ui.focused(&mut game.cx).as_deref(), Some("slot:1"));
        assert_eq!(game.send(&[down(Key::Enter)]), [pressed("slot:1")]);
    }
}

/// An image that data names loads as the UI next draws, once, and is laid out at its size in the
/// same frame. What doesn't load warns once, and what's left draws.
#[test]
fn what_data_names_loads_as_it_s_drawn() {
    let logged = logged();
    let text = "
        data { icon: \"\" }
        column { anchor: start start
            image logo { source: {icon} }
            text \"HERE\" { text.font: ui/none.ttf }
        }
    ";
    let (mut cx, scratch) = context("ui-images", &[("ui/menu.ui", text)]);
    let (color, depth) = (png::ColorType::Rgba, png::BitDepth::Eight);
    let image = crate::image::tests::png(color, depth, 2, &[255; 8], None);
    fs::write(scratch.0.join("ui/sword.png"), image).expect("written");
    let ui = cx.add_ui("menu", "ui/menu.ui").expect("added");
    assert_eq!(told(&logged), ["asset.no_font"], "as it's added");
    ui.draw(&mut cx);
    assert!(told(&logged).is_empty(), "no name is no image");

    ui.set(&mut cx, "icon", "ui/sword.png");
    ui.draw(&mut cx);
    let size = |cx: &mut Context| ui.rect(cx, "logo").expect("it shows").size;
    assert_eq!(size(&mut cx), Vec2::new(2.0, 1.0), "in the same frame");
    let images = |cx: &Context| {
        let pieces = cx.uis().paint.pieces.iter();
        pieces.filter(|p| matches!(p, Piece::Image { .. })).count()
    };
    assert_eq!(images(&cx), 1);
    for _ in 0..3 {
        ui.set(&mut cx, "icon", "ui/shield.png");
        ui.draw(&mut cx);
    }
    assert_eq!(told(&logged), ["asset.no_texture"], "once");
    assert_eq!((images(&cx), painted(&cx)), (0, vec!["HERE"]));
}

/// Input plays the sounds that the styles ask for, each loaded the first time it's heard. The
/// engine's go by `gg:`, and a game's by path. One that isn't there warns as the UI is added.
#[test]
fn a_ui_plays_its_styles_sounds() {
    let logged = logged();
    let loads = || {
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let of = |code: &str| codes.iter().filter(|known| **known == code).count();
        (of("asset.sound_loaded"), of("asset.no_sound"))
    };
    let text = "
        style a { width: 100; height: 50; sound.focus: gg:move; sound.press: ui/thud.sound }
        style b { width: 100; height: 50; sound.focus: gg:mov; sound.press: ui/gone.sound }
        column { button one { style: a }; button two { style: a }; button three { style: b } }
    ";
    let thud = "Sound(seconds: 0.01, layers: [Tone(hz: 440)])";
    let files = [("ui/menu.ui", text), ("ui/thud.sound", thud)];
    let (mut cx, _scratch) = context("ui-sounds", &files);
    let ui = cx.add_ui("menu", "ui/menu.ui").expect("added");
    assert_eq!(loads(), (0, 2), "nothing loads until it's heard");
    ui.draw(&mut cx);
    let mut press = |key| ui.event(&mut cx, &down(key));
    press(Key::ArrowDown);
    assert_eq!(loads(), (1, 0), "the move's");
    press(Key::ArrowDown);
    assert_eq!(loads(), (0, 0), "known");
    assert_eq!(press(Key::Enter), Some(pressed("two")));
    assert_eq!(loads().0, 0, "the interface's own, so scripts know no name");
    press(Key::ArrowDown);
    press(Key::Enter);
    assert_eq!(loads(), (0, 0), "those that aren't there were told of");
}

/// Prompts name the keys or buttons of the device last used, as the player has them bound.
#[test]
fn prompts_follow_the_device_and_the_player_s_bindings() {
    use crate::{Actions, Binding, Controls, Source};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Act {
        Jump,
        Walk,
    }

    struct Acts(Actions<Act>);

    impl Layer for Acts {
        fn actions(&self) -> Controls {
            self.0.controls()
        }

        fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
            self.0.event_shared(cx, event, |_| {});
            ControlFlow::Continue(())
        }
    }

    let text = "row {
        prompt { control: confirm }; prompt { control: previous }; prompt { control: move }
        prompt { action: Jump }; prompt { action: Walk }; prompt { action: Fly }
    }";
    let (mut game, _) = Game::new("ui-prompts", text);
    let mut actions = Actions::default();
    let binds = [
        (Act::Jump, Binding::Button(Source::Key(Key::KeyJ))),
        (
            Act::Jump,
            Binding::Button(Source::PadButton(PadButton::West)),
        ),
        (Act::Walk, Binding::WASD),
        (Act::Walk, Binding::stick(Stick::Left)),
    ];
    actions.bind_all(binds).expect("they bind");
    game.stack.push_layer(Acts(actions));
    game.send(&[down(Key::F5), up(Key::F5)]);
    game.frames(2);
    let enter = if cfg!(target_os = "macos") {
        "Return"
    } else {
        "Enter"
    };
    // As the keys are drawn: the left one, those in the middle, then the right one.
    let keys = |jump| {
        let mut keys = vec![enter, "Q", "←", "↑", "↓", "→", jump];
        keys.extend(["A", "W", "S", "D"]);
        keys
    };
    assert_eq!(painted(&game.cx), keys("J"));

    game.cx.player.devices.know(&[crate::PadKind::PlayStation]);
    game.send(&[pad(PadButton::Select, true)]);
    game.frames(1);
    let drawn = painted(&game.cx).into_iter().map(icons::spelled);
    let pads = ["[Cross]", "[L1]", "[D-Pad]", "[Square]", "[Left Stick]"];
    assert!(drawn.eq(pads));

    // Bound again by the player, and back on the keys.
    (game.cx.rebind("Jump", 0, Source::Key(Key::KeyK))).expect("it binds");
    game.send(&[down(Key::F5), up(Key::F5)]);
    game.frames(1);
    assert_eq!(painted(&game.cx), keys("K"));
}

/// A `move` prompt has the arrows under W, A, S and D when its file takes them, and stays the D-pad
/// on a pad.
#[test]
fn move_prompt_has_wasd_when_the_file_takes_it() {
    let text = "wasd: true\nprompt { control: move }";
    let (mut game, _) = Game::new("ui-prompts-wasd", text);
    game.frames(1);
    assert_eq!(painted(&game.cx), vec!["A\n←", "W\n↑", "S\n↓", "D\n→"]);

    game.cx.player.devices.know(&[crate::PadKind::Xbox]);
    game.send(&[pad(PadButton::Select, true)]);
    game.frames(1);
    let drawn: Vec<String> = painted(&game.cx).into_iter().map(icons::spelled).collect();
    assert_eq!(drawn, vec!["[D-Pad]"]);
}

/// What an action's keys look like: each on its own cap where it lies on a keyboard, up, left, down
/// and right, its arrow under its letter if both play it. Keys with words on them are written out.
#[test]
fn an_action_s_keys_lie_as_on_a_keyboard() {
    use crate::{Binding, BoundSlot, Source};
    use Key::{
        ArrowDown, ArrowLeft, ArrowRight, ArrowUp, KeyA, KeyD, KeyS, KeyW, Numpad4, Numpad6,
    };
    let axis = |less, more| Binding::Axis {
        negative: Source::Key(less),
        positive: Source::Key(more),
    };
    let both = "W\n↑\tA\n←\tS\n↓\tD\n→";
    let cases = [
        (vec![Binding::WASD], "W\tA\tS\tD", Legend::Keys),
        (vec![Binding::ARROWS], "↑\t←\t↓\t→", Legend::Keys),
        (vec![Binding::WASD, Binding::ARROWS], both, Legend::Keys),
        (vec![Binding::ARROWS, Binding::WASD], both, Legend::Keys),
        (
            vec![axis(KeyA, KeyD), axis(ArrowLeft, ArrowRight)],
            "\tA\n←\t\tD\n→",
            Legend::Keys,
        ),
        (vec![axis(KeyS, KeyW)], "W\t\tS\t", Legend::Keys),
        (vec![axis(ArrowDown, ArrowUp)], "↑\t\t↓\t", Legend::Keys),
        (vec![axis(Numpad4, Numpad6)], "Num 4 Num 6", Legend::Words),
        (
            vec![Binding::Button(Source::Key(ArrowUp))],
            "↑",
            Legend::Words,
        ),
    ];
    for (bindings, said, how) in cases {
        let slots = |&binding: &Binding| PlayerBindings::default().slots_of("Walk", binding);
        let slots: Vec<BoundSlot> = bindings.iter().flat_map(slots).collect();
        let mut written = String::new();
        let legend = host::write_action(&slots, None, &mut written);
        assert_eq!((written.as_str(), legend), (said, how), "{bindings:?}");
    }
}

/// The player's text size and reduced motion reach every UI.
#[test]
fn the_player_s_settings_reach_every_ui() {
    let text = "
        style gone { leave { offset: 900 0; motion: ease 0.5 linear } }
        text title \"TITLE\" { style: gone; anchor: start start }
    ";
    let (mut game, ui) = Game::new("ui-settings", text);
    let width = |game: &mut Game| ui.rect(&mut game.cx, "title").expect("it shows").size.x;
    let plain = width(&mut game);
    let mut settings = game.cx.player_settings().clone();
    (settings.text_size, settings.reduce_motion) = (1.4, true);
    game.cx.set_player_settings(settings);
    game.frames(1);
    assert!((width(&mut game) / plain - 1.4).abs() < 0.02);
    // It fades for 0.12 s instead of moving for half a second.
    ui.show(&mut game.cx, false);
    game.frames(10);
    assert!(!ui.showing(&mut game.cx));
}

/// Of UIs over each other in a folder, only the top one that's under the pointer or has the focus
/// hears a press. So one press acts once.
#[test]
fn a_press_acts_on_one_of_a_folder_s_uis() {
    let choice = "dropdown mode { options: [\"Easy\", \"Hard\"]; width: 300; height: 100 }";
    let files = [
        ("ui/a.ui", "button under { width: 300; height: 100 }"),
        ("ui/b.ui", choice),
        ("ui/gg.ui", crate_library()),
        ("ui/front_end/menu.ui", "button theirs"),
    ];
    let (mut cx, _scratch) = context("ui-folder-presses", &files);
    let mut uis = cx.add_uis("ui").expect("added");
    assert_eq!(
        uis.len(),
        2,
        "what replaces the engine's is no UI of the game's"
    );
    let (under, over) = (uis[0], uis[1]);
    let mut frame = Extracted::default();
    for _ in 0..2 {
        uis.draw(&mut cx);
        cx.extract(&mut frame, VIEW);
    }
    let mut send = |cx: &mut Context, event| {
        cx.record_input(&event);
        uis.event(cx, &event)
    };
    let focused_over = Some((over, focused("mode")));
    assert_eq!(send(&mut cx, cursor(960.0, 540.0)), focused_over);
    assert_eq!(under.focused(&mut cx), None, "it isn't pointed at");
    // Opening the options gives the layer nothing, and the button below isn't pressed for it.
    assert_eq!(send(&mut cx, click(true)), None);
    assert_eq!(send(&mut cx, click(false)), None);
    assert_eq!(send(&mut cx, pad(PadButton::East, true)), None, "closed");
    assert_eq!(send(&mut cx, pad(PadButton::East, false)), None);
    under.focus(&mut cx, "under").expect("a button");
    assert_eq!(send(&mut cx, pad(PadButton::South, true)), None, "opened");
    assert_eq!(send(&mut cx, pad(PadButton::South, false)), None);
    // Once the top one is hidden, the other hears.
    over.show(&mut cx, false);
    let pressed_under = Some((under, pressed("under")));
    assert_eq!(send(&mut cx, pad(PadButton::South, true)), pressed_under);
}

/// The engine's own library, as a game's file that replaces it.
fn crate_library() -> &'static str {
    include_str!("../../../gg-ui/assets/gg.ui")
}

/// A theme is set before the files that read its tokens, from the project. Another may take its
/// place, and clearing that goes back to the project's. One that's refused changes nothing.
#[test]
fn a_run_starts_with_its_project_s_theme_and_goes_back_to_it() {
    let logged = logged();
    let files = [
        ("ui/night.theme", "color.warm: #ff0000"),
        ("ui/day.theme", "color.warm: #00ff00"),
        ("ui/cold.theme", "color.cold: #0000ff"),
        (
            "ui/menu.ui",
            "stack { width: 9; height: 9; fill: $color.warm }",
        ),
    ];
    let (mut cx, _scratch) = context("ui-theme", &files);
    assert_eq!(cx.ui_theme(), None);
    let (mut cx, _scratch) = context("ui-theme", &files);
    cx.project.theme = Some("ui/night.theme".to_owned());
    assert_eq!(cx.ui_theme(), Some("ui/night.theme"), "before any UI");
    let ui = cx
        .add_ui("menu", "ui/menu.ui")
        .expect("it reads the theme's");
    let fill = |cx: &mut Context| {
        ui.draw(cx);
        let Some(Piece::Panel { colors, .. }) = cx.uis().paint.pieces.first() else {
            panic!("a panel: {:?}", cx.uis().paint);
        };
        colors[0].to_array().map(|channel| channel > 0.5)
    };
    let [red, green] = [[true, false, false, true], [false, true, false, true]];
    assert_eq!(fill(&mut cx), red);
    cx.set_ui_theme("ui/day.theme").expect("set");
    assert_eq!(fill(&mut cx), green);
    let lacks = cx.set_ui_theme("ui/cold.theme").expect_err("no `warm`");
    assert_eq!(lacks.code(), "ui.no_token");
    let gone = cx.set_ui_theme("ui/gone.theme").expect_err("no file");
    assert_eq!(gone.code(), "ui.unreadable");
    assert_eq!(fill(&mut cx), green, "as it was");
    assert_eq!(cx.ui_theme(), Some("ui/day.theme"));
    cx.clear_ui_theme();
    assert_eq!(fill(&mut cx), red, "the project's, not the engine's");
    cx.project.theme = None;
    cx.clear_ui_theme();
    assert_eq!(told(&logged), ["ui.no_token"], "the engine's own lacks it");
    assert_eq!(fill(&mut cx), red);
}

/// A token of the theme that looks misspelled warns once a frame has every file that may read it,
/// and not again for as long as it stays.
#[test]
fn a_misspelled_token_warns_once() {
    let logged = logged();
    let files = [
        (
            "ui/night.theme",
            "color.acent: #ff0000\ncolor.accents: #00ff00",
        ),
        (
            "ui/menu.ui",
            "stack { width: 9; height: 9; fill: $color.accents }",
        ),
        ("ui/hud.ui", "text \"HUD\""),
    ];
    let (mut cx, _scratch) = context("ui-misspelled", &files);
    let mut frame = Extracted::default();
    cx.set_ui_theme("ui/night.theme").expect("set");
    cx.add_ui("hud", "ui/hud.ui").expect("added");
    cx.add_ui("menu", "ui/menu.ui").expect("added");
    assert!(told(&logged).is_empty(), "the next file may read it");
    cx.extract(&mut frame, VIEW);
    let first = told(&logged);
    assert_eq!(first.len(), 1, "{first:?}");
    cx.set_ui_theme("ui/night.theme").expect("set again");
    cx.extract(&mut frame, VIEW);
    assert!(told(&logged).is_empty(), "it stayed");
    cx.clear_ui_theme();
    assert_eq!(
        told(&logged),
        ["ui.no_token"],
        "`menu` reads the theme's own"
    );
}

/// A UI built into the executable draws from that, a game's file at its path replaces it, and other
/// files use it by that path.
#[test]
fn a_game_s_file_replaces_one_that_s_built_in() {
    const PATH: &str = "ui/front_end/test_only.ui";
    const TEXT: &str = "component Mark() { text \"MARK\" }\nMark";
    let uses = "use \"ui/front_end/test_only.ui\"\nMark";
    let (mut cx, _scratch) = context("ui-embedded", &[("ui/own.ui", uses)]);
    let ui = cx.add_ui_embedded("mark", PATH, TEXT).expect("added");
    ui.draw(&mut cx);
    assert_eq!(painted(&cx), ["MARK"]);
    let own = cx.add_ui("own", "ui/own.ui").expect("it uses it");
    own.draw(&mut cx);
    assert_eq!(painted(&cx), ["MARK"]);

    let theirs = "component Mark() { text \"THEIRS\" }\nMark";
    let files = [(PATH, theirs), ("ui/own.ui", uses)];
    let (mut cx, _scratch) = context("ui-embedded-own", &files);
    let ui = cx.add_ui_embedded("mark", PATH, TEXT).expect("added");
    ui.draw(&mut cx);
    assert_eq!(painted(&cx), ["THEIRS"]);

    // One that doesn't read leaves the one built in.
    let logged = logged();
    let (mut cx, _scratch) = context("ui-embedded-broken", &[(PATH, "txt \"THEIRS\"")]);
    let ui = cx.add_ui_embedded("mark", PATH, TEXT).expect("added");
    assert_eq!(told(&logged), ["ui.no_kind"]);
    ui.draw(&mut cx);
    assert_eq!(painted(&cx), ["MARK"]);

    let (mut cx, _scratch) = context("ui-embedded-bad", &[]);
    let bad = cx
        .add_ui_embedded("bad", PATH, "txt")
        .expect_err("no such kind");
    assert_eq!(bad.code(), "ui.no_kind");
}

/// What's wrong with a file is the error of adding it, with its place. The old form says so.
#[test]
fn a_file_that_doesnt_read_fails_with_its_place() {
    let files = [
        ("ui/old.ui", "(nodes: [Text(name: \"a\")])"),
        ("ui/bad.ui", "text \"A\"\n  txt \"B\""),
        ("ui/user.ui", "use \"ui/bad.ui\"\ntext \"C\""),
        ("ui/none.ui", "use \"ui/gone.ui\""),
    ];
    let (mut cx, _scratch) = context("ui-refused", &files);
    for (path, code, place) in [
        ("ui/old.ui", "ui.old_format", "ui/old.ui:1:1"),
        ("ui/bad.ui", "ui.no_kind", "ui/bad.ui:2:3"),
        ("ui/user.ui", "ui.no_kind", "ui/bad.ui:2:3"),
        ("ui/none.ui", "ui.no_file", "ui/none.ui:1:5"),
        ("ui/gone.ui", "ui.unreadable", "gone.ui"),
    ] {
        let error = cx.add_ui("menu", path).expect_err(path);
        assert_eq!(error.code(), code, "{error:#}");
        assert!(error.to_string().contains(place), "{error:#}");
    }
    assert!(cx.uis().names().is_empty());
}

/// A run reads its UIs, what they use, their theme and their images from its package alone, as a
/// shipped game does.
#[test]
fn a_ui_reads_from_the_game_s_package() {
    let scratch = Scratch::new("ui-package");
    let files = [
        ("ui/menu.ui", "use \"ui/common.ui\"\nMark"),
        (
            "ui/common.ui",
            "component Mark() { text \"MARK\" { text.color: $color.warm } }",
        ),
        ("ui/night.theme", "color.warm: #ff0000"),
        ("ui/front_end/test_only.ui", "text \"THEIRS\""),
    ];
    let mut writer = Writer::new(".", None, None).theme(Some("ui/night.theme"));
    for (path, text) in files {
        writer
            .add(path, None, Kind::File, text.into())
            .expect("added");
    }
    let path = scratch.0.join("game.ggpk");
    writer.write(&path).expect("written");
    let package = Package::open(&path).expect("opened");
    let mut cx = Context::seeded(1);
    cx.project.theme = package.theme().map(str::to_owned);
    // No such folder is on the disk.
    let root = scratch.0.join("game");
    cx.project.root = Some(root.clone());
    cx.project.files = Files::package(Arc::new(package), root);
    let uis = cx.add_uis("ui").expect("added");
    assert_eq!(cx.uis().names(), ["common", "menu"]);
    uis[1].draw(&mut cx);
    assert_eq!(painted(&cx), ["MARK"]);
    let theirs = cx.add_ui_embedded("menu", "ui/front_end/test_only.ui", "text \"OURS\"");
    theirs.expect("added").draw(&mut cx);
    assert_eq!(painted(&cx), ["THEIRS"]);
}

/// A UI draws on the canvas in the frame that's handed off, and says how many draws it took.
#[test]
fn a_ui_draws_on_the_canvas() {
    let text = "column { anchor: start start
        stack a { width: 10; height: 10; fill: #ff0000 }
        stack b { width: 10; height: 10; fill: #00ff00 }
        text \"TEXT\"
        stack c { width: 10; height: 10; fill: #0000ff }
        scroll list { width: 50; height: 50; text \"MANY\"; text \"LINES\"; text \"HERE\" }
    }";
    let (mut game, ui) = Game::new("ui-canvas", text);
    // Four glyphs of "TEXT", and more.
    assert!(game.frame.canvas.len() > 7, "{}", game.frame.canvas.len());
    let runs = game.cx.ui_parts().uis.state(ui).runs;
    assert!((4..=8).contains(&runs), "{runs}");
    // Not drawn, it's in no frame.
    game.hand_off();
    assert_eq!(game.frame.canvas.len(), 0);
}

/// A UI scrolled to more than it ever drew allocates nothing as it glides there and stays.
#[test]
fn scrolling_to_more_than_was_drawn_allocates_nothing() {
    // One label, so shaping holds it from the first frame. The later rows show it three times,
    // filled, so the end draws more than twice the top: past any room the top grew. One of them
    // with a shadow and an outline is three times as many glyphs as a text drew before.
    let row = |n: usize| match n > 15 {
        true => {
            "stack { width: 400; height: 60; fill: #ffffff; text \"ROW\"; text \"ROW\"
                text \"ROW\" { text.shadow: 0 0 0.06 #000000@0.95; text.outline: 0.02 #000000 }
            }\n"
        }
        false => "text \"ROW\" { height: 60 }\n",
    };
    let rows: String = (1..=30).map(row).collect();
    let text = format!("scroll list {{ anchor: start start; width: 400; height: 180\n{rows}}}");
    let (mut game, ui) = Game::new("ui-scroll-room", &text);
    game.frames(10);
    let top = game.frame.canvas.len();
    let list = ui.rect(&mut game.cx, "list").expect("a scroll").middle();
    game.send(&[cursor(f64::from(list.x), f64::from(list.y))]);
    game.send(&[Event::Scroll(Scroll::Lines { x: 0.0, y: -30.0 })]);
    let (allocations, ()) = counted(|| game.frames(60));
    let end = game.frame.canvas.len();
    assert!(end > 2 * top, "{end} draws at the end, {top} at the top");
    assert_eq!(allocations, 0);
}

/// The files of a library, to save and look at, with no context.
struct Saves {
    reads: Reads,
    library: gg_ui::Library,
    scratch: Scratch,
}

impl Saves {
    /// A library that holds `files`, the theme among them if it's one.
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let mut made = Self {
            reads: Reads::default(),
            library: gg_ui::Library::new(),
            scratch: written(name, files),
        };
        for (key, text) in files {
            let part = part(key);
            super::files::give(
                &mut made.library,
                part,
                key,
                text,
                &mut Self::disk(&made.scratch),
            )
            .unwrap_or_else(|found| panic!("{key}: {found:?}"));
            made.reads.took(part, key, text);
        }
        made
    }

    fn disk(scratch: &Scratch) -> Disk<'_> {
        static DISK: std::sync::LazyLock<Files> = std::sync::LazyLock::new(Files::default);
        Disk {
            files: &DISK,
            root: Some(&scratch.0),
            embedded: &[],
            read: Vec::new(),
        }
    }

    /// Saves `text` as the file at `key`. Gives what took, and where what's refused is.
    fn save(&mut self, key: &str, text: &str) -> (Vec<String>, Vec<String>) {
        let (read, _) = self.reads.known(part(key), key);
        let mut disk = Self::disk(&self.scratch);
        let Saved { took, refused } = (self.reads).saved(read, text, &mut self.library, &mut disk);
        let place = |found: &Diagnostic| format!("{}:{} {}", found.file, found.line, found.code);
        (
            took.iter().map(|key| key.to_string()).collect(),
            refused.iter().map(place).collect(),
        )
    }
}

fn part(key: &str) -> Part {
    match key.ends_with(".theme") {
        true => Part::Theme,
        false => Part::File,
    }
}

/// A save that's refused is tried again after each later save, in whichever file that is. What's
/// wrong is said at each save of its own file, and not again at another's.
#[test]
fn a_save_mends_what_was_refused_before() {
    let files = [
        ("ui/common.ui", "component Mark() { text \"MARK\" }"),
        ("ui/menu.ui", "use \"ui/common.ui\"\nMark"),
        ("ui/night.theme", "color.warm: #ff0000"),
    ];
    let mut files = Saves::new("ui-mends", &files);
    let none: Vec<String> = Vec::new();
    // A component that isn't there yet, then is.
    let uses = "use \"ui/common.ui\"\nMark\nStar";
    let refused = vec!["ui/menu.ui:3 ui.no_component".to_owned()];
    let again = format!("{uses} // saved again");
    for text in [uses, &*again] {
        let said = files.save("ui/menu.ui", text);
        assert_eq!(said, (none.clone(), refused.clone()));
    }
    let halfway = "component Mark() { text \"MARK!\" }";
    let (took, refused) = files.save("ui/common.ui", halfway);
    assert_eq!(
        (took, refused),
        (vec!["ui/common.ui".to_owned()], none.clone())
    );
    let both = "component Mark() { text \"MARK\" }\ncomponent Star() { text \"STAR\" }";
    let (took, _) = files.save("ui/common.ui", both);
    assert_eq!(took, ["ui/common.ui", "ui/menu.ui"]);
    // A token, by way of the theme.
    let colored = "text \"HOT\" { text.color: $color.hot }";
    let (took, refused) = files.save("ui/menu.ui", colored);
    assert_eq!(
        (took, refused),
        (none.clone(), vec!["ui/menu.ui:1 ui.no_token".to_owned()])
    );
    let (took, _) = files.save("ui/night.theme", "color.hot: #ff0000");
    assert_eq!(took, ["ui/night.theme", "ui/menu.ui"]);
    // Back as it was: that's what's shown, so there's nothing to say but that.
    files.save("ui/menu.ui", "text {");
    assert_eq!(files.save("ui/menu.ui", colored).0, ["ui/menu.ui"]);
    assert_eq!(files.save("ui/menu.ui", colored), (none.clone(), none));
}

/// Two files that fit only as both were saved take each other's change once both are there, though
/// each alone breaks with the other as it was. A third that's broken doesn't hold them up.
#[test]
fn files_that_fit_only_together_are_taken_together() {
    let files = [
        ("ui/common.ui", "component Mark() { text \"MARK\" }"),
        ("ui/menu.ui", "use \"ui/common.ui\"\nMark"),
        ("ui/other.ui", "text \"OTHER\""),
        ("ui/night.theme", "color.warm: #ff0000"),
        ("ui/hot.ui", "text \"HOT\" { text.color: $color.warm }"),
    ];
    let mut files = Saves::new("ui-together", &files);
    let ids: Vec<_> = ["ui/common.ui", "ui/menu.ui", "ui/other.ui", "ui/hot.ui"]
        .map(|key| files.library.file(key))
        .to_vec();
    assert!(files.save("ui/other.ui", "text {").0.is_empty());
    // A component renamed where it's made, then where it's used.
    let (took, refused) = files.save("ui/common.ui", "component Star() { text \"STAR\" }");
    assert!(took.is_empty());
    assert_eq!(refused, ["ui/menu.ui:2 ui.no_component"]);
    let before = files.library.revision();
    let (mut took, refused) = files.save("ui/menu.ui", "use \"ui/common.ui\"\nStar");
    took.sort_unstable();
    assert_eq!(took, ["ui/common.ui", "ui/menu.ui"]);
    assert!(refused.is_empty(), "{refused:?}");
    assert!(files.library.revision() > before, "so every UI follows");
    // A token renamed in the theme, then in what reads it.
    assert!(
        files
            .save("ui/night.theme", "color.hot: #ff0000")
            .0
            .is_empty()
    );
    let (took, _) = files.save("ui/hot.ui", "text \"HOT\" { text.color: $color.hot }");
    assert_eq!(took.len(), 2, "{took:?}");
    assert_eq!(files.library.theme(), Some("ui/night.theme"));
    let after = ["ui/common.ui", "ui/menu.ui", "ui/other.ui", "ui/hot.ui"];
    let after: Vec<_> = after.map(|key| files.library.file(key)).to_vec();
    assert_eq!(after, ids, "each file is the one the UIs have");
    // The third, mended.
    assert_eq!(
        files.save("ui/other.ui", "text \"MENDED\"").0,
        ["ui/other.ui"]
    );
}

/// A file that a saved one uses, which isn't there or doesn't read, mends it as it's saved.
#[test]
fn a_used_file_that_comes_mends_what_uses_it() {
    let mut files = Saves::new("ui-comes", &[("ui/menu.ui", "text \"MENU\"")]);
    let uses = "use \"ui/new.ui\"\nMark";
    let (took, refused) = files.save("ui/menu.ui", uses);
    assert!(took.is_empty());
    assert!(
        refused.contains(&"ui/menu.ui:1 ui.no_file".to_owned()),
        "{refused:?}"
    );
    let text = "component Mark() { text \"MARK\" }";
    fs::write(files.scratch.0.join("ui/new.ui"), text).expect("written");
    let (took, refused) = files.save("ui/new.ui", text);
    assert_eq!(took.len(), 2, "{took:?}");
    assert!(refused.is_empty());
}

/// Setting a theme whose `sound.*` token points to a missing sound warns `asset.no_sound`
/// immediately, before any UI input plays that sound.
#[test]
fn setting_theme_with_missing_sound_warns_immediately() {
    let (mut cx, _scratch) = context(
        "ui-theme-sound-warn",
        &[
            ("ui/bad.theme", "sound.move: ui/does_not_exist.sound\n"),
            ("ui/menu.ui", "button ok \"OK\""),
        ],
    );
    let logged = logged();
    cx.set_ui_theme("ui/bad.theme").expect("theme parses");
    assert!(
        told(&logged)
            .iter()
            .any(|code| code == crate::codes::ASSET_NO_SOUND.as_str()),
        "expected immediate asset.no_sound warning"
    );
}

/// Reloading a theme with a missing sound warns `asset.no_sound` immediately in dev builds.
#[cfg(feature = "dev")]
#[test]
fn reloading_theme_with_missing_sound_warns_immediately() {
    let (mut cx, _scratch) = context(
        "ui-theme-reload-sound",
        &[
            ("ui/live.theme", "sound.move: gg:move\n"),
            ("ui/menu.ui", "button ok \"OK\""),
        ],
    );
    cx.set_ui_theme("ui/live.theme").expect("initial theme");
    let _ui = cx.add_ui("menu", "ui/menu.ui").expect("added");
    let watch = cx.uis().watch_of("ui/live.theme").expect("theme watched");
    let logged = logged();
    cx.reload_ui(watch, "sound.move: ui/missing_after_reload.sound\n");
    assert!(
        told(&logged)
            .iter()
            .any(|code| code == crate::codes::ASSET_NO_SOUND.as_str()),
        "expected asset.no_sound on theme reload"
    );
}

/// On a viewport resize frame, UI fills re-layout and re-paint to span the new width on that same
/// frame, preserving draw order with interleaved `Context::canvas` draws and zero steady-state
/// allocations.
#[test]
fn ui_fill_spans_new_viewport_on_resize_frame_and_preserves_canvas_order() {
    use gg_core::math::{Mat4, Vec4};
    use gg_renderer::Panel;

    let text = "stack bg { width: fill; height: fill; fill: #ff0000 }";
    let (mut cx, _scratch) = context("ui-resize-frame", &[("ui/bg.ui", text)]);
    let ui = cx.add_ui("bg", "ui/bg.ui").expect("added");
    let mut frame = Extracted::default();

    // Frame 1 at 1920x1080: establish initial viewport.
    let v1 = Viewport {
        origin: [0, 0],
        size: [1920, 1080],
    };
    ui.draw(&mut cx);
    cx.extract(&mut frame, v1);
    assert_eq!(ui.rect(&mut cx, "bg").expect("bg").size.x, 1920.0);

    // Frame 2: draw a background canvas panel, the UI, and a foreground canvas panel, then hand
    // off at a wider 2560x1080 viewport. On THIS SAME frame, the UI must re-layout to 2560 wide
    // while keeping the three segments in exact order.
    let v2 = Viewport {
        origin: [0, 0],
        size: [2560, 1080],
    };
    let marker = |w: f32| Panel {
        size: Vec2::new(w, 10.0),
        colors: [Vec4::ONE; 4],
        ..Panel::default()
    };
    let draw_interleaved = |cx: &mut Context| {
        cx.canvas([crate::Align::Start; 2])
            .draw_panel(Mat4::IDENTITY, &marker(11.0));
        ui.draw(cx);
        cx.canvas([crate::Align::Start; 2])
            .draw_panel(Mat4::IDENTITY, &marker(22.0));
    };
    draw_interleaved(&mut cx);
    cx.extract(&mut frame, v2);
    let bg = ui.rect(&mut cx, "bg").expect("bg at new size");
    assert_eq!(bg.size, Vec2::new(2560.0, 1080.0));
    // All 3 panels must be present in exact order: canvas(11), UI(2560), canvas(22).
    assert_eq!(frame.canvas.len(), 3);
    // The middle panel's transform translation X is half of 2560 (= 1280 px).
    let transforms = frame.canvas.transforms();
    assert!(
        (transforms[1].w_axis.x - 1280.0).abs() < 1.0,
        "UI panel must be centered at 1280 in 2560-wide viewport, got {transforms:?}"
    );
    // Steady-state interleaved frames at constant viewport allocate nothing once warm.
    for _ in 0..3 {
        draw_interleaved(&mut cx);
        cx.extract(&mut frame, v2);
    }
    let (allocations, ()) = counted(|| {
        draw_interleaved(&mut cx);
        cx.extract(&mut frame, v2);
    });
    assert_eq!(allocations, 0);
}
