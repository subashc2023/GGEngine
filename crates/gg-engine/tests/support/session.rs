//! A run in this process, driven from another thread by a client of its tool API.

use std::any::Any;
use std::ffi::OsString;
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{fs, thread};

use gg_api::{Client, Session};
use gg_engine::{App, Context, Layer};
use serde_json::Value;

/// Runs `app`, called `name`, with `args`, while `check` drives it through the tool API.
///
/// The run is on this thread, because layers stay on the thread they're made on. The client is on
/// a thread of its own. It waits at most `deadline` for the run to serve the API, to connect, and
/// for each answer. The run ends whatever the client does:
///
/// - A client that connected sends `quit` once `check` returns or panics.
/// - A layer ends the run once the client is done, for a client that never connected or whose
///   `quit` failed. So a run that starts slower than `deadline` fails its test instead of running
///   forever.
///
/// A failed test's output says why, though an embedded run logs panics to its log file alone. The
/// client's panic is printed, and Rust's own panic hook takes the run's place once the run ends.
///
/// Returns the run's status.
///
/// # Panics
///
/// - The client panicked, with its panic: the run didn't serve the API within `deadline`, the
///   client couldn't connect, `check` panicked, or `quit` failed.
pub fn drive(
    app: App,
    name: &'static str,
    args: impl IntoIterator<Item = impl Into<OsString>>,
    deadline: Duration,
    check: impl FnOnce(&mut Client) + Send + 'static,
) -> ExitCode {
    let done = Arc::new(AtomicBool::new(false));
    let ends = Ends(Arc::clone(&done));
    let client = thread::spawn(move || {
        let mut connected = None;
        let checked = panic::catch_unwind(AssertUnwindSafe(|| {
            let session = session(name, deadline);
            let client = Client::connect(&session, "test", deadline).expect("it connects");
            check(connected.insert(client));
        }));
        // Whatever the checks found, end the run.
        let quit = connected.map(|mut client| client.call("quit", Value::Null));
        // Only after `quit`'s answer, which the run's end would cut off.
        done.store(true, Ordering::Relaxed);
        if let Err(panic) = checked {
            panic::resume_unwind(panic);
        }
        if let Some(quit) = quit {
            quit.expect("the run asked to end");
        }
    });
    let status = gg_engine::run_with(app.layer(ends), args);
    let client = client.join();
    // The run's hook logged the client's panic, to the log file alone in an embedded run. Later
    // panics, such as the test's check of the status, print as Rust prints them.
    drop(panic::take_hook());
    if let Err(panic) = client {
        eprintln!("the client panicked: {}", message(&*panic));
        panic::resume_unwind(panic);
    }
    status
}

/// The text of a panic's payload.
fn message(payload: &(dyn Any + Send)) -> &str {
    if let Some(text) = payload.downcast_ref::<&str>() {
        text
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text
    } else {
        "(a panic whose payload isn't text)"
    }
}

/// Ends the run once its client is done.
struct Ends(Arc<AtomicBool>);

impl Layer for Ends {
    fn update(&mut self, cx: &mut Context, _: Duration) {
        // Each frame, because an embedded run's exit while a copy of the world plays only stops the
        // copy.
        if self.0.load(Ordering::Relaxed) {
            cx.exit();
        }
    }
}

/// The session that app `app`, run in this process, serves the tool API at, once it has written
/// it.
///
/// # Panics
///
/// - The session isn't written within `deadline`.
fn session(app: &str, deadline: Duration) -> Session {
    let exe = std::env::current_exe().expect("the test's executable");
    let dir = Session::dir(exe.parent().expect("its directory"));
    let file = dir.join(Session::file_name(app, std::process::id()));
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < deadline, "the run never served the API");
        let text = fs::read(&file).ok();
        if let Some(session) = text.and_then(|text| serde_json::from_slice(&text).ok()) {
            return session;
        }
        thread::sleep(Duration::from_millis(10));
    }
}
