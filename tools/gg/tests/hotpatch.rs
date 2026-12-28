//! Hot reload through the CLI, including the game's response to the same input after each save.
//!
//! Run with `cargo test -p gg --test hotpatch -- --ignored --nocapture`. CI does so on Linux.
//! Linux and Windows need dx. On macOS set `GG_DX_PATCHES=1` to test dx alongside gg's builder.

#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::fs;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

const GG: &str = env!("CARGO_BIN_EXE_gg");

/// How long the first build may take with dx's flags on a cold cache.
const BUILD: Duration = Duration::from_secs(3600);

/// `gg run`, ended when dropped, so its game ends too however the test ends.
struct Running {
    child: Child,
    snapshot: PathBuf,
    recoveries: Vec<String>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn gg(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(GG);
    command.args(args).current_dir(dir).env_remove("GG_AGENT");
    command
}

#[track_caller]
fn printed(dir: &Path, args: &[&str]) -> String {
    let output = gg(dir, args).output().expect("gg runs");
    let (stdout, stderr) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(output.status.success(), "gg {args:?}: {stdout}{stderr}");
    stdout.trim().to_owned()
}

#[track_caller]
fn refused(dir: &Path, args: &[&str], code: &str) {
    let output = gg(dir, args).output().expect("gg runs");
    refusal(&output, args, code);
}

#[track_caller]
fn refusal(output: &Output, args: &[&str], code: &str) -> Value {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "gg {args:?} succeeded");
    stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|v| v["error"]["code"] == code)
        .unwrap_or_else(|| panic!("gg {args:?}: {stderr}"))
}

impl Running {
    fn start(game: &Path, args: &[&str]) -> Self {
        // The editor keeps stdin open while its embedded game runs.
        let mut command = gg(game, args);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut run = Self {
            child: command.spawn().expect("`gg run` starts"),
            snapshot: PathBuf::new(),
            recoveries: Vec::new(),
        };
        let stdout = run.child.stdout.take().expect("piped");
        let (events, received) = mpsc::channel();
        std::thread::spawn(move || {
            // Keep draining stdout after startup so the supervisor can always write its events.
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                println!("{line}");
                let _ = events.send(line);
            }
        });
        let deadline = Instant::now() + BUILD;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = received.recv_timeout(left).expect("the game serves");
            let event: Value = serde_json::from_str(&line).expect("a run event");
            match event["event"].as_str() {
                Some("built") => {
                    let exe = Path::new(event["exe"].as_str().expect("built executable"));
                    run.snapshot = exe
                        .with_file_name("snapshots")
                        .join("gg")
                        .join(format!("probe-{}.snapshot", run.child.id()));
                }
                Some("recoverable") => run.recoveries.push(
                    event["snapshot"]
                        .as_str()
                        .expect("a recovery path")
                        .to_owned(),
                ),
                Some("serving") => return run,
                Some("build_failed" | "patches_off" | "crashed" | "hung") => panic!("{event}"),
                _ => {}
            }
        }
    }

    /// Refuse just this run's final save, even when CI runs as root. Keep the older snapshot
    /// readable so falling back to it would silently undo the latest edit.
    fn block_rebuild(&self, game: &Path) {
        let writable = self
            .snapshot
            .metadata()
            .expect("last snapshot")
            .permissions();
        let mut blocked = writable.clone();
        blocked.set_readonly(true);
        fs::set_permissions(&self.snapshot, blocked).unwrap();
        let args = ["--agent", "one", "rebuild"];
        let output = gg(game, &args).output();
        fs::set_permissions(&self.snapshot, writable).unwrap();
        let failure = refusal(&output.expect("gg runs"), &args, "gg.build_failed");
        let message = failure["error"]["message"].as_str().unwrap();
        assert!(message.contains("snapshot"), "{failure}");
    }

    fn quit(self, game: &Path) {
        printed(game, &["quit"]);
        self.ended();
    }

    /// The editor ended without saying `discard`, leaving any unsaved edits to recover.
    fn interrupted(mut self) {
        drop(self.child.stdin.take());
        self.ended();
    }

    fn ended(mut self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = self.child.try_wait().expect("waited") {
                assert!(status.success(), "`gg run` exited with {status}");
                return;
            }
            assert!(Instant::now() < deadline, "`gg run` ends");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[track_caller]
fn edit(game: &Path, changes: &[(&str, &str)]) {
    let main = game.join("src/main.rs");
    let mut text = fs::read_to_string(&main).expect("the game's main.rs");
    for &(before, after) in changes {
        assert_eq!(text.matches(before).count(), 1, "{before} in the template");
        text = text.replace(before, after);
    }
    save(&main, &text);
}

/// Model an editor's atomic save on a coarse clock. For equal-length edits to Rust and
/// embedded data, the supervisor must notice the bytes and the build must use them.
#[track_caller]
fn save(path: &Path, text: &str) {
    use std::io::Write as _;

    let stamp = path.metadata().unwrap().modified().unwrap();
    let temp = path.with_file_name(".saving");
    let mut file = fs::File::create_new(&temp).unwrap();
    file.write_all(text.as_bytes()).unwrap();
    file.set_modified(stamp).unwrap();
    drop(file);
    fs::rename(temp, path).expect("edited");
}

#[track_caller]
fn wait(game: &Path, agent: &str, expected: &[&str]) -> Value {
    let told = printed(game, &["--agent", agent, "wait"]);
    let told: Value = serde_json::from_str(&told).expect("JSON");
    let events: Vec<_> = told["reloads"]
        .as_array()
        .expect("reloads")
        .iter()
        .map(|reload| reload["event"].as_str().expect("event"))
        .collect();
    assert_eq!(events, expected, "{agent} saw {told}");
    told
}

/// At speed 7, holding right for 16 of the 64 ticks per second moves 1.75 units per multiplier.
#[track_caller]
fn steer(game: &Path, from: f64, multiplier: f64) -> f64 {
    let x = || {
        printed(game, &["get", "Player", "Transform.translation.x"])
            .parse::<f64>()
            .expect("the player's x")
    };
    assert_eq!(printed(game, &["get", "Player", "Player.speed"]), "7.0");
    assert_eq!(x(), from, "the world keeps its position");
    let right = r#"[{"action":{"name":"Steer","value":[1,0]}}]"#;
    printed(game, &["input", "--hold", "16", right]);
    let to = from + 1.75 * multiplier;
    assert_eq!(x(), to, "the edited code moved the player");
    to
}

#[test]
#[ignore = "builds a new game, needs Vulkan and on Linux and Windows dx"]
fn patches_and_restarts_change_play_and_keep_the_world() {
    let root = std::env::temp_dir().join(format!("gg-hotpatch-{}", std::process::id()));
    fs::create_dir(&root).expect("a new folder");
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    printed(
        &root,
        &["new", "probe", "--engine", engine.to_str().unwrap()],
    );
    let game = root.join("probe");

    let run = Running::start(
        &game,
        &[
            "run",
            "--snapshot",
            "3600",
            "--",
            "--headless",
            "--real-time",
            "--size",
            "320x180",
        ],
    );
    printed(&game, &["pause"]);
    printed(
        &game,
        &["--agent", "one", "set", "Player", "Player.speed", "7"],
    );
    printed(
        &game,
        &["--agent", "two", "set", "Player", "Player.speed", "9"],
    );
    refused(&game, &["--agent", "one", "undo"], "ops.overwrites");
    printed(&game, &["--agent", "two", "undo"]);
    let x = steer(&game, 0.0, 1.0);

    edit(
        &game,
        &[(
            "player.speed * Tick::SECONDS;",
            "player.speed * Tick::SECONDS * 1.5;",
        )],
    );
    let note = r#"{"level":"warn","code":"probe.warning","message":"Check movement"}"#;
    printed(&game, &["call", "note", note]);
    for (agent, expected) in [("one", true), ("two", true), ("one", false)] {
        let told = wait(&game, agent, if expected { &["patched"] } else { &[] });
        let mut warnings = told["warnings"].as_array().into_iter().flatten();
        assert_eq!(
            warnings.any(|w| w["code"] == "probe.warning"),
            expected,
            "{told}"
        );
    }
    let x = steer(&game, x, 1.5);

    // A failed patch leaves the last good code running. Both agents hear about it.
    edit(
        &game,
        &[("Tick::SECONDS * 1.5;", "Tick::SECONDS * missing;")],
    );
    for agent in ["one", "two"] {
        refused(&game, &["--agent", agent, "wait"], "gg.build_failed");
    }
    let x = steer(&game, x, 1.5);

    // Once the ticker takes this pointer, patching only the function leaves it calling old code.
    edit(
        &game,
        &[
            (
                "struct Play {",
                "struct Play {\n    pace: Option<fn(f32) -> f32>,",
            ),
            (
                "Some(Play { scripts })",
                "Some(Play { scripts, pace: None })",
            ),
            (
                "impl Ticker for Play",
                r#"fn pace(v: f32) -> f32 { v * 2.0 }
macro_rules! remember {
    ($slot:expr, $f:ident()) => { $slot.get_or_insert($f); };
}
impl Ticker for Play"#,
            ),
            (
                "player.heading = heading;",
                "player.heading = heading;\n            remember!(self.pace, pace());",
            ),
            (
                "Tick::SECONDS * missing;",
                "Tick::SECONDS * self.pace.unwrap()(1.0);",
            ),
        ],
    );
    wait(&game, "one", &["restarted"]);
    printed(&game, &["--agent", "two", "redo"]);
    assert_eq!(printed(&game, &["get", "Player", "Player.speed"]), "9.0");
    refused(&game, &["--agent", "one", "undo"], "ops.overwrites");
    printed(&game, &["--agent", "two", "undo"]);
    let x = steer(&game, x, 2.0);
    let create = r#"[{"create": {"components": {"Name": "crate"}}}]"#;
    let made = printed(&game, &["--agent", "three", "apply", create]);
    let made: Value = serde_json::from_str(&made).expect("JSON");
    let id = made["entities"][0].as_str().expect("an ID");
    printed(&game, &["--agent", "three", "set", id, "Name.0", "box"]);
    let delete = format!(r#"[{{"delete": {{"id": "{id}"}}}}]"#);
    printed(&game, &["--agent", "three", "apply", &delete]);
    edit(&game, &[("v * 2.0", "v * 3.0")]);
    wait(&game, "one", &["restarted"]);
    // The restart kept the deletion to undo, and the edit before it.
    for name in ["box", "crate"] {
        printed(&game, &["--agent", "three", "undo"]);
        assert_eq!(printed(&game, &["get", id, "Name.0"]), format!("{name:?}"));
    }
    let x = steer(&game, x, 3.0);

    // The new input isn't in the original build's dep-info. A save to it alone must reach play.
    let pace = game.join("pace.txt");
    fs::write(&pace, "4").expect("a new embedded file");
    edit(
        &game,
        &[(
            "v * 3.0",
            r#"v * include_str!("../pace.txt").parse::<f32>().unwrap()"#,
        )],
    );
    wait(&game, "one", &["rebuilt"]);
    let x = steer(&game, x, 4.0);
    save(&pace, "5");
    let pid = wait(&game, "one", &["rebuilt"])["pids"][0].to_string();
    let x = steer(&game, x, 5.0);

    // Redo after a full restart. A failed rebuild must leave this very process running.
    printed(&game, &["--agent", "two", "redo"]);
    run.block_rebuild(&game);
    assert_eq!(
        printed(&game, &["--pid", &pid, "get", "Player", "Player.speed"]),
        "9.0"
    );
    printed(&game, &["--agent", "one", "--pid", &pid, "rebuild"]);
    refused(&game, &["--agent", "one", "undo"], "ops.overwrites");
    printed(&game, &["--agent", "two", "undo"]);
    steer(&game, x, 5.0);
    // The undo passes through to the world as edited. Redo there after dropping the copy.
    printed(&game, &["--agent", "one", "undo"]);
    printed(&game, &["stop"]);
    assert_eq!(printed(&game, &["get", "Player", "Player.speed"]), "4.0");
    printed(&game, &["--agent", "one", "redo"]);
    assert_eq!(printed(&game, &["get", "Player", "Player.speed"]), "7.0");
    run.quit(&game);

    let embedded = Running::start(&game, &["run", "--embedded"]);
    printed(
        &game,
        &["--agent", "one", "set", "Player", "Player.speed", "9"],
    );
    edit(
        &game,
        &[
            ("struct Game {", "struct Game {\n    _embedded: u32,"),
            (
                "uis: UiFolder::default(),",
                "uis: UiFolder::default(),\n            _embedded: 0,",
            ),
        ],
    );
    wait(&game, "one", &["restarted"]);
    assert_eq!(printed(&game, &["get", "Player", "Player.speed"]), "9.0");
    // The editor crashes twice. The second agent edits while the first prompt is unanswered.
    let prior = embedded.recoveries.clone();
    embedded.interrupted();
    let editor = ["run", "--embedded", "--", "--stopped"];
    let second = Running::start(&game, &editor);
    let first = second
        .recoveries
        .iter()
        .find(|p| !prior.contains(p))
        .expect("first recovery")
        .clone();
    printed(
        &game,
        &["--agent", "two", "set", "Player", "Player.speed", "11"],
    );
    second.interrupted();
    let third = Running::start(&game, &editor);
    assert!(third.recoveries.contains(&first), "original still offered");
    let second = third
        .recoveries
        .iter()
        .find(|p| **p != first && !prior.contains(p))
        .expect("second recovery")
        .clone();
    third.quit(&game);
    for (path, speed) in [(&first, "9.0"), (&second, "11.0")] {
        let args = [&editor[..], &["--restore", path]].concat();
        let restored = Running::start(&game, &args);
        assert_eq!(printed(&game, &["get", "Player", "Player.speed"]), speed);
        restored.quit(&game);
        assert!(
            !Path::new(path).exists(),
            "only the chosen recovery was consumed"
        );
    }
    let _ = fs::remove_dir_all(&root);
}
