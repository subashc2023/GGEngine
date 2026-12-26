//! The harness that gg-gpu's and gg-renderer's GPU tests share. It is hidden because no game uses
//! it.
//!
//! Each crate runs its tests in one process with a main of its own. It [`begin`]s before any
//! thread exists. Then it runs the tests one after another through [`Tests`]. It runs the tests
//! whose names contain a non-flag argument, like libtest picks them, or all of them without one.
//! `--shard <index>/<count>` runs one slice of those matched tests. Of libtest's flags, `--list`,
//! `--skip`, `--exact` and `--ignored` do as there, those that say how to run or print change
//! nothing, and any other flag is refused. Tests may share an [`instance`]. `GG_SKIP_GPU_TESTS`
//! makes every picked test ignored, as CI's runners without a GPU set it. On a Mac, the first test
//! picked waits for other processes' [turns](gg_core::gpu_turn) on the GPU.

use std::cell::RefCell;
use std::fmt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gg_core::gpu_turn::GpuTurn;

use crate::wait::Watch;
use crate::{Device, Frames, Instance, InstanceDesc, Validation};

/// The instance [`instance`] gives, made by its first call. [`Tests::finish`] destroys it.
static SHARED: Mutex<Option<Arc<Instance>>> = Mutex::new(None);

thread_local! {
    /// The reason the running test asked [`Tests::run`] to count it as ignored.
    static SKIPPED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Marks the running test as ignored for `reason`.
///
/// [`Tests::run`] counts the test as ignored instead of passed when it finishes without panicking.
/// Validation still runs on the shared [`instance`], so a panic or validation error still fails
/// the test.
pub fn skip(reason: impl fmt::Display) {
    SKIPPED.with(|slot| *slot.borrow_mut() = Some(reason.to_string()));
}

/// Readies a run of `name`'s GPU tests, logging into `dir`, and returns the JSON log's path.
///
/// # Safety
///
/// No other thread may exist yet, because it sets the environment.
///
/// # Panics
///
/// - With gg-core's `tracy` feature, because that starts Tracy's thread before main.
/// - If the JSON log can't be made.
pub unsafe fn begin(name: &str, dir: &Path) -> PathBuf {
    if gg_core::profile::ENABLED {
        panic!(
            "the GPU tests set the environment before any other thread exists, and Tracy's start \
             before main; run them without the tracy feature"
        );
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
        // As games run.
        if let Some((variable, value)) = crate::QUICK_LOADS
            && std::env::var_os(variable).is_none()
        {
            std::env::set_var(variable, value);
        }
        if std::env::var_os("RUST_LOG").is_none() {
            std::env::set_var("RUST_LOG", "warn,gg_gpu::vulkan::general=error");
        }
    }
    crate::kernels::CHECKED.store(true, Ordering::Relaxed);
    gg_core::log::init(name, Some(dir), true).expect("the tests read the JSON log")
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
    /// `--skip`'s: a test whose name contains one doesn't run.
    skips: Vec<String>,
    /// Whether names must be a filter whole, not contain it (`--exact`).
    exact: bool,
    /// Whether picked tests are listed instead of run (`--list`).
    lists: bool,
    /// Whether only tests marked ignored run (`--ignored`), of which there are none.
    only_ignored: bool,
    shard_index: usize,
    shard_count: usize,
    /// How many tests have matched `filters` so far, for sharding.
    matched: usize,
    /// Whether picked tests are ignored instead of run, as `GG_SKIP_GPU_TESTS` asks.
    skip: bool,
    passed: usize,
    failed: usize,
    ignored: usize,
    /// Whether the GPU's turn is still to be taken, by the first test picked.
    waits: bool,
    /// Held from then until the run ends.
    turn: Option<GpuTurn>,
}

impl Tests {
    /// Reads test filters and `--shard <index>/<count>` from the process's arguments, and
    /// `GG_SKIP_GPU_TESTS` from the environment.
    ///
    /// # Panics
    ///
    /// - If `--shard` has no value, or its value isn't `<index>/<count>` with `index < count`.
    /// - If a flag isn't one of those the [module](self) says.
    pub fn from_args() -> Self {
        let mut tests = Self::from_iter(std::env::args().skip(1));
        // CI runners without a GPU or a Vulkan driver set this: Windows' and macOS's. Linux CI runs
        // the tests on lavapipe instead.
        tests.skip = std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty());
        if tests.skip && !tests.lists {
            println!("GPU tests skipped: GG_SKIP_GPU_TESTS is set");
        }
        tests.waits = !tests.skips();
        tests
    }

    /// Waits for the GPU's turn, unless the run has it.
    ///
    /// Not before a test is picked: a run for a crate's other tests picks none of these, and would
    /// wait minutes for nothing.
    fn take_turn(&mut self) {
        if std::mem::take(&mut self.waits) {
            let turn = GpuTurn::take(|| println!("waiting for another process's turn on the GPU"));
            self.turn = Some(turn.expect("the GPU's turn"));
        }
    }

    /// Whether picked tests are ignored or listed instead of run, as `GG_SKIP_GPU_TESTS` and
    /// `--list` ask.
    ///
    /// A main checks it before it asks the GPU anything outside [`Tests::run`]: the runners that
    /// skip have no Vulkan driver, so [`instance`] panics there. So a list lacks the tests whose
    /// names the GPU's answers decide.
    pub fn skips(&self) -> bool {
        self.skip || self.lists
    }

    fn from_iter<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let (mut filters, mut skips) = (Vec::new(), Vec::new());
        let (mut exact, mut lists) = (false, false);
        let (mut only_ignored, mut all) = (false, false);
        let mut shard_index = 0;
        let mut shard_count = 1;
        let mut args = args.into_iter().map(|arg| arg.as_ref().to_owned());
        while let Some(arg) = args.next() {
            if !arg.starts_with('-') {
                filters.push(arg);
                continue;
            }
            let (flag, given) = match arg.split_once('=') {
                Some((flag, given)) => (flag, Some(given.to_owned())),
                None => (arg.as_str(), None),
            };
            match flag {
                "--shard" => {
                    let value = given.or_else(|| args.next()).unwrap_or_else(|| {
                        panic!("--shard takes <index>/<count>, such as 0/4");
                    });
                    (shard_index, shard_count) = parse_shard(&value);
                }
                "--skip" => skips.extend(given.or_else(|| args.next())),
                "--exact" => exact = true,
                "--list" => lists = true,
                "--ignored" => only_ignored = true,
                "--include-ignored" => all = true,
                "--test-threads" | "--logfile" | "--format" | "--color" | "-Z" => {
                    if given.is_none() {
                        args.next();
                    }
                }
                "--nocapture" | "--no-capture" | "--show-output" | "-q" | "--quiet" => {}
                _ => {
                    panic!("GPU tests take no {arg:?}: `--list` lists them, and a name picks some")
                }
            }
        }
        Self {
            filters,
            skips,
            exact,
            lists,
            only_ignored: only_ignored && !all,
            shard_index,
            shard_count,
            matched: 0,
            skip: false,
            passed: 0,
            failed: 0,
            ignored: 0,
            waits: false,
            turn: None,
        }
    }

    fn matches(&self, name: &str) -> bool {
        let named = |filter: &String| match self.exact {
            true => name == filter,
            false => name.contains(filter.as_str()),
        };
        !self.only_ignored
            && (self.filters.is_empty() || self.filters.iter().any(named))
            && !self.skips.iter().any(named)
    }

    /// Whether the test filters match any name in `names`, without advancing sharding.
    ///
    /// It uses the same rule as [`Tests::run`]. Callers can check this before building shared setup
    /// for a group of tests, so `true` comes once the run has the GPU's turn.
    ///
    /// # Panics
    ///
    /// - If the GPU's turn can't be taken.
    pub fn matches_any(&mut self, names: &[&str]) -> bool {
        let any = names.iter().any(|name| self.matches(name));
        if any {
            self.take_turn();
        }
        any
    }

    fn pick(&mut self, name: &str) -> bool {
        if !self.matches(name) {
            return false;
        }
        let current = self.matched;
        self.matched += 1;
        current % self.shard_count == self.shard_index
    }

    /// Records `name` as ignored for `reason` if the filters and shard pick it.
    ///
    /// Matched tests count toward sharding just as in [`Tests::run`], so shards stay aligned
    /// whether a test runs or skips.
    pub fn skip(&mut self, name: &str, reason: &str) {
        if !self.pick(name) {
            return;
        }
        if self.lists {
            println!("{name}: test");
            return;
        }
        self.ignored += 1;
        println!("test {name} ... ignored, {reason}");
    }

    /// Runs `test` if the filters and shard pick it, and prints how it went.
    ///
    /// A failing test stops there and the log shows its panic, but later tests still run. A test
    /// also fails if validation reports anything through the shared [`instance`] while it runs. A
    /// test that calls [`skip`] and finishes cleanly counts as ignored.
    ///
    /// # Panics
    ///
    /// - If the GPU's turn can't be taken.
    pub fn run(&mut self, name: &str, test: impl FnOnce()) {
        if !self.pick(name) {
            return;
        }
        if self.lists {
            println!("{name}: test");
            return;
        }
        if self.skip {
            self.ignored += 1;
            println!("test {name} ... ignored");
            return;
        }
        self.take_turn();
        if let Some(validation) = shared_validation() {
            validation.reset();
        }
        SKIPPED.with(|slot| *slot.borrow_mut() = None);
        let tested = panic::catch_unwind(AssertUnwindSafe(|| {
            test();
            if let Some(validation) = shared_validation() {
                check(&validation);
            }
        }));
        let skipped = SKIPPED.with(|slot| slot.borrow_mut().take());
        if tested.is_err() {
            self.failed += 1;
            println!("test {name} ... FAILED");
        } else if let Some(reason) = skipped {
            self.ignored += 1;
            println!("test {name} ... ignored, {reason}");
        } else {
            self.passed += 1;
            println!("test {name} ... ok");
        }
    }

    /// Destroys the shared [`instance`] and prints how many tests passed, failed and were ignored.
    ///
    /// Fails the run if any test failed, or if validation reported anything as the instance was
    /// destroyed.
    pub fn finish(self) -> ExitCode {
        if self.lists {
            println!("others may be named by what the GPU answers, and aren't listed");
            return ExitCode::SUCCESS;
        }
        // The turn is held until the instance is gone.
        let Self {
            passed,
            failed,
            ignored,
            turn: _turn,
            ..
        } = self;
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
        println!("test result: {passed} passed; {failed} failed; {ignored} ignored");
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

/// Waits for `frames`' last frame, warning `gpu.slow_wait` after each `slice` in place of the
/// engine's.
pub fn settle_slowly(frames: &mut Frames, slice: Duration) -> gg_core::Result<()> {
    frames.settle_by(slice)
}

fn parse_shard(value: &str) -> (usize, usize) {
    let parsed = value.split_once('/').and_then(|(index, count)| {
        let index: usize = index.parse().ok()?;
        let count: usize = count.parse().ok()?;
        (index < count).then_some((index, count))
    });
    parsed.unwrap_or_else(|| {
        panic!(
            "bad --shard {value:?}: expected <index>/<count> with 0 <= index < count, such as 0/4"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shard_parses_both_forms_and_leaves_filters_clean() {
        let plain = Tests::from_iter(std::iter::empty::<&str>());
        assert!(plain.filters.is_empty());
        assert_eq!((plain.shard_index, plain.shard_count), (0, 1));

        let split = Tests::from_iter(["--shard", "1/4"]);
        assert!(split.filters.is_empty());
        assert_eq!((split.shard_index, split.shard_count), (1, 4));

        let joined = Tests::from_iter([
            "--shard=2/4",
            "picks",
            "--test-threads",
            "1",
            "--nocapture",
            "shadows",
        ]);
        assert_eq!(joined.filters, ["picks", "shadows"]);
        assert_eq!((joined.shard_index, joined.shard_count), (2, 4));
    }

    /// A flag that asks for fewer tests never runs them all: each does as in libtest, or is refused.
    #[test]
    fn flags_pick_or_are_refused() {
        let ran = |args: &[&str]| {
            let mut tests = Tests::from_iter(args);
            let mut ran = Vec::new();
            for name in ["picks", "picks_answer", "lit"] {
                tests.run(name, || ran.push(name));
            }
            ran
        };
        assert_eq!(ran(&["--exact", "picks"]), ["picks"]);
        assert_eq!(ran(&["--skip", "picks"]), ["lit"]);
        assert_eq!(ran(&["picks", "--skip=answer"]), ["picks"]);
        for args in [&["--ignored"][..], &["--list"]] {
            assert!(ran(args).is_empty(), "{args:?}");
        }
        assert_eq!(ran(&["--ignored", "--include-ignored"]).len(), 3);
        for flag in ["--lst", "--help", "-l", "--test"] {
            let refused = panic::catch_unwind(|| Tests::from_iter([flag]));
            assert!(refused.is_err(), "{flag} was taken");
        }
    }

    #[test]
    fn malformed_shard_panics() {
        let bad: &[&[&str]] = &[
            &["--shard"],
            &["--shard", ""],
            &["--shard", "0"],
            &["--shard", "0/0"],
            &["--shard", "4/4"],
            &["--shard=5/4"],
            &["--shard=-1/4"],
            &["--shard=a/4"],
            &["--shard=0/b"],
            &["--shard=0/4/1"],
        ];
        for &args in bad {
            let result = panic::catch_unwind(|| Tests::from_iter(args));
            assert!(result.is_err(), "{args:?} did not panic");
        }
    }

    #[test]
    fn skipping_ignores_each_picked_test_without_running_it() {
        let mut tests = Tests::from_iter(["picks", "--shard", "0/2"]);
        tests.skip = true;
        for name in ["picks_a", "lit", "picks_b", "picks_c"] {
            tests.run(name, || panic!("{name} ran"));
        }
        assert_eq!((tests.passed, tests.failed, tests.ignored), (0, 0, 2));
    }

    #[test]
    fn tests_skip_respects_filters_and_sharding() {
        let mut shard0 = Tests::from_iter(["mesh", "--shard", "0/2"]);
        let mut ran0 = Vec::new();
        shard0.skip("mesh_a", "no mesh shaders");
        shard0.skip("other", "filtered out");
        shard0.run("mesh_b", || ran0.push("mesh_b"));
        shard0.skip("mesh_c", "no mesh shaders");
        shard0.run("mesh_d", || ran0.push("mesh_d"));
        assert_eq!(ran0, Vec::<&str>::new());
        assert_eq!((shard0.passed, shard0.failed, shard0.ignored), (0, 0, 2));

        let mut shard1 = Tests::from_iter(["mesh", "--shard", "1/2"]);
        let mut ran1 = Vec::new();
        shard1.skip("mesh_a", "no mesh shaders");
        shard1.skip("other", "filtered out");
        shard1.run("mesh_b", || ran1.push("mesh_b"));
        shard1.skip("mesh_c", "no mesh shaders");
        shard1.run("mesh_d", || ran1.push("mesh_d"));
        assert_eq!(ran1, ["mesh_b", "mesh_d"]);
        assert_eq!((shard1.passed, shard1.failed, shard1.ignored), (2, 0, 0));
    }

    #[test]
    fn skip_inside_run_ignores_and_resets_for_next_test() {
        let mut tests = Tests::from_iter(std::iter::empty::<&str>());
        skip("stale skip before run");
        tests.run("before", || {});
        tests.run("skipped", || skip("no ray queries"));
        tests.run("after", || {});
        assert_eq!((tests.passed, tests.failed, tests.ignored), (2, 0, 1));
    }

    #[test]
    fn panic_after_skip_still_counts_as_failed() {
        let mut tests = Tests::from_iter(std::iter::empty::<&str>());
        tests.run("panics_after_skip", || {
            skip("no ray queries");
            panic!("validation or assertion failed");
        });
        tests.run("later_passes", || {});
        assert_eq!((tests.passed, tests.failed, tests.ignored), (1, 1, 0));
    }

    #[test]
    fn shards_partition_matched_tests_disjointly() {
        let suite = [
            "sprites_match",
            "picks_answer",
            "lit_spheres",
            "shadows_fall",
            "picks_wait",
            "models_match",
            "picks_see_through_the_grid",
            "smaa_smooths",
            "lit_spheres by meshlets",
            "models_match by meshlets",
            "picks_answer by meshlets",
            "picks_extra",
        ];

        let mut unsharded = Tests::from_iter(std::iter::empty::<&str>());
        let mut expected = Vec::new();
        for &name in &suite {
            unsharded.run(name, || expected.push(name));
        }
        assert_eq!(unsharded.passed, suite.len());

        let mut all_ran = Vec::new();
        let mut total_passed = 0;
        for index in 0..4 {
            let spec = format!("{index}/4");
            let mut shard = Tests::from_iter(["--shard", spec.as_str()]);
            let mut ran = Vec::new();
            for &name in &suite {
                shard.run(name, || ran.push(name));
            }
            assert_eq!(shard.passed, ran.len());
            assert_eq!(shard.failed, 0);
            total_passed += shard.passed;
            all_ran.extend(ran);
        }
        assert_eq!(total_passed, unsharded.passed);
        all_ran.sort_unstable();
        expected.sort_unstable();
        assert_eq!(all_ran, expected);

        // Combining `--shard` with a name filter partitions only the matching tests.
        let mut filtered_ran = Vec::new();
        let mut filtered_passed = 0;
        for index in 0..4 {
            let spec = format!("--shard={index}/4");
            let mut shard = Tests::from_iter([spec.as_str(), "picks"]);
            let mut ran = Vec::new();
            for &name in &suite {
                shard.run(name, || ran.push(name));
            }
            let expected_len = 1 + usize::from(index == 0);
            assert_eq!(ran.len(), expected_len, "shard {index}: {ran:?}");
            filtered_passed += shard.passed;
            filtered_ran.extend(ran);
        }
        assert_eq!(filtered_passed, 5);
        assert_eq!(
            filtered_ran,
            [
                "picks_answer",
                "picks_extra",
                "picks_wait",
                "picks_see_through_the_grid",
                "picks_answer by meshlets",
            ]
        );
    }

    #[test]
    fn matches_any_follows_filters_without_advancing_shards() {
        let mut unfiltered = Tests::from_iter(std::iter::empty::<&str>());
        assert!(unfiltered.matches_any(&["lit_spheres", "picks_answer"]));

        let mut filtered = Tests::from_iter(["--shard", "0/2", "picks", "shadows"]);
        assert!(filtered.matches_any(&["lit_spheres", "picks_answer"]));
        assert!(filtered.matches_any(&["shadows_fall"]));
        assert!(!filtered.matches_any(&["lit_spheres", "models_match"]));
        assert!(!filtered.matches_any(&[]));
        assert_eq!(filtered.matched, 0);

        let mut ran = Vec::new();
        filtered.run("picks_a", || ran.push("picks_a"));
        assert_eq!(filtered.matched, 1);
        assert!(filtered.matches_any(&["picks_b", "shadows_fall"]));
        assert_eq!(filtered.matched, 1);
        filtered.run("shadows_fall", || ran.push("shadows_fall"));
        filtered.run("picks_b", || ran.push("picks_b"));
        assert_eq!(filtered.matched, 3);
        assert_eq!(ran, ["picks_a", "picks_b"]);
    }
}
