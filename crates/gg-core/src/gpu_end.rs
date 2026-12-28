//! Whether a GPU device is ending, which a process mustn't cut short on a Mac.
//!
//! On macOS 26, a process that ends while Metal still lets a device's queues go can crash the
//! kernel, and the whole Mac with it. gg-gpu's device waits for them as it drops. What ends the
//! process at once, without dropping the device, waits here first.

use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

/// How many devices are ending.
static ENDING: AtomicU32 = AtomicU32::new(0);

/// Says that a device is ending, until this drops.
#[derive(Debug)]
#[must_use = "the device's end is over as this drops"]
pub struct GpuEnd(());

impl GpuEnd {
    pub fn begin() -> Self {
        ENDING.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for GpuEnd {
    fn drop(&mut self) {
        ENDING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Waits until no device is ending, for `longest` at most.
///
/// A signal's handler may call it: it only reads an atomic and sleeps. One that runs on the thread
/// that ends the device waits for all of `longest`.
pub fn wait(longest: Duration) {
    const STEP: Duration = Duration::from_millis(2);
    let mut waited = Duration::ZERO;
    while ENDING.load(Ordering::SeqCst) > 0 && waited < longest {
        thread::sleep(STEP);
        waited += STEP;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_wait_lasts_until_the_last_device_has_ended_or_its_time_is_up() {
        let start = Instant::now();
        wait(Duration::from_secs(60));
        assert!(start.elapsed() < Duration::from_secs(30), "nothing ends");

        let (one, other) = (GpuEnd::begin(), GpuEnd::begin());
        drop(one);
        let start = Instant::now();
        wait(Duration::from_millis(20));
        assert!(
            start.elapsed() >= Duration::from_millis(20),
            "one still ends"
        );

        let ending = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            drop(other);
        });
        wait(Duration::from_secs(60));
        assert_eq!(ENDING.load(Ordering::SeqCst), 0);
        ending.join().unwrap();
    }
}
