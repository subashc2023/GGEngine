//! The front end's title and main menu, in the engine's look and in a brutalist theme, as a player
//! comes to them.
//!
//! The test pins that each matches its reference image, within what GPUs differ by in rasterizing
//! and filtering. Behind them is a plain shade, so no scene's change changes them.
//!
//! Pages move by real time, and each comes to rest. So the client looks until the view is as its
//! reference has it, however long the machine takes.
//!
//! It needs a GPU and the validation layer, like the GPU tests do (lavapipe serves). It runs in a
//! process of its own, because a process starts the log once. `GG_UPDATE_REFERENCES=1` writes the
//! captures as the new references instead of comparing.
#![cfg(feature = "dev")]

use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Captured, Client, UiList};
use gg_engine::{App, Context, Error, FrontEnd, GameUi, Layer};
use reference::{matches, read_png, updates};
use serde_json::{Value, json};

#[path = "support/png.rs"]
mod png_file;
#[path = "support/reference.rs"]
mod reference;
#[path = "support/session.rs"]
mod session;

/// How long to wait before failing rather than hanging. A debug build under validation starts
/// slowly.
const DEADLINE: Duration = Duration::from_secs(30);

/// How long a page takes to come to rest, at most, for references that are written.
const RESTS: Duration = Duration::from_secs(4);

/// The view's size: half a pixel to each of the canvas's units.
const SIZE: [u32; 2] = [960, 540];

/// The theme that the showcase swaps the engine's look for, as gg-ui's tests have it.
const BRUTAL: &str = include_str!("../../gg-ui/tests/files/poster.theme");

/// What's behind the menus: bright at the right, where the shade ends.
const BACKDROP: &str = "stack { width: fill; height: fill; fill: across #244a6b #b5703f }";

/// Whether the client asks for the brutalist theme.
static ASKS: AtomicBool = AtomicBool::new(false);

/// Draws the backdrop, and takes the theme the client asks for.
#[derive(Default)]
struct Backdrop {
    ui: Option<GameUi>,
    brutal: bool,
}

impl Layer for Backdrop {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        self.ui = Some(cx.add_ui("backdrop", "backdrop.ui")?);
        Ok(())
    }

    fn update(&mut self, cx: &mut Context, _: Duration) {
        if ASKS.load(Ordering::Relaxed) && !self.brutal {
            cx.set_ui_theme("brutal.theme").expect("a theme");
            self.brutal = true;
        }
        self.ui.expect("loaded").draw(cx);
    }
}

#[test]
fn the_title_and_the_menu_draw_as_their_references() {
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("front_end");
    fs::create_dir_all(dir.join("sounds")).expect("the test's directory is made");
    fs::write(dir.join("backdrop.ui"), BACKDROP).expect("the UI's file is written");
    // The theme's sounds are the showcase's own.
    let silent: String = (BRUTAL.lines())
        .filter(|line| !line.starts_with("sound."))
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(dir.join("brutal.theme"), silent).expect("the theme is written");
    // The run is on this thread, because layers stay on the thread they're made on.
    let client = thread::spawn(|| {
        let session = session::session("Front End Test", DEADLINE);
        let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
        let checked = panic::catch_unwind(AssertUnwindSafe(|| check(&mut client)));
        // Whatever the checks found, end the run.
        let quit = client.call("quit", Value::Null);
        if let Err(panic) = checked {
            panic::resume_unwind(panic);
        }
        quit.expect("the run asked to end");
    });
    let front_end = FrontEnd::new("NIGHT HARBOR").credit("MADE BY", ["One"]);
    let app = App::new("Front End Test")
        .root(dir)
        .layer(Backdrop::default())
        .front_end(front_end);
    let size = format!("{}x{}", SIZE[0], SIZE[1]);
    let status = gg_engine::run_with(app, ["--headless", "--menu", "--size", &size]);
    if let Err(panic) = client.join() {
        panic::resume_unwind(panic);
    }
    assert_eq!(
        status,
        ExitCode::SUCCESS,
        "the run ended cleanly, without validation messages"
    );
}

/// Presses `key` and lets it go.
fn press(client: &mut Client, key: &str) {
    let key = |pressed| json!({"key": {"key": key, "pressed": pressed}});
    let events = json!({"events": [key(true), key(false)]});
    client.call("input", events).expect("the input");
}

/// Waits until the data of the menu's page says that the run is at `stage`.
fn comes_to(client: &mut Client, stage: &str) {
    let start = Instant::now();
    let at = |client: &mut Client| {
        let list: UiList = client.call_as("ui", Value::Null).expect("the UIs");
        let menu = list.uis.iter().find(|ui| ui.name.ends_with("menu.ui"));
        menu.is_some_and(|menu| menu.showing && menu.data["stage"] == stage)
    };
    while !at(client) {
        assert!(start.elapsed() < DEADLINE, "never at the {stage}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn check(client: &mut Client) {
    // The mark ends by itself. A press to skip it could come as the title does, and skip that too.
    comes_to(client, "title");
    shows(client, "front_end_title");
    press(client, "Enter");
    comes_to(client, "menu");
    shows(client, "front_end_menu");
    ASKS.store(true, Ordering::Relaxed);
    press(client, "ArrowDown");
    shows(client, "front_end_menu_brutal");
    press(client, "Escape");
    comes_to(client, "title");
    shows(client, "front_end_title_brutal");
}

/// Checks that the view comes to be as the reference `name` has it.
fn shows(client: &mut Client, name: &str) {
    if updates() {
        thread::sleep(RESTS);
    }
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.capture.png"));
    let start = Instant::now();
    loop {
        let captured: Captured = client
            .call_as("capture", json!({"own": true, "path": path}))
            .expect("a capture");
        assert_eq!([captured.width, captured.height], SIZE);
        let (size, pixels) = read_png(&path);
        match matches(name, size, &pixels) {
            Ok(()) if !captured.streaming => return,
            Err(why) if start.elapsed() > DEADLINE => panic!("{why}"),
            _ => thread::sleep(Duration::from_millis(100)),
        }
    }
}
