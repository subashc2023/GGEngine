//! Ctrl+C ends a headless run or a server between frames, like `--frames`, not the process at once.
//!
//! The run takes Ctrl+C through the console's handler on Windows, and through `SIGINT`'s handler
//! on Unix. A second Ctrl+C before the run ends ends the process, as the OS would.
//!
//! Under `--supervised`, stdin's end also ends any run except a replay, windowed runs included. A
//! supervisor that holds stdin (such as `gg run`) closes it however it ends, even when killed. So
//! no game it ran (possibly embedded out of sight) outlives it.
//!
//! A run ends cleanly at stdin's end as its next frame starts. A run whose main thread doesn't get
//! there within [`GRACE`] ends at once: a hung frame, or a modal loop such as a file dialog or
//! Windows' window menu. This works alike on every OS, without a job object or
//! `PR_SET_PDEATHSIG`.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::codes;
use gg_core::gpu_end;
use tracing::{error, warn};

/// How long a run has after stdin's end to end cleanly, before the process ends at once.
///
/// A clean end takes well under a second: a frame starts within a frame's time, and the run then
/// drops its layers and the GPU.
const GRACE: Duration = Duration::from_secs(3);

/// Set once Ctrl+C has been pressed.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Set once stdin has ended, under `--supervised`.
static ORPHANED: AtomicBool = AtomicBool::new(false);

/// Reads stdin to its end on a thread, then sets [`orphaned`] and calls `wake`.
///
/// `wake` wakes a loop that waits for events. If the process still runs [`GRACE`] later, the thread
/// logs `engine.orphan_hung` and ends it with status 1. Warns `engine.supervised` if the thread
/// can't start.
pub(crate) fn watch_stdin(wake: impl FnOnce() + Send + 'static) {
    let watching = thread::Builder::new()
        .name("gg-stdin".to_owned())
        .spawn(move || {
            // A supervisor writes nothing, and a read that breaks counts as the end.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a read that fails counts as the supervisor's end, as a clean one does"
            )]
            let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
            ORPHANED.store(true, Ordering::Relaxed);
            wake();
            // A clean end returns from `main` meanwhile, which ends this thread with the process.
            thread::sleep(GRACE);
            error!(
                code = codes::ENGINE_ORPHAN_HUNG.as_str(),
                grace_s = GRACE.as_secs(),
                "Ending the process, as the run didn't end within {} s of stdin's end with its \
                 supervisor; a frame may be hung, or a modal loop holds the main thread",
                GRACE.as_secs()
            );
            // The JSON log writes each line as it comes, so the line is kept.
            end_now(1);
        });
    if let Err(error) = watching {
        warn!(
            code = codes::ENGINE_SUPERVISED.as_str(),
            "Can't watch stdin, so the run outlives its supervisor: {error}"
        );
    }
}

/// How long an end at once waits for a GPU device that's ending ([`gpu_end`]): a little longer than
/// the device waits itself.
const GPU_GRACE: Duration = Duration::from_secs(6);

/// The same for a second Ctrl+C, whose handler may run on the very thread that ends the device.
#[cfg(unix)]
const GPU_GRACE_IN_HANDLER: Duration = Duration::from_secs(1);

/// Ends the process at once with `status`, running no exit handlers. It waits only for a GPU device
/// that's ending ([`gpu_end`]).
///
/// `process::exit` would run them: C's `atexit` handlers on Unix, and DLLs' detach on Windows. A
/// driver's handler may wait for a lock that the hung main thread holds, and then the process
/// never ends.
pub(crate) fn end_now(status: u8) -> ! {
    gpu_end::wait(GPU_GRACE);
    #[cfg(unix)]
    {
        // SAFETY: `_exit` takes any status and ends the process without running handlers or
        // destructors.
        unsafe { libc::_exit(i32::from(status)) }
    }
    #[cfg(not(unix))]
    {
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

            // SAFETY: `GetCurrentProcess` gives a pseudo-handle that needs no closing, and
            // `TerminateProcess` takes it. On success the call doesn't return.
            unsafe { TerminateProcess(GetCurrentProcess(), u32::from(status)) };
        }
        // Where the OS's call failed, or there is none.
        std::process::exit(i32::from(status))
    }
}

/// Whether stdin has ended since [`watch_stdin`].
pub(crate) fn orphaned() -> bool {
    ORPHANED.load(Ordering::Relaxed)
}

/// Makes Ctrl+C set [`interrupted`] instead of ending the process. Warns `engine.interrupt` if the
/// OS refuses.
pub(crate) fn watch() {
    #[cfg(target_os = "windows")]
    // SAFETY: `on_control` is a valid handler routine. It only touches an atomic, so any thread
    // may call it.
    let watched = unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_control), 1) != 0
    };
    #[cfg(unix)]
    // SAFETY: `on_interrupt` does only what a signal handler may: it touches atomics, sleeps by
    // `nanosleep` and calls `_exit`, which are async-signal-safe.
    let watched = unsafe {
        let handler = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler) != libc::SIG_ERR
    };
    if !watched {
        let error = std::io::Error::last_os_error();
        warn!(
            code = codes::ENGINE_INTERRUPT.as_str(),
            error = %error,
            "Can't take Ctrl+C, which ends the process at once, without the run's end: {error}"
        );
    }
}

/// Whether Ctrl+C has been pressed since [`watch`].
pub(crate) fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// Takes the first Ctrl+C or Ctrl+Break.
///
/// The second, and other events such as a window closing, go to the OS's handler. The OS's handler
/// ends the process.
#[cfg(target_os = "windows")]
unsafe extern "system" fn on_control(event: u32) -> windows_sys::Win32::Foundation::BOOL {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};

    let taken = matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT)
        && !INTERRUPTED.swap(true, Ordering::Relaxed);
    i32::from(taken)
}

/// Takes the first `SIGINT`. The second ends the process with the status a shell reports for it.
#[cfg(unix)]
extern "C" fn on_interrupt(_: libc::c_int) {
    if INTERRUPTED.swap(true, Ordering::Relaxed) {
        gpu_end::wait(GPU_GRACE_IN_HANDLER);
        // SAFETY: `_exit` is async-signal-safe and runs no destructors or handlers.
        unsafe { libc::_exit(130) }
    }
}
