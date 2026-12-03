//! An app that runs from a game's package ends as its run starts when it has no package.
//!
//! The reference player runs from a package too. The app ends in any build, with status 1 and
//! `engine.no_package` last in its log. It ends before any renderer starts, so the test needs no
//! GPU.
//!
//! It runs in a process of its own, because a process starts the log once.

use std::process::ExitCode;

use gg_engine::App;

#[path = "support/logs.rs"]
mod run_log;

#[test]
fn an_app_that_runs_from_a_package_without_one_ends_as_it_starts() {
    let app = App::new("No Package").from_package();
    let status = gg_engine::run_with(app, ["--headless", "--frames", "1"]);
    assert_eq!(status, ExitCode::FAILURE);
    // Other apps' logs share the folder, and a PID can be an earlier run's.
    run_log::assert_ends_in_error(
        &gg_engine::log_dir("No Package"),
        "no-package-",
        "engine.no_package",
    );
}
