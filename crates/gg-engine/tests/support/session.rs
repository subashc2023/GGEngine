//! The tool API's session of a run in this process.

use std::time::{Duration, Instant};
use std::{fs, thread};

use gg_api::Session;

/// The session that app `app`, run in this process, serves the tool API at, once it has written
/// it.
///
/// # Panics
///
/// - The session isn't written within `deadline`.
pub fn session(app: &str, deadline: Duration) -> Session {
    let exe = std::env::current_exe().expect("the test's executable");
    let dir = Session::dir(exe.parent().expect("its directory"));
    let file = dir.join(Session::file_name(app, std::process::id()));
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < deadline, "the run never served the API");
        let text = fs::read(&file).ok();
        if let Some(session) = text.and_then(|text| serde_json::from_slice(&text).ok()) {
            return session;
        }
        thread::sleep(Duration::from_millis(10));
    }
}
