//! `gg gates`: the seven gates AGENTS.md lists, run as `cargo test` can't: its test binaries at once.
//!
//! - fmt and the four clippy runs go one after another, because each takes cargo's build lock.
//! - `cargo test --workspace --no-run` then builds every test binary. Worker threads run the
//!   binaries across the CPU's cores, heaviest first, sharding gg-renderer's GPU tests four ways,
//!   while the docs build and the doc-tests run.
//! - Tests that wait on the clock run alone once the pool and doc-tests end ([`ALONE`]).
//! - On a Mac, binaries that draw take [turns](gg_core::gpu_turn) on the GPU ([`DRAWING`]).
//! - `--tests` skips fmt, clippy and `cargo doc`; `--locked` passes `--locked` to cargo.
//! - `--quick`, for CI at each push, also skips [`SLOW`]'s tests and the doc-tests.
//! - `--hardware` runs only the device checks, in sequence. Only `--windowed` opens a window.
//! - Each run has its own logs. A failing binary's failures also go to stderr because CI's
//!   runners don't keep the logs.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use gg_api::Failure;
use gg_core::gpu_turn::GpuTurn;
use serde_json::{Value, json};

use crate::build::{cargo, metadata};
use crate::codes;

mod logs;

/// What `gg gates` runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Gates {
    pub(crate) mode: Mode,
    /// Pass `--locked` to cargo.
    pub(crate) locked: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    All,
    Tests {
        /// Leave out [`SLOW`]'s tests and the doc-tests.
        quick: bool,
    },
    Hardware {
        windowed: bool,
    },
}

/// How many shards `gg-renderer`'s `gpu` test binary splits into when GPU tests run.
const GPU_SHARDS: usize = 4;

/// The package whose tests `--quick` leaves out, because its scenes run for minutes on a CI runner.
/// The gates run them before a push, and CI each night on every platform, where its hashes must
/// match.
const SLOW: &str = "showcase";

/// Tests that run alone once the pool and doc-tests end, because they wait on the clock.
///
/// The pool's load can stall a process's work for most of a minute: on 2026-12-16, three of the
/// client-driven runs on a 16-core Windows PC took 48 s to start, and a thumbnail drawn on a thread
/// took over 10 s. gg-engine's `net::` tests and gg-relay's tests are paced by the clock.
const ALONE: &[Alone] = &[
    Alone {
        name: "editor bin gg-editor",
        tests: Some((
            "assets::tests::a_textures_cell_shows_its_thumbnail",
            "thumbnail",
        )),
    },
    Alone {
        name: "gg-engine lib",
        tests: Some(("net::", "net")),
    },
    Alone {
        name: "gg-engine test embedded",
        tests: None,
    },
    Alone {
        name: "gg-engine test runs",
        tests: None,
    },
    Alone {
        name: "gg-relay lib",
        tests: None,
    },
];

/// The test binaries that draw, less those that take the GPU's turn themselves: gg-gpu's and
/// gg-renderer's `gpu`, and gg-engine's lib, for its one test that draws.
const DRAWING: &[&str] = &[
    "cook test bake",
    "cook test kinds",
    "editor bin gg-editor thumbnail",
    "gg-engine test embedded",
    "gg-engine test frames",
    "gg-engine test runs",
];

/// A test binary, or some of its tests, that runs alone.
struct Alone {
    /// The binary, named as [`Binary::name`].
    name: &'static str,
    /// The filter of the tests that run alone, and what their run's name adds to the binary's.
    /// `None`: all of them.
    tests: Option<(&'static str, &'static str)>,
}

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
        "-p",
        "sandbox",
        "--all-targets",
        "--features",
        "gg-core/tracy,sandbox/tracy",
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
        "-p",
        "cards",
        "-p",
        "fps",
        "-p",
        "platformer",
        "-p",
        "rts",
        "-p",
        "topdown",
        "-p",
        "tps",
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

/// A test binary run `cargo test --no-run` built.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Binary {
    exe: PathBuf,
    /// Its package's directory, where cargo runs it.
    dir: PathBuf,
    package: String,
    /// As `gg-engine lib` or `gg-engine test frames`. Never holds `/`, because its log's name is
    /// made from it.
    name: String,
    args: Vec<String>,
    envs: Vec<(String, String)>,
}

/// The test binary runs planned for the parallel pool and for the solo tail after it.
struct Plan {
    parallel: Vec<Binary>,
    solo: Vec<Binary>,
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
pub(crate) fn gates(asked: Gates) -> Result<bool, Failure> {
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
    let root = Path::new(root);
    let parent = Path::new(target).join("gg").join(match asked.mode {
        Mode::Hardware { .. } => "hardware",
        Mode::All | Mode::Tests { .. } => "gates",
    });
    let logs = logs::start(&parent)?;
    let counts = Mutex::new(Counts::default());
    let tests_only = match asked.mode {
        Mode::Hardware { windowed } => {
            let run = |suite| cargo_tests(root, &logs, &counts, asked.locked, suite);
            let mut passed = run(Suite::Gpu)?;
            passed &= run(Suite::Renderer)?;
            passed &= run(Suite::Frames)?;
            if windowed {
                eprintln!("Disconnect gamepads and move the mouse over the Frames window.");
                passed &= run(Suite::Windowed)?;
            }
            return finish(
                &logs,
                started,
                counts.into_inner().expect("single thread"),
                passed,
            );
        }
        Mode::Tests { .. } => true,
        Mode::All => false,
    };
    let quick = asked.mode == Mode::Tests { quick: true };
    let _aside = if cfg!(windows) {
        std::env::current_exe()
            .ok()
            .and_then(|exe| step_aside_in(&exe, Path::new(target), &logs, std::process::id()))
    } else {
        None
    };

    let mut passed = true;
    if !tests_only {
        for args in CHECKS {
            passed &= check(root, args, &[], asked.locked)?;
        }
    }
    let cpus = std::thread::available_parallelism().map_or(4, usize::from);
    let Some(Plan { parallel, solo }) = build(root, asked.locked, quick, cpus)? else {
        if !tests_only {
            // The tests didn't build, as cargo said: the docs still say what they would.
            check(root, DOC, &[("RUSTDOCFLAGS", "-D warnings")], asked.locked)?;
        }
        return finish(&logs, started, Counts::default(), false);
    };
    let library_path = library_path(root, Path::new(target))?;
    let next = AtomicUsize::new(0);
    let pool_passed = std::thread::scope(|scope| {
        let documents = scope.spawn(|| -> Result<bool, Failure> {
            let documented = if tests_only {
                true
            } else {
                check(root, DOC, &[("RUSTDOCFLAGS", "-D warnings")], asked.locked)?
            };
            let tested = quick || cargo_tests(root, &logs, &counts, asked.locked, Suite::Docs)?;
            Ok(documented && tested)
        });
        let workers = parallel.len().min(cpus);
        let runs: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| -> Result<bool, Failure> {
                    let mut ok = true;
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let Some(binary) = parallel.get(at) else {
                            break;
                        };
                        ok &= run(binary, &logs, &library_path, &counts)?;
                    }
                    Ok(ok)
                })
            })
            .collect();
        let mut outcomes = Vec::with_capacity(runs.len() + 1);
        for (index, handle) in runs.into_iter().enumerate() {
            outcomes.push((format!("worker {}", index + 1), handle.join()));
        }
        outcomes.push(("docs".to_owned(), documents.join()));
        collect_pool(outcomes, |label, message| {
            println!(
                "{}",
                json!({
                    "gate": label,
                    "passed": false,
                    "error": message,
                })
            );
            if message.starts_with(label) {
                eprintln!("{message}");
            } else {
                eprintln!("{label} failed: {message}");
            }
        })
    })?;
    let mut solo_passed = true;
    for binary in &solo {
        solo_passed &= run(binary, &logs, &library_path, &counts)?;
    }
    passed &= pool_passed && solo_passed;
    let counts = counts
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    finish(&logs, started, counts, passed)
}

fn failed(message: String) -> Failure {
    Failure::new(codes::GG_GATES, message)
}

/// Extracts a readable message from a thread panic payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

/// Joins the parallel pool's thread outcomes, turning any panic into a [`Failure`] and combining
/// every failure so none is dropped.
///
/// Calls `report` with each failed thread's label and error message before returning.
fn collect_pool(
    outcomes: impl IntoIterator<Item = (String, std::thread::Result<Result<bool, Failure>>)>,
    mut report: impl FnMut(&str, &str),
) -> Result<bool, Failure> {
    let mut passed = true;
    let mut failures: Vec<(String, Failure)> = Vec::new();
    for (label, joined) in outcomes {
        match joined {
            Ok(Ok(ok)) => passed &= ok,
            Ok(Err(failure)) => {
                report(&label, &failure.message);
                failures.push((label, failure));
            }
            Err(payload) => {
                let message = format!("{label} panicked: {}", panic_message(&*payload));
                report(&label, &message);
                failures.push((label, failed(message)));
            }
        }
    }
    if failures.is_empty() {
        return Ok(passed);
    }
    if failures.len() == 1 {
        return Err(failures.pop().expect("one failure").1);
    }
    let combined = failures
        .iter()
        .map(|(label, failure)| {
            if failure.message.starts_with(label) {
                failure.message.clone()
            } else {
                format!("{label}: {}", failure.message)
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(failed(format!(
        "{} gate workers failed: {combined}",
        failures.len()
    )))
}

/// `gg`'s executable moved aside while cargo runs, restored on drop if cargo didn't replace it.
///
/// Windows forbids replacing a running `.exe`, but permits renaming it on the same volume.
struct Aside {
    exe: PathBuf,
    aside: PathBuf,
}

impl Drop for Aside {
    fn drop(&mut self) {
        if !self.exe.exists()
            && let Err(error) = fs::rename(&self.aside, &self.exe)
        {
            let message = format!(
                "gg's executable can't move back from {}, so gg is missing until it's moved or \
                 built again: {error}",
                self.aside.display()
            );
            crate::warn(codes::GG_ASIDE, &message, &self.exe);
        }
    }
}

/// Moves `exe` into `logs` when `exe` is under `target`, freeing `exe`'s path for cargo.
fn step_aside_in(exe: &Path, target: &Path, logs: &Path, pid: u32) -> Option<Aside> {
    let (Ok(real_exe), Ok(real_target), Ok(real_logs)) = (
        exe.canonicalize(),
        target.canonicalize(),
        logs.canonicalize(),
    ) else {
        return None;
    };
    if !real_exe.starts_with(&real_target) || real_exe.starts_with(&real_logs) {
        return None;
    }
    let extension = real_exe
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    let aside = real_logs.join(format!("gg-running-{pid}{extension}"));
    fs::rename(&real_exe, &aside).ok()?;
    Some(Aside {
        exe: real_exe,
        aside,
    })
}

/// `args` with `--locked` before any `--`, except for `fmt`, which takes none.
fn cargo_args<'a>(args: &[&'a str], locked: bool) -> Vec<&'a str> {
    let mut out = args.to_vec();
    if locked && args.first() != Some(&"fmt") {
        let at = out.iter().position(|&arg| arg == "--").unwrap_or(out.len());
        out.insert(at, "--locked");
    }
    out
}

/// The last line: whether every gate passed, the tests' counts and the time it all took.
fn finish(logs: &Path, started: Instant, counts: Counts, passed: bool) -> Result<bool, Failure> {
    let summary = json!({
        "logs": logs,
        "gates": if passed { "passed" } else { "failed" },
        "passed": counts.passed,
        "failed": counts.failed,
        "ignored": counts.ignored,
        "seconds": seconds(started),
    });
    logs::complete(logs, &summary)?;
    println!("{summary}");
    Ok(passed)
}

fn seconds(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 10.0).round() / 10.0
}

/// Runs `cargo ARGS` in `root`, all its output on stderr, and prints its line.
///
/// # Errors
///
/// - `gg.gates`: cargo can't start.
fn check(root: &Path, args: &[&str], env: &[(&str, &str)], locked: bool) -> Result<bool, Failure> {
    let started = Instant::now();
    let args = cargo_args(args, locked);
    // On stderr, so that stdout holds gg's lines alone: fmt's differences go to stdout.
    let status = (cargo(Some(root)).args(&args).envs(env.iter().copied()))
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

/// Builds every test binary, as `cargo test --workspace` would, less [`SLOW`]'s where `quick`, plans
/// their parallel and solo runs, and prints its line.
///
/// None where the build failed, which cargo says on stderr.
///
/// # Errors
///
/// - `gg.gates`: cargo can't start.
fn build(root: &Path, locked: bool, quick: bool, cpus: usize) -> Result<Option<Plan>, Failure> {
    let started = Instant::now();
    let mut args = vec!["test", "--workspace", "--no-run"];
    if quick {
        args.extend(["--exclude", SLOW]);
    }
    let args = cargo_args(&args, locked);
    let mut child = (cargo(Some(root)).args(&args))
        .arg("--message-format=json-render-diagnostics")
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    let stdout = child.stdout.take().expect("piped");
    let lines = BufReader::new(stdout).lines().map_while(Result::ok);
    let messages = lines.filter_map(|line| serde_json::from_str::<Value>(&line).ok());
    let skip_gpu = skips_gpu();
    let lp_threads_set = std::env::var_os("LP_NUM_THREADS").is_some();
    let plan = schedule(messages, skip_gpu, lp_threads_set, cpus);
    let status = child
        .wait()
        .map_err(|error| failed(format!("can't wait for cargo: {error}")))?;
    println!(
        "{}",
        json!({
            "gate": format!("cargo {}", args.join(" ")),
            "passed": status.success(),
            "binaries": plan.parallel.len() + plan.solo.len(),
            "seconds": seconds(started),
        })
    );
    Ok(status.success().then_some(plan))
}

/// Whether the GPU tests are skipped, as `GG_SKIP_GPU_TESTS` asks.
fn skips_gpu() -> bool {
    std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty())
}

/// The GPU's turn, for the test binary `name`.
///
/// # Errors
///
/// - `gg.gates`: it can't be taken.
fn turn(name: &str) -> Result<GpuTurn, Failure> {
    GpuTurn::take(|| eprintln!("{name} waits for its turn on the GPU"))
        .map_err(|error| failed(format!("can't take the GPU's turn: {error}")))
}

/// Plans cargo's compiler-artifact `messages` into the parallel pool (heaviest first) and the runs
/// that go alone after it.
fn schedule(
    messages: impl IntoIterator<Item = Value>,
    skip_gpu: bool,
    lp_threads_set: bool,
    cpus: usize,
) -> Plan {
    let mut parallel = Vec::new();
    let mut solo = Vec::new();
    for message in messages {
        for (binary, alone) in binaries(&message, skip_gpu, lp_threads_set, cpus) {
            if alone {
                solo.push(binary);
            } else {
                parallel.push(binary);
            }
        }
    }
    parallel.sort_by(|a, b| (weight(a), &a.name).cmp(&(weight(b), &b.name)));
    solo.sort_by(|a, b| a.name.cmp(&b.name));
    Plan { parallel, solo }
}

/// Order heavy binaries first so long runs don't trail after the pool empties.
fn weight(binary: &Binary) -> u8 {
    match binary.name.as_str() {
        name if name.starts_with("gg-renderer test gpu") => 0,
        "gg-engine test frames" => 1,
        "gg-engine lib" => 2,
        "gg-engine test ticks" => 3,
        _ if binary.package == "showcase" => 5,
        "gg-sim lib" => 6,
        "gg-world lib" => 7,
        _ if binary.package == "gg-ui" => 8,
        _ if binary.package == "cook" => 9,
        _ => 10,
    }
}

/// The test binary runs a message of cargo's names, each paired with whether it runs alone.
fn binaries(
    message: &Value,
    skip_gpu: bool,
    lp_threads_set: bool,
    cpus: usize,
) -> Vec<(Binary, bool)> {
    if message["reason"] != "compiler-artifact" || message["profile"]["test"] != true {
        return Vec::new();
    }
    let Some(exe) = message["executable"].as_str().map(PathBuf::from) else {
        return Vec::new();
    };
    let Some(dir) = message["manifest_path"]
        .as_str()
        .and_then(|path| Path::new(path).parent())
        .map(Path::to_owned)
    else {
        return Vec::new();
    };
    let target = &message["target"];
    let Some(target_name) = target["name"].as_str() else {
        return Vec::new();
    };
    let kind = target["kind"][0].as_str().unwrap_or("lib");
    // A package's ID is its source then `#name@version`, or `#version` where its folder is named
    // for it.
    let id = message["package_id"].as_str().unwrap_or_default();
    let package = (dir.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let package = id
        .rsplit_once('#')
        .and_then(|(_, named)| named.split_once('@'))
        .map_or(package, |(name, _)| name.to_owned());
    let name = match kind {
        "lib" | "proc-macro" => format!("{package} lib"),
        kind => format!("{package} {kind} {target_name}"),
    };
    let alone = ALONE.iter().find(|alone| alone.name == name);
    if let Some(Alone { tests, .. }) = alone {
        let whole = Binary {
            exe,
            dir,
            package,
            name,
            args: Vec::new(),
            envs: Vec::new(),
        };
        let Some((tests, suffix)) = tests else {
            return vec![(whole, true)];
        };
        let rest = Binary {
            args: vec!["--skip".to_owned(), (*tests).to_owned()],
            ..whole.clone()
        };
        let alone = Binary {
            name: format!("{} {suffix}", whole.name),
            args: vec![(*tests).to_owned()],
            ..whole
        };
        return vec![(rest, false), (alone, true)];
    }
    if !skip_gpu && package == "gg-renderer" && kind == "test" && target_name == "gpu" {
        // glibc keeps what a test freed, in a pool for each few of lavapipe's threads. Four shards came
        // to hold more than the 16 GB of CI's runners, which ended the run. Two pools hold a third as
        // much, and one makes the threads wait for each other.
        let mut envs = vec![("MALLOC_ARENA_MAX".to_owned(), "2".to_owned())];
        if !lp_threads_set {
            let threads = (cpus / GPU_SHARDS).max(1).to_string();
            envs.push(("LP_NUM_THREADS".to_owned(), threads));
        }
        return (0..GPU_SHARDS)
            .map(|shard| {
                let binary = Binary {
                    exe: exe.clone(),
                    dir: dir.clone(),
                    package: package.clone(),
                    name: format!("gg-renderer test gpu {}", shard + 1),
                    args: vec!["--shard".to_owned(), format!("{shard}/{GPU_SHARDS}")],
                    envs: envs.clone(),
                };
                (binary, false)
            })
            .collect();
    }
    vec![(
        Binary {
            exe,
            dir,
            package,
            name,
            args: Vec::new(),
            envs: Vec::new(),
        },
        false,
    )]
}

/// The library path cargo gives what it runs: the target's `deps`, and the toolchain's libraries and
/// its standard library's, which a proc macro's test binary links to.
///
/// # Errors
///
/// - `gg.gates`: rustc can't say where they are.
fn library_path(root: &Path, target: &Path) -> Result<(&'static str, OsString), Failure> {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let asked = ["--print", "sysroot", "--print", "target-libdir"];
    let output = (Command::new(rustc).args(asked))
        .current_dir(root)
        .output()
        .map_err(|error| failed(format!("can't run rustc: {error}")))?;
    let said = String::from_utf8_lossy(&output.stdout);
    let mut said = said.lines().map(|line| PathBuf::from(line.trim()));
    let (Some(sysroot), Some(std)) = (said.next(), said.next()) else {
        return Err(failed(
            "rustc doesn't say where its libraries are".to_owned(),
        ));
    };
    let (name, toolchain) = if cfg!(windows) {
        ("PATH", sysroot.join("bin"))
    } else if cfg!(target_os = "macos") {
        ("DYLD_FALLBACK_LIBRARY_PATH", sysroot.join("lib"))
    } else {
        ("LD_LIBRARY_PATH", sysroot.join("lib"))
    };
    let mut paths = vec![target.join("debug").join("deps"), toolchain, std];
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
/// - `gg.gates`: its log can't be made, it can't start, or the GPU's turn can't be taken.
fn run(
    binary: &Binary,
    logs: &Path,
    (name, path): &(&str, OsString),
    counts: &Mutex<Counts>,
) -> Result<bool, Failure> {
    let draws = DRAWING.contains(&binary.name.as_str()) && !skips_gpu();
    let _turn = draws.then(|| turn(&binary.name)).transpose()?;
    let started = Instant::now();
    let log = logs.join(format!("{}.log", binary.name.replace(' ', ".")));
    let file =
        File::create(&log).map_err(|error| failed(format!("can't make {log:?}: {error}")))?;
    let errors = file
        .try_clone()
        .map_err(|error| failed(format!("can't share {log:?}: {error}")))?;
    let status = Command::new(&binary.exe)
        .args(&binary.args)
        .current_dir(&binary.dir)
        .env(name, path)
        .env("CARGO_MANIFEST_DIR", &binary.dir)
        .env("CARGO_PKG_NAME", &binary.package)
        .envs(binary.envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .env_remove("GG_UPDATE_REFERENCES")
        .stdout(file)
        .stderr(errors)
        .status()
        .map_err(|error| failed(format!("can't run {:?}: {error}", binary.exe)))?;
    let text = logs::read(&log)?;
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
    if !passed {
        eprintln!(
            "{} failed; its log says:\n{}",
            binary.name,
            said_of_failures(&text)
        );
    }
    Ok(passed)
}

/// Tests that cargo runs itself. The frame tests build apart from the workspace to keep
/// `gg-engine/dev` off. Its watcher allocates while windowed frames run.
#[derive(Clone, Copy)]
enum Suite {
    Docs,
    Gpu,
    Renderer,
    Frames,
    Windowed,
}

impl Suite {
    /// Each GPU filter must pass on at least one path. Unsupported paths can still skip.
    fn filters(self) -> &'static [&'static str] {
        match self {
            Self::Gpu => &[
                "compute_queue_passes_run_beside_the_graphics_queues",
                "textures_and_buffers_stream_by_parts_on_every_path",
                "rgba16f_textures_write_regions_and_hdr_images_read_back",
            ],
            Self::Renderer => &[
                "a_reload_draws_the_old_until_the_new_is_drawable",
                "an_hdr_output_shows_outlines_and_ui_and_reads_back_sdr",
                "meshlets_draw_as_their_indices_do",
                "path_traced_keeps_picks_and_outline_working",
                "picks_answer_what_their_frame_drew",
                "the_rasters_lights_match_cycles_in_the_cornell_box",
                "world_oom_draws_canvas_without_world_and_retries_when_world_shrinks",
                "world_oom_still_ends_when_canvas_fallback_cannot_fit",
            ],
            Self::Docs | Self::Frames | Self::Windowed => &[],
        }
    }

    /// A skipped frame test and an unmatched GPU filter both exit zero.
    fn missing(self, text: &str) -> Vec<&'static str> {
        let frames = match self {
            Self::Docs => return Vec::new(),
            Self::Gpu | Self::Renderer => return missing_filters(self.filters(), text),
            Self::Frames => "frames headless",
            Self::Windowed => "frames in a window",
        };
        let counted = text
            .lines()
            .any(|line| line.contains(frames) && line.ends_with("allocated nothing"));
        if counted { Vec::new() } else { vec![frames] }
    }
}

/// The harness adds a space and the path to a test's name.
fn missing_filters<'a>(filters: &[&'a str], text: &str) -> Vec<&'a str> {
    let passed = text
        .lines()
        .filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... ok"))
        .filter_map(|name| name.split_whitespace().next());
    filters
        .iter()
        .copied()
        .filter(|filter| !passed.clone().any(|name| name == *filter))
        .collect()
}

/// Runs a suite with its output in its log, adds its counts and prints its line.
///
/// # Errors
///
/// - `gg.gates`: their log can't be made, or cargo can't start.
fn cargo_tests(
    root: &Path,
    logs: &Path,
    counts: &Mutex<Counts>,
    locked: bool,
    suite: Suite,
) -> Result<bool, Failure> {
    let started = Instant::now();
    let (name, args): (_, &[&str]) = match suite {
        Suite::Docs => ("doc-tests", &["test", "--workspace", "--doc"]),
        Suite::Gpu => (
            "gg-gpu test gpu",
            &["test", "-p", "gg-gpu", "--test", "gpu", "--"],
        ),
        Suite::Renderer => (
            "gg-renderer test gpu",
            &["test", "-p", "gg-renderer", "--test", "gpu", "--"],
        ),
        Suite::Frames => (
            "gg-engine test frames",
            &["test", "-p", "gg-engine", "--test", "frames"],
        ),
        Suite::Windowed => (
            "gg-engine test frames windowed",
            &[
                "test",
                "-p",
                "gg-engine",
                "--test",
                "frames",
                "--",
                "--windowed",
            ],
        ),
    };
    let log = logs.join(format!("{}.log", name.replace(' ', ".")));
    let file =
        File::create(&log).map_err(|error| failed(format!("can't make {log:?}: {error}")))?;
    let hardware = !matches!(suite, Suite::Docs);
    let mut command = cargo(Some(root));
    command.env_remove("GG_UPDATE_REFERENCES");
    if hardware {
        command.env("GG_SKIP_GPU_TESTS", "");
    }
    let _turn = match suite {
        Suite::Frames | Suite::Windowed => Some(turn(name)?),
        Suite::Docs | Suite::Gpu | Suite::Renderer => None,
    };
    let status = command
        .args(cargo_args(args, locked))
        .args(suite.filters())
        .stdout(file)
        .status()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    let text = logs::read(&log)?;
    let missing = suite.missing(&text);
    let passed = status.success() && missing.is_empty();
    let said = Counts::of(&text, passed);
    counts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .add(said);
    let mut line = json!({
        "tests": name,
        "passed": said.passed,
        "failed": said.failed,
        "ignored": said.ignored,
        "seconds": seconds(started),
    });
    if hardware {
        let skips = text
            .lines()
            .filter(|line| line.starts_with("test ") && line.contains(" ... ignored"));
        line["skipped"] = json!(skips.collect::<Vec<_>>());
    }
    if !passed {
        if status.success() {
            eprintln!("{name} has no passing result for {}", missing.join(", "));
            line["missing"] = json!(missing);
        }
        line["failures"] = json!(failures(&text));
    }
    if !passed || hardware {
        line["log"] = json!(log);
    }
    println!("{line}");
    if !passed {
        eprintln!("{name} failed; its log says:\n{}", said_of_failures(&text));
    }
    Ok(passed)
}

/// What a failed run's log says of its failures: libtest's sections from the first `---- NAME
/// stdout ----` on, at most 200 lines. Or else, as a GPU harness logs them, each failed test's
/// panic (`log.panic`), whose backtrace can push it out of the log's last 40 lines, and those
/// lines.
fn said_of_failures(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let sections =
        (lines.iter()).position(|line| line.starts_with("---- ") && line.ends_with(" ----"));
    let said: Vec<String> = match sections {
        Some(first) => lines[first..].iter().map(|&line| line.to_owned()).collect(),
        None => {
            let mut said = Vec::new();
            // A test's panic, until a line says how it ended: a passing test may catch one.
            let mut panic = None;
            for line in &lines {
                if let Some((_, message)) = line.split_once("[log.panic] ") {
                    // The logger's fields follow the message, the backtrace among them.
                    let message = message
                        .split_once("  location=")
                        .map_or(message, |(m, _)| m);
                    panic = Some(message);
                } else if let Some(ended) = line.strip_prefix("test ") {
                    let message = panic.take();
                    if let (Some(named), Some(message)) =
                        (ended.strip_suffix(" ... FAILED"), message)
                    {
                        said.push(format!("{named} panicked: {message}"));
                    }
                }
            }
            let last = &lines[lines.len().saturating_sub(40)..];
            said.extend(last.iter().map(|&line| line.to_owned()));
            said
        }
    };
    let mut out = said[..said.len().min(200)].join("\n");
    if said.len() > 200 {
        out.push_str(&format!(
            "\n… and {} more lines in the log",
            said.len() - 200
        ));
    }
    out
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
    /// A harness without them counts its `test … ok`, `test … FAILED` and `test … ignored` lines,
    /// as gg-core's logging and a skipped frames test print. One without those either, as frames
    /// and ticks, is one test, which `passed` says the result of.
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
                } else if line.ends_with(" ... ignored") || line.contains(" ... ignored, ") {
                    counts.ignored += 1;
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

    fn artifact(package: &str, kind: &str, name: &str, test: bool) -> Value {
        json!({
            "reason": "compiler-artifact",
            "package_id": format!("path+file:///w/crates/{package}#0.1.0"),
            "manifest_path": format!("/w/crates/{package}/Cargo.toml"),
            "target": {"kind": [kind], "name": name},
            "profile": {"test": test},
            "executable": format!("/w/target/debug/deps/{name}-1"),
        })
    }

    /// Games depend on the engine, never the other way round: no file of a crate, app or tool names a
    /// game's folder. Its tests keep what they read in their own `tests`.
    ///
    /// Shards may be named by its path from the root, as the example that docs and usage give.
    #[test]
    fn nothing_of_the_engine_reads_a_games_folder() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let list = |folder: &Path| {
            let entries = std::fs::read_dir(folder).expect("a folder of the workspace");
            entries.map(|entry| entry.expect("an entry").path())
        };
        // Put together here, so that this file holds none of them.
        let mut paths = vec![format!("../{}/", "games")];
        paths.extend(list(&root.join("games")).filter_map(|game| {
            let name = game.file_name()?.to_str()?;
            (game.is_dir() && name != "shards").then(|| format!("games/{name}/"))
        }));
        assert!(paths.len() > 1, "no games in {}", root.display());
        let mut folders: Vec<PathBuf> = ["crates", "apps", "tools"].map(|of| root.join(of)).into();
        let mut found = Vec::new();
        while let Some(folder) = folders.pop() {
            for path in list(&folder) {
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let bytes = std::fs::read(&path).expect("a file of the workspace");
                if bytes.contains(&0) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes);
                let lines = (1..).zip(text.lines());
                found.extend(
                    lines
                        .filter(|(_, line)| paths.iter().any(|path| line.contains(path)))
                        .map(|(at, line)| format!("{}:{at}: {}", path.display(), line.trim())),
                );
            }
        }
        assert!(
            found.is_empty(),
            "the engine reads a game's folder:\n{}",
            found.join("\n")
        );
    }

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
    fn a_failed_runs_failures_are_said_from_libtests_sections_or_its_panics_and_the_logs_end() {
        let libtest = "\
running 2 tests
test a ... ok
test b ... FAILED

failures:

---- b stdout ----
thread 'b' panicked at src/lib.rs:3:5:
two isn't three

failures:
    b

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
";
        let said = said_of_failures(libtest);
        assert!(said.starts_with("---- b stdout ----\nthread 'b' panicked"));
        assert!(said.ends_with(
            "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out"
        ));

        let harness: String = (0..50).map(|n| format!("line {n}\n")).collect();
        let said = said_of_failures(&harness);
        assert!(said.starts_with("line 10\n"));
        assert!(said.ends_with("line 49"));

        // A GPU harness's panics, each a line its backtrace follows, far from the log's end. The
        // first test caught its panic and passed.
        let panic = |message: &str| {
            format!(
                "   0.4 ERROR  panic  [log.panic] {message}  location=gpu.rs:1:5 backtrace=   0:\n"
            )
        };
        let harness = [
            panic("caught"),
            "test a ... ok\n".to_owned(),
            panic("two isn't three"),
            (0..50).map(|n| format!("   {n}: frame\n")).collect(),
            "test b ... FAILED\n".to_owned(),
            (0..50).map(|n| format!("test c{n} ... ok\n")).collect(),
        ]
        .concat();
        let said = said_of_failures(&harness);
        assert!(said.starts_with("b panicked: two isn't three\ntest c10 ... ok\n"));
        assert!(!said.contains("caught"));
        assert!(said.ends_with("test c49 ... ok"));

        let long: String = std::iter::once("---- b stdout ----\n".to_owned())
            .chain((0..300).map(|n| format!("line {n}\n")))
            .collect();
        assert!(said_of_failures(&long).ends_with("line 198\n… and 101 more lines in the log"));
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
        let skipped =
            "the frames test skipped: GG_SKIP_GPU_TESTS is set\ntest frames ... ignored\n";
        assert_eq!(
            Counts::of(skipped, true),
            Counts {
                passed: 0,
                failed: 0,
                ignored: 1
            }
        );
    }

    #[test]
    fn a_harness_without_results_counts_ignored_lines_with_reasons() {
        let output = "\
test a ... ok
test b ... ignored
test c ... ignored, GG_SKIP_GPU_TESTS is set
test d ... FAILED
";
        assert_eq!(
            Counts::of(output, false),
            Counts {
                passed: 1,
                failed: 1,
                ignored: 2,
            }
        );
        let skipped = "test foo ... ignored, reason\n";
        assert_eq!(
            Counts::of(skipped, true),
            Counts {
                passed: 0,
                failed: 0,
                ignored: 1,
            }
        );
    }

    #[test]
    fn hardware_requires_a_pass_even_if_a_filter_only_found_skips() {
        let output = "\
test uploads on transfer queue ... ignored, no transfer queue
test uploads on graphics queue ... ok
test tracing ... ignored, no ray queries
test picking_by_hand ... ok
test result: 2 passed; 0 failed; 2 ignored
";
        let expected = ["uploads", "tracing", "picking", "picking_by_hand"];
        assert_eq!(missing_filters(&expected, output), ["tracing", "picking"]);
        assert_eq!(missing_filters(&expected, ""), expected);

        let skipped =
            "the frames test skipped: GG_SKIP_GPU_TESTS is set\ntest frames ... ignored\n";
        assert_eq!(Suite::Frames.missing(skipped), ["frames headless"]);
        let headless = "24 frames headless, by SMAA, allocated nothing\n";
        assert!(Suite::Frames.missing(headless).is_empty());
        assert_eq!(Suite::Windowed.missing(headless), ["frames in a window"]);
        let windowed = "24 frames in a window, by SMAA, allocated nothing\r\n";
        assert!(Suite::Windowed.missing(windowed).is_empty());
    }

    #[test]
    fn a_test_binary_is_named_by_its_package_and_target() {
        let frames = &binaries(
            &artifact("gg-engine", "test", "frames", true),
            false,
            false,
            8,
        );
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0.name, "gg-engine test frames");
        assert_eq!(frames[0].0.dir, Path::new("/w/crates/gg-engine"));
        assert!(!frames[0].1);
        assert!(binaries(&artifact("gg", "bin", "gg", false), false, false, 8).is_empty());
        let named = json!({
            "reason": "compiler-artifact",
            "package_id": "path+file:///w/apps/server#host@0.1.0",
            "manifest_path": "/w/apps/server/Cargo.toml",
            "target": {"kind": ["bin"], "name": "gg-host"},
            "profile": {"test": true},
            "executable": "/w/target/debug/deps/gg_host-1",
        });
        let named = &binaries(&named, false, false, 8)[0].0;
        assert_eq!(
            (named.package.as_str(), named.name.as_str()),
            ("host", "host bin gg-host")
        );
    }

    #[test]
    fn locked_goes_before_double_dash_and_leaves_fmt_alone() {
        assert_eq!(
            cargo_args(&["fmt", "--all", "--check"], true),
            ["fmt", "--all", "--check"]
        );
        assert_eq!(
            cargo_args(&["clippy", "--workspace", "--", "-D", "warnings"], true),
            ["clippy", "--workspace", "--locked", "--", "-D", "warnings"]
        );
        assert_eq!(
            cargo_args(&["test", "--workspace", "--no-run"], true),
            ["test", "--workspace", "--no-run", "--locked"]
        );
        assert_eq!(
            cargo_args(&["test", "--workspace", "--no-run"], false),
            ["test", "--workspace", "--no-run"]
        );
    }

    #[test]
    fn gg_engine_lib_splits_net_out_to_run_alone_after_the_pool() {
        let split = binaries(
            &artifact("gg-engine", "lib", "gg_engine", true),
            false,
            false,
            4,
        );
        assert_eq!(split.len(), 2);
        assert_eq!(
            (&*split[0].0.name, &*split[0].0.args, split[0].1),
            (
                "gg-engine lib",
                &["--skip".to_owned(), "net::".to_owned()][..],
                false
            )
        );
        assert_eq!(
            (&*split[1].0.name, &*split[1].0.args, split[1].1),
            ("gg-engine lib net", &["net::".to_owned()][..], true)
        );
    }

    #[test]
    fn gg_renderer_gpu_shards_four_ways_unless_skipped() {
        let gpu = artifact("gg-renderer", "test", "gpu", true);
        let env = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let pools = env("MALLOC_ARENA_MAX", "2");
        let sharded = binaries(&gpu, false, false, 12);
        assert_eq!(sharded.len(), 4);
        for (at, (binary, alone)) in sharded.iter().enumerate() {
            assert!(!alone);
            assert!(!binary.name.contains('/'));
            assert_eq!(binary.name, format!("gg-renderer test gpu {}", at + 1));
            assert_eq!(binary.args, ["--shard", &format!("{at}/4")]);
            assert_eq!(binary.envs, [pools.clone(), env("LP_NUM_THREADS", "3")]);
        }
        let two_vcpu = binaries(&gpu, false, false, 2);
        assert_eq!(
            two_vcpu[0].0.envs,
            [pools.clone(), env("LP_NUM_THREADS", "1")]
        );
        let caller_set = binaries(&gpu, false, true, 12);
        assert_eq!(caller_set[0].0.envs, [pools]);
        let skipped = binaries(&gpu, true, false, 12);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].0.name, "gg-renderer test gpu");
        assert!(skipped[0].0.args.is_empty());
    }

    #[test]
    fn heavy_binaries_start_first_and_clock_bound_tests_wait_in_solo() {
        let messages = vec![
            artifact("gg-core", "lib", "gg_core", true),
            artifact("cook", "lib", "cook", true),
            artifact("editor", "bin", "gg-editor", true),
            artifact("gg-ui", "test", "ui", true),
            artifact("gg-world", "lib", "gg_world", true),
            artifact("gg-sim", "lib", "gg_sim", true),
            artifact("showcase", "bin", "gg-showcase", true),
            artifact("gg-engine", "test", "runs", true),
            artifact("gg-engine", "test", "embedded", true),
            artifact("gg-relay", "lib", "gg_relay", true),
            artifact("gg-engine", "test", "ticks", true),
            artifact("gg-engine", "lib", "gg_engine", true),
            artifact("gg-engine", "test", "frames", true),
            artifact("gg-renderer", "test", "gpu", true),
        ];
        let Plan { parallel, solo } = schedule(messages, false, true, 4);
        let names: Vec<&str> = parallel.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "gg-renderer test gpu 1",
                "gg-renderer test gpu 2",
                "gg-renderer test gpu 3",
                "gg-renderer test gpu 4",
                "gg-engine test frames",
                "gg-engine lib",
                "gg-engine test ticks",
                "showcase bin gg-showcase",
                "gg-sim lib",
                "gg-world lib",
                "gg-ui test ui",
                "cook lib",
                "editor bin gg-editor",
                "gg-core lib",
            ]
        );
        let editor = &parallel[12];
        let thumbnail = "assets::tests::a_textures_cell_shows_its_thumbnail".to_owned();
        assert_eq!(editor.args, ["--skip".to_owned(), thumbnail.clone()]);
        let solo_names: Vec<&str> = solo.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            solo_names,
            [
                "editor bin gg-editor thumbnail",
                "gg-engine lib net",
                "gg-engine test embedded",
                "gg-engine test runs",
                "gg-relay lib",
            ]
        );
        assert_eq!(solo[0].args, [thumbnail]);
        assert!(solo[2].args.is_empty() && solo[3].args.is_empty() && solo[4].args.is_empty());
    }

    #[test]
    fn collect_pool_reports_worker_panics_and_secondary_failures() {
        let mut reported = Vec::new();
        let ok = collect_pool(
            [
                ("worker 1".to_owned(), Ok(Ok(true))),
                ("docs".to_owned(), Ok(Ok(false))),
            ],
            |label, msg| reported.push((label.to_owned(), msg.to_owned())),
        );
        assert_eq!(ok, Ok(false));
        assert!(reported.is_empty());

        let panicked = std::thread::scope(|scope| {
            let static_str = scope.spawn(|| -> Result<bool, Failure> {
                panic!("boom");
            });
            let owned_string = scope.spawn(|| -> Result<bool, Failure> {
                panic!("broken {}", 42);
            });
            let mut reported = Vec::new();
            let result = collect_pool(
                [
                    (
                        "worker 1".to_owned(),
                        Ok(Err(failed("first failure".to_owned()))),
                    ),
                    ("worker 2".to_owned(), static_str.join()),
                    ("worker 3".to_owned(), owned_string.join()),
                    (
                        "docs".to_owned(),
                        Ok(Err(failed("secondary failure".to_owned()))),
                    ),
                ],
                |label, msg| reported.push((label.to_owned(), msg.to_owned())),
            );
            (result, reported)
        });
        let (result, reported) = panicked;
        assert_eq!(
            reported,
            [
                ("worker 1".to_owned(), "first failure".to_owned()),
                ("worker 2".to_owned(), "worker 2 panicked: boom".to_owned()),
                (
                    "worker 3".to_owned(),
                    "worker 3 panicked: broken 42".to_owned()
                ),
                ("docs".to_owned(), "secondary failure".to_owned()),
            ]
        );
        let failure = result.expect_err("panics and failures must not be swallowed");
        assert_eq!(failure.code, codes::GG_GATES.as_str());
        assert!(
            failure.message.contains("4 gate workers failed"),
            "{failure:?}"
        );
        assert!(failure.message.contains("first failure"), "{failure:?}");
        assert!(
            failure.message.contains("worker 2 panicked: boom"),
            "{failure:?}"
        );
        assert!(
            failure.message.contains("worker 3 panicked: broken 42"),
            "{failure:?}"
        );
        assert!(failure.message.contains("secondary failure"), "{failure:?}");

        // A single panic returns a Failure naming the worker and panic payload.
        let single_panic = std::thread::scope(|scope| {
            let handle = scope.spawn(|| -> Result<bool, Failure> {
                panic!("solo panic");
            });
            let mut reported = Vec::new();
            let result = collect_pool([("docs".to_owned(), handle.join())], |label, msg| {
                reported.push((label.to_owned(), msg.to_owned()))
            });
            (result, reported)
        });
        assert_eq!(
            single_panic.1,
            [("docs".to_owned(), "docs panicked: solo panic".to_owned())]
        );
        let err = single_panic.0.expect_err("single panic returns Err");
        assert_eq!(err.code, codes::GG_GATES.as_str());
        assert_eq!(err.message, "docs panicked: solo panic");
    }

    #[test]
    fn step_aside_moves_a_target_binary_only_and_restores_it_unless_replaced() {
        let dir = std::env::temp_dir().join(format!("gg-gates-aside-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (target, installed) = (dir.join("target"), dir.join("bin"));
        let (debug, logs) = (target.join("debug"), target.join("gg").join("gates"));
        for folder in [&debug, &logs, &installed] {
            fs::create_dir_all(folder).expect("a directory");
        }
        let outside = installed.join("gg.exe");
        fs::write(&outside, b"installed").expect("written");
        assert!(step_aside_in(&outside, &target, &logs, 42).is_none());
        assert!(outside.exists());

        let exe = debug.join("gg.exe");
        fs::write(&exe, b"old").expect("written");
        let moved = logs.join("gg-running-42.exe");
        {
            let _aside = step_aside_in(&exe, &target, &logs, 42).expect("moved aside");
            assert!(!exe.exists() && moved.exists());
        }
        assert_eq!(fs::read(&exe).expect("restored"), b"old");

        {
            let _aside = step_aside_in(&exe, &target, &logs, 42).expect("moved aside");
            fs::write(&exe, b"rebuilt").expect("written");
        }
        assert_eq!(fs::read(&exe).expect("kept rebuilt"), b"rebuilt");
        let _ = fs::remove_dir_all(&dir);
    }
}
