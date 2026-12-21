//! The editor of the project it starts in, or else of the project its [`hub`] picks.
//!
//! [`game`] describes the editor. It takes the flags every app shares, and [`RELEASE_GAME`].

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

mod assets;
mod camera;
/// The codes of the editor's log events.
mod codes;
mod debugger;
mod file;
mod game;
mod handles;
mod hub;
mod overlay;
mod paint;
mod scenes;
mod shortcuts;
mod sound;
mod thumbnails;
mod view;
mod viewport;

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::thread;

use gg_engine::App;

/// The editor's own flag, described in [`USAGE`]. It changes only the game's build.
const RELEASE_GAME: &str = "--release-game";

/// What `--help` adds, after the flags every app shares.
const USAGE: &str = "
Editor options:
  --release-game    Build and run the project's game optimized, under `gg run --release`:
                    as fast as a player's, without Vulkan validation, each edit to its code
                    restarting it rather than patching it
";

fn main() -> ExitCode {
    let (release_game, args) = own_flags(std::env::args_os().skip(1));
    let help = args.iter().any(|arg| arg == "-h" || arg == "--help");
    let status = gg_engine::run_with(app(release_game), args);
    if help && status == ExitCode::SUCCESS {
        print!("{USAGE}");
    }
    status
}

/// Returns whether `args` give [`RELEASE_GAME`], and the other arguments, in order, for the engine.
/// `args` start after the program's name.
fn own_flags(args: impl IntoIterator<Item = OsString>) -> (bool, Vec<OsString>) {
    let (own, rest): (Vec<_>, Vec<_>) = args.into_iter().partition(|arg| arg == RELEASE_GAME);
    (!own.is_empty(), rest)
}

/// The editor of the project it's started in, if any.
///
/// Its hub finds projects in the engine's workspace. The workspace is where the editor runs, or
/// where its executable is.
fn app(release_game: bool) -> App {
    let dir = std::env::current_dir().ok();
    let exe = std::env::current_exe().ok();
    let workspace = hub::workspace(dir.as_deref(), exe.as_deref());
    let project = dir.and_then(|dir| gg_api::Project::find(&dir));
    game::app(project, workspace, release_game)
}

/// The engine's checkout, two folders above the editor.
fn engine() -> &'static Path {
    let editor = Path::new(env!("CARGO_MANIFEST_DIR"));
    (editor.ancestors().nth(2)).expect("the editor is at apps/editor in the engine")
}

/// A cargo command that runs the [`engine`]'s gg by its manifest, in `dir`.
///
/// `dir`'s cargo config and toolchain apply. gg's arguments follow. The command is `cargo gg`,
/// which no alias gives in a game's own workspace. The cargo is the one `CARGO` names, else the
/// one on the `PATH`. Cargo sets `CARGO` for what it runs.
fn gg(dir: &Path) -> Command {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command.args(["run", "--quiet", "--manifest-path"]);
    command.arg(engine().join("tools").join("gg").join("Cargo.toml"));
    command.arg("--").current_dir(dir);
    command
}

/// Whether `name` fits Linux's 15-byte ASCII thread-name limit.
const fn valid_thread_name(name: &str) -> bool {
    name.len() <= 15 && name.is_ascii()
}

/// Spawns an OS thread named `name`, within Linux's 15-byte ASCII limit.
///
/// # Panics
/// - If `name` exceeds 15 bytes or contains non-ASCII characters in debug builds.
/// - If the OS fails to spawn the thread.
pub(crate) fn spawn_named<F, T>(name: &str, f: F) -> thread::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    debug_assert!(
        valid_thread_name(name),
        "thread name {name:?} exceeds Linux's 15-byte ASCII limit"
    );
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(f)
        .unwrap_or_else(|error| panic!("spawn {name} thread: {error}"))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::sync::mpsc;
    use std::time::Duration;

    use gg_engine::math::DVec2;
    use gg_engine::{Viewport, egui};

    use crate::camera::Screen;
    use crate::handles::Reading;

    /// Hold the scanner at its repaint request so it can't finish the next scan until after drop.
    pub(crate) fn drop_during_scan<P>(mut panel: P, scan: impl Fn(&mut P, Option<egui::Context>)) {
        const TIMEOUT: Duration = Duration::from_secs(5);
        let ctx = egui::Context::default();
        let (started, waiting) = mpsc::channel();
        ctx.set_request_repaint_callback(move |_| {
            let (resume, paused) = mpsc::channel();
            if started.send(resume).is_ok() {
                // Let even a blocking drop finish so the test can report the failure.
                let _ = paused.recv_timeout(TIMEOUT);
            }
        });
        scan(&mut panel, Some(ctx));
        let resume = waiting
            .recv_timeout(TIMEOUT)
            .expect("scanner requested a repaint");
        scan(&mut panel, None);
        drop(panel);
        resume
            .send(())
            .expect("dropping the panel waited for the scanner");
    }

    /// `--release-game` comes off the arguments wherever it is; the rest go to the engine as given.
    #[test]
    fn the_editor_takes_its_own_flag_and_leaves_the_engine_the_rest() {
        let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        let given = args(&["--max-fps", "60", "--release-game", "--gpu=nvidia"]);
        assert_eq!(
            super::own_flags(given),
            (true, args(&["--max-fps", "60", "--gpu=nvidia"]))
        );
        let given = args(&["--max-fps", "60"]);
        assert_eq!(super::own_flags(given.clone()), (false, given));
    }

    /// gg runs in the directory given, from the engine's gg manifest, wherever the directory is.
    #[test]
    fn gg_runs_from_the_engines_manifest_in_the_directory_given() {
        let dir = std::env::temp_dir();
        let gg = super::gg(&dir);
        let args: Vec<_> = gg.get_args().collect();
        assert_eq!(args[..3], ["run", "--quiet", "--manifest-path"]);
        assert_eq!(args[4..], ["--"]);
        let manifest = std::fs::read_to_string(args[3]).expect("gg's manifest reads");
        assert_eq!(manifest.lines().nth(1), Some("name = \"gg\""), "{manifest}");
        assert_eq!(gg.get_current_dir(), Some(dir.as_path()));
    }

    /// `spawn_named` names the thread it starts, and `valid_thread_name` enforces Linux's 15-byte
    /// ASCII limit.
    #[test]
    fn spawn_named_sets_the_threads_name() {
        assert!(super::valid_thread_name("gg-ed-123456789"));
        assert!(!super::valid_thread_name("gg-ed-1234567890"));
        assert!(!super::valid_thread_name("gg-ed-é"));
        let observed = super::spawn_named("gg-ed-test", || {
            std::thread::current().name().map(str::to_owned)
        })
        .join()
        .expect("named thread finished");
        assert_eq!(observed.as_deref(), Some("gg-ed-test"));
    }

    /// A view offset from the window's top left, at [`SCALE`] pixels per point.
    ///
    /// The editor's starting camera shows 10 units of height. The origin is at the view's middle
    /// (500, 350), and a unit is 60 pixels across.
    pub(crate) const VIEW: Viewport = Viewport {
        origin: [100, 50],
        size: [800, 600],
    };
    pub(crate) const SCALE: f32 = 1.5;

    /// [`VIEW`] as the editor reads the window, the cursor at pixel `at`, no modifier held.
    pub(crate) fn reading(at: impl Into<DVec2>) -> Reading {
        Reading {
            screen: Screen {
                view: Some(VIEW),
                scale: SCALE,
                alt: false,
            },
            command: false,
            shift: false,
            cursor: Some(at.into().to_array()),
        }
    }

    /// A reading's answer at pixel `at` of an 800 by 600 view.
    ///
    /// It holds a material's light as shown, on entity Crate. It has depth but no distance, like an
    /// orthographic view's answer.
    pub(crate) fn pixel(at: [f64; 2]) -> gg_api::pixel::Pixel {
        gg_api::pixel::Pixel {
            source: None,
            at,
            size: [800, 600],
            ticks: 9,
            base_color: Some([0.5, 0.25, 1.0]),
            normal: Some([0.0, 0.0, 1.0]),
            vertex_normal: Some([0.0, 0.0, 1.0]),
            metallic: Some(0.25),
            roughness: Some(0.75),
            occlusion: Some(1.0),
            emissive: Some([0.0; 3]),
            specular_color: Some([0.155, 0.0925, 0.28]),
            direct_light: Some([12, 30, 40]),
            sky_light: Some([1, 2, 3]),
            reflection: Some([0, 0, 0]),
            diffuse_light: Some([10, 25, 35]),
            specular_light: Some([4, 6, 8]),
            shown: Some([20, 40, 60]),
            depth: Some(1.0 / 4096.0),
            distance: None,
            entity: gg_api::Picked {
                id: Some("2b7e151628aed2a6".to_owned()),
                name: Some("Crate".to_owned()),
                parent: None,
                parent_name: None,
            },
            quantized: String::new(),
        }
    }
}
