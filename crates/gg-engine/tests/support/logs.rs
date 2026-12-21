//! The ending of a run's JSON log, for tests of runs that fail as they start.

use std::fs;
use std::path::Path;

use serde_json::Value;

/// Asserts that this process's latest log in `dir`, named `prefix…-PID.jsonl`, ends in an error
/// with `code`.
pub fn assert_ends_in_error(dir: &Path, prefix: &str, code: &str) {
    assert_process_ends_in_error(dir, prefix, std::process::id(), code);
}

/// Like [`assert_ends_in_error`], for the process of ID `pid`. Returns the log's last event.
///
/// Other apps' logs share the folder, and a PID can be an earlier run's, so the latest counts.
/// Names compare by their app's name first, so `prefix` names the app and the time decides.
pub fn assert_process_ends_in_error(dir: &Path, prefix: &str, pid: u32, code: &str) -> Value {
    assert!(!prefix.is_empty(), "the prefix names the run's app");
    let ending = format!("-{pid}.jsonl");
    let log = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            name.starts_with(prefix) && name.ends_with(&ending)
        })
        .max()
        .expect("the run's log");
    let text = fs::read_to_string(&log).expect("the log");
    let last = text.lines().next_back().expect("a log event");
    let event: Value = serde_json::from_str(last)
        .unwrap_or_else(|error| panic!("{}: {error}: {last}", log.display()));
    assert_eq!(event["level"], "ERROR", "{}: {event}", log.display());
    assert_eq!(event["code"], code, "{}: {event}", log.display());
    event
}
