//! The message box a run without a console shows as it ends in an error or a panic.
//!
//! Games built without `dev` have no console (`windows_subsystem = "windows"`). Without the box,
//! a player whose GPU lacks Vulkan 1.4, or whose package is missing, sees the game close and
//! nothing else.

use std::path::Path;
use std::time::Duration;

use gg_renderer::gpu_codes;
use tracing::Level;

use crate::args::{Args, Net};
use crate::{codes, message_box};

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
    if let Some(alert) = message(app, error.as_ref(), log) {
        message_box::error(&alert.title, &alert.text);
    }
}

/// The code and message of `line`, an error event of the JSON log. `None` if it isn't one.
///
/// An event logged without a code, such as a panic's location, takes `engine.error`.
fn last_error(line: &str) -> Option<(String, String)> {
    let event: serde_json::Value = serde_json::from_str(line).ok()?;
    let message = event.get("message")?.as_str()?;
    let code = event.get("code").and_then(serde_json::Value::as_str);
    Some((
        code.unwrap_or(codes::ENGINE_ERROR.as_str()).to_owned(),
        message.to_owned(),
    ))
}

struct Alert {
    title: String,
    text: String,
}

// Native alerts can grow past the screen with OK below it. Budget two short lines for
// the cause, one for its code and three for the log. UTF-8 bytes count wide characters
// more conservatively. The JSON log already has the entire event.
const WIDTH: usize = 42;

/// Keep line breaks under the dialog's control, including those in file names.
fn plain(text: &str) -> String {
    text.replace(|c: char| c.is_control() || c.is_whitespace(), " ")
}

fn brief(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return plain(text);
    }
    let end = text.floor_char_boundary(limit - '…'.len_utf8());
    format!("{}…", plain(&text[..end]))
}

/// Two lines of the error at most. Break a long word if there's nowhere else to wrap.
fn summary(detail: &str) -> String {
    if detail.len() <= WIDTH {
        return plain(detail);
    }
    let first = &detail[..detail.floor_char_boundary(WIDTH)];
    let split = first
        .rfind(char::is_whitespace)
        .filter(|&i| i > 0)
        .unwrap_or(first.len());
    let (first, rest) = detail.split_at(split);
    format!(
        "{}\n{}",
        plain(first.trim_end()),
        brief(rest.trim_start(), WIDTH)
    )
}

/// Wrap a path from the right so the log's name stays together. Drop leading directories
/// if the whole path won't fit.
fn log_location(log: &Path) -> String {
    let path = log.to_string_lossy();
    let mut rest = path.as_ref();
    let mut lines = Vec::with_capacity(3);
    while rest.len() > WIDTH && lines.len() < 2 {
        let start = rest.ceil_char_boundary(rest.len() - WIDTH);
        let tail = &rest[start..];
        let split = tail
            .trim_end_matches(['/', '\\'])
            .find(['/', '\\'])
            .map_or(start, |i| start + i + 1);
        let (prefix, line) = rest.split_at(split);
        lines.push(plain(line));
        rest = prefix;
    }
    if rest.len() > WIDTH {
        let start = rest.ceil_char_boundary(rest.len() - WIDTH + '…'.len_utf8());
        let tail = &rest[start..];
        let dir = tail
            .trim_end_matches(['/', '\\'])
            .find(['/', '\\'])
            .unwrap_or(0);
        lines.push(format!("…{}", plain(&tail[dir..])));
    } else {
        lines.push(plain(rest));
    }
    lines.reverse();
    lines.join("\n")
}

/// A validation-only failure has no player-facing error.
fn message(app: &str, error: Option<&(String, String)>, log: Option<&Path>) -> Option<Alert> {
    let error = error.map(|(code, detail)| (code.as_str(), detail.trim()));
    let detail = match error {
        Some((code, _)) if code == codes::ENGINE_VALIDATION => return None,
        Some((code, _)) if code == gpu_codes::GPU_OUT_OF_MEMORY => {
            "Out of video memory. Close other games and try again."
        }
        Some((code, _)) if code == gpu_codes::GPU_NO_LOADER => "The game couldn't load Vulkan.",
        Some((_, detail)) if !detail.is_empty() => detail,
        _ => "An unexpected error occurred.",
    };
    let mut text = summary(detail);
    if let Some((code, _)) = error {
        text.push_str(&format!("\n({})", brief(code, WIDTH - 2)));
    }
    if let Some(log) = log {
        text.push_str("\n\nLog file\n");
        text.push_str(&log_location(log));
    }
    Some(Alert {
        title: format!("{} stopped", brief(app, WIDTH - " stopped".len())),
        text,
    })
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
        let alert = message("Shards", error.as_ref(), Some(log)).expect("a box");
        assert_eq!(alert.title, "Shards stopped");
        assert_eq!(
            alert.text,
            "no device supports Vulkan 1.4\n(gpu.no_device)\n\nLog file\n/logs/shards.json"
        );
        let validation = ("engine.validation".to_owned(), "2 problems".to_owned());
        assert!(message("Shards", Some(&validation), Some(log)).is_none());
        let memory = ("gpu.out_of_memory".to_owned(), "no room".to_owned());
        let alert = message("Shards", Some(&memory), None).expect("a box");
        assert_eq!(
            alert.text,
            "Out of video memory. Close other games\nand try again.\n(gpu.out_of_memory)"
        );
        let uncoded = last_error(r#"{"level":"ERROR","message":"a panic"}"#);
        assert_eq!(
            uncoded,
            Some(("engine.error".to_owned(), "a panic".to_owned()))
        );
        assert_eq!(last_error("not JSON"), None);
        assert_eq!(
            message("Shards", None, None).expect("a box").text,
            "An unexpected error occurred."
        );
    }

    #[test]
    fn the_loader_trace_stays_in_the_log_and_out_of_the_box() {
        let trace = "dlopen(libvulkan.1.dylib): different Team IDs\n".repeat(100);
        let line = serde_json::json!({"code":"gpu.no_loader","message":trace}).to_string();
        let error = last_error(&line).expect("the full logged error");
        let name = "shards-20270102T153920Z-14620.jsonl";
        let path = Path::new("/users/")
            .join("長".repeat(200))
            .join("logs")
            .join(name);
        let alert = message("Shards", Some(&error), Some(&path)).expect("a box");
        assert_eq!(error.1, trace);
        assert!(
            alert
                .text
                .starts_with("The game couldn't load Vulkan.\n(gpu.no_loader)")
        );
        assert!(!alert.text.contains("dlopen"));
        assert!(alert.text.ends_with(name));
        check_size(&alert);
    }

    fn check_size(alert: &Alert) {
        assert!(alert.title.len() <= WIDTH && alert.title.lines().count() == 1);
        assert!(alert.text.lines().count() <= 8);
        assert!(alert.text.lines().all(|line| line.len() <= WIDTH));
        for text in [&alert.title, &alert.text] {
            assert!(!text.contains(['\r', '\0', '\t', '\u{2028}', '\u{2029}']));
        }
    }

    #[test]
    fn no_field_can_push_the_dismiss_button_off_screen() {
        for word in ["x", "界", "🦀", "\r\n\0\t\u{2028}\u{2029}"] {
            let long = word.repeat(1024);
            let error = (format!("custom.{long}"), format!("Failed {long} here"));
            let path = format!("{long}.jsonl");
            let alert = message(&long, Some(&error), Some(Path::new(&path))).expect("a box");
            check_size(&alert);
            assert!(alert.text.ends_with(".jsonl"));
            assert!(alert.text.contains('…'));
        }
    }
}
