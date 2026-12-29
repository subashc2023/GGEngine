//! Whole-engine run tests, each isolated in a child process of this binary.
//!
//! Each run starts logging and the job system once in its process. Running each in a child process
//! keeps them apart while linking `gg-engine` once.

#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::io::Write as _;
use std::process::{Command, ExitCode, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "dev")]
#[path = "support/png.rs"]
mod png_file;
#[cfg(feature = "dev")]
#[path = "support/reference.rs"]
mod reference;
#[path = "support/logs.rs"]
mod run_log;
#[cfg(feature = "dev")]
#[path = "support/session.rs"]
mod session;

#[path = "runs/args.rs"]
mod args;
#[cfg(feature = "dev")]
#[path = "runs/front_end.rs"]
mod front_end;
#[path = "runs/hung.rs"]
mod hung;
#[cfg(feature = "dev")]
#[path = "runs/levels.rs"]
mod levels;
#[path = "runs/load.rs"]
mod load;
#[path = "runs/package.rs"]
mod package;
#[path = "runs/project.rs"]
mod project;
#[cfg(feature = "dev")]
#[path = "runs/settings.rs"]
mod settings;
#[cfg(feature = "dev")]
#[path = "runs/text.rs"]
mod text;
#[cfg(feature = "dev")]
#[path = "runs/trimmed.rs"]
mod trimmed;
#[cfg(feature = "dev")]
#[path = "runs/ui.rs"]
mod ui;

/// Names the case a child process runs, set before the parent spawns it.
const CASE_ENV: &str = "GG_ENGINE_RUN_CASE";

/// Default number of child run processes at once.
const DEFAULT_THREADS: usize = 4;

struct Case {
    key: &'static str,
    name: &'static str,
    gpu: bool,
    run: fn(),
}

const CASES: &[Case] = &[
    Case {
        key: "args",
        name: "args::a_run_that_refuses_its_arguments_logs_why",
        gpu: false,
        run: args::run,
    },
    #[cfg(feature = "dev")]
    Case {
        key: "front_end",
        name: "front_end::the_title_and_the_menu_draw_as_their_references",
        gpu: true,
        run: front_end::run,
    },
    Case {
        key: "hung",
        name: "hung::a_server_whose_tick_never_returns_ends_itself",
        gpu: false,
        run: hung::run,
    },
    #[cfg(feature = "dev")]
    Case {
        key: "levels",
        name: "levels::the_list_of_levels_and_the_pause_draw_as_their_references",
        gpu: true,
        run: levels::run,
    },
    Case {
        key: "load",
        name: "load::a_layer_whose_load_fails_ends_the_run_as_it_starts",
        gpu: true,
        run: load::run,
    },
    Case {
        key: "package",
        name: "package::an_app_that_runs_from_a_package_without_one_ends_as_it_starts",
        gpu: false,
        run: package::run,
    },
    Case {
        key: "project",
        name: "project::a_project_whose_manifest_doesnt_read_ends_the_run_as_it_starts",
        gpu: false,
        run: project::run,
    },
    #[cfg(feature = "dev")]
    Case {
        key: "settings",
        name: "settings::the_display_tab_draws_as_its_reference_in_both_themes",
        gpu: true,
        run: settings::run,
    },
    #[cfg(feature = "dev")]
    Case {
        key: "text",
        name: "text::text_in_latin_arabic_and_hebrew_draws_as_its_reference",
        gpu: true,
        run: text::run,
    },
    #[cfg(feature = "dev")]
    Case {
        key: "trimmed",
        name: "trimmed::trimmed_sheets_draw_as_the_even_ones_they_hold",
        gpu: true,
        run: trimmed::run,
    },
    #[cfg(feature = "dev")]
    Case {
        key: "ui",
        name: "ui::a_ui_draws_as_its_reference_and_lists_where_it_draws",
        gpu: true,
        run: ui::run,
    },
];

struct Args {
    filters: Vec<String>,
    skips: Vec<String>,
    exact: bool,
    nocapture: bool,
    only_ignored: bool,
    threads: usize,
}

impl Args {
    fn parse() -> Self {
        let mut filters = Vec::new();
        let mut skips = Vec::new();
        let mut exact = false;
        let mut nocapture = false;
        let mut only_ignored = false;
        let mut include_ignored = false;
        let mut threads = DEFAULT_THREADS;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--exact" => exact = true,
                "--nocapture" | "--show-output" => nocapture = true,
                "--ignored" => only_ignored = true,
                "--include-ignored" => include_ignored = true,
                "--skip" => {
                    if let Some(skip) = args.next() {
                        skips.push(skip);
                    }
                }
                "--test-threads" => {
                    if let Some(count) = args.next().and_then(|v| v.parse::<usize>().ok()) {
                        threads = count.max(1);
                    }
                }
                "--logfile" | "--format" | "--color" | "--shuffle-seed" | "-Z" => {
                    args.next();
                }
                _ if arg.starts_with("--skip=") => {
                    skips.push(arg["--skip=".len()..].to_owned());
                }
                _ if arg.starts_with("--test-threads=") => {
                    if let Ok(count) = arg["--test-threads=".len()..].parse::<usize>() {
                        threads = count.max(1);
                    }
                }
                _ if !arg.starts_with('-') => filters.push(arg),
                _ => {}
            }
        }
        Self {
            filters,
            skips,
            exact,
            nocapture,
            only_ignored: only_ignored && !include_ignored,
            threads,
        }
    }

    fn matches(&self, case: &Case, pattern: &str) -> bool {
        if self.exact {
            case.name == pattern || case.key == pattern
        } else {
            case.name.contains(pattern)
        }
    }

    fn picks(&self, case: &Case) -> bool {
        if self.only_ignored {
            return false;
        }
        if self.skips.iter().any(|skip| self.matches(case, skip)) {
            return false;
        }
        self.filters.is_empty() || (self.filters.iter()).any(|filter| self.matches(case, filter))
    }
}

#[derive(Default)]
struct Outcomes {
    passed: usize,
    failed: usize,
    failures: Vec<(&'static str, Output)>,
}

fn write_child_output(output: &Output) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&output.stdout);
    let _ = stdout.write_all(&output.stderr);
}

fn main() -> ExitCode {
    if let Ok(key) = std::env::var(CASE_ENV) {
        let Some(case) = CASES.iter().find(|case| case.key == key) else {
            eprintln!("unknown run case `{key}`");
            return ExitCode::FAILURE;
        };
        (case.run)();
        return ExitCode::SUCCESS;
    }

    let args = Args::parse();
    let skip_gpu = std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty());
    let selected: Vec<&Case> = CASES.iter().filter(|case| args.picks(case)).collect();
    let filtered_out = CASES.len() - selected.len();

    println!("running {} tests", selected.len());
    let mut ignored = 0;
    let mut to_run = Vec::new();
    for case in selected {
        if case.gpu && skip_gpu {
            ignored += 1;
            println!("test {} ... ignored", case.name);
        } else {
            to_run.push(case);
        }
    }

    let exe = std::env::current_exe().expect("the test's path");
    let next = AtomicUsize::new(0);
    let outcomes = Mutex::new(Outcomes::default());
    let workers = to_run.len().min(args.threads);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(case) = to_run.get(index).copied() else {
                        break;
                    };
                    let output = Command::new(&exe)
                        .env(CASE_ENV, case.key)
                        .output()
                        .expect("a child run of the test");
                    let mut locked = outcomes
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if output.status.success() {
                        locked.passed += 1;
                        if args.nocapture {
                            write_child_output(&output);
                        }
                        println!("test {} ... ok", case.name);
                    } else {
                        locked.failed += 1;
                        println!("test {} ... FAILED", case.name);
                        locked.failures.push((case.name, output));
                    }
                }
            });
        }
    });

    let outcomes = outcomes
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !outcomes.failures.is_empty() {
        println!("\nfailures:\n");
        for (name, output) in &outcomes.failures {
            println!("---- {name} output ----");
            write_child_output(output);
            if output.stdout.is_empty() && output.stderr.is_empty() {
                println!("process exited with {}", output.status);
            }
        }
        println!("\nfailures:");
        for (name, _) in &outcomes.failures {
            println!("    {name}");
        }
    }
    let verdict = if outcomes.failed == 0 { "ok" } else { "FAILED" };
    println!(
        "\ntest result: {verdict}. {} passed; {} failed; {ignored} ignored; 0 measured; \
         {filtered_out} filtered out\n",
        outcomes.passed, outcomes.failed,
    );
    if outcomes.failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
