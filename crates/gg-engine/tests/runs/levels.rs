//! The front end's list of levels and its pause menu, drawn by a run embedded in a tool.
//!
//! The test plays as a player does, by the tool API's `input`. It pins that each page's capture
//! matches its reference image in the default theme, within what GPUs differ by.
//!
//! Like `ui`, it needs a GPU and the validation layer, and runs in a process of its own.
//! `GG_UPDATE_REFERENCES=1` writes the captures as the new references instead of comparing.

use std::fs;
use std::ops::ControlFlow;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Captured, Client, UiList};
use gg_engine::{
    Actions, App, Binding, Commands, Context, Controls, Error, Event, FrontEnd, GameUi, Key, Layer,
    Level, Queue, Queued, Reflect, Source, Tick, Ticker, Ticks, World,
};
use serde_json::{Value, json};

use crate::reference::{compare, read_png};
use crate::session;

/// How long to wait before failing rather than hanging. A debug build under validation starts
/// slowly.
const DEADLINE: Duration = Duration::from_secs(60);

/// The view's size: half a pixel to each of the canvas's units.
const SIZE: [u32; 2] = [960, 540];

/// Everything is where it ends up at once, so any frame is the same.
const STILL: &str = "
motion.quick: none
motion.page: none
motion.enter: none
motion.slide: none
motion.flash: none
motion.sweep: 0
motion.stagger: 0
";

/// What the pages are over, in place of a world: a plain color, as bright as daylight on grass. The
/// data tells the test how far the run is.
const BACKDROP: &str = r#"
data { scene: ""; menus: true }
stack { width: fill; height: fill; fill: #7fa060 }
"#;

/// The backdrop, where no page darkens it.
const CLEAR: [u8; 3] = [0x7f, 0xa0, 0x60];

/// The groups and their levels.
const LEVELS: [(&str, &[&str]); 3] = [
    (
        "Coast",
        &[
            "Harbor",
            "Lighthouse",
            "Wreck",
            "Salt flats",
            "Cliffs",
            "Long pier",
        ],
    ),
    (
        "Below",
        &[
            "Entrance",
            "Caves",
            "Crystal lake",
            "Old mine",
            "Deep",
            "The gate",
        ],
    ),
    (
        "Heights",
        &[
            "Foothills",
            "Pass",
            "Monastery",
            "Glacier",
            "Ridge",
            "Summit",
            "Sky",
        ],
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Walk,
    Jump,
}

#[derive(Reflect)]
struct Open(String);

/// The game: it draws the backdrop and changes to the scenes it's asked for.
#[derive(Default)]
struct Game {
    backdrop: Option<GameUi>,
    asked: Queue<Open>,
    actions: Actions<Act>,
}

/// The game's ticks: they change to the scenes the game was asked for.
struct Opens(Queued<Open>);

impl Ticker for Opens {
    fn tick(&mut self, world: &mut World, _: Tick) {
        for Open(scene) in self.0.drain() {
            world.change_scene(&scene);
        }
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.0)
    }
}

impl Layer for Game {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.set_ui_theme("still.theme")?;
        self.backdrop = Some(cx.add_ui("backdrop", "backdrop.ui")?);
        let bound = self.actions.bind_all([
            (Act::Walk, Binding::WASD),
            (Act::Jump, Binding::Button(Source::Key(Key::Space))),
        ]);
        bound.expect("bindings of one kind each");
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(Opens(self.asked.queued())))
    }

    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    fn event(&mut self, _: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        if let Event::OpenScene(scene) = event {
            self.asked.push(Open((*scene).to_owned()));
        }
        ControlFlow::Continue(())
    }

    fn update(&mut self, cx: &mut Context, _: Duration) {
        let backdrop = self.backdrop.expect("loaded");
        let scene = cx.world().scene().unwrap_or_default().to_owned();
        backdrop.set(cx, "scene", &scene);
        let menus = cx.in_menus();
        backdrop.set(cx, "menus", menus);
        backdrop.draw(cx);
    }
}

/// The path of the scene of the level `name`.
fn scene(name: &str) -> String {
    format!("scenes/{}.ron", name.to_lowercase().replace(' ', "_"))
}

pub(super) fn run() {
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("levels");
    fs::create_dir_all(dir.join("scenes")).expect("the test's directory is made");
    fs::write(dir.join("backdrop.ui"), BACKDROP).expect("the backdrop is written");
    fs::write(dir.join("still.theme"), STILL).expect("the theme is written");
    let mut levels = Vec::new();
    for (group, names) in LEVELS {
        for name in names {
            let scene = scene(name);
            fs::write(dir.join(&scene), "(\n    entities: {},\n)\n").expect("a scene");
            levels.push(Level {
                scene,
                name: (*name).to_owned(),
                group: group.to_owned(),
                about: "A place with a sentence about it, which is long enough to wrap.".to_owned(),
                controls: ["Walk", "Jump"]
                    .map(|act| (act.to_owned(), String::new()))
                    .to_vec(),
                ..Level::default()
            });
        }
    }
    // The run is on this thread, because layers stay on the thread they're made on.
    let client = thread::spawn(|| {
        let session = session::session("Levels Test", DEADLINE);
        let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
        let checked = panic::catch_unwind(AssertUnwindSafe(|| check(&mut client)));
        // Whatever the checks found, end the run.
        let quit = client.call("quit", Value::Null);
        if let Err(panic) = checked {
            panic::resume_unwind(panic);
        }
        quit.expect("the run asked to end");
    });
    let app = App::new("Levels Test")
        .root(dir)
        .layer(Game::default())
        .front_end(
            FrontEnd::new("GAME")
                .levels(levels)
                .levels_called("Scene", "Scenes"),
        );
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
    let start = Instant::now();
    while reader.take().is_none_or(|frame| frame.size != SIZE) {
        assert!(
            start.elapsed() < DEADLINE,
            "no frame of the size asked for came"
        );
        thread::sleep(Duration::from_millis(1));
    }
    // Past the mark, to the title, to the menu, to the list of levels.
    press(client, "Enter");
    once_in(client, "", true);
    press(client, "Enter");
    seen(client, "menu", "entry:levels");
    press(client, "Enter");
    seen(client, "levels", "level:0");
    // In the middle of the list, so that both of its edges fade.
    for _ in 0..9 {
        press(client, "ArrowDown");
    }
    let pixels = once_in(client, &scene("Old mine"), true);
    compare("levels", SIZE, &pixels);
    press(client, "Enter");
    once_in(client, &scene("Old mine"), false);
    press(client, "Escape");
    seen(client, "pause", "entry:resume");
    compare("pause", SIZE, &once_in(client, &scene("Old mine"), true));
}

fn press(client: &mut Client, key: &str) {
    let event = |pressed| json!({"key": {"key": key, "pressed": pressed}});
    let events = json!({"events": [event(true), event(false)]});
    client.call("input", events).expect("the input");
}

/// Waits until the front end's page `page` shows, with the focus on `focus`.
fn seen(client: &mut Client, page: &str, focus: &str) {
    let name = format!("gg:ui/front_end/{page}.ui");
    until(client, page, |client| {
        let list: UiList = client.call_as("ui", Value::Null).expect("the UIs");
        let ui = list.uis.iter().find(|ui| ui.name == name)?;
        (ui.runs > 0 && ui.focus.as_deref() == Some(focus)).then_some(())
    });
}

/// The view once the world is in `scene`, in the menus or in play as `menus` says, and nothing
/// darkens the picture any more.
fn once_in(client: &mut Client, scene: &str, menus: bool) -> Vec<u8> {
    until(client, scene, |client| {
        let list: UiList = client.call_as("ui", Value::Null).expect("the UIs");
        let backdrop = list.uis.iter().find(|ui| ui.name == "backdrop")?;
        if backdrop.data["scene"] != scene || backdrop.data["menus"] != menus {
            return None;
        }
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("levels.capture.png");
        let captured: Captured = client
            .call_as("capture", json!({"own": true, "path": path}))
            .expect("a capture");
        assert_eq!([captured.width, captured.height], SIZE);
        let (_, pixels) = read_png(&path);
        // Near the upper right corner, which no page covers.
        let at = ((20 * SIZE[0] + SIZE[0] - 20) * 4) as usize;
        let clear = (pixels[at..at + 3].iter())
            .zip(CLEAR)
            .all(|(&is, clear)| is.abs_diff(clear) <= 2);
        clear.then_some(pixels)
    })
}

/// What `get` gives, once it gives something.
fn until<T>(client: &mut Client, what: &str, mut get: impl FnMut(&mut Client) -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(got) = get(client) {
            return got;
        }
        assert!(start.elapsed() < DEADLINE, "{what} never came");
        thread::sleep(Duration::from_millis(10));
    }
}
