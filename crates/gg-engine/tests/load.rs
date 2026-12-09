//! A layer whose load fails ends the run before any layer attaches, its error last in the log.
//!
//! It needs a GPU, because the headless renderer starts first. It runs in a process of its own,
//! because a process starts the log once.

use std::process::ExitCode;

use gg_engine::{App, Context, Error, Layer};

#[path = "support/logs.rs"]
mod run_log;

gg_engine::codes! {
    /// A layer that can't load.
    TEST_UNLOADABLE = "test.unloadable";
}

/// Fails to load, so it never attaches.
struct Unloadable;

impl Layer for Unloadable {
    fn load(&mut self, _: &mut Context) -> Result<(), Error> {
        Err(Error::new(TEST_UNLOADABLE, "the layer can't load"))
    }

    fn attach(&mut self, _: &mut Context) {
        panic!("a layer attached after a load failed");
    }
}

#[test]
fn a_layer_whose_load_fails_ends_the_run_as_it_starts() {
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
        return;
    }
    let app = App::new("Unloadable").layer(Unloadable);
    let status = gg_engine::run_with(app, ["--headless", "--frames", "1"]);
    assert_eq!(status, ExitCode::FAILURE);
    // Other apps' logs share the folder, and a PID can be an earlier run's.
    run_log::assert_ends_in_error(
        &gg_engine::log_dir("Unloadable"),
        "unloadable-",
        "test.unloadable",
    );
}
