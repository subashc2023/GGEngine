//! macOS's Quit, made to ask the run's window to close.
//!
//! Cmd+Q, the menu bar's Quit and the Dock's all have AppKit end the process. The app's delegate
//! may refuse, but winit's doesn't have the method that says so. This gives it one, so that a game
//! can ask about what would be lost, and fade out.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::ffi::class_addMethod;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, class, msg_send, sel};
use winit::event_loop::EventLoopProxy;

/// `NSTerminateCancel` and `NSTerminateNow`.
const CANCEL: usize = 0;
const NOW: usize = 1;

/// `why?`, which the event that quits apps as the player logs out carries.
const WHY: u32 = u32::from_be_bytes(*b"why?");

/// What `applicationShouldTerminate:` is to Objective-C's runtime.
type ShouldQuit = unsafe extern "C-unwind" fn(&AnyObject, Sel, Option<&AnyObject>) -> usize;

static ASKED: AtomicBool = AtomicBool::new(false);
static WAKER: OnceLock<EventLoopProxy<()>> = OnceLock::new();

/// Has Quit wake the event loop by `proxy`, for it to [`take_asked`]. Call it once the loop is
/// made, on the main thread.
pub(crate) fn asks(proxy: EventLoopProxy<()>) {
    if MainThreadMarker::new().is_none() || WAKER.set(proxy).is_err() {
        return;
    }
    // SAFETY: on the main thread, `NSApplication` has these methods. winit's delegate is an object
    // of a class that winit made and that has no such method, or adding it would do nothing. `Q@:@`
    // is the type of `applicationShouldTerminate:`, and the function has the signature that it
    // says. Setting the delegate again has AppKit see what it now answers to.
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let delegate: Option<Retained<AnyObject>> = msg_send![&app, delegate];
        let Some(delegate) = delegate else { return };
        let added = class_addMethod(
            std::ptr::from_ref(delegate.class()).cast_mut(),
            sel!(applicationShouldTerminate:),
            std::mem::transmute::<ShouldQuit, Imp>(should_quit),
            c"Q@:@".as_ptr(),
        );
        if added.as_bool() {
            let () = msg_send![&app, setDelegate: &*delegate];
        }
    }
}

/// Whether Quit was asked for since the last time.
pub(crate) fn take_asked() -> bool {
    ASKED.swap(false, Ordering::Relaxed)
}

/// `applicationShouldTerminate:`. The run ends once the window has closed, so AppKit doesn't end
/// it, except as the player logs out or shuts down, which a refusal would stop.
unsafe extern "C-unwind" fn should_quit(_: &AnyObject, _: Sel, _: Option<&AnyObject>) -> usize {
    // SAFETY: AppKit calls this on the main thread, where the manager has these methods.
    let leaves = unsafe {
        let manager: Retained<AnyObject> =
            msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let event: Option<Retained<AnyObject>> = msg_send![&manager, currentAppleEvent];
        event.is_some_and(|event| {
            let why: Option<Retained<AnyObject>> =
                msg_send![&event, attributeDescriptorForKeyword: WHY];
            why.is_some()
        })
    };
    if leaves {
        return NOW;
    }
    ASKED.store(true, Ordering::Relaxed);
    // Fails only once the loop has ended, and the run with it.
    let sent = WAKER
        .get()
        .is_some_and(|proxy| proxy.send_event(()).is_ok());
    if sent { CANCEL } else { NOW }
}
