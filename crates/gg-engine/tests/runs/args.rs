//! A run that refuses its arguments logs why, last in its log, where `gg run` reads it.
//!
//! It runs in a process of its own, because a process starts the log once.

use std::process::ExitCode;

use gg_engine::App;

use crate::run_log;

pub(super) fn run() {
    let status = gg_engine::run_with(App::new("Flagged"), ["--headless", "--frames", "many"]);
    assert_eq!(status, ExitCode::from(2));
    // Other apps' logs share the folder, and a PID can be an earlier run's.
    run_log::assert_ends_in_error(&gg_engine::log_dir("Flagged"), "flagged-", "engine.args");
}
