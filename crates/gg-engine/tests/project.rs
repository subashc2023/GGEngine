//! A game whose project's manifest doesn't read ends as its run starts.
//!
//! It ends with status 1 and the manifest's error last in its log. It ends before any renderer
//! starts, so the test needs no GPU.
//!
//! It runs in a process of its own, because a process starts the log once.

use std::fs;
use std::path::Path;
use std::process::ExitCode;

use gg_engine::App;

#[path = "support/logs.rs"]
mod run_log;

#[test]
fn a_project_whose_manifest_doesnt_read_ends_the_run_as_it_starts() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bad-project");
    fs::create_dir_all(&dir).expect("a directory");
    fs::write(dir.join("project.ron"), "(\n    game: \"bad\",\n)\n").expect("written");
    let app = App::new("Bad Project").project(&dir);
    let status = gg_engine::run_with(app, ["--headless", "--frames", "1"]);
    assert_eq!(status, ExitCode::FAILURE);
    let logs = gg_engine::log_dir("Bad Project");
    // A build without `dev` reads no manifest. It runs from the game's package, which isn't there.
    let code = if cfg!(feature = "dev") {
        "project.bad"
    } else {
        "engine.no_package"
    };
    run_log::assert_ends_in_error(&logs, "", code);
}
