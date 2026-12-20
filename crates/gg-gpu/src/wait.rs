//! Waits for the GPU in slices, so a hang ends with a code instead of hanging the run.
//!
//! A driver with a watchdog loses the device on a hang (`gpu.device_lost`). Without one, as on
//! lavapipe or after a missed signal, a wait without a timeout would never return. So each wait
//! waits a [`SLICE`] at a time:
//!
//! - It warns `gpu.slow_wait` after each slice it is still waiting.
//! - A wait for the GPU's work fails with `gpu.hang` past [`DEADLINE`]. The device is then marked
//!   hung, and drops leak what the GPU may still use instead of waiting again.
//! - A wait for a hidden or covered display only warns. A hidden window can hold its images as
//!   long as it stays hidden, such as under FIFO on Wayland.
//! - A wait for a shown display fails with `gpu.display_timeout` past [`DEADLINE`] without marking
//!   the device hung.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ash::vk;

/// How long a wait waits at a time. A wait still waiting after a slice warns.
pub(crate) const SLICE: Duration = Duration::from_secs(5);

/// How long a wait for the GPU's work waits before it fails with `gpu.hang`.
///
/// It is far past any frame's time, lavapipe's included, and past Windows' 2 s watchdog, which
/// loses the device first.
pub(crate) const DEADLINE: Duration = Duration::from_secs(60);

/// How a wait is sliced, and whether it fails past a deadline.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Watch<'a> {
    slice: Duration,
    deadline: Option<Duration>,
    /// Whether passing `deadline` marks the device hung (`gpu.hang`) rather than timing out a
    /// display wait (`gpu.display_timeout`).
    pub(crate) hangs_device: bool,
    /// Optional live visibility flag for display waits; while `false`, the deadline timer resets
    /// instead of expiring so minimizing or occluding a window mid-wait never triggers a false
    /// timeout.
    visible: Option<&'a AtomicBool>,
}

impl<'a> Watch<'a> {
    /// For the GPU's work: warns each [`SLICE`], and fails with `gpu.hang` past [`DEADLINE`].
    pub(crate) const WORK: Watch<'static> = Watch {
        slice: SLICE,
        deadline: Some(DEADLINE),
        hangs_device: true,
        visible: None,
    };

    /// The watch for a display wait: bounded by [`DEADLINE`] while `visible` is `true`, and
    /// paused/reset whenever `visible` flips `false` so hidden or occluded windows never time out.
    pub(crate) const fn display(visible: &'a AtomicBool) -> Self {
        Self {
            slice: SLICE,
            deadline: Some(DEADLINE),
            hangs_device: false,
            visible: Some(visible),
        }
    }

    /// A watch of `slice` and `deadline`, for tests.
    pub(crate) const fn new(slice: Duration, deadline: Option<Duration>) -> Watch<'static> {
        Watch {
            slice,
            deadline,
            hangs_device: deadline.is_some(),
            visible: None,
        }
    }

    /// Whether passing the deadline fails the device, so a hung device fails this wait at once.
    pub(crate) fn fails_device(self) -> bool {
        self.deadline.is_some() && self.hangs_device
    }

    /// The slice in nanoseconds, as Vulkan's timeouts take it.
    fn slice_ns(self) -> u64 {
        u64::try_from(self.slice.as_nanos()).unwrap_or(u64::MAX)
    }
}

/// How a sliced wait ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Waited {
    Done,
    /// The wait failed with this result.
    Failed(vk::Result),
    /// The deadline passed, after this long.
    Hung(Duration),
}

/// Waits through `wait` a slice at a time, as `watch` says.
///
/// `wait` takes a timeout in nanoseconds. It returns `Ok(true)` once what it waits for is done,
/// and `Ok(false)` on a timeout. `slow` hears how long the wait has taken after each slice that
/// timed out, unless the deadline has passed.
pub(crate) fn sliced(
    watch: Watch<'_>,
    wait: impl FnMut(u64) -> Result<bool, vk::Result>,
    slow: impl FnMut(Duration),
) -> Waited {
    let start = Instant::now();
    sliced_by(watch, wait, slow, || start.elapsed())
}

/// [`sliced`], with `elapsed` telling how long the wait has taken so far.
///
/// Tests give their own clock, so a slow sleep can't change how many slices pass.
fn sliced_by(
    watch: Watch<'_>,
    mut wait: impl FnMut(u64) -> Result<bool, vk::Result>,
    mut slow: impl FnMut(Duration),
    mut elapsed: impl FnMut() -> Duration,
) -> Waited {
    let mut shown_since = match watch.visible {
        Some(visible) if !visible.load(Ordering::Relaxed) => None,
        _ => Some(Duration::ZERO),
    };
    loop {
        match wait(watch.slice_ns()) {
            Ok(true) => return Waited::Done,
            Ok(false) => {}
            Err(result) => return Waited::Failed(result),
        }
        let waited = elapsed();
        let counted = match watch.visible {
            Some(visible) => {
                if visible.load(Ordering::Relaxed) {
                    let start = *shown_since.get_or_insert(waited);
                    Some(waited.saturating_sub(start))
                } else {
                    shown_since = None;
                    None
                }
            }
            None => Some(waited),
        };
        if let (Some(deadline), Some(counted)) = (watch.deadline, counted)
            && counted >= deadline
        {
            return Waited::Hung(counted);
        }
        slow(waited);
    }
}

/// [`sliced`]'s `wait` for a Vulkan wait whose timeout returns `VK_TIMEOUT`.
pub(crate) fn timed_out(result: Result<(), vk::Result>) -> Result<bool, vk::Result> {
    match result {
        Ok(()) => Ok(true),
        Err(vk::Result::TIMEOUT) => Ok(false),
        Err(result) => Err(result),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// A wait that times out `slices` times, then succeeds. Each timeout moves `clock` on by the
    /// whole slice, as if it slept exactly that long.
    fn after(slices: u32, clock: &Cell<Duration>) -> impl FnMut(u64) -> Result<bool, vk::Result> {
        let mut left = slices;
        move |timeout| {
            if left == 0 {
                return Ok(true);
            }
            left -= 1;
            clock.set(clock.get() + Duration::from_nanos(timeout));
            Ok(false)
        }
    }

    #[test]
    fn a_wait_that_ends_warns_after_each_slice_it_took() {
        let (clock, mut slow) = (Cell::new(Duration::ZERO), Vec::new());
        let watch = Watch::new(MS, Some(Duration::from_secs(10)));
        let waited = sliced_by(
            watch,
            after(3, &clock),
            |waited| slow.push(waited),
            || clock.get(),
        );
        assert_eq!(waited, Waited::Done);
        assert_eq!(slow, [MS, 2 * MS, 3 * MS]);
    }

    #[test]
    fn a_wait_past_its_deadline_hangs_without_warning_again() {
        let (clock, mut slow) = (Cell::new(Duration::ZERO), 0);
        let watch = Watch::new(2 * MS, Some(10 * MS));
        let waited = sliced_by(
            watch,
            after(u32::MAX, &clock),
            |_| slow += 1,
            || clock.get(),
        );
        // Slices end at 2, 4, 6 and 8 ms, each warning. The fifth ends at the deadline.
        assert_eq!((waited, slow), (Waited::Hung(10 * MS), 4));
    }

    /// On the real clock, a wait that sleeps through its slices hangs once past its deadline.
    #[test]
    fn a_wait_on_the_real_clock_hangs_past_its_deadline() {
        let sleeping = |timeout| {
            std::thread::sleep(Duration::from_nanos(timeout));
            Ok(false)
        };
        let watch = Watch::new(2 * MS, Some(10 * MS));
        let Waited::Hung(waited) = sliced(watch, sleeping, |_| {}) else {
            panic!("the wait passed its deadline");
        };
        assert!(waited >= 10 * MS, "{waited:?}");
    }

    #[test]
    fn a_wait_without_a_deadline_never_hangs_and_failures_end_it() {
        let clock = Cell::new(Duration::ZERO);
        let watch = Watch::new(MS, None);
        let waited = sliced_by(watch, after(20, &clock), |_| {}, || clock.get());
        assert_eq!(waited, Waited::Done);
        let lost = |_| Err(vk::Result::ERROR_DEVICE_LOST);
        assert_eq!(
            sliced(watch, lost, |_| {}),
            Waited::Failed(vk::Result::ERROR_DEVICE_LOST)
        );
        assert_eq!(timed_out(Err(vk::Result::TIMEOUT)), Ok(false));
        assert_eq!(timed_out(Ok(())), Ok(true));
    }

    #[test]
    fn display_watch_bounds_only_shown_windows_without_hanging_the_device() {
        const {
            assert!(Watch::WORK.hangs_device);
        }
        let hidden = AtomicBool::new(false);
        let shown = AtomicBool::new(true);
        let hidden_watch = Watch::display(&hidden);
        let shown_watch = Watch::display(&shown);
        assert!(Watch::WORK.fails_device());
        assert!(!hidden_watch.hangs_device);
        assert!(!shown_watch.hangs_device);
        assert!(!hidden_watch.fails_device());
        assert!(!shown_watch.fails_device());
        assert_eq!(shown_watch.deadline, Some(DEADLINE));

        // A shown display watch ends with `Waited::Hung` past its deadline while a hidden one
        // keeps waiting until the display releases an image.
        let clock = Cell::new(Duration::ZERO);
        let waited = sliced_by(shown_watch, after(u32::MAX, &clock), |_| {}, || clock.get());
        assert_eq!(waited, Waited::Hung(DEADLINE));

        let clock = Cell::new(Duration::ZERO);
        let waited = sliced_by(hidden_watch, after(20, &clock), |_| {}, || clock.get());
        assert_eq!(waited, Waited::Done);
    }

    #[test]
    fn display_watch_resets_its_deadline_when_hidden_mid_wait() {
        let visible = AtomicBool::new(true);
        let watch = Watch::display(&visible);
        let clock = Cell::new(Duration::ZERO);
        let mut slices = 0u32;
        // Stay shown for 11 slices (55 s, just under 60 s), hide for 20 slices (100 s), then show
        // again: it must not time out while hidden, and once re-shown must allow a full DEADLINE
        // before timing out.
        let waited = sliced_by(
            watch,
            |timeout| {
                slices += 1;
                if slices == 12 {
                    visible.store(false, Ordering::Relaxed);
                } else if slices == 32 {
                    visible.store(true, Ordering::Relaxed);
                }
                clock.set(clock.get() + Duration::from_nanos(timeout));
                Ok(false)
            },
            |_| {},
            || clock.get(),
        );
        assert_eq!(waited, Waited::Hung(DEADLINE));
        // Slice 32 re-arms `shown_since` at 160 s; 12 more 5 s slices reach 220 s (60 s shown).
        assert_eq!(slices, 44);
        assert_eq!(clock.get(), Duration::from_secs(44 * 5));
    }
}
