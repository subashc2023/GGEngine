//! Keeping the display awake while a game is played.
//!
//! An OS dims the display once nobody has used the keyboard or mouse for a while, and a gamepad
//! doesn't count. So a run asks it not to as long as it's played
//! ([`keeps_awake`](crate::front_end::keeps_awake)). On Linux it doesn't ask.

/// The run's word to the OS that the display stays on. Dropping it takes it back.
#[derive(Default)]
pub(crate) struct Awake(Option<os::Kept>);

impl Awake {
    /// Keeps the display on from now, or no longer.
    pub(crate) fn keep(&mut self, on: bool) {
        if on != self.0.is_some() {
            self.0 = on.then(os::Kept::new);
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, ns_string};

    pub(super) struct Kept(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    impl Kept {
        pub(super) fn new() -> Self {
            let options =
                NSActivityOptions::UserInitiated | NSActivityOptions::IdleDisplaySleepDisabled;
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

    /// The state is the thread's that set it, so it stays on that thread.
    pub(super) struct Kept(PhantomData<*const ()>);

    impl Kept {
        pub(super) fn new() -> Self {
            // SAFETY: it takes flags by value. If it fails, the display sleeps as it would have.
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
            };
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
    pub(super) struct Kept;

    impl Kept {
        pub(super) fn new() -> Self {
            Self
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::Command;

    use super::Awake;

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
        awake.keep(true);
        assert!(kept());
        awake.keep(false);
        assert!(!kept());
    }
}
