//! Waits for the GPU in slices, so a hang ends with a code instead of hanging the run.
//!
//! A driver with a watchdog loses the device on a hang (`gpu.device_lost`). Without one, as on
//! lavapipe or after a missed signal, a wait without a timeout would never return. So each wait
//! waits a [`SLICE`] at a time:
//!
//! - It warns `gpu.slow_wait` after each slice it is still waiting.
//! - A wait for the GPU's work fails with `gpu.hang` past [`DEADLINE`]. The device is then marked
//!   hung, and drops leak what the GPU may still use instead of waiting again.
//! - A wait for the display only warns. A hidden window can hold its images as long as it stays
//!   hidden, such as under FIFO on Wayland.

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
pub(crate) struct Watch {
    slice: Duration,
    deadline: Option<Duration>,
}

impl Watch {
    /// For the GPU's work: warns each [`SLICE`], and fails past [`DEADLINE`].
    pub(crate) const WORK: Self = Self {
        slice: SLICE,
        deadline: Some(DEADLINE),
    };

    /// For the display: warns each [`SLICE`], and never fails.
    pub(crate) const DISPLAY: Self = Self {
        slice: SLICE,
        deadline: None,
    };

    /// A watch of `slice` and `deadline`, for tests.
    pub(crate) const fn new(slice: Duration, deadline: Option<Duration>) -> Self {
        Self { slice, deadline }
    }

    /// Whether the wait fails past a deadline.
    pub(crate) fn fails(self) -> bool {
        self.deadline.is_some()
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
    watch: Watch,
    mut wait: impl FnMut(u64) -> Result<bool, vk::Result>,
    mut slow: impl FnMut(Duration),
) -> Waited {
    let start = Instant::now();
    loop {
        match wait(watch.slice_ns()) {
            Ok(true) => return Waited::Done,
            Ok(false) => {}
            Err(result) => return Waited::Failed(result),
        }
        let waited = start.elapsed();
        if watch.deadline.is_some_and(|deadline| waited >= deadline) {
            return Waited::Hung(waited);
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
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// A wait that times out `slices` times, sleeping each timeout, then succeeds.
    fn after(slices: u32) -> impl FnMut(u64) -> Result<bool, vk::Result> {
        let mut left = slices;
        move |timeout| {
            if left == 0 {
                return Ok(true);
            }
            left -= 1;
            std::thread::sleep(Duration::from_nanos(timeout));
            Ok(false)
        }
    }

    #[test]
    fn a_wait_that_ends_warns_after_each_slice_it_took() {
        let mut slow = Vec::new();
        let watch = Watch::new(MS, Some(Duration::from_secs(10)));
        assert_eq!(
            sliced(watch, after(3), |waited| slow.push(waited)),
            Waited::Done
        );
        assert_eq!(slow.len(), 3);
        assert!(slow.is_sorted() && slow[0] >= MS, "{slow:?}");
    }

    #[test]
    fn a_wait_past_its_deadline_hangs_without_warning_again() {
        let mut slow = 0;
        let watch = Watch::new(2 * MS, Some(10 * MS));
        let Waited::Hung(waited) = sliced(watch, after(u32::MAX), |_| slow += 1) else {
            panic!("the wait passed its deadline");
        };
        assert!(waited >= 10 * MS, "{waited:?}");
        assert!((3..=5).contains(&slow), "{slow} warnings");
    }

    #[test]
    fn a_wait_without_a_deadline_never_hangs_and_failures_end_it() {
        let watch = Watch::new(MS, None);
        assert_eq!(sliced(watch, after(20), |_| {}), Waited::Done);
        let lost = |_| Err(vk::Result::ERROR_DEVICE_LOST);
        assert_eq!(
            sliced(watch, lost, |_| {}),
            Waited::Failed(vk::Result::ERROR_DEVICE_LOST)
        );
        assert_eq!(timed_out(Err(vk::Result::TIMEOUT)), Ok(false));
        assert_eq!(timed_out(Ok(())), Ok(true));
    }
}
