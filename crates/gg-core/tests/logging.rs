//! Checks logging under several filters.
//!
//! - Under each filter, including `off`, a panic reaches the console and the JSON log. So does one
//!   where the thread logs nothing, and one as an event is being logged.
//! - A value of only targets keeps the default for the other targets.
//! - A value that isn't a filter keeps the default and warns with `log.filter`.
//! - The events kept in memory are the JSON log's lines.
//! - Without the console, nothing reaches stderr.
//!
//! Logging and the panic hook belong to the process. So for each filter, the test reruns itself as
//! a run that logs and panics, then reads what the run printed and wrote.

use std::fmt;
use std::panic;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use tracing::{Dispatch, Level, dispatcher};

/// Where the test's reruns log. Only the reruns set it.
const RUN: &str = "GG_LOGGING_TEST_DIR";

/// Set in a rerun that logs without the console.
const QUIET: &str = "GG_LOGGING_TEST_QUIET";

/// The events a run logs before it panics: a game's at info, and one of gg-gpu's at trace.
const EVENTS: [&str; 2] = ["a game's event", "a gg-gpu trace event"];

/// The panics of a run, in order: of unlogged work, of an event's value, and the one that ends it.
const PANICS: [&str; 3] = ["unlogged work panics", "a value panics", "the run panics"];

fn main() {
    if let Some(dir) = std::env::var_os(RUN) {
        log_and_panic(Path::new(&dir));
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logs");
    // Each filter, the events it passes, whether it warns, and whether the run has the console.
    let filters: [(&str, &[&str], bool, bool); 5] = [
        ("gg_gpu=trace", &EVENTS, false, true),
        ("info,gg_gpu=debug", &EVENTS[..1], false, true),
        ("off", &[], false, true),
        // `loud` isn't a level, so the default applies.
        ("gg_gpu=loud", &EVENTS[..1], true, true),
        ("gg_gpu=trace", &EVENTS, false, false),
    ];
    for (filter, shown, warns, console) in filters {
        let mut run = Command::new(std::env::current_exe().expect("the test's path"));
        run.env(RUN, &dir)
            .env("RUST_LOG", filter)
            .env("NO_COLOR", "1")
            .env_remove(QUIET);
        if !console {
            run.env(QUIET, "1");
        }
        let run = run.output().expect("a run of the test");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(101), "{filter}: {stderr}");
        for panic in PANICS {
            assert_eq!(
                stderr.contains(&format!("[log.panic] {panic}")),
                console,
                "{filter}: the panic on the console:\n{stderr}"
            );
        }
        let stdout = String::from_utf8(run.stdout).expect("what the run printed");
        let mut printed = stdout.lines();
        let path = printed.next().expect("the JSON log's path");
        let json = std::fs::read_to_string(path.trim()).expect("the JSON log");
        let panics = json
            .lines()
            .filter(|line| line.contains(r#""code":"log.panic""#));
        let panics: Vec<&str> = panics.collect();
        assert_eq!(panics.len(), PANICS.len(), "{filter}: its panics:\n{json}");
        for (line, panic) in panics.into_iter().zip(PANICS) {
            assert!(line.contains(panic), "{filter}: {panic}:\n{json}");
            check_frames(line);
        }
        // The run printed the events kept before it panicked.
        let kept: Vec<&str> = printed.collect();
        let written: Vec<&str> = (json.lines())
            .filter(|line| !line.contains(r#""code":"log.panic""#))
            .collect();
        assert_eq!(kept, written, "{filter}: the events kept");
        let warning = json
            .lines()
            .find(|line| line.contains(r#""code":"log.filter""#));
        assert_eq!(
            warning.is_some_and(|line| {
                line.contains(r#""level":"WARN""#)
                    && line.contains(&format!(r#""value":"{filter}""#))
            }),
            warns,
            "{filter}: log.filter in the JSON log:\n{json}"
        );
        assert_eq!(
            stderr.contains("[log.filter] "),
            warns && console,
            "{filter}: log.filter on the console:\n{stderr}"
        );
        for event in EVENTS {
            let expected = shown.contains(&event);
            assert_eq!(
                stderr.contains(event),
                expected && console,
                "{filter}: {event}\n{stderr}"
            );
            assert_eq!(json.contains(event), expected, "{filter}: {event}\n{json}");
        }
        let without = if console { "" } else { " without the console" };
        println!("test a panic is logged under RUST_LOG={filter}{without} ... ok");
    }
}

/// Checks the panic's line, `panic`.
///
/// The line has a backtrace at any `RUST_BACKTRACE`, and frames, innermost first. The first frame
/// is in the test's executable, which links the panic hook. That frame gives the
/// executable's file name and an offset within the file.
fn check_frames(panic: &str) {
    let field = |name: &str| {
        let rest = panic.split(&format!(r#""{name}":""#)).nth(1)?;
        rest.split('"').next()
    };
    assert!(
        field("backtrace").is_some_and(|backtrace| !backtrace.is_empty()),
        "{panic}"
    );
    let frames = field("frames").expect("the panic's frames");
    let exe = std::env::current_exe().expect("the test's path");
    let name = exe
        .file_name()
        .and_then(|name| name.to_str())
        .expect("its name");
    let first = frames.split(' ').next().expect("a frame");
    let (module, offset) = first.split_once("+0x").expect("a module and an offset");
    let offset = u64::from_str_radix(offset, 16).expect("hex digits");
    let size = std::fs::metadata(&exe).expect("the test's file").len();
    assert_eq!(module, name, "{frames}");
    assert!(offset < size, "{offset:#x} of {size} bytes: {frames}");
    assert!(frames.split(' ').count() > 3, "{frames}");
}

/// A value whose text panics.
struct Panics;

impl fmt::Display for Panics {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("{}", PANICS[1]);
    }
}

/// Starts logging (on the console unless [`QUIET`]), prints the JSON log's path, logs [`EVENTS`],
/// prints the lines kept, and panics as [`PANICS`] says.
fn log_and_panic(dir: &Path) -> ! {
    let console = std::env::var_os(QUIET).is_none();
    let log = gg_core::log::init("logging test", Some(dir), console).expect("the JSON log");
    println!("{}", log.display());
    tracing::info!(target: "game", "{}", EVENTS[0]);
    tracing::trace!(target: "gg_gpu::test", "{}", EVENTS[1]);
    let kept = gg_core::log::EVENTS.read(None, None, Level::TRACE, Duration::ZERO, usize::MAX);
    for line in kept.lines {
        println!("{line}");
    }
    let unlogged = || dispatcher::with_default(&Dispatch::none(), || panic!("{}", PANICS[0]));
    panic::catch_unwind(unlogged).expect_err("it panics");
    let logging = || tracing::error!(target: "panic", "{Panics}");
    panic::catch_unwind(logging).expect_err("its value panics");
    panic!("{}", PANICS[2]);
}
