//! Run the local relay monitor's offline checks where the renewal hooks run.
#![cfg(unix)]

#[test]
fn the_monitor_reports_failures_without_echoing_the_journal() {
    let result = std::process::Command::new("/usr/bin/python3")
        .env_clear()
        .arg("-I")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/monitor/test_health.py"
        ))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}
