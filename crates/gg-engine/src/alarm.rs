//! Sleeping until an instant, to within a tenth of a millisecond.
//!
//! macOS lets an ordinary sleep run past its time, to wake for several at once: measured on an M5
//! Max, by half its length. Its critical timers wake on time. `thread::sleep` does elsewhere.

#[cfg(target_os = "macos")]
use std::io;
#[cfg(target_os = "macos")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::thread;
use std::time::{Duration, Instant};

/// What a thread sleeps by.
#[derive(Debug, Default)]
pub(crate) struct Alarm {
    #[cfg(target_os = "macos")]
    queue: Queue,
}

/// The queue an alarm's timers come through. `None` if the OS gave none: then the alarm sleeps as
/// elsewhere.
#[cfg(target_os = "macos")]
#[derive(Debug)]
struct Queue(Option<OwnedFd>);

#[cfg(target_os = "macos")]
impl Default for Queue {
    fn default() -> Self {
        // SAFETY: the call takes nothing.
        let queue = unsafe { libc::kqueue() };
        // SAFETY: a queue made is a descriptor of its own, which nothing else closes.
        Self((queue >= 0).then(|| unsafe { OwnedFd::from_raw_fd(queue) }))
    }
}

impl Alarm {
    /// Sleeps until `due`. Returns at once if it's past.
    pub(crate) fn wait_until(&self, due: Instant) {
        loop {
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            if !self.sleep(left) {
                thread::sleep(left);
            }
        }
    }

    /// Sleeps about `time`, less if a signal comes. Returns `false` if it can't.
    #[cfg(target_os = "macos")]
    fn sleep(&self, time: Duration) -> bool {
        let Queue(Some(queue)) = &self.queue else {
            return false;
        };
        let timer = libc::kevent {
            ident: 1,
            filter: libc::EVFILT_TIMER,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_NSECONDS | libc::NOTE_CRITICAL,
            data: isize::try_from(time.as_nanos()).unwrap_or(isize::MAX),
            udata: std::ptr::null_mut(),
        };
        let mut rung = timer;
        // SAFETY: the queue is open, and each list holds one event. The call waits with no limit,
        // for the one timer the queue has, and keeps neither list.
        let events = unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                &raw const timer,
                1,
                &raw mut rung,
                1,
                std::ptr::null(),
            )
        };
        match events {
            1 => rung.flags & libc::EV_ERROR == 0,
            _ => io::Error::last_os_error().kind() == io::ErrorKind::Interrupted,
        }
    }

    /// Sleeps no better than `thread::sleep`.
    #[cfg(not(target_os = "macos"))]
    fn sleep(&self, _: Duration) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An alarm never wakes early, and one already due doesn't sleep.
    #[test]
    fn an_alarm_wakes_no_earlier_than_its_time() {
        let alarm = Alarm::default();
        for millis in [0, 1, 5, 0, 2] {
            let due = Instant::now() + Duration::from_millis(millis);
            alarm.wait_until(due);
            assert!(Instant::now() >= due, "{millis} ms");
        }
        let past = Instant::now();
        alarm.wait_until(past);
        assert!(past.elapsed() < Duration::from_secs(1));
    }
}
