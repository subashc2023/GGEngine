//! Exercise the local relay directory, launcher and offline Ohio plan.
#![cfg(unix)]

#[test]
fn only_approved_hosts_can_start_a_temporary_relay() {
    for suite in ["test_broker.py", "test_play.py", "test_ohio.py"] {
        let result = std::process::Command::new("/usr/bin/python3")
            .env_clear()
            .env("GG_TEST_RELAY", env!("CARGO_BIN_EXE_gg-relay"))
            .arg("-I")
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("demand")
                    .join(suite),
            )
            .output()
            .unwrap();
        assert!(result.status.success(), "{suite}: {result:?}");
    }
}
