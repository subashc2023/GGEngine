//! Checks whether a game's test code builds, which `gg run`'s builds leave out.
//!
//! The check is `cargo check --tests` of the game. It runs in the background while the run builds
//! nothing. A change or a build stops it. It starts again once the run is idle on sources it hasn't
//! checked. It runs at a low priority, because its first run checks every dependency.

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use serde_json::{Value, json};

use crate::build;
use crate::codes;
use crate::run::{event, millis};

/// `gg run`'s check of its game's test code.
pub(crate) struct TestCode {
    package: String,
    release: bool,
    dir: Option<PathBuf>,
    /// The sources that the check under way, or the last to finish, checked, as
    /// [`tend`](Self::tend)'s caller hashed them.
    checked: Option<u64>,
    running: Option<Running>,
    /// The last finished check's errors: empty if the test code built, `None` before one finished.
    errors: Option<Vec<String>>,
}

struct Running {
    child: Child,
    started: Instant,
    /// Reads cargo's messages, giving rustc's errors as cargo ends.
    reader: JoinHandle<Vec<String>>,
}

impl Running {
    /// Ends cargo. A rustc that cargo started may finish its crate on its own, because cargo
    /// doesn't stop its children.
    fn stop(mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the child is being stopped, and it may have ended already"
        )]
        let _ = self.child.kill();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the child is being stopped, and it may have ended already"
        )]
        let _ = self.child.wait();
    }
}

impl TestCode {
    pub(crate) fn new(package: &str, release: bool, dir: Option<&Path>) -> Self {
        Self {
            package: package.to_owned(),
            release,
            dir: dir.map(Path::to_owned),
            checked: None,
            running: None,
            errors: None,
        }
    }

    /// Runs one turn of the run's loop.
    ///
    /// `idle` is the hash of the sources while the run builds nothing and its game's code holds
    /// every edit to them. `None` stops the check under way. An idle turn starts a check of sources
    /// not yet checked.
    ///
    /// Returns the outcome of a check that finished, if it differs from what the last check said:
    /// `tests_broken` with its `error`, or `tests_fixed`. Each has `check_ms`. The first check to
    /// find the test code building says nothing.
    pub(crate) fn tend(&mut self, idle: Option<u64>) -> Option<Value> {
        let Some(sources) = idle else {
            self.stop();
            return None;
        };
        if self.checked != Some(sources) {
            self.stop();
            self.start(sources);
            return None;
        }
        let running = self.running.as_mut()?;
        let status = match running.child.try_wait() {
            Ok(None) => return None,
            Ok(Some(status)) => Some(status),
            Err(_) => None,
        };
        let running = self.running.take()?;
        let Some(status) = status else {
            running.stop();
            return None;
        };
        let started = running.started;
        let errors = running.reader.join().unwrap_or_default();
        self.finished(status, errors, millis(started.elapsed()))
    }

    /// Stops the check under way, if there is one. The sources it checked then count as unchecked.
    pub(crate) fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.stop();
            self.checked = None;
        }
    }

    fn start(&mut self, sources: u64) {
        self.checked = Some(sources);
        let mut command = self.command(true);
        let spawned = command.spawn().or_else(|_| self.command(false).spawn());
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let message = format!("`{}` can't run: {error}", self.what());
                let error = json!({"code": codes::GG_CARGO.as_str(), "message": message});
                event(&json!({"event": "tests_unchecked", "error": error}));
                return;
            }
        };
        let stdout = child.stdout.take().expect("piped");
        let reader = thread::spawn(move || {
            let lines = BufReader::new(stdout).lines().map_while(Result::ok);
            build::read_errors(lines)
        });
        self.running = Some(Running {
            child,
            started: Instant::now(),
            reader,
        });
    }

    /// Cargo's check of the game's test code.
    ///
    /// With `lowered`, cargo runs at a low priority, and its compilers inherit it: `nice -n 19` on
    /// Unix, and the below-normal priority class on Windows.
    fn command(&self, lowered: bool) -> Command {
        let cargo = build::cargo_program();
        let mut command = if cfg!(unix) && lowered {
            let mut nice = Command::new("nice");
            nice.args(["-n", "19"]).arg(cargo);
            nice
        } else {
            Command::new(cargo)
        };
        #[cfg(windows)]
        if lowered {
            use std::os::windows::process::CommandExt as _;
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
            command.creation_flags(BELOW_NORMAL_PRIORITY_CLASS);
        }
        if let Some(dir) = &self.dir {
            command.current_dir(dir);
        }
        command.args(["check", "--tests", "--package", &self.package]);
        // The fixture builds in its own directory. An inherited CARGO_TARGET_DIR would
        // make it wait for the workspace's concurrent docs build in gg gates.
        #[cfg(test)]
        command.args(["--target-dir", "target"]);
        if self.release {
            command.arg("--release");
        }
        command
            .arg("--message-format=json")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    fn what(&self) -> String {
        let release = if self.release { " --release" } else { "" };
        format!("cargo check --tests --package {}{release}", self.package)
    }

    fn finished(&mut self, status: ExitStatus, mut errors: Vec<String>, ms: u64) -> Option<Value> {
        if !status.success() && errors.is_empty() {
            errors.push(format!(
                "`{}` failed ({status}), naming no error",
                self.what()
            ));
        }
        let was = self.errors.replace(errors.clone());
        match (was, errors.is_empty()) {
            (Some(was), _) if was == errors => None,
            (None, true) => None,
            (_, true) => Some(json!({"event": "tests_fixed", "check_ms": ms})),
            (_, false) => {
                let message = format!(
                    "The game's test code doesn't build, though the game does: `{}` failed:\n\n{}",
                    self.what(),
                    build::listed_errors(&errors)
                );
                let error = json!({"code": codes::GG_TESTS_BROKEN.as_str(), "message": message});
                Some(json!({"event": "tests_broken", "error": error, "check_ms": ms}))
            }
        }
    }
}

impl Drop for TestCode {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use super::*;

    /// Tends `test_code` on `sources` until a check finishes, giving its outcome.
    fn checked(test_code: &mut TestCode, sources: u64) -> Option<Value> {
        let start = Instant::now();
        loop {
            let outcome = test_code.tend(Some(sources));
            if test_code.running.is_none() && test_code.checked == Some(sources) {
                return outcome;
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "cargo took too long"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_check_tells_when_test_code_breaks_and_builds_again() {
        let dir = std::env::temp_dir().join(format!("gg-test-code-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        let manifest = "[package]\nname = \"game\"\nedition = \"2024\"\n\n[workspace]\n";
        fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        let main = |test: &str| format!("fn main() {{}}\n\n#[test]\nfn works() {{ {test} }}\n");
        fs::write(dir.join("src/main.rs"), main("")).unwrap();
        let mut test_code = TestCode::new("game", false, Some(&dir));

        assert_eq!(
            checked(&mut test_code, 1),
            None,
            "building, as first checked"
        );
        fs::write(dir.join("src/main.rs"), main("gone();")).unwrap();
        let broken = checked(&mut test_code, 2).expect("an outcome");
        assert_eq!(broken["event"], "tests_broken");
        assert_eq!(broken["error"]["code"], codes::GG_TESTS_BROKEN.as_str());
        let message = broken["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("E0425") && message.contains("gone"),
            "{message}"
        );
        assert_eq!(
            checked(&mut test_code, 3),
            None,
            "the same errors, told once"
        );

        // A turn that isn't idle stops a check. The check's sources count as unchecked.
        fs::write(dir.join("src/main.rs"), main("")).unwrap();
        assert_eq!(test_code.tend(Some(4)), None);
        assert!(test_code.running.is_some());
        assert_eq!(test_code.tend(None), None);
        assert!(test_code.running.is_none() && test_code.checked.is_none());
        let fixed = checked(&mut test_code, 4).expect("an outcome");
        assert_eq!(fixed["event"], "tests_fixed");
        assert!(fixed["check_ms"].is_u64());
        drop(test_code);
        let _ = fs::remove_dir_all(&dir);
    }
}
