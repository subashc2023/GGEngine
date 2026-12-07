//! The message box a run without a console shows as it ends in an error or a panic.
//!
//! Games built without `dev` have no console (`windows_subsystem = "windows"`). Without the box,
//! a player whose GPU lacks Vulkan 1.4, or whose package is missing, sees the game close and
//! nothing else.

use std::path::Path;
use std::time::Duration;

use tracing::Level;

use crate::args::{Args, Net};

/// Whether a run that ends in an error shows it in a message box.
///
/// Only a windowed run of a build without `dev` does. Development builds, headless, embedded and
/// supervised runs, replays and servers have a console or a tool to tell, and an agent must never
/// wait on a box.
pub(crate) fn shown(args: &Args) -> bool {
    !cfg!(feature = "dev")
        && !args.headless
        && !args.embedded
        && !args.supervised
        && args.replay.is_none()
        && !matches!(args.net, Some(Net::Serve(_)))
}

/// Shows `app`'s box: the last error logged, by its code, and where `log` is.
///
/// It blocks until the player closes it. A run that failed only on Vulkan's validation shows
/// none: validation is for developers, and players' release builds run without it.
pub(crate) fn show(app: &str, log: Option<&Path>) {
    let read = gg_core::log::EVENTS.read(None, Some(1), Level::ERROR, Duration::ZERO, 1 << 20);
    let error = read.lines.last().and_then(|line| last_error(line));
    let Some(text) = message(app, error.as_ref(), log) else {
        return;
    };
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(app)
        .set_description(text)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// The code and message of `line`, an error event of the JSON log. `None` if it isn't one.
///
/// An event logged without a code, such as a panic's location, takes `engine.error`.
fn last_error(line: &str) -> Option<(String, String)> {
    let event: serde_json::Value = serde_json::from_str(line).ok()?;
    let message = event.get("message")?.as_str()?;
    let code = event.get("code").and_then(serde_json::Value::as_str);
    Some((
        code.unwrap_or("engine.error").to_owned(),
        message.to_owned(),
    ))
}

/// The box's text: that `app` stopped, `error`'s code and message if known, and the log's path.
///
/// Running out of GPU memory says so first, and what a player can do about it. `None` for
/// `engine.validation`, which ends a run that otherwise ran.
fn message(app: &str, error: Option<&(String, String)>, log: Option<&Path>) -> Option<String> {
    let mut text = match error.map(|(code, _)| code.as_str()) {
        Some("engine.validation") => return None,
        Some("gpu.out_of_memory") => format!(
            "{app} ran out of video memory and had to close.\n\nThere isn't enough free for what \
             it draws. Closing other games and programs can help."
        ),
        _ => format!("{app} stopped because of an error."),
    };
    if let Some((code, message)) = error {
        text.push_str(&format!("\n\n{message}\n\n({code})"));
    }
    if let Some(log) = log {
        text.push_str(&format!("\n\nThe log says more: {}", log.display()));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    /// Only a windowed run of a build without `dev` shows the box. A tool or an agent reads a
    /// console or the log instead, and must never wait on a box.
    #[test]
    fn only_a_windowed_run_without_dev_shows_the_box() {
        let parsed = |args: &[&str]| {
            let args = args.iter().map(OsString::from);
            crate::args::parse(args).expect("parsed").expect("not help")
        };
        let windowed = !cfg!(feature = "dev");
        assert_eq!(shown(&parsed(&[])), windowed);
        assert_eq!(shown(&parsed(&["--host", "127.0.0.1:7700"])), windowed);
        // Only development builds take `--embedded`.
        let embedded = if cfg!(feature = "dev") {
            &["--embedded"][..]
        } else {
            &["--headless"]
        };
        for args in [
            &["--headless"][..],
            embedded,
            &["--supervised"],
            &["--replay", "run.recording"],
            &["--serve", "0.0.0.0:7700"],
        ] {
            assert!(!shown(&parsed(args)), "{args:?}");
        }
    }

    /// The box names the error by its code and message, and the log by its path. One for GPU memory
    /// says what helps. A run that failed only on validation shows none.
    #[test]
    fn the_box_names_the_error_and_the_log() {
        let line = r#"{"timestamp":"2026-12-01T10:00:00Z","level":"ERROR","message":"no device supports Vulkan 1.4","code":"gpu.no_device","target":"gg_engine"}"#;
        let error = last_error(line);
        let log = Path::new("/logs/shards.json");
        assert_eq!(
            message("Shards", error.as_ref(), Some(log)),
            Some(format!(
                "Shards stopped because of an error.\n\nno device supports Vulkan 1.4\n\n\
                 (gpu.no_device)\n\nThe log says more: {}",
                log.display()
            ))
        );
        let validation = ("engine.validation".to_owned(), "2 problems".to_owned());
        assert_eq!(message("Shards", Some(&validation), Some(log)), None);
        let memory = ("gpu.out_of_memory".to_owned(), "no room".to_owned());
        assert_eq!(
            message("Shards", Some(&memory), None).as_deref(),
            Some(
                "Shards ran out of video memory and had to close.\n\nThere isn't enough free for \
                 what it draws. Closing other games and programs can help.\n\nno room\n\n\
                 (gpu.out_of_memory)"
            )
        );
        let uncoded = last_error(r#"{"level":"ERROR","message":"a panic"}"#);
        assert_eq!(
            uncoded,
            Some(("engine.error".to_owned(), "a panic".to_owned()))
        );
        assert_eq!(last_error("not JSON"), None);
        assert_eq!(
            message("Shards", None, None).as_deref(),
            Some("Shards stopped because of an error.")
        );
    }
}
