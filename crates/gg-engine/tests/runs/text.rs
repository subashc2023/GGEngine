//! Text in Latin, Arabic and Hebrew, drawn by a run embedded in a tool, like the editor embeds a
//! game.
//!
//! The test pins that its capture matches its reference image:
//!
//! - a line of right-to-left text starts at its right, and each of its lines does;
//! - Latin with Arabic or Hebrew among it, and Arabic or Hebrew with Latin and digits among it,
//!   show each run its own way, Arabic's letters joined;
//! - what Inter lacks draws from the engine's fallback faces: Noto Sans Arabic and Hebrew, their
//!   bold for a bold font, and the icons.
//!
//! The capture waits for the glyphs that bake as text first draws, so nothing streams in it. It
//! needs a GPU and the validation layer, like the GPU tests do (lavapipe serves). It runs in a
//! process of its own, because a process starts the log once. `GG_UPDATE_REFERENCES=1` writes the
//! capture as the new reference instead of comparing.

use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Captured, Client};
use gg_engine::math::{Mat4, Vec3, Vec4};
use gg_engine::{Align, App, Context, Error, Font, Layer, Sprite, TextStyle};
use serde_json::{Value, json};

use crate::{reference, session};

/// How long to wait before failing rather than hanging. A debug build under validation starts
/// slowly.
const DEADLINE: Duration = Duration::from_secs(60);

/// The view's size the client asks for: half a pixel to each of the canvas's units.
const SIZE: [u32; 2] = [960, 540];

const WHITE: Vec4 = Vec4::new(0.95, 0.96, 1.0, 1.0);
const GOLD: Vec4 = Vec4::new(1.0, 0.8, 0.15, 1.0);
const ORANGE: Vec4 = Vec4::new(1.0, 0.42, 0.1, 1.0);

/// Draws the texts each frame, from the view's top middle, over a dark sprite across the view.
#[derive(Default)]
struct Texts {
    /// Inter Bold, as a game's font.
    bold: Option<Font>,
}

impl Texts {
    fn draw(&self, cx: &mut Context) {
        let mut canvas = cx.canvas([Align::Center, Align::Start]);
        let dark = Sprite {
            color: Vec4::new(0.04, 0.05, 0.08, 1.0),
            ..Sprite::default()
        };
        canvas.draw_sprite(Mat4::from_scale(Vec3::new(4000.0, 4000.0, 1.0)), dark);
        let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
        let style = |size: f32, align: [Align; 2]| TextStyle {
            font: None,
            size,
            color: WHITE,
            align,
        };
        let centered = style(56.0, [Align::Center; 2]);
        let lines = [
            "Hello is \u{645}\u{631}\u{62d}\u{628}\u{627} in Arabic, and peace is \u{633}\u{644}\u{627}\u{645}.",
            "Shalom, \u{5e9}\u{5dc}\u{5d5}\u{5dd}, means peace in Hebrew.",
            "\u{645}\u{631}\u{62d}\u{628}\u{627} \u{628}\u{627}\u{644}\u{639}\u{627}\u{644}\u{645} from GGEngine 2026",
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}, 2026!",
        ];
        for (line, text) in lines.into_iter().enumerate() {
            canvas.draw_text(at(0.0, -90.0 - 100.0 * line as f32), text, &centered);
        }
        let bold = TextStyle {
            font: self.bold,
            color: GOLD,
            ..centered
        };
        let said = "Inter Bold falls back to bold: \u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{633}\u{644}\u{627}\u{645}";
        canvas.draw_text(at(0.0, -490.0), said, &bold);
        canvas.draw_text(at(0.0, -590.0), "Press \u{f000} to jump", &centered);
        // Each start at its marker: right to left, its right; left to right, its left.
        let marker = Sprite {
            color: ORANGE,
            ..Sprite::default()
        };
        for x in [-60.0, 60.0] {
            canvas.draw_sprite(at(x, -720.0) * Mat4::from_scale(Vec3::splat(12.0)), marker);
        }
        let start = style(56.0, [Align::Start, Align::Center]);
        canvas.draw_text(
            at(-60.0, -720.0),
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}",
            &start,
        );
        canvas.draw_text(at(60.0, -720.0), "Hello, world", &start);
        // Two lines right to left, each from the right, at the marker.
        canvas.draw_sprite(
            at(-60.0, -820.0) * Mat4::from_scale(Vec3::splat(12.0)),
            marker,
        );
        let lines = style(48.0, [Align::Start, Align::Start]);
        let two = "\u{645}\u{631}\u{62d}\u{628}\u{627}\n\u{628}\u{627}\u{644}\u{639}\u{627}\u{644}\u{645} 42";
        canvas.draw_text(at(-60.0, -820.0), two, &lines);
    }
}

impl Layer for Texts {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        self.bold = Some(cx.add_font("bold", "bold.ttf")?);
        Ok(())
    }

    fn update(&mut self, cx: &mut Context, _: Duration) {
        self.draw(cx);
    }
}

pub(super) fn run() {
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("text");
    fs::create_dir_all(&dir).expect("the test's directory is made");
    let bold = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/Inter/Inter-Bold.ttf");
    fs::copy(bold, dir.join("bold.ttf")).expect("the font is copied");
    // The run is on this thread, because layers stay on the thread they're made on.
    let client = thread::spawn(|| {
        let session = session::session("Text Test", DEADLINE);
        let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
        let checked = panic::catch_unwind(AssertUnwindSafe(|| check(&mut client)));
        // Whatever the checks found, end the run.
        let quit = client.call("quit", Value::Null);
        if let Err(panic) = checked {
            panic::resume_unwind(panic);
        }
        quit.expect("the run asked to end");
    });
    let app = App::new("Text Test").root(dir).layer(Texts::default());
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

/// Publishes the view at [`SIZE`], and compares its capture with the reference.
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
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("text.capture.png");
    let captured: Captured = client
        .call_as("capture", json!({"own": true, "path": path}))
        .expect("a capture");
    assert_eq!([captured.width, captured.height], SIZE);
    assert!(!captured.streaming, "every glyph baked");
    let (size, pixels) = reference::read_png(&path);
    assert_eq!(size, SIZE);
    reference::compare("text", SIZE, &pixels);
}
