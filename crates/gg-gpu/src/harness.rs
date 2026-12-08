//! The harness that gg-gpu's and gg-renderer's GPU tests share. It is hidden because no game uses
//! it.
//!
//! Each crate runs its tests in one process with a main of its own. It [`begin`]s before any
//! thread exists. Then it runs the tests one after another through [`Tests`]. It runs the tests
//! whose names contain a non-flag argument, like libtest picks them, or all of them without one.
//! Tests may share an [`instance`].

use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::wait::Watch;
use crate::{Device, Instance, InstanceDesc, Validation};

/// The instance [`instance`] gives, made by its first call. [`Tests::finish`] destroys it.
static SHARED: Mutex<Option<Arc<Instance>>> = Mutex::new(None);

/// Readies a run of `name`'s GPU tests, logging into `dir`.
///
/// Returns the JSON log's path, or `None` where the tests are skipped. It prints that they are
/// skipped.
///
/// # Safety
///
/// No other thread may exist yet, because it sets the environment.
///
/// # Panics
///
/// - With gg-core's `tracy` feature, because that starts Tracy's thread before main.
/// - If the JSON log can't be made.
pub unsafe fn begin(name: &str, dir: &Path) -> Option<PathBuf> {
    if gg_core::profile::ENABLED {
        panic!(
            "the GPU tests set the environment before any other thread exists, and Tracy's start \
             before main; run them without the tracy feature"
        );
    }
    // CI runners without a GPU or a Vulkan driver set this: Windows' and macOS's. Linux CI runs
    // the tests on lavapipe instead.
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("GPU tests skipped: GG_SKIP_GPU_TESTS is set");
        return None;
    }
    // The tests disable implicit layers. Overlays such as Steam's and OBS's load into every
    // instance as implicit layers and can add validation errors of their own. Apps keep implicit
    // layers, since RenderDoc's capture layer is one. The loader warns about each one left out
    // here. Unless `RUST_LOG` is set, only warnings and errors are logged, and only errors of the
    // loader's and other layers' messages. So a passing run's output is its test results, not what
    // each instance, device and pipeline logs as it's made.
    // SAFETY: the caller guarantees that no other thread exists yet to read the environment.
    unsafe {
        std::env::set_var("VK_LOADER_LAYERS_DISABLE", "~implicit~");
        if std::env::var_os("RUST_LOG").is_none() {
            std::env::set_var("RUST_LOG", "warn,gg_gpu::vulkan::general=error");
        }
    }
    Some(gg_core::log::init(name, Some(dir), true).expect("the tests read the JSON log"))
}

/// An instance under validation for the tests to share.
///
/// Making one per renderer took over a quarter of gg-renderer's GPU tests' time on an RTX 4090.
/// [`Tests::run`] counts what validation reports through it against the running test.
///
/// # Panics
///
/// - If the instance can't be made, or doesn't validate the way [`assert_validating`] asks.
pub fn instance() -> Arc<Instance> {
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    let instance = shared.get_or_insert_with(|| {
        let instance = Instance::new(&InstanceDesc {
            app_name: "GPU tests",
            validation: true,
            windows: false,
        })
        .expect("a Vulkan instance");
        assert_validating(&instance.validation());
        instance
    });
    Arc::clone(instance)
}

/// What validation reports through the shared [`instance`], once made.
fn shared_validation() -> Option<Validation> {
    let shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    shared.as_ref().map(|instance| instance.validation())
}

/// Runs the tests the arguments pick, one after another, and counts how they go.
pub struct Tests {
    /// The arguments that aren't libtest's flags or their values.
    ///
    /// A test runs if its name contains one, or if there are none.
    filters: Vec<String>,
    passed: usize,
    failed: usize,
}

impl Tests {
    pub fn from_args() -> Self {
        let mut filters = Vec::new();
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let takes_value = matches!(
                arg.as_str(),
                "--test-threads"
                    | "--skip"
                    | "--logfile"
                    | "--format"
                    | "--color"
                    | "--shuffle-seed"
                    | "-Z"
            );
            if takes_value {
                args.next();
            } else if !arg.starts_with('-') {
                filters.push(arg);
            }
        }
        Self {
            filters,
            passed: 0,
            failed: 0,
        }
    }

    /// Runs `test` if the filters pick it, and prints whether it passed.
    ///
    /// A failing test stops there and the log shows its panic, but later tests still run. A test
    /// also fails if validation reports anything through the shared [`instance`] while it runs.
    pub fn run(&mut self, name: &str, test: impl FnOnce()) {
        let picked = self.filters.is_empty()
            || (self.filters.iter()).any(|filter| name.contains(filter.as_str()));
        if !picked {
            return;
        }
        if let Some(validation) = shared_validation() {
            validation.reset();
        }
        let tested = panic::catch_unwind(AssertUnwindSafe(|| {
            test();
            if let Some(validation) = shared_validation() {
                check(&validation);
            }
        }));
        if tested.is_ok() {
            self.passed += 1;
            println!("test {name} ... ok");
        } else {
            self.failed += 1;
            println!("test {name} ... FAILED");
        }
    }

    /// Destroys the shared [`instance`] and prints how many tests passed and failed.
    ///
    /// Fails the run if any test failed, or if validation reported anything as the instance was
    /// destroyed.
    pub fn finish(self) -> ExitCode {
        let Self { passed, failed, .. } = self;
        let shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner).take();
        let destroyed_cleanly = shared.is_none_or(|instance| {
            let validation = instance.validation();
            validation.reset();
            drop(instance);
            validation.messages() == 0
        });
        if !destroyed_cleanly {
            println!(
                "validation reported problems as the shared instance was destroyed; the log above \
                 says what"
            );
        }
        println!("test result: {passed} passed; {failed} failed");
        if failed == 0 && destroyed_cleanly {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
}

/// Asserts that `validation` is on, including synchronization validation, as GPU tests run.
#[track_caller]
pub fn assert_validating(validation: &Validation) {
    assert!(
        validation.enabled(),
        "GPU tests run under validation; install the Vulkan SDK's validation layer (on macOS, \
         `cargo gg setup`)"
    );
    assert!(
        validation.synchronization(),
        "GPU tests run under synchronization validation; install a newer Vulkan SDK, whose \
         validation layer takes VK_EXT_layer_settings"
    );
}

/// Checks that validation reported nothing, once what it validated has been dropped.
///
/// Through the shared [`instance`], it checks that nothing was reported since the test began.
#[track_caller]
pub fn check(validation: &Validation) {
    assert_eq!(
        validation.messages(),
        0,
        "validation reported problems; the log above says what"
    );
}

/// Lowers the most bytes `device` makes a buffer of to `bytes`.
///
/// The device then acts as a GPU whose `maxBufferSize` or `maxMemoryAllocationSize` is that small.
/// Real limits are at least 1 GiB, past what a test can cheaply fill.
pub fn limit_buffers(device: &Device, bytes: u64) {
    device.limit_buffers(bytes);
}

/// Has `device`'s later buffers, and memory for a frame's images, fail with `gpu.out_of_memory`
/// past `headroom` bytes more than its allocations hold now.
///
/// The device then acts as a GPU whose memory runs out there. Real memory runs out past what a
/// test can cheaply fill.
pub fn limit_memory(device: &Device, headroom: u64) {
    device.allocator().limit(headroom);
}

/// Waits for a signal that never comes, as a hung GPU without a watchdog leaves a wait.
///
/// The wait warns `gpu.slow_wait` after each `slice`, and fails with `gpu.hang` past `deadline`,
/// in place of the engine's. The device is then hung.
pub fn miss_a_signal(device: &Device, slice: Duration, deadline: Duration) -> gg_core::Result<()> {
    device.miss_a_signal(Watch::new(slice, Some(deadline)))
}
