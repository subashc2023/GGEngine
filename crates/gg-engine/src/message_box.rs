//! The OS's own message box, for a run whose player has no console to read.
//!
//! It blocks until the player closes it. It belongs to no window, so it shows before a run has one
//! and after it's gone.
//!
//! - Windows: `MessageBoxW`.
//! - macOS: CoreFoundation's alert. The OS shows it from a process of its own, so the run needs no
//!   event loop for it.
//! - Elsewhere: the program `zenity`, which GNOME's desktops come with. Without it no box shows,
//!   which warns `engine.no_message_box`.

/// Shows `text` as an error, under `title`.
pub(crate) fn error(title: &str, text: &str) {
    show(title, text, false);
}

/// Asks `text`, a question that Yes or No answers, under `title`.
///
/// Gives whether the answer is Yes. `None` if the player closed the box, or it can't show.
pub(crate) fn ask(title: &str, text: &str) -> Option<bool> {
    show(title, text, true)
}

/// Shows a question with Yes and No, or an error with OK, whose answer means nothing.
#[cfg(target_os = "windows")]
fn show(title: &str, text: &str, question: bool) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDNO, IDYES, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_YESNO, MessageBoxW,
    };

    let [title, text] = [title, text].map(|text| -> Vec<u16> {
        // Windows reads a text as far as its first 0.
        text.encode_utf16().chain([0]).collect()
    });
    let style = match question {
        true => MB_ICONWARNING | MB_YESNO,
        false => MB_ICONERROR | MB_OK,
    };
    // SAFETY: both texts end in a 0 and outlive the call, and 0 is no owner window.
    let answer = unsafe { MessageBoxW(0, text.as_ptr(), title.as_ptr(), style) };
    match answer {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}

/// Shows a question with Yes and No, or an error with OK, whose answer means nothing.
#[cfg(target_os = "macos")]
fn show(title: &str, text: &str, question: bool) -> Option<bool> {
    use objc2_core_foundation::{
        CFString, CFUserNotification, kCFUserNotificationAlternateResponse,
        kCFUserNotificationCautionAlertLevel, kCFUserNotificationDefaultResponse,
        kCFUserNotificationStopAlertLevel,
    };

    let level = match question {
        true => kCFUserNotificationCautionAlertLevel,
        false => kCFUserNotificationStopAlertLevel,
    };
    let [title, text] = [title, text].map(CFString::from_str);
    // Without a name, the first button is OK and the second isn't there.
    let [yes, no] = ["Yes", "No"].map(|name| question.then(|| CFString::from_str(name)));
    let mut response = 0;
    // SAFETY: the strings and `response` outlive the call, which writes `response` before it
    // returns. A timeout of 0 is none.
    let failed = unsafe {
        CFUserNotification::display_alert(
            0.0,
            level,
            None,
            None,
            None,
            Some(&title),
            Some(&text),
            yes.as_deref(),
            no.as_deref(),
            None,
            &mut response,
        )
    };
    // The lowest two bits say which button closed the box. The rest are for checkboxes.
    let pressed = |button| failed == 0 && response & 3 == button;
    if pressed(kCFUserNotificationDefaultResponse) {
        Some(true)
    } else if pressed(kCFUserNotificationAlternateResponse) {
        Some(false)
    } else {
        None
    }
}

/// Shows a question with Yes and No, or an error with OK, whose answer means nothing.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn show(title: &str, text: &str, question: bool) -> Option<bool> {
    let mut zenity = std::process::Command::new("zenity");
    zenity.args(["--no-markup", "--title", title, "--text", text]);
    if question {
        // zenity gives a closed box as its last button's, so that's a Cancel, and No is one more,
        // whose name it prints.
        zenity.args(["--question", "--extra-button=No", "--cancel-label=Cancel"]);
    } else {
        zenity.arg("--error");
    }
    match zenity.output() {
        Ok(closed) if closed.status.success() => Some(true),
        Ok(closed) if !closed.stdout.is_empty() => Some(false),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(
                code = crate::codes::ENGINE_NO_MESSAGE_BOX.as_str(),
                "Can't show a message box, as `zenity` doesn't start: {error}"
            );
            None
        }
    }
}
