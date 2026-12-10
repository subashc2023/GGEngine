//! A run embedded in a tool, like the editor embeds a game.
//!
//! - Once a client has the view published to memory it made, a frame comes as the client takes
//!   the last.
//! - Each frame is at the size the client asks for, with the viewpoint and viewport revision it was
//!   drawn with.
//! - The client's input reaches the layers until the client asks the run to end.
//! - A layer's exit while a copy of the world as edited plays stops the copy instead.
//!
//! The test needs a GPU and the validation layer, like the GPU tests do. It runs in a process of
//! its own, because a process starts the log once.
#![cfg(feature = "dev")]
#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::ops::ControlFlow;
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use gg_api::view::{Frame, Reader};
use gg_api::{Captured, Client, Status, ViewportState};
use gg_engine::{App, Context, Event, Key, Layer, Tick};
use serde_json::{Value, json};

#[path = "support/session.rs"]
mod session;

/// How long to wait before failing rather than hanging. A debug build under validation starts
/// slowly.
const DEADLINE: Duration = Duration::from_secs(60);

/// Clears the view to green, or to red while W is held. Q is the game's Quit.
struct Lit;

impl Layer for Lit {
    fn update(&mut self, cx: &mut Context, _: Duration) {
        let held = cx.input().key_down(Key::KeyW);
        cx.set_clear_color(if held { RED } else { GREEN });
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        if let Event::Key {
            key: Key::KeyQ,
            pressed: true,
            ..
        } = event
        {
            cx.exit();
        }
        ControlFlow::Continue(())
    }
}

const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

/// Takes frames until `wanted` accepts one, and returns it with its pixels.
fn take_until(reader: &mut Reader, wanted: impl Fn(&Frame, &[u8]) -> bool) -> (Frame, Vec<u8>) {
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < DEADLINE, "no such frame came");
        if let Some(frame) = reader.take() {
            let mut pixels = vec![0; frame.bytes()];
            reader.read(&mut pixels);
            if wanted(&frame, &pixels) {
                return (frame, pixels);
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn all(pixels: &[u8], color: [u8; 4]) -> bool {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|&pixel| pixel == color)
}

#[test]
fn an_embedded_run_publishes_its_view_as_its_client_takes_it() {
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
        return;
    }
    // The run is on this thread, because layers stay on the thread they're made on.
    let client = thread::spawn(|| {
        let mut client = Client::connect(
            &session::session("Embedded Test", DEADLINE),
            "test",
            DEADLINE,
        )
        .expect("it connects");
        let checked = panic::catch_unwind(AssertUnwindSafe(|| check(&mut client)));
        // Whatever the checks found, end the run.
        let quit = client.call("quit", Value::Null);
        if let Err(panic) = checked {
            panic::resume_unwind(panic);
        }
        quit.expect("the run asked to end");
    });
    let app = App::new("Embedded Test").layer(Lit);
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

/// Publishes the view to memory of its own and checks the frames taken.
///
/// The frames are green and at the size asked. The next comes only once the last is taken. They
/// are timed, red once W is held, and as fast paused as playing.
fn check(client: &mut Client) {
    let mut reader = Reader::create(64, 32).expect("memory for the view");
    let memory = json!({"memory": reader.name()});
    client.call("view", memory).expect("the view published");
    reader.unlink();

    let (frame, pixels) = take_until(&mut reader, |_, _| true);
    assert_eq!(frame.size, [64, 32], "the size the client asked for");
    assert!(all(&pixels, [0, 255, 0, 255]), "the view cleared to green");
    // The run is paced: it makes a frame ahead, but publishes it only once the client takes the
    // one before.
    thread::sleep(Duration::from_millis(50));
    let published = reader.published();
    assert!(published <= frame.number + 1, "{published} published");

    assert!(reader.ask([32, 16]));
    let (frame, _) = take_until(&mut reader, |frame, _| frame.size == [32, 16]);
    assert!(frame.started <= frame.published);
    // Frames carry the game's times for a frame before them, a wait for the client among them.
    // They don't carry the first wait's times, because a run's first frame measured is kept apart.
    // The run makes its next frame as the client stalls, so it waits the stall less that frame's
    // time. A loaded machine's slow frame can leave too short a wait, so each stall doubles the
    // last, up to the deadline.
    let waited = |frame: &Frame| frame.times.is_some_and(|t| t.limit >= 30_000_000);
    let mut stall = Duration::from_millis(50);
    loop {
        thread::sleep(stall);
        // The wait shows within a few frames. The client takes those at once, so they wait little.
        if (0..8).any(|_| waited(&take_until(&mut reader, |_, _| true).0)) {
            break;
        }
        stall *= 2;
        assert!(stall < DEADLINE, "no frame carried a wait for the client");
    }

    // Frames drawn with a viewport carry its viewpoint and revision. A capture of the game's own
    // view still comes, though that view's frame isn't published.
    let viewpoint = json!({"position": [0, 0, 5], "rotation": [0, 0, 0, 1],
        "projection": {"Perspective": {"fov": 1.0, "near": 0.1}}});
    let set: ViewportState =
        (client.call_as("viewport", json!({ "viewpoint": viewpoint }))).expect("the viewport");
    let (frame, _) = take_until(&mut reader, |frame, _| {
        frame.viewport_revision == set.revision
    });
    assert_eq!(Some(frame.viewpoint), set.viewpoint);
    let path = std::env::temp_dir().join(format!("gg-embedded-{}.png", std::process::id()));
    let own = json!({"own": true, "path": path});
    let captured: Captured = client.call_as("capture", own).expect("a capture");
    assert_eq!([captured.width, captured.height], [32, 16]);
    let _ = std::fs::remove_file(path);

    let held = json!({"events": [{"key": {"key": "KeyW", "pressed": true}}]});
    client.call("input", held).expect("the input");
    take_until(&mut reader, |_, pixels| all(pixels, [255, 0, 0, 255]));

    // Paused, frames come as fast as the client takes them, like when playing. They don't come a
    // tick or more apart, like in a paused headless run with no request.
    let playing = shortest_apart(&mut reader);
    client.call("pause", Value::Null).expect("paused");
    let paused = shortest_apart(&mut reader);
    assert!(
        paused < playing + Tick::DT / 2,
        "frames {paused:?} apart at the least paused, {playing:?} playing"
    );

    // A viewport's cap spaces frames out, like a window's frame rate limit does. Once the cap is
    // given back, frames come as the client takes them again.
    let capping: ViewportState = client
        .call_as("viewport", json!({"max_fps": 25}))
        .expect("capped");
    // Takes frames up to the one that took the cap, then the next, which is due at once. The game
    // runs a frame ahead of its client, so a frame drawn before the cap can come between.
    take_until(&mut reader, |frame, _| {
        frame.viewport_revision >= capping.revision
    });
    take_until(&mut reader, |_, _| true);
    // The cap holds the rate, not each gap: a frame that wakes late is followed by one due sooner
    // (gg-engine's `frame_rate::next_due`). So the frames are 40 ms apart on average.
    let capped = mean_apart(&mut reader);
    assert!(
        capped >= Duration::from_millis(34),
        "{capped:?} apart capped, on average"
    );
    client
        .call("viewport", json!({"max_fps": null}))
        .expect("uncapped");
    let uncapped = shortest_apart(&mut reader);
    assert!(uncapped < playing + Tick::DT, "{uncapped:?} apart uncapped");

    // The game's Quit while a copy plays stops the copy, like the editor's Stop does. Frames go on
    // until the client's `quit`.
    client.call("stop", Value::Null).expect("stopped");
    client.call("play", Value::Null).expect("a copy plays");
    let quit = json!({"events": [{"key": {"key": "KeyQ", "pressed": true}}]});
    client.call("input", quit).expect("the input");
    let start = Instant::now();
    while !(client.call_as::<Status>("status", Value::Null))
        .expect("the status")
        .stopped
    {
        assert!(
            start.elapsed() < DEADLINE,
            "the Quit never stopped the copy"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let last = reader.published();
    take_until(&mut reader, |frame, _| frame.number > last);
}

/// The shortest time between the starts of consecutive frames among the next 16, by the run's
/// clock. Takes each frame as it comes.
fn shortest_apart(reader: &mut Reader) -> Duration {
    let (mut last, _) = take_until(reader, |_, _| true);
    let mut shortest = Duration::MAX;
    for _ in 0..16 {
        let (frame, _) = take_until(reader, |_, _| true);
        if frame.number == last.number + 1 {
            let apart = Duration::from_nanos(frame.started.saturating_sub(last.started));
            shortest = shortest.min(apart);
        }
        last = frame;
    }
    shortest
}

/// The mean time between the starts of the next 9 frames, by the run's clock, per frame the run
/// made between them.
fn mean_apart(reader: &mut Reader) -> Duration {
    let (first, _) = take_until(reader, |_, _| true);
    let mut last = first;
    for _ in 0..8 {
        (last, _) = take_until(reader, |_, _| true);
    }
    let apart = Duration::from_nanos(last.started.saturating_sub(first.started));
    apart / u32::try_from(last.number - first.number).expect("8 frames or so")
}
