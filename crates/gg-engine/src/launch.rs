//! The game's start from its launcher ([`FrontEnd::launcher`](crate::FrontEnd::launcher)).
//!
//! The launcher is a run of the game's own executable that loads nothing of the game
//! ([`App::launches`](crate::App::launches)). As its player chooses Play, the run ends, then starts
//! the executable again with its arguments and `--launched`, and waits for it.

use std::ffi::OsString;
use std::process::{Command, ExitCode};

use gg_core::{Error, Result};
use tracing::info;

use crate::codes;

/// Starts the game with `args`, the launcher's own arguments, and `--launched`, and waits for it
/// to end. Returns its exit code.
///
/// The game inherits the console, so a development build's log goes on in the same terminal. A
/// terminal, a script or a store that started the launcher sees one run, ending with the game's
/// code.
///
/// # Errors
///
/// - `engine.launch`: the executable can't be found or started.
pub(crate) fn play(args: Vec<OsString>) -> Result<ExitCode> {
    let cant = |error| Error::new(codes::ENGINE_LAUNCH, "can't start the game").with_source(error);
    let exe = std::env::current_exe().map_err(cant)?;
    info!(exe = %exe.display(), "Starting the game from its launcher");
    let status = Command::new(&exe)
        .args(args)
        .arg("--launched")
        .status()
        .map_err(cant)?;
    info!(exit = status.code(), "The game ended");
    Ok(exit_code(status.code()))
}

/// The exit code a process ended with as one of ours. A crash's on Windows, past 255, or a Unix
/// signal's, which has none, is 1.
fn exit_code(code: Option<i32>) -> ExitCode {
    match code.and_then(|code| u8::try_from(code).ok()) {
        Some(code) => ExitCode::from(code),
        None => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The game's code is the launcher's, and one that doesn't fit in a byte is a failure.
    #[test]
    fn the_games_exit_code_is_the_launchers() {
        assert_eq!(exit_code(Some(0)), ExitCode::SUCCESS);
        assert_eq!(exit_code(Some(2)), ExitCode::from(2));
        // STATUS_ACCESS_VIOLATION, as Windows ends a crashed process.
        assert_eq!(exit_code(Some(0xC000_0005_u32 as i32)), ExitCode::FAILURE);
        assert_eq!(exit_code(None), ExitCode::FAILURE);
    }
}
