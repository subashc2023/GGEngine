//! `gg gates`: the seven gates AGENTS.md lists, run as `cargo test` can't: its test binaries at once.
//!
//! - fmt and the four clippy runs go one after another, because each takes cargo's build lock.
//! - `cargo test --workspace --no-run` then builds every test binary. Each runs as a process of its
//!   own, all at once, from its package's directory, as `cargo test` runs them one at a time. Each
//!   keeps its own threads, so a binary's tests run as they do under `cargo test`.
//! - Meanwhile the docs build, then the doc-tests run: cargo's lock is free once the binaries are
//!   built.
//! - Each binary's output goes to a log in the target directory's `gg/gates`, named in its line.
//!
//! On an M5 Max, after an edit to gg-engine, `cargo test --workspace` ran its binaries in 270 s,
//! and they run at once in about 60 s, the showcase's the longest.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;

use gg_api::Failure;
use serde_json::{Value, json};

use crate::build::{cargo, metadata};
use crate::codes;

/// The gates cargo runs one after another before the tests are built, as AGENTS.md lists them.
const CHECKS: &[&[&str]] = &[
    &["fmt", "--all", "--check"],
    &[
        "clippy",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ],
    &[
        "clippy",
        "-p",
        "gg-core",
        "-p",
        "gg-gpu",
        "--all-targets",
        "--features",
        "gg-core/tracy",
        "--",
        "-D",
        "warnings",
    ],
    &[
        "clippy",
        "-p",
        "player",
        "-p",
        "shards",
        "-p",
        "showcase",
        "--no-default-features",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ],
    &[
        "clippy",
        "-p",
        "gg-world",
        "-p",
        "gg-sim",
        "-p",
        "gg-engine",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ],
];

/// The docs' gate, which runs beside the tests.
const DOC: &[&str] = &[
    "doc",
    "--workspace",
    "--no-deps",
    "--document-private-items",
];

/// A test binary `cargo test --no-run` built.
struct Binary {
    exe: PathBuf,
    /// Its package's directory, where cargo runs it.
    dir: PathBuf,
    package: String,
    /// As `gg-engine lib` or `gg-engine test frames`.
    name: String,
}

/// What a run of tests said: the sums of its `test result` lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    passed: u64,
    failed: u64,
    ignored: u64,
}

/// Runs the gates in the engine's workspace, the one the current directory is in, printing a line
/// of JSON for each gate and test binary as it ends, then one for them all.
///
/// Ok(false) where a gate failed.
///
/// # Errors
///
/// - `gg.gates`: the workspace isn't the engine's, or a gate or a test binary can't start.
/// - `gg.cargo`: as [`metadata`].
pub(crate) fn gates() -> Result<bool, Failure> {
    let started = Instant::now();
    let workspace = metadata(false, None)?;
    let engine = (workspace["packages"].as_array().into_iter().flatten())
        .any(|package| package["name"] == "gg-engine");
    let (Some(root), Some(target)) = (
        workspace["workspace_root"].as_str(),
        workspace["target_directory"].as_str(),
    ) else {
        return Err(failed(
            "`cargo metadata` named no workspace root".to_owned(),
        ));
    };
    if !engine {
        let message = "`gg gates` runs the engine's gates: run it in the engine's workspace";
        return Err(failed(message.to_owned()));
    }
    let (root, logs) = (Path::new(root), Path::new(target).join("gg").join("gates"));
    let _ = fs::remove_dir_all(&logs);
    fs::create_dir_all(&logs).map_err(|error| failed(format!("can't make {logs:?}: {error}")))?;

    let mut passed = true;
    for args in CHECKS {
        passed &= check(root, args, &[])?;
    }
    let binaries = build(root)?;
    let Some(binaries) = binaries else {
        // The tests didn't build, as cargo said: the docs still say what they would.
        check(root, DOC, &[("RUSTDOCFLAGS", "-D warnings")])?;
        return Ok(finish(started, Counts::default(), false));
    };
    let library_path = library_path(root, Path::new(target))?;
    let counts = Mutex::new(Counts::default());
    let mut docs = Ok(true);
    let all_passed = std::thread::scope(|scope| {
        let documents = scope.spawn(|| -> Result<bool, Failure> {
            let documented = check(root, DOC, &[("RUSTDOCFLAGS", "-D warnings")])?;
            let tested = doc_tests(root, &logs, &counts)?;
            Ok(documented && tested)
        });
        let runs: Vec<_> = (binaries.iter())
            .map(|binary| scope.spawn(|| run(binary, &logs, &library_path, &counts)))
            .collect();
        let mut all = true;
        for handle in runs {
            all &= handle.join().unwrap_or(Ok(false))?;
        }
        docs = documents.join().unwrap_or(Ok(false));
        Ok::<_, Failure>(all)
    })?;
    passed &= all_passed && docs?;
    let counts = counts
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Ok(finish(started, counts, passed))
}

fn failed(message: String) -> Failure {
    Failure::new(codes::GG_GATES, message)
}

/// The last line: whether every gate passed, the tests' counts and the time it all took.
fn finish(started: Instant, counts: Counts, passed: bool) -> bool {
    println!(
        "{}",
        json!({
            "gates": if passed { "passed" } else { "failed" },
            "passed": counts.passed,
            "failed": counts.failed,
            "ignored": counts.ignored,
            "seconds": seconds(started),
        })
    );
    passed
}

fn seconds(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 10.0).round() / 10.0
}

/// Runs `cargo ARGS` in `root`, all its output on stderr, and prints its line.
///
/// # Errors
///
/// - `gg.gates`: cargo can't start.
fn check(root: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<bool, Failure> {
    let started = Instant::now();
    // On stderr, so that stdout holds gg's lines alone: fmt's differences go to stdout.
    let status = (cargo(Some(root)).args(args).envs(env.iter().copied()))
        .stdout(std::io::stderr())
        .status()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    let gate = env
        .iter()
        .map(|(name, value)| format!("{name}=\"{value}\" "));
    let gate = gate.collect::<String>() + "cargo " + &args.join(" ");
    println!(
        "{}",
        json!({"gate": gate, "passed": status.success(), "seconds": seconds(started)})
    );
    Ok(status.success())
}

/// Builds every test binary, as `cargo test --workspace` would, and prints its line.
///
/// None where the build failed, which cargo says on stderr.
///
/// # Errors
///
/// - `gg.gates`: cargo can't start.
fn build(root: &Path) -> Result<Option<Vec<Binary>>, Failure> {
    let started = Instant::now();
    let args = ["test", "--workspace", "--no-run"];
    let mut child = (cargo(Some(root)).args(args))
        .arg("--message-format=json-render-diagnostics")
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    let stdout = child.stdout.take().expect("piped");
    let lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let messages = lines.filter_map(|line| serde_json::from_str::<Value>(&line).ok());
    let binaries: Vec<Binary> = messages.filter_map(|message| binary(&message)).collect();
    let status = child
        .wait()
        .map_err(|error| failed(format!("can't wait for cargo: {error}")))?;
    println!(
        "{}",
        json!({
            "gate": format!("cargo {}", args.join(" ")),
            "passed": status.success(),
            "binaries": binaries.len(),
            "seconds": seconds(started),
        })
    );
    Ok(status.success().then_some(binaries))
}

/// The test binary a message of cargo's names, if it names one.
fn binary(message: &Value) -> Option<Binary> {
    if message["reason"] != "compiler-artifact" || message["profile"]["test"] != true {
        return None;
    }
    let exe = PathBuf::from(message["executable"].as_str()?);
    let manifest = Path::new(message["manifest_path"].as_str()?);
    let target = &message["target"];
    let kind = target["kind"][0].as_str().unwrap_or("lib");
    // A package's ID is its source then `#name@version`, or `#version` where its folder is named
    // for it.
    let id = message["package_id"].as_str().unwrap_or_default();
    let package = (manifest.parent())
        .and_then(|dir| dir.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let package = id
        .rsplit_once('#')
        .and_then(|(_, named)| named.split_once('@'))
        .map_or(package, |(name, _)| name.to_owned());
    let name = match kind {
        "lib" | "proc-macro" => format!("{package} lib"),
        kind => format!("{package} {kind} {}", target["name"].as_str()?),
    };
    Some(Binary {
        exe,
        dir: manifest.parent()?.to_owned(),
        package,
        name,
    })
}

/// The library path cargo gives what it runs: the target's `deps` and the toolchain's libraries,
/// which a proc macro's test binary links to.
///
/// # Errors
///
/// - `gg.gates`: rustc can't say its sysroot.
fn library_path(root: &Path, target: &Path) -> Result<(&'static str, OsString), Failure> {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = (Command::new(rustc).args(["--print", "sysroot"]))
        .current_dir(root)
        .output()
        .map_err(|error| failed(format!("can't run rustc: {error}")))?;
    let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let (name, toolchain) = if cfg!(windows) {
        ("PATH", sysroot.join("bin"))
    } else if cfg!(target_os = "macos") {
        ("DYLD_FALLBACK_LIBRARY_PATH", sysroot.join("lib"))
    } else {
        ("LD_LIBRARY_PATH", sysroot.join("lib"))
    };
    let mut paths = vec![target.join("debug").join("deps"), toolchain];
    paths.extend(
        std::env::var_os(name)
            .iter()
            .flat_map(std::env::split_paths),
    );
    let joined = std::env::join_paths(paths)
        .map_err(|error| failed(format!("can't make {name}: {error}")))?;
    Ok((name, joined))
}

/// Runs a test binary with its output in its log, adds its counts, and prints its line.
///
/// # Errors
///
/// - `gg.gates`: its log can't be made, or it can't start.
fn run(
    binary: &Binary,
    logs: &Path,
    (name, path): &(&str, OsString),
    counts: &Mutex<Counts>,
) -> Result<bool, Failure> {
    let started = Instant::now();
    let log = logs.join(format!("{}.log", binary.name.replace(' ', ".")));
    let file =
        File::create(&log).map_err(|error| failed(format!("can't make {log:?}: {error}")))?;
    let errors = file
        .try_clone()
        .map_err(|error| failed(format!("can't share {log:?}: {error}")))?;
    let status = Command::new(&binary.exe)
        .current_dir(&binary.dir)
        .env(name, path)
        .env("CARGO_MANIFEST_DIR", &binary.dir)
        .env("CARGO_PKG_NAME", &binary.package)
        .stdout(file)
        .stderr(errors)
        .status()
        .map_err(|error| failed(format!("can't run {:?}: {error}", binary.exe)))?;
    let text = fs::read_to_string(&log).unwrap_or_default();
    let passed = status.success();
    let said = Counts::of(&text, passed);
    counts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .add(said);
    let mut line = json!({
        "tests": binary.name,
        "passed": said.passed,
        "failed": said.failed,
        "ignored": said.ignored,
        "seconds": seconds(started),
    });
    if !passed {
        line["exit"] = json!(status.code());
        line["failures"] = json!(failures(&text));
        line["log"] = json!(log);
    }
    println!("{line}");
    Ok(passed)
}

/// Runs the doc-tests with their output in their log, adds their counts, and prints their line.
///
/// # Errors
///
/// - `gg.gates`: their log can't be made, or cargo can't start.
fn doc_tests(root: &Path, logs: &Path, counts: &Mutex<Counts>) -> Result<bool, Failure> {
    let started = Instant::now();
    let log = logs.join("doc-tests.log");
    let file =
        File::create(&log).map_err(|error| failed(format!("can't make {log:?}: {error}")))?;
    let status = (cargo(Some(root)).args(["test", "--workspace", "--doc"]))
        .stdout(file)
        .status()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    let text = fs::read_to_string(&log).unwrap_or_default();
    let said = Counts::of(&text, status.success());
    counts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .add(said);
    let mut line = json!({
        "tests": "doc-tests",
        "passed": said.passed,
        "failed": said.failed,
        "ignored": said.ignored,
        "seconds": seconds(started),
    });
    if !status.success() {
        line["failures"] = json!(failures(&text));
        line["log"] = json!(log);
    }
    println!("{line}");
    Ok(status.success())
}

/// The tests a run's output says failed: libtest's `test NAME ... FAILED` lines.
fn failures(text: &str) -> Vec<&str> {
    let failed = text.lines().filter_map(|line| {
        let named = line.strip_prefix("test ")?.strip_suffix(" ... FAILED")?;
        Some(named.trim())
    });
    failed.collect()
}

impl Counts {
    /// The sums of `text`'s `test result` lines: libtest's, as `test result: ok. 3 passed; 0
    /// failed; 1 ignored; …`, and the GPU harnesses', as `test result: 36 passed; 0 failed`.
    ///
    /// A harness without them counts its `test … ok` and `test … FAILED` lines, as gg-core's
    /// logging does. One without those either, as frames and ticks, is one test, which `passed`
    /// says the result of.
    fn of(text: &str, passed: bool) -> Self {
        let mut counts = Self::default();
        let mut results = text
            .lines()
            .filter_map(|line| line.strip_prefix("test result: "))
            .peekable();
        if results.peek().is_none() {
            let lines = text.lines().filter(|line| line.starts_with("test "));
            for line in lines {
                if line.ends_with(" ... ok") {
                    counts.passed += 1;
                } else if line.ends_with(" ... FAILED") {
                    counts.failed += 1;
                }
            }
            if counts == Self::default() {
                if passed {
                    counts.passed = 1;
                } else {
                    counts.failed = 1;
                }
            }
            return counts;
        }
        for result in results {
            for part in result.split([';', '.']) {
                let mut words = part.split_whitespace();
                let (Some(count), Some(what)) = (words.next(), words.next()) else {
                    continue;
                };
                let Ok(count) = count.parse::<u64>() else {
                    continue;
                };
                match what {
                    "passed" => counts.passed += count,
                    "failed" => counts.failed += count,
                    "ignored" => counts.ignored += count,
                    _ => {}
                }
            }
        }
        counts
    }

    fn add(&mut self, other: Self) {
        self.passed += other.passed;
        self.failed += other.failed;
        self.ignored += other.ignored;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_sum_libtests_and_the_gpu_harnesses_results() {
        let text = "\
running 3 tests
test a ... ok
test b ... FAILED
test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 1.5s
test result: 36 passed; 0 failed
";
        let counts = Counts::of(text, false);
        assert_eq!(
            counts,
            Counts {
                passed: 37,
                failed: 1,
                ignored: 1
            }
        );
        assert_eq!(failures(text), ["b"]);
    }

    #[test]
    fn a_harness_without_results_counts_its_lines_or_is_one_test() {
        let logging = "test a ... ok\ntest b ... FAILED\nnoise\n";
        let counted = |passed, failed| Counts {
            passed,
            failed,
            ignored: 0,
        };
        assert_eq!(Counts::of(logging, false), counted(1, 1));
        assert_eq!(
            Counts::of("1000 ticks allocated nothing\n", true),
            counted(1, 0)
        );
        assert_eq!(Counts::of("", false), counted(0, 1));
    }

    #[test]
    fn a_test_binary_is_named_by_its_package_and_target() {
        let message = |kind: &str, name: &str, test: bool| {
            json!({
                "reason": "compiler-artifact",
                "package_id": "path+file:///w/crates/gg-engine#0.1.0",
                "manifest_path": "/w/crates/gg-engine/Cargo.toml",
                "target": {"kind": [kind], "name": name},
                "profile": {"test": test},
                "executable": "/w/target/debug/deps/frames-1",
            })
        };
        let frames = binary(&message("test", "frames", true)).expect("a test binary");
        assert_eq!(frames.name, "gg-engine test frames");
        assert_eq!(frames.dir, Path::new("/w/crates/gg-engine"));
        let lib = binary(&message("lib", "gg_engine", true)).expect("a test binary");
        assert_eq!(lib.name, "gg-engine lib");
        assert!(binary(&message("bin", "gg", false)).is_none());
        let named = json!({
            "reason": "compiler-artifact",
            "package_id": "path+file:///w/apps/server#host@0.1.0",
            "manifest_path": "/w/apps/server/Cargo.toml",
            "target": {"kind": ["bin"], "name": "gg-host"},
            "profile": {"test": true},
            "executable": "/w/target/debug/deps/gg_host-1",
        });
        let named = binary(&named).expect("a test binary");
        assert_eq!(
            (named.package.as_str(), named.name.as_str()),
            ("host", "host bin gg-host")
        );
    }
}
