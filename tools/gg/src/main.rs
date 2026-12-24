//! `gg`, the command-line tool for GGEngine's games (ARCHITECTURE.md's Agents and tools).
//!
//! It builds, runs and supervises games, checks and ships them, and fetches a project's missing
//! files. It talks to running games through the tool API, and makes new games. In a game's project,
//! it builds and reaches only that project's games. It prints JSON, a line at a time,
//! except `gg help` and `gg api`, which print text.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

#[cfg(test)]
mod agents_md;
mod api;
mod art;
mod build;
mod classify;
mod cli;
/// The codes of gg's failures, warnings and notes.
mod codes;
mod dx;
mod fetch;
mod game;
mod gates;
mod help;
mod hotpatch;
mod lab;
mod luau;
mod mcp;
mod new;
mod ops;
mod patch;
mod pixel;
mod reach;
mod run;
mod runs;
mod scenario;
mod settings;
mod setup;
mod ship;
mod test_code;
mod ui;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gg_api::Failure;
use gg_diag::Code;
use serde_json::json;

use cli::{Command, parse};
pub(crate) use cli::{MOST_EDITS, MOST_LOG_LINES, NO_PARAMETERS, Parsed, bad};
pub(crate) use help::section;

/// The project gg works in.
///
/// It holds the project's absolute manifest path, whose directory is where cargo runs, and its
/// game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scope {
    pub(crate) manifest: PathBuf,
    pub(crate) game: String,
}

impl Scope {
    pub(crate) fn dir(&self) -> &Path {
        self.manifest.parent().unwrap_or(Path::new("."))
    }
}

fn main() -> ExitCode {
    // When gg runs as rustc's wrapper or linker for a patch or its base build, it does nothing else.
    if let Some(wrapped) = hotpatch::wrap_rustc() {
        return wrapped;
    }
    if let Some(linked) = hotpatch::link() {
        return linked;
    }
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let args = args.map_err(|arg| bad(format!("{arg:?} isn't valid Unicode")));
    let command = match args.and_then(|args| parse(&args)) {
        Ok(command) => command,
        Err(failure) => {
            report(&failure);
            // Bad arguments exit 2; an unreadable manifest, 1.
            return ExitCode::from(if failure.code == codes::GG_ARGS.as_str() {
                2
            } else {
                1
            });
        }
    };
    let done = match command {
        Command::Help(text) => {
            print(&text);
            Ok(true)
        }
        Command::Run(run) => run::run(&run),
        Command::Check(check) => run::check(&check),
        Command::Ship(ship) => ship::ship(&ship).map(|()| true),
        Command::Fetch(scope) => fetch::fetch(&scope).map(|()| true),
        Command::Setup => setup::setup().map(|()| true),
        Command::Gates(asked) => gates::gates(asked),
        Command::RenderLab(asked) => lab::lab(&asked).map(|()| true),
        Command::Art(asked) => art::art(&asked).map(|done| {
            print(&done.to_string());
            art::passed(&done)
        }),
        Command::UiCheck(asked) => ui::check(&asked).map(|checked| {
            checked.lines().for_each(|line| print(&line));
            checked.passed()
        }),
        Command::Api(asked) => api::api(&asked).map(|answer| {
            if !answer.text.is_empty() {
                print(&answer.text);
            }
            for name in &answer.missing {
                report(&api::missing(name));
            }
            answer.missing.is_empty()
        }),
        Command::New(name, engine) => new::new(&name, engine.as_ref()).map(|()| true),
        Command::Sessions(project) => game::sessions(project.as_deref()).map(|sessions| {
            print(&sessions.to_string());
            // A game built with another CARGO_TARGET_DIR wrote its session file elsewhere.
            let none = sessions.as_array().is_some_and(Vec::is_empty);
            if let Ok(targets) = game::targets(project.as_deref())
                && none
            {
                let message = format!(
                    "gg found no session file under {}; a game built with another \
                     CARGO_TARGET_DIR is under that directory: set it for gg too",
                    game::listed(&targets)
                );
                warn(codes::GG_NO_SESSIONS, &message, &targets[0]);
            }
            true
        }),
        Command::Logs(pick, asked) => game::logs(&pick, &asked).map(|()| true),
        Command::Call {
            pick,
            method,
            params,
            shown,
        } => game::call(&pick, &method, params).map(|result| {
            print(&shown.of(result.get()));
            true
        }),
        Command::Capture {
            pick,
            params,
            view_modes,
        } => game::captures(&pick, params, &view_modes).map(|taken| {
            print(&game::joined(&taken));
            true
        }),
        Command::Pixel { pick, at, own } => pixel::run(&pick, at, own).map(|read| {
            print(&read.to_string());
            true
        }),
        Command::Mcp(pick) => mcp::serve(pick).map(|()| true),
        Command::LuauTypes { pick, manifest } => game::connect(&pick)
            .and_then(|mut client| luau::write(&mut client, &manifest))
            .map(|written| {
                print(&written.to_string());
                true
            }),
        Command::Retry(pick) => game::retry(&pick).map(|result| {
            print(result.get());
            true
        }),
        Command::Scenario(pick, request) => scenario::run(&pick, request).map(|report| {
            print(&report.to_string());
            report["state"] == "ready"
        }),
        Command::Wait(pick, timeout) => runs::wait(&pick, timeout).map(|told| {
            print(&told.to_string());
            true
        }),
        Command::Rebuild {
            pick,
            timeout,
            fresh,
            discard,
        } => runs::rebuild(&pick, timeout, fresh, discard).map(|told| {
            print(&told.to_string());
            true
        }),
        Command::Hold {
            pick,
            timeout,
            release,
        } => runs::hold(&pick, release, timeout).map(|told| {
            print(&told.to_string());
            true
        }),
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(failure) => {
            report(&failure);
            ExitCode::FAILURE
        }
    }
}

/// Prints `line`, and ignores a closed stdout, such as under `| head`.
fn print(line: &str) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stdout, as when piped into head, leaves nowhere to print"
    )]
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

fn report(failure: &Failure) {
    let error = json!({"error": failure});
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stderr leaves nowhere to report to"
    )]
    let _ = writeln!(std::io::stderr().lock(), "{error}");
}

fn warn(code: Code, message: &str, path: &Path) {
    let code = code.as_str();
    let warning = json!({"warning": {"code": code, "message": message, "path": path}});
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stderr leaves nowhere to report to"
    )]
    let _ = writeln!(std::io::stderr().lock(), "{warning}");
}
