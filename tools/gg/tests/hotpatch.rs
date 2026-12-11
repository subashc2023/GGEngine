//! gg's own patches on macOS, end to end, as an agent uses them: `gg run` serves a game `gg new`
//! made, headless; an edit inside a function body is patched in by gg's builder (hotpatch.rs), and
//! the world keeps a value set before it.
//!
//! CI's hot-reload job checks the same on Linux, where dx builds the patches. This test is ignored
//! by default: run it with `cargo test -p gg --test hotpatch -- --ignored --nocapture`.

#![cfg(target_os = "macos")]
#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::fs;
use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const GG: &str = env!("CARGO_BIN_EXE_gg");

/// How long the first build may take: every crate of the engine, with dx's flags.
const BUILD: Duration = Duration::from_secs(3600);

/// The template's line that moves the player, and the same line edited inside its body.
const MOVES: &str = "player.speed * Tick::SECONDS;";
const EDITED: &str = "player.speed * Tick::SECONDS * 1.5;";

/// `gg run`, ended when dropped, so its game ends too however the test ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `gg` with `args` in `dir`, building in the game's own target directory and with gg's patches.
fn gg(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(GG);
    command
        .args(args)
        .current_dir(dir)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("GG_DX_PATCHES");
    command
}

/// What `gg ARGS` prints, run in `dir`.
///
/// # Panics
///
/// - If gg fails, with what it printed.
fn printed(dir: &Path, args: &[&str]) -> String {
    let output = gg(dir, args).output().expect("gg runs");
    let (stdout, stderr) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(output.status.success(), "gg {args:?}: {stdout}{stderr}");
    stdout.trim().to_owned()
}

#[test]
#[ignore = "builds a `gg new` game and every engine crate from scratch, for minutes, and needs \
            macOS and a Vulkan driver"]
fn a_body_edit_is_patched_in_and_the_world_keeps_a_value_set_before_it() {
    let started = Instant::now();
    // Outside the engine's workspace, so the game is a workspace of its own.
    let root = std::env::temp_dir().join(format!("gg-hotpatch-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("a folder");
    let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let engine = engine.canonicalize().expect("the engine's checkout");
    let engine = engine.to_str().expect("a UTF-8 path");
    printed(&root, &["new", "probe", "--engine", engine]);
    let game = root.join("probe");
    let main = game.join("src/main.rs");

    // gg's events on stdout, a line each; cargo's and the game's output in a file.
    let log = root.join("run.log");
    let mut run = gg(&game, &["run", "--", "--headless", "--real-time"]);
    let stderr = fs::File::create(&log).expect("a log");
    run.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(stderr);
    let mut run = Running(run.spawn().expect("`gg run` starts"));
    let stdout = run.0.stdout.take().expect("piped");
    let (events, received) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if events.send(line).is_err() {
                break;
            }
        }
    });
    let until = |event: &str, within: Duration| {
        let event = format!("\"event\":\"{event}\"");
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = received.recv_timeout(left).unwrap_or_else(|error| {
                panic!("no {event} ({error}); the build's and game's output is in {log:?}")
            });
            for refused in ["build_failed", "patches_off", "crashed", "hung"] {
                let refused = format!("\"event\":\"{refused}\"");
                assert!(!line.contains(&refused), "{line}; output in {log:?}");
            }
            if line.contains(&event) {
                return line;
            }
        }
    };
    until("serving", BUILD);
    let built = started.elapsed();

    printed(&game, &["set", "Player", "Player.speed", "7"]);
    let text = fs::read_to_string(&main).expect("the game's main.rs");
    assert!(text.contains(MOVES), "the template moves the player so");
    fs::write(&main, text.replace(MOVES, EDITED)).expect("edited");
    let waited = printed(&game, &["wait"]);
    let told: serde_json::Value = serde_json::from_str(&waited).expect("JSON");
    let reloads = told["reloads"].as_array().expect("reloads");
    let patched = reloads.iter().find(|reload| reload["event"] == "patched");
    let patched = patched.unwrap_or_else(|| panic!("a patch: {waited}"));
    assert_eq!(printed(&game, &["get", "Player", "Player.speed"]), "7.0");

    printed(&game, &["quit"]);
    let deadline = Instant::now() + Duration::from_secs(60);
    while run.0.try_wait().expect("waited").is_none() {
        assert!(Instant::now() < deadline, "`gg run` ends after `gg quit`");
        std::thread::sleep(Duration::from_millis(100));
    }
    println!(
        "built and serving in {} s; patched in {} ms ({} ms building it); {} s in all",
        built.as_secs(),
        patched["saved_ms"],
        patched["build_ms"],
        started.elapsed().as_secs()
    );
    let _ = fs::remove_dir_all(&root);
}
