//! Keeping the display awake while a game is played, and the game itself while it plays on unseen.
//!
//! An OS dims the display once nobody has used the keyboard or mouse for a while, and a gamepad
//! doesn't count. So a run asks it not to as long as it's played
//! ([`keeps_awake`](crate::front_end::keeps_awake)). On Linux it doesn't ask.
//!
//! macOS slows an app whose windows are all minimized or covered (App Nap): its timers and sleeps
//! wake late. So a session's game asks it not to while its window is minimized.

/// What a run asks of the OS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keeps {
    /// The display stays on.
    Display,
    /// The run goes at its own pace, though nobody sees it.
    Pace,
}

/// The run's word to the OS that it keeps something awake. Dropping it takes it back.
#[derive(Default)]
pub(crate) struct Awake(Option<(Keeps, os::Kept)>);

impl Awake {
    /// Keeps `keeps` awake from now, and nothing else.
    pub(crate) fn keep(&mut self, keeps: Option<Keeps>) {
        if keeps != self.0.as_ref().map(|&(kept, _)| kept) {
            self.0 = None;
            self.0 = keeps.map(|keeps| (keeps, os::Kept::new(keeps)));
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, ns_string};

    use super::Keeps;

    pub(super) struct Kept(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    impl Kept {
        pub(super) fn new(keeps: Keeps) -> Self {
            let options = match keeps {
                Keeps::Display => {
                    NSActivityOptions::UserInitiated | NSActivityOptions::IdleDisplaySleepDisabled
                }
                Keeps::Pace => NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
            };
            let reason = ns_string!("A game is played");
            Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, reason))
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            // SAFETY: it's the activity that `beginActivityWithOptions:reason:` gave, ended once.
            unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
        }
    }
}

#[cfg(target_os = "windows")]
mod os {
    use std::marker::PhantomData;

    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    use super::Keeps;

    /// The state is the thread's that set it, so it stays on that thread.
    pub(super) struct Kept(PhantomData<*const ()>);

    impl Kept {
        pub(super) fn new(keeps: Keeps) -> Self {
            let flags = match keeps {
                Keeps::Display => ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED,
                // Its timers may wake up to 16 ms late then, and the next frame makes up the ticks.
                Keeps::Pace => 0,
            };
            // SAFETY: it takes flags by value. If it fails, the display sleeps as it would have.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | flags) };
            Self(PhantomData)
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            // SAFETY: as above. Alone, it clears what the thread asked for.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod os {
    use super::Keeps;

    pub(super) struct Kept;

    impl Kept {
        pub(super) fn new(_: Keeps) -> Self {
            Self
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::Command;

    use super::{Awake, Keeps};

    /// What macOS lists as keeping the display on changes as a run asks for it and takes it back.
    #[test]
    fn macos_keeps_the_display_on_while_asked() {
        let process = format!("pid {}(", std::process::id());
        let kept = || {
            let output = Command::new("pmset").args(["-g", "assertions"]).output();
            let output = output.expect("macOS has pmset").stdout;
            let mut lines = str::from_utf8(&output).expect("text").lines();
            lines.any(|line| line.contains(&process) && line.contains("UserIdleDisplaySleep"))
        };
        let mut awake = Awake::default();
        assert!(!kept());
        awake.keep(Some(Keeps::Display));
        assert!(kept());
        awake.keep(Some(Keeps::Pace));
        assert!(!kept());
        awake.keep(Some(Keeps::Display));
        assert!(kept());
        awake.keep(None);
        assert!(!kept());
    }
}
