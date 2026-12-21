//! A server whose tick never returns ends its process, `engine.hung` last in its log.
//!
//! A server needs no GPU. The test runs itself again as the server, because the server ends its
//! process.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gg_engine::{App, Context, Error, Grant, Layer, Mods, Ticks};

use crate::run_log;

/// The server's folder of mods. Only the test's rerun has it set.
const RUN: &str = "GG_HUNG_TEST_MODS";

/// Loads the run's mods, then hangs in its third tick.
#[derive(Default)]
struct Hangs {
    mods: Option<Mods>,
}

impl Layer for Hangs {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        self.mods = Some(Mods::load(cx, Grant::default()));
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::each(|_, tick| {
            if tick.number == 2 {
                loop {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }))
    }
}

pub(super) fn run() {
    if let Some(mods) = std::env::var_os(RUN) {
        let app = App::new("Hung").hang_limit(1).layer(Hangs::default());
        let args = ["--serve", "127.0.0.1:0", "--mods"].map(Into::into);
        gg_engine::run_with(app, args.into_iter().chain([mods]));
        unreachable!("the run never ends by itself");
    }
    let mods = Path::new(env!("CARGO_TARGET_TMPDIR")).join("hung-mods");
    let idle = mods.join("idle");
    std::fs::create_dir_all(&idle).expect("a directory");
    let manifest = r#"(name: "idle", version: "1.0.0", game: "Hung", capabilities: [])"#;
    std::fs::write(idle.join("mod.ron"), manifest).expect("written");
    let mut run = Command::new(std::env::current_exe().expect("the test's path"))
        .env(RUN, &mods)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("a run of the test");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = run.try_wait().expect("the run's status") {
            break status;
        }
        if started.elapsed() > Duration::from_secs(60) {
            let _ = run.kill();
            let _ = run.wait();
            panic!("the run still hangs after a minute");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(1));
    let dir = gg_engine::log_dir("Hung");
    let last = run_log::assert_process_ends_in_error(&dir, "hung-", run.id(), "engine.hung");
    assert_eq!(last["region"], "tick", "{last}");
    assert_eq!(last["limit_s"], 1, "{last}");
    assert_eq!(last["slow"], false, "{last}");
    assert_eq!(last["mods"], "`idle`", "{last}");
}
