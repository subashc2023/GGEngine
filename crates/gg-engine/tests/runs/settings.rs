//! The front end's settings page, drawn by a run embedded in a tool.
//!
//! The test opens it from the boot as a player does. It pins that the Display tab's capture matches
//! its reference image, in the engine's theme and in the showcase's brutalist one. The run's game
//! changes themes by a setting of its own, on the page's Game tab.
//!
//! The `ui` test says what it needs, why it's in a process of its own and how references are
//! written.

use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Captured, Client, ListedUi, UiList};
use gg_engine::{App, Context, FrontEnd, GameSetting, GameSettingKind, Layer};
use serde_json::{Value, json};

use crate::{reference, session};

/// How long to wait before failing rather than hanging.
const DEADLINE: Duration = Duration::from_secs(60);

const SIZE: [u32; 2] = [960, 540];

/// Shows the brutalist theme while the player has it so.
#[derive(Default)]
struct Themed(bool);

impl Layer for Themed {
    fn update(&mut self, cx: &mut Context, _: Duration) {
        let brutal = cx.game_setting("brutal") == Some(1.0);
        if std::mem::replace(&mut self.0, brutal) != brutal {
            let theme = if brutal {
                "ui/brutal.theme"
            } else {
                "ui/plain.theme"
            };
            cx.set_ui_theme(theme).expect("the theme");
        }
    }
}

pub(super) fn run() {
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings");
    // The theme's sounds are the showcase's own.
    let brutal: String = (include_str!("../../../gg-ui/tests/files/poster.theme").lines())
        .filter(|line| !line.starts_with("sound."))
        .map(|line| format!("{line}\n"))
        .collect();
    fs::create_dir_all(dir.join("ui")).expect("made");
    fs::write(dir.join("ui/brutal.theme"), brutal).expect("written");
    fs::write(dir.join("ui/plain.theme"), "// The engine's own\n").expect("written");
    let client = thread::spawn(|| {
        let session = session::session("Settings Test", DEADLINE);
        let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
        let checked = panic::catch_unwind(AssertUnwindSafe(|| check(&mut client)));
        // Whatever the checks found, end the run.
        let quit = client.call("quit", Value::Null);
        if let Err(panic) = checked {
            panic::resume_unwind(panic);
        }
        quit.expect("the run asked to end");
    });
    let brutal = GameSetting {
        name: "brutal".to_owned(),
        label: "Brutalist theme".to_owned(),
        help: "Red, paper and ink.".to_owned(),
        kind: GameSettingKind::Toggle { default: false },
    };
    let app = App::new("Settings Test")
        .root(dir)
        .front_end(FrontEnd::new("GAME").setting(brutal))
        .layer(Themed::default());
    let status = gg_engine::run_with(app, ["--embedded", "--menu"]);
    if let Err(panic) = client.join() {
        panic::resume_unwind(panic);
    }
    assert_eq!(
        status,
        ExitCode::SUCCESS,
        "the run ended cleanly, without validation messages"
    );
}

fn check(client: &mut Client) {
    let mut reader = gg_api::view::Reader::create(SIZE[0], SIZE[1]).expect("the view's memory");
    let memory = json!({"memory": reader.name()});
    client.call("view", memory).expect("the view published");
    reader.unlink();
    let mut player = Player { client, reader };
    let start = Instant::now();
    // Past the mark, the title and the menu, however long each takes.
    while player.page("settings").is_none() {
        assert!(start.elapsed() < DEADLINE, "no settings page");
        match player.page("menu").and_then(|menu| menu.focus) {
            Some(focus) if focus == "entry:settings" => player.press("Enter"),
            Some(_) => player.press("ArrowDown"),
            None => player.press("Enter"),
        }
        player.frames(10);
    }
    player.turn_to("display");
    player.focus("row:brightness");
    player.compare("settings");

    player.turn_to("game");
    player.focus("row:own0");
    player.press("Enter");
    player.turn_to("display");
    player.focus("row:brightness");
    player.compare("settings_brutal");
}

/// A player of the run, who sees its frames.
struct Player<'a> {
    client: &'a mut Client,
    reader: gg_api::view::Reader,
}

impl Player<'_> {
    /// Waits for `count` frames of the size asked for.
    fn frames(&mut self, count: u32) {
        let start = Instant::now();
        let mut seen = 0;
        while seen < count {
            let frame = self.reader.take();
            seen += u32::from(frame.is_some_and(|frame| frame.size == SIZE));
            assert!(start.elapsed() < DEADLINE, "no frame came");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn press(&mut self, key: &str) {
        for pressed in [true, false] {
            let events = json!({"events": [{"key": {"key": key, "pressed": pressed}}]});
            self.client.call("input", events).expect("the input");
            self.frames(2);
        }
    }

    /// The UI of the front end's page `name`, while it shows.
    fn page(&mut self, name: &str) -> Option<ListedUi> {
        let list: UiList = self.client.call_as("ui", Value::Null).expect("the UIs");
        let file = format!("front_end/{name}.ui");
        let mut uis = list.uis.into_iter();
        uis.find(|ui| ui.name.ends_with(&file) && ui.drawn && ui.showing)
    }

    fn turn_to(&mut self, tab: &str) {
        let start = Instant::now();
        while self.page("settings").expect("the page").data["tab"] != tab {
            assert!(start.elapsed() < DEADLINE, "no tab {tab}");
            self.press("KeyE");
        }
        self.frames(5);
    }

    fn focus(&mut self, row: &str) {
        let start = Instant::now();
        while self.page("settings").expect("the page").focus.as_deref() != Some(row) {
            assert!(start.elapsed() < DEADLINE, "no row {row}");
            self.press("ArrowDown");
        }
    }

    /// Compares the view, once everything on it rests, with the reference image `name`.
    fn compare(&mut self, name: &str) {
        if reference::updates() {
            // Each frame steps UI motion by at most 100 ms, so step past every motion.
            for _ in 0..20 {
                thread::sleep(Duration::from_millis(80));
                self.frames(1);
            }
        }
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.capture.png"));
        let start = Instant::now();
        loop {
            self.frames(2);
            let captured: Captured = (self.client)
                .call_as("capture", json!({"own": true, "path": path}))
                .expect("a capture");
            assert_eq!([captured.width, captured.height], SIZE);
            let (size, pixels) = reference::read_png(&path);
            assert_eq!(size, SIZE);
            match reference::matches(name, SIZE, &pixels) {
                Ok(()) if !captured.streaming => return,
                Err(why) if start.elapsed() > DEADLINE => panic!("{why}"),
                _ => thread::sleep(Duration::from_millis(40)),
            }
        }
    }
}
