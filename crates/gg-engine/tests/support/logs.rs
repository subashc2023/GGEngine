//! The ending of a run's JSON log, for tests of runs that fail as they start.

use std::fs;
use std::path::Path;

/// Asserts that this process's latest log in `dir`, named `prefix…-PID.jsonl`, ends in an error
/// with `code`.
///
/// Other apps' logs share the folder, and a PID can be an earlier run's, so the latest counts.
pub fn assert_ends_in_error(dir: &Path, prefix: &str, code: &str) {
    let ending = format!("-{}.jsonl", std::process::id());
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
    let last = text.lines().last().unwrap_or_default();
    let error =
        last.contains("\"level\":\"ERROR\"") && last.contains(&format!("\"code\":\"{code}\""));
    assert!(error, "{}: {last}", log.display());
}
