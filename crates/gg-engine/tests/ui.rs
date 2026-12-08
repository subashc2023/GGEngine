//! A game's UI from its file, drawn by a run embedded in a tool, like the editor embeds a game.
//!
//! The test pins that:
//!
//! - its capture matches its reference image, within what GPUs differ by in rasterizing and
//!   filtering;
//! - the tool API's `ui` lists its nodes where the capture shows them;
//! - a click at a button's pixels through `input` presses it, which the layer shows in the UI's
//!   text.
//!
//! It needs a GPU and the validation layer, like the GPU tests do (lavapipe serves). It runs in a
//! process of its own, because a process starts the log once. `GG_UPDATE_REFERENCES=1` writes the
//! capture as the new reference instead of comparing.
#![cfg(feature = "dev")]

use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Captured, Client, UiList, UiNode, UiValue};
use gg_engine::{App, Context, Error, Event, GameUi, Layer, UiEvent};
use serde_json::{Value, json};

#[path = "support/png.rs"]
mod png_file;
#[path = "support/reference.rs"]
mod reference;
#[path = "support/session.rs"]
mod session;

/// How long to wait before failing rather than hanging. A debug build under validation starts
/// slowly.
const DEADLINE: Duration = Duration::from_secs(60);

/// The view's size the client asks for: half a pixel to each of the canvas's units.
const SIZE: [u32; 2] = [960, 540];

/// The theme: everything is where it ends up at once, so any frame is the same. It also gives the
/// title a color of its own.
const STILL: &str = "
motion.quick: none
motion.page: none
motion.enter: none
motion.slide: none
motion.flash: none
motion.sweep: 0
motion.stagger: 0
color.title: #8fd0ff
";

/// The UI's file:
///
/// - Behind it all, a shade across the view.
/// - A menu on a panel with a shadow and a border, its title outlined, shadowed and glowing, its
///   first button focused under a highlight, its last disabled.
/// - A row of texts along the view's top, with room to spare between them.
/// - A corner panel with a textured image and a text saying what was pressed.
/// - A panel of every widget at the right, its scroll at its middle. So the scroll's rows are cut
///   at both of its edges, where they fade.
const MENU: &str = r#"
data { clock: "00:00"; status: "READY"; scrolled: 60 }
focus: play

style panel {
    fill: down #141c2c #080b12
    radius: 24; border: 2 #ffffff@0.2; shadow: 0 16 40 #000000@0.8
    padding: 40; gap: 16
}

stack { width: fill; height: fill; fill: across #244a6b #6b3a24 }

column menu { style: panel
    text title "MENU" {
        text.font: $font.strong; text.size: 88; text.color: $color.title; text.tracking: 0.08
        text.outline: 0.05 #000000; text.shadow: 0.06 0.06 0.03 #ff5a4d
        text.glow: 40 #8fd0ff@0.35
    }
    Menu {
        button play "Play" { style: menu.item }
        button options "Options" { style: menu.item }
        button credits "Credits" { style: menu.item; disabled: true }
    }
    text "Text that wraps to the width it's given, a word at a time." {
        style: body; wrap: true; width: 360
    }
}

row hud { anchor: center start; margin: 32 24; width: fill
    text score "SCORE 120" { style: hud.value }
    spacer
    text clock "{clock}" { style: hud.value }
}

row corner { style: panel; anchor: start end; margin: 32; padding: 16; align: start center
    image logo { source: checker.png; width: 64 }
    text status "{status}"
}

column widgets { style: panel; anchor: end center; margin: 32 0
    slider volume { width: 360; value: 0.7 }
    toggle sound "Sound" { width: 360; on: true }
    stepper quality { width: 360; options: ["Low", "High"]; choice: 1 }
    dropdown difficulty { width: 360; options: ["Easy", "Normal", "Hard"]; choice: 1 }
    field player { width: 360; hint: "Name" }
    bar health { width: 360; height: 12; value: 0.6 }
    scroll lines { width: 360; height: 160; fade: 40; fill: #ffffff@0.06; at: {scrolled}
        stack { width: fill; height: 40; fill: #4d5266 }
        text "FIRST LINE" { text.size: 40 }
        text "SECOND LINE" { text.size: 40 }
        text "THIRD LINE" { text.size: 40 }
        text fourth "FOURTH LINE" { text.size: 40 }
    }
}
"#;

/// Draws the menu each frame. Its status says which button was pressed or which widget changed.
#[derive(Default)]
struct Menu {
    ui: Option<GameUi>,
}

impl Layer for Menu {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.set_ui_theme("still.theme")?;
        self.ui = Some(cx.add_ui("menu", "menu.ui")?);
        Ok(())
    }

    fn update(&mut self, cx: &mut Context, _: Duration) {
        let ui = self.ui.expect("loaded");
        ui.set_fmt(cx, "clock", format_args!("{}:{}", 12, 34));
        ui.draw(cx);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> std::ops::ControlFlow<()> {
        let ui = self.ui.expect("loaded");
        let status = match ui.event(cx, event) {
            Some(UiEvent::Pressed(name)) => format!("PRESSED {}", name.to_uppercase()),
            Some(UiEvent::Changed(name, _)) => format!("CHANGED {}", name.to_uppercase()),
            _ => return std::ops::ControlFlow::Continue(()),
        };
        ui.set(cx, "status", &status);
        std::ops::ControlFlow::Continue(())
    }
}

#[test]
fn a_ui_draws_as_its_reference_and_lists_where_it_draws() {
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ui");
    fs::create_dir_all(&dir).expect("the test's directory is made");
    fs::write(dir.join("menu.ui"), MENU).expect("the UI's file is written");
    fs::write(dir.join("still.theme"), STILL).expect("the theme is written");
    // 8 by 8 texels, in squares of 2, orange and white.
    png_file::write_png(&dir.join("checker.png"), [8, 8], |x, y| {
        match (x / 2 + y / 2) % 2 {
            0 => [240, 140, 40, 255],
            _ => [250, 250, 250, 255],
        }
    });
    // The run is on this thread, because layers stay on the thread they're made on.
    let client = thread::spawn(|| {
        let mut client = Client::connect(&session::session("UI Test", DEADLINE), "test", DEADLINE)
            .expect("it connects");
        let checked = panic::catch_unwind(AssertUnwindSafe(|| check(&mut client)));
        // Whatever the checks found, end the run.
        let quit = client.call("quit", Value::Null);
        if let Err(panic) = checked {
            panic::resume_unwind(panic);
        }
        quit.expect("the run asked to end");
    });
    let app = App::new("UI Test").root(dir).layer(Menu::default());
    let status = gg_engine::run_with(app, ["--embedded"]);
    if let Err(panic) = client.join() {
        panic::resume_unwind(panic);
    }
    assert_eq!(
        status,
        ExitCode::SUCCESS,
        "the run ended cleanly, without validation messages"
    );
}

fn node<'l>(list: &'l UiList, name: &str) -> &'l UiNode {
    let found = (list.uis[0].nodes.iter()).find(|node| node.name.as_deref() == Some(name));
    found.unwrap_or_else(|| panic!("a node `{name}`: {list:?}"))
}

/// Publishes the view at [`SIZE`], compares its capture with the reference, checks the tool API's
/// `ui` against the capture, and clicks a button.
fn check(client: &mut Client) {
    let mut reader = gg_api::view::Reader::create(SIZE[0], SIZE[1]).expect("the view's memory");
    let memory = json!({"memory": reader.name()});
    client.call("view", memory).expect("the view published");
    reader.unlink();
    // Wait for a frame at the size asked for. The capture follows it.
    let start = Instant::now();
    while reader.take().is_none_or(|frame| frame.size != SIZE) {
        assert!(
            start.elapsed() < DEADLINE,
            "no frame of the size asked for came"
        );
        thread::sleep(Duration::from_millis(1));
    }
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ui.capture.png");
    let captured: Captured = client
        .call_as("capture", json!({"own": true, "path": path}))
        .expect("a capture");
    assert_eq!([captured.width, captured.height], SIZE);
    assert!(!captured.streaming, "everything streamed");
    let (size, pixels) = reference::read_png(&path);
    assert_eq!(size, SIZE);
    reference::compare("ui", SIZE, &pixels);

    // The nodes sit where the capture shows them, half a pixel to a unit.
    let list: UiList = client.call_as("ui", Value::Null).expect("the UIs");
    assert_eq!(list.view, SIZE);
    let ui = &list.uis[0];
    assert!(ui.drawn && ui.showing && ui.input);
    assert!((10..200).contains(&ui.runs), "{}", ui.runs);
    assert_eq!(ui.theme.as_deref(), Some("still.theme"));
    assert_eq!(ui.data["clock"], "12:34");
    assert_eq!(ui.data["scrolled"], 60);
    assert_eq!(ui.focus.as_deref(), Some("play"));
    let play = node(&list, "play");
    for (units, pixels) in play.rect.iter().zip(play.pixels) {
        assert!((units / 2.0 - pixels).abs() < 1e-3, "{play:?}");
    }
    assert!(play.focused && !node(&list, "credits").focused);
    assert!(play.states.contains(&"focus".to_owned()), "{play:?}");
    assert_eq!(play.style.as_deref(), Some("menu.item"));
    assert!(node(&list, "credits").disabled);
    let corner = node(&list, "corner");
    assert_eq!(corner.rect[0], 32.0, "{corner:?}");
    assert!(
        (corner.rect[1] + corner.rect[3] - 1048.0).abs() <= 1.0,
        "{corner:?}"
    );
    let logo = node(&list, "logo");
    assert_eq!(logo.rect[2..], [64.0, 64.0], "its texture's shape");
    assert_eq!(node(&list, "clock").text.as_deref(), Some("12:34"));
    let hud = node(&list, "hud");
    assert_eq!(hud.rect[..3], [32.0, 24.0, 1920.0 - 64.0]);
    // The menu's middle is at the view's middle, to a pixel.
    let menu = node(&list, "menu");
    let middle = [
        menu.pixels[0] + menu.pixels[2] / 2.0,
        menu.pixels[1] + menu.pixels[3] / 2.0,
    ];
    assert!((middle[0] - 480.0).abs() <= 1.0 && (middle[1] - 270.0).abs() <= 1.0);

    // A click at the options' middle focuses it and presses it on release.
    let options = node(&list, "options").pixels;
    let at = [options[0] + options[2] / 2.0, options[1] + options[3] / 2.0];
    let button = |pressed| json!({"button": {"button": "left", "pressed": pressed}});
    let events = json!({"events": [{"cursor": at}, button(true), button(false)]});
    client.call("input", events).expect("the input");
    let list: UiList = client.call_as("ui", Value::Null).expect("the UIs");
    assert_eq!(list.uis[0].focus.as_deref(), Some("options"));
    let status = node(&list, "status").text.as_deref();
    assert_eq!(status, Some("PRESSED OPTIONS"));

    // The widgets list what they hold. The scroll's last line lies past its bottom, clipped.
    assert_eq!(node(&list, "volume").value, Some(UiValue::Number(0.7)));
    assert_eq!(node(&list, "sound").value, Some(UiValue::On(true)));
    let difficulty = node(&list, "difficulty");
    assert_eq!(difficulty.value, Some(UiValue::Choice(1)));
    assert_eq!(difficulty.text.as_deref(), Some("Normal"));
    let lines = node(&list, "lines").rect;
    let fourth = node(&list, "fourth").rect;
    assert!(
        fourth[1] + fourth[3] > lines[1] + lines[3],
        "{fourth:?} past {lines:?}"
    );
    // A click flips the toggle, and a click on the text field takes typed text.
    let middle = |name: &str| {
        let pixels = node(&list, name).pixels;
        [pixels[0] + pixels[2] / 2.0, pixels[1] + pixels[3] / 2.0]
    };
    let events = json!({"events": [
        {"cursor": middle("sound")}, button(true), button(false),
        {"cursor": middle("player")}, button(true), button(false), {"text": "ADA"},
    ]});
    client.call("input", events).expect("the input");
    let list: UiList = client.call_as("ui", Value::Null).expect("the UIs");
    assert_eq!(node(&list, "sound").value, Some(UiValue::On(false)));
    assert_eq!(node(&list, "player").text.as_deref(), Some("ADA"));
    assert_eq!(list.uis[0].focus.as_deref(), Some("player"));
    let status = node(&list, "status").text.as_deref();
    assert_eq!(status, Some("CHANGED PLAYER"));
}
