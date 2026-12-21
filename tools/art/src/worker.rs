//! Workers: headless Blenders running `tools/blender/serve.py`, which runs the code sent to it.
//!
//! [`start`] records each worker in [`state_dir`](crate::state_dir)'s `workers` folder, a
//! `<port>.json` file the user alone may read, because it holds the worker's token. Later calls,
//! from any process of the user's, find workers there.
//!
//! The protocol is `serve.py`'s: one request a connection, JSON then a NUL byte each way. Every
//! request carries the worker's token, a fresh [`nonce`](gg_api::nonce), which reaches Blender
//! through its environment, never its command line.
//!
//! A worker is killed only while its pid's start time is the one its record holds. So a pid the
//! OS gave another process since, such as the user's own Blender, is never killed.

use std::{
    fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use gg_api::Failure;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::blender::Blender;
use crate::codes;

/// How long a worker has to start listening. Blender starts in a few seconds, more when its
/// first start on a machine compiles shaders.
const START: Duration = Duration::from_secs(120);
/// How long a worker that isn't running a request has to answer a ping.
const PING: Duration = Duration::from_millis(1500);
/// How long a worker asked to quit has to end before it's killed.
const QUIT: Duration = Duration::from_secs(10);
/// How long a killed worker has to end.
const KILLED: Duration = Duration::from_secs(5);
/// The most bytes a worker's reply may hold before its terminating NUL byte: 16 MiB.
const MAX_REPLY_BYTES: usize = 16 << 20;

/// A worker, as its record holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub port: u16,
    pub pid: u32,
    /// The pid's start time as the OS tells it, which tells this worker from a later process
    /// given its pid. Empty where the OS wouldn't say, and such a worker is never killed.
    pub started: String,
    /// The secret its requests carry.
    token: String,
    /// Blender's version, such as `5.3.0`.
    pub blender: String,
    /// The `tools/blender` it serves.
    pub scripts: PathBuf,
    /// Where its output goes.
    pub log: PathBuf,
    /// A name given at its start, to tell workers apart.
    pub tag: Option<String>,
}

impl Record {
    /// The record as `gg art` shows it: all but the token.
    pub fn shown(&self) -> Value {
        json!({
            "port": self.port,
            "pid": self.pid,
            "blender": self.blender,
            "scripts": self.scripts,
            "log": self.log,
            "tag": self.tag,
        })
    }
}

/// What a worker is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Waiting for a request.
    Idle,
    /// Running one, or not answering.
    Busy,
}

/// What a worker runs: code, or a file of it.
#[derive(Clone, Debug)]
pub enum Script {
    Code(String),
    File(PathBuf),
}

/// The folder of workers' records.
fn records() -> Result<PathBuf, Failure> {
    Ok(crate::state_dir()?.join("workers"))
}

/// Starts a worker, tagged `tag`, and records it. It runs on after this process ends, until
/// [`stop`]ped.
///
/// # Errors
///
/// - As [`Blender::find`] and [`scripts`](crate::scripts) fail.
/// - `art.start_failed`: Blender can't be started, ends before it listens, or doesn't listen
///   within 2 minutes. The message has its log's last lines.
/// - `art.io`: its record or log can't be written.
pub fn start(tag: Option<&str>) -> Result<Record, Failure> {
    let blender = Blender::find()?;
    let scripts = crate::scripts()?;
    let dir = records()?;
    let logs = dir.join("logs");
    gg_api::private::create_dir_all(&logs).map_err(|error| io_failure(&logs, &error))?;
    let token = gg_api::nonce().map_err(|error| io_failure(&dir, &error))?;
    let name = gg_api::nonce().map_err(|error| io_failure(&dir, &error))?;
    let name = &name[..16];
    let port_file = dir.join(format!("{name}.port"));
    let log = logs.join(format!("{name}.log"));
    let out = fs::File::create(&log).map_err(|error| io_failure(&log, &error))?;
    let err = out.try_clone().map_err(|error| io_failure(&log, &error))?;
    let mut command = Command::new(&blender.path);
    command
        .args([
            "--background",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
        ])
        .arg(scripts.join("serve.py"))
        .env("GG_ART_TOKEN", &token)
        .env("GG_ART_PORT_FILE", &port_file)
        .stdin(Stdio::null())
        // A file, never a pipe: a pipe nobody reads blocks Blender once full.
        .stdout(out)
        .stderr(err);
    detach(&mut command);
    let failed = |message: String| {
        let message = format!("{message}{}", tail(&log));
        Failure::new(codes::ART_START_FAILED, message)
    };
    let mut child = (command.spawn())
        .map_err(|error| failed(format!("can't start {}: {error}", blender.path.display())))?;
    let port = wait_port(&mut child, &port_file, START, &failed)?;
    let pid = child.id();
    let record = Record {
        port,
        pid,
        started: started(pid).unwrap_or_default(),
        token,
        blender: blender.version_text(),
        scripts,
        log,
        tag: tag.map(str::to_owned),
    };
    record_or_abandon(child, &dir, &record)?;
    Ok(record)
}

/// Kills and reaps `child` when startup fails, so no detached Blender leaks or zombies.
fn abandon(child: &mut std::process::Child) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the worker is being given up on, and it may have ended already"
    )]
    let _ = child.kill();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort reap after killing a failed worker"
    )]
    let _ = child.wait();
}

/// Waits up to `timeout` for `child` to write its port to `port_file`.
///
/// Kills and reaps `child` if it writes invalid port text or times out before listening.
fn wait_port(
    child: &mut std::process::Child,
    port_file: &Path,
    timeout: Duration,
    failed: &dyn Fn(String) -> Failure,
) -> Result<u16, Failure> {
    let began = Instant::now();
    loop {
        if let Ok(text) = fs::read_to_string(port_file) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a stale port file is harmless, and the next start rewrites it"
            )]
            let _ = fs::remove_file(port_file);
            match text.trim().parse::<u16>() {
                Ok(port) => return Ok(port),
                Err(_) => {
                    abandon(child);
                    return Err(failed(format!("it wrote the port {text:?}")));
                }
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(failed(format!("Blender ended before listening, {status}")));
        }
        if began.elapsed() > timeout {
            abandon(child);
            return Err(failed("Blender didn't listen within 2 minutes".to_owned()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Writes `record` in `dir`, or kills and reaps `child` if writing fails, then spawns a reaper.
fn record_or_abandon(
    mut child: std::process::Child,
    dir: &Path,
    record: &Record,
) -> Result<(), Failure> {
    if let Err(error) = write_record(dir, record) {
        abandon(&mut child);
        return Err(error);
    }
    // Reaps it once it ends, while this process lives, as `gg mcp` does for long.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The workers recorded, and what each is doing. Forgets those that ended.
///
/// Files not owned by the current user are skipped and left untouched.
///
/// # Errors
///
/// - `art.io`: the records' folder can't be read.
pub fn list() -> Result<Vec<(Record, State)>, Failure> {
    list_in(&records()?)
}

/// Lists worker records in `dir`, skipping files not owned by the current user without deleting
/// them, and forgetting corrupt or dead records owned by the current user.
fn list_in(dir: &Path) -> Result<Vec<(Record, State)>, Failure> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_failure(dir, &error)),
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let bytes = match gg_api::private::read_owned(&path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(_) => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "an unreadable record is dropped, and a file left behind is dropped next time"
                )]
                let _ = fs::remove_file(&path);
                continue;
            }
        };
        let Ok(record) = serde_json::from_slice::<Record>(&bytes) else {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "an unreadable record is dropped, and a file left behind is dropped next time"
            )]
            let _ = fs::remove_file(&path);
            continue;
        };
        match state(&record) {
            Some(state) => found.push((record, state)),
            None => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "an unreadable record is dropped, and a file left behind is dropped next time"
                )]
                let _ = fs::remove_file(&path);
            }
        }
    }
    found.sort_by_key(|(record, _)| record.port);
    Ok(found)
}

/// What `record`'s worker is doing, or None if it ended.
fn state(record: &Record) -> Option<State> {
    if !alive(record) {
        return None;
    }
    match call(record, json!({"op": "ping"}), Some(PING)) {
        Ok(_) => Some(State::Idle),
        Err(failure) if failure.code == codes::ART_TIMEOUT.as_str() => Some(State::Busy),
        Err(_) => None,
    }
}

/// Whether `record`'s process still runs: its pid's start time is the recorded one.
fn alive(record: &Record) -> bool {
    match started(record.pid) {
        Some(now) => record.started.is_empty() || now == record.started,
        None => false,
    }
}

/// The worker on `port`, or else the first idle one.
///
/// # Errors
///
/// - `art.no_worker`: no worker is on `port`, or none is recorded.
/// - `art.busy`: every worker is running a request.
pub fn find(port: Option<u16>) -> Result<Record, Failure> {
    let workers = list()?;
    if let Some(port) = port {
        let found = workers.into_iter().find(|(record, _)| record.port == port);
        let message = format!("no worker on port {port}: `gg art ls` lists them");
        return found
            .map(|(record, _)| record)
            .ok_or(Failure::new(codes::ART_NO_WORKER, message));
    }
    if workers.is_empty() {
        let message = "no worker: start one with `gg art up`";
        return Err(Failure::new(codes::ART_NO_WORKER, message));
    }
    let idle = workers.iter().find(|(_, state)| *state == State::Idle);
    match idle {
        Some((record, _)) => Ok(record.clone()),
        None => {
            let message = "every worker is running a request: wait, or start another with `gg \
                           art up`";
            Err(Failure::new(codes::ART_BUSY, message))
        }
    }
}

/// Runs `script` on `record`'s worker with `args` as its `args`, waiting at most `timeout`.
///
/// Returns the reply: `result`, `stdout`, `stderr` and `seconds`.
///
/// # Errors
///
/// - `art.script`: the script raised. The message has its traceback and what it printed.
/// - `art.read`: `script` is a file that can't be read.
/// - As [`call`] fails.
pub fn run(
    record: &Record,
    script: &Script,
    args: &Value,
    timeout: Option<Duration>,
) -> Result<Value, Failure> {
    let request = match script {
        Script::Code(code) => json!({"op": "run", "code": code, "args": args}),
        Script::File(path) => {
            let absolute = fs::canonicalize(path).map_err(|error| {
                let message = format!("can't read the script {}: {error}", path.display());
                Failure::new(codes::ART_READ, message)
            })?;
            json!({"op": "run", "path": absolute, "args": args})
        }
    };
    let mut reply = call(record, request, timeout)?;
    if reply["ok"] != json!(true) {
        let error = &reply["error"];
        let mut message = format!(
            "{}: {}\n{}",
            error["type"].as_str().unwrap_or("Error"),
            error["message"].as_str().unwrap_or(""),
            error["traceback"].as_str().unwrap_or("")
        );
        for stream in ["stdout", "stderr"] {
            if let Some(text) = reply[stream].as_str().filter(|text| !text.is_empty()) {
                message += &format!("{stream}:\n{text}");
            }
        }
        return Err(Failure::new(
            codes::ART_SCRIPT,
            message.trim_end().to_owned(),
        ));
    }
    if let Some(object) = reply.as_object_mut() {
        object.remove("ok");
    }
    Ok(reply)
}

/// Sends `request`, with the worker's token added, and waits at most `timeout` for the reply.
///
/// # Errors
///
/// - `art.no_worker`: nothing listens on the worker's port.
/// - `art.timeout`: no reply within `timeout`. The worker may still be running the request.
/// - `art.crashed`: the worker closed the connection without a reply, exceeded the reply size
///   limit, sent malformed framing or non-object JSON, or a socket call failed. The message has
///   its log's last lines.
/// - `art.refused`: the worker refused the request, as for a wrong token.
pub fn call(
    record: &Record,
    mut request: Value,
    timeout: Option<Duration>,
) -> Result<Value, Failure> {
    request["token"] = json!(record.token);
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, record.port));
    let mut stream =
        TcpStream::connect_timeout(&address, Duration::from_secs(2)).map_err(|error| {
            let message = format!("no worker listens on port {}: {error}", record.port);
            Failure::new(codes::ART_NO_WORKER, message)
        })?;
    let timed_out = || {
        let message = format!(
            "the worker on port {} didn't answer in time; it may still be running the request. \
             `gg art down {}` stops it",
            record.port, record.port
        );
        Failure::new(codes::ART_TIMEOUT, message)
    };
    let crashed = |what: String| {
        let message = format!(
            "the worker on port {} {what}{}",
            record.port,
            tail(&record.log)
        );
        Failure::new(codes::ART_CRASHED, message)
    };
    stream
        .set_read_timeout(timeout)
        .map_err(|error| crashed(format!("couldn't set read timeout: {error}")))?;
    let mut bytes = serde_json::to_vec(&request).expect("JSON");
    bytes.push(0);
    stream
        .write_all(&bytes)
        .map_err(|error| crashed(format!("refused the request: {error}")))?;
    let reply = read_reply(&mut stream, MAX_REPLY_BYTES, &timed_out, &crashed)?;
    parse_reply(&reply, record.port, &crashed)
}

/// Reads one NUL-terminated reply from `reader`, capped at `limit` bytes before the NUL.
///
/// Stops at the first NUL byte in each chunk and rejects trailing bytes after it, replies past
/// `limit`, and EOF before the NUL.
fn read_reply(
    reader: &mut impl Read,
    limit: usize,
    timed_out: &dyn Fn() -> Failure,
    crashed: &dyn Fn(String) -> Failure,
) -> Result<Vec<u8>, Failure> {
    let mut reply = Vec::new();
    let mut chunk = [0u8; 1 << 16];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Err(crashed("closed without a reply".to_owned())),
            Ok(read) => {
                let data = &chunk[..read];
                if let Some(nul) = data.iter().position(|&byte| byte == 0) {
                    if reply.len().saturating_add(nul) > limit {
                        return Err(crashed(format!("answered more than {limit} bytes")));
                    }
                    if nul + 1 < data.len() {
                        return Err(crashed(
                            "answered unexpected bytes after its reply's NUL terminator".to_owned(),
                        ));
                    }
                    reply.extend_from_slice(&data[..nul]);
                    return Ok(reply);
                }
                if reply.len().saturating_add(data.len()) > limit {
                    return Err(crashed(format!("answered more than {limit} bytes")));
                }
                reply.extend_from_slice(data);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(timed_out());
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(crashed(format!("failed: {error}"))),
        }
    }
}

/// Parses a worker's JSON reply, requiring a JSON object and mapping token refusal to `art.refused`.
fn parse_reply(
    bytes: &[u8],
    port: u16,
    crashed: &dyn Fn(String) -> Failure,
) -> Result<Value, Failure> {
    let reply: Value = serde_json::from_slice(bytes)
        .map_err(|error| crashed(format!("answered what isn't JSON: {error}")))?;
    if !reply.is_object() {
        return Err(crashed("answered JSON that isn't an object".to_owned()));
    }
    if reply["ok"] != json!(true) && reply["error"]["type"] == "token" {
        let message = format!("the worker on port {port} refused its token");
        return Err(Failure::new(codes::ART_REFUSED, message));
    }
    Ok(reply)
}

/// Stops `record`'s worker: asks it to quit, and kills it if it hasn't within 10 s, as when it's
/// running a request. Forgets its record once it has ended.
///
/// # Errors
///
/// - `art.unkillable`: it didn't quit, and its start time is unknown, so it isn't killed. Or it
///   outlived a kill, and the message says what the kill answered.
pub fn stop(record: &Record) -> Result<(), Failure> {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the worker may have gone, and then stop kills it"
    )]
    let _ = call(record, json!({"op": "quit"}), Some(Duration::from_secs(2)));
    let began = Instant::now();
    while alive(record) && began.elapsed() < QUIT {
        std::thread::sleep(Duration::from_millis(100));
    }
    if alive(record) {
        if record.started.is_empty() {
            let message = format!(
                "the worker on port {} didn't quit, and its pid {}'s start time is unknown, so \
                 it isn't killed",
                record.port, record.pid
            );
            return Err(Failure::new(codes::ART_UNKILLABLE, message));
        }
        let killed = kill(record.pid);
        let began = Instant::now();
        while alive(record) && began.elapsed() < KILLED {
            std::thread::sleep(Duration::from_millis(100));
        }
        if alive(record) {
            let answer = match killed {
                Ok(output) => match String::from_utf8_lossy(&output.stderr).trim() {
                    "" => output.status.to_string(),
                    said => format!("{}: {said}", output.status),
                },
                Err(error) => format!("it didn't run: {error}"),
            };
            let message = format!(
                "the worker on port {} didn't quit, and outlived a kill of its pid {}, which \
                 answered {answer}",
                record.port, record.pid
            );
            return Err(Failure::new(codes::ART_UNKILLABLE, message));
        }
    }
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a record left behind is dropped by the next listing, as its worker has ended"
    )]
    let _ = fs::remove_file(records()?.join(format!("{}.json", record.port)));
    Ok(())
}

fn write_record(dir: &Path, record: &Record) -> Result<(), Failure> {
    let path = dir.join(format!("{}.json", record.port));
    let nonce = gg_api::nonce().map_err(|error| io_failure(dir, &error))?;
    let temp = dir.join(format!(".{}.{}.tmp", record.port, &nonce[..16]));
    let bytes = serde_json::to_vec_pretty(record).expect("JSON");
    // It holds the token: the user's alone (0600 on Unix, owner-only DACL on Windows).
    let mut file = gg_api::private::create_new(&temp).map_err(|error| io_failure(&temp, &error))?;
    let written = file
        .write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| io_failure(&temp, &error));
    drop(file);
    if let Err(failure) = written {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the write's own error is returned, and a temp file left behind is harmless"
        )]
        let _ = fs::remove_file(&temp);
        return Err(failure);
    }
    if let Err(error) = fs::rename(&temp, &path) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the rename's own error is returned, and a temp file left behind is harmless"
        )]
        let _ = fs::remove_file(&temp);
        return Err(io_failure(&path, &error));
    }
    Ok(())
}

/// Runs `command` apart from this process's terminal, so the terminal's Ctrl-C doesn't reach it.
fn detach(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
}

/// When the OS says process `pid` started, as text to compare, or None if it isn't running.
///
/// Linux reads it from `/proc`, because containers such as Debian's image lack `ps`.
fn started(pid: u32) -> Option<String> {
    if cfg!(target_os = "linux") {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        return start_in_stat(&stat);
    }
    let output = if cfg!(windows) {
        let script = format!("(Get-Process -Id {pid}).StartTime.ToString('o')");
        Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .ok()?
    } else {
        let pid = pid.to_string();
        Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid])
            .output()
            .ok()?
    };
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// Field 22 of a `/proc/<pid>/stat` line: the process's start, in clock ticks since boot.
///
/// Field 2, the command's name, is in parentheses and may hold spaces and parentheses. So fields
/// are counted after its end.
fn start_in_stat(stat: &str) -> Option<String> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(19).map(str::to_owned)
}

/// Kills process `pid`, and on Windows what it started, and returns the kill's output.
///
/// Elsewhere it's the shell's `kill`, because systems without procps, such as Debian's container
/// image, have no `kill` program.
fn kill(pid: u32) -> io::Result<std::process::Output> {
    if cfg!(windows) {
        Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output()
    } else {
        Command::new("sh")
            .args(["-c", &format!("kill -KILL {pid}")])
            .output()
    }
}

/// The last lines of the log at `path`, as a message's end, or nothing.
fn tail(path: &Path) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<_> = text.lines().collect();
    let last = &lines[lines.len().saturating_sub(20)..];
    if last.is_empty() {
        return String::new();
    }
    format!(". Its log, {}, ends:\n{}", path.display(), last.join("\n"))
}

fn io_failure(path: &Path, error: &io::Error) -> Failure {
    Failure::new(codes::ART_IO, format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This test process is running, and its start time stays put.
    #[test]
    fn a_running_process_has_a_start_time() {
        let pid = std::process::id();
        let first = started(pid).expect("a start time");
        assert_eq!(started(pid), Some(first));
    }

    /// A `stat` line's start is its 22nd field, whatever its command's name holds.
    #[test]
    fn a_stat_line_s_start_is_its_22nd_field() {
        let stat = "8046 (gg (art) x) S 1 8046 8046 0 -1 4194560 1234 0 0 0 5 3 0 0 20 0 4 0 \
                    123456 1234567 890 18446744073709551615\n";
        assert_eq!(start_in_stat(stat).as_deref(), Some("123456"));
        assert_eq!(start_in_stat("8046 (gg) S 1"), None);
    }

    /// A record never shows its token.
    #[test]
    fn records_show_no_token() {
        let record = Record {
            port: 1,
            pid: 2,
            started: String::new(),
            token: "secret".to_owned(),
            blender: "5.3.0".to_owned(),
            scripts: PathBuf::from("s"),
            log: PathBuf::from("l"),
            tag: None,
        };
        assert!(!record.shown().to_string().contains("secret"));
    }

    /// A worker's record is written atomically via a temporary file, leaving no `.tmp` behind and
    /// replacing an earlier record whole.
    #[test]
    fn write_record_replaces_atomically_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("gg-art-worker-record-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a folder");
        let make = |token: &str| Record {
            port: 4242,
            pid: 99,
            started: "100".to_owned(),
            token: token.to_owned(),
            blender: "5.3.0".to_owned(),
            scripts: PathBuf::from("tools/blender"),
            log: PathBuf::from("worker.log"),
            tag: Some("warm".to_owned()),
        };
        let first = make("token-one");
        write_record(&dir, &first).expect("written");
        let path = dir.join("4242.json");
        let read: Record = serde_json::from_slice(&fs::read(&path).expect("reads")).expect("JSON");
        assert_eq!(read, first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let second = make("token-two-longer");
        write_record(&dir, &second).expect("replaced");
        let read: Record = serde_json::from_slice(&fs::read(&path).expect("reads")).expect("JSON");
        assert_eq!(read, second);
        let names: Vec<String> = fs::read_dir(&dir)
            .expect("listed")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["4242.json"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Every error path during worker startup (invalid port text, startup timeout, and
    /// `write_record` failure) kills and reaps the spawned child process.
    #[test]
    fn start_error_paths_kill_and_reap_child() {
        let spawn_sleeper = || {
            #[cfg(windows)]
            let mut command = Command::new("ping");
            #[cfg(windows)]
            command.args(["-n", "60", "127.0.0.1"]);
            #[cfg(not(windows))]
            let mut command = Command::new("sleep");
            #[cfg(not(windows))]
            command.arg("60");
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("sleeper starts")
        };
        let dir =
            std::env::temp_dir().join(format!("gg-art-worker-start-err-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a folder");
        let failed = |message: String| Failure::new(codes::ART_START_FAILED, message);

        // 1. Invalid port text kills and reaps child.
        let port_file = dir.join("bad.port");
        fs::write(&port_file, "not-a-port").expect("port file");
        let mut child = spawn_sleeper();
        let err = wait_port(&mut child, &port_file, Duration::from_secs(5), &failed)
            .expect_err("invalid port fails");
        assert_eq!(err.code, codes::ART_START_FAILED.as_str());
        assert!(child.try_wait().expect("reaped").is_some(), "reaped");

        // 2. Startup timeout kills and reaps child.
        let missing_port = dir.join("missing.port");
        let mut child = spawn_sleeper();
        let err = wait_port(
            &mut child,
            &missing_port,
            Duration::from_millis(50),
            &failed,
        )
        .expect_err("timeout fails");
        assert_eq!(err.code, codes::ART_START_FAILED.as_str());
        assert!(child.try_wait().expect("reaped").is_some(), "reaped");

        // 3. `write_record` failure kills and reaps child.
        let not_a_dir = dir.join("file-not-dir");
        fs::write(&not_a_dir, b"x").expect("blocking file");
        let child = spawn_sleeper();
        let pid = child.id();
        let initial = started(pid);
        assert!(initial.is_some(), "child running before failure");
        let record = Record {
            port: 4321,
            pid,
            started: initial.clone().unwrap_or_default(),
            token: "t".to_owned(),
            blender: "5.3.0".to_owned(),
            scripts: PathBuf::from("s"),
            log: PathBuf::from("l"),
            tag: None,
        };
        let err = record_or_abandon(child, &not_a_dir, &record).expect_err("write fails");
        assert_eq!(err.code, codes::ART_IO.as_str());
        assert_ne!(started(pid), initial, "child killed and reaped");

        let _ = fs::remove_dir_all(&dir);
    }

    struct ScriptedReader {
        steps: std::collections::VecDeque<io::Result<Vec<u8>>>,
    }

    impl ScriptedReader {
        fn new(steps: impl IntoIterator<Item = io::Result<Vec<u8>>>) -> Self {
            Self {
                steps: steps.into_iter().collect(),
            }
        }
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(step) = self.steps.pop_front() else {
                return Ok(0);
            };
            let bytes = step?;
            let count = bytes.len().min(buf.len());
            buf[..count].copy_from_slice(&bytes[..count]);
            if count < bytes.len() {
                self.steps.push_front(Ok(bytes[count..].to_vec()));
            }
            Ok(count)
        }
    }

    /// Framing stops at the first NUL byte, handles multi-chunk reads and EINTR, and rejects
    /// trailing bytes after NUL or EOF before NUL.
    #[test]
    fn read_reply_handles_chunks_mid_chunk_nul_and_errors() {
        let timed_out = || Failure::new(codes::ART_TIMEOUT, "timed out");
        let crashed = |what: String| Failure::new(codes::ART_CRASHED, what);

        // Multi-chunk reply with an Interrupted retry succeeds.
        let mut reader = ScriptedReader::new([
            Ok(b"{\"ok\":".to_vec()),
            Err(io::Error::new(io::ErrorKind::Interrupted, "eintr")),
            Ok(b"true}\0".to_vec()),
        ]);
        let bytes = read_reply(&mut reader, 64, &timed_out, &crashed).expect("valid framed reply");
        assert_eq!(bytes, br#"{"ok":true}"#);

        // A NUL byte mid-chunk with trailing bytes fails cleanly instead of looping or keeping junk.
        let mut reader = ScriptedReader::new([Ok(b"{\"ok\":true}\0trailing".to_vec())]);
        let err =
            read_reply(&mut reader, 64, &timed_out, &crashed).expect_err("trailing bytes refused");
        assert_eq!(err.code, codes::ART_CRASHED.as_str());

        // EOF without a terminating NUL fails with art.crashed.
        let mut reader = ScriptedReader::new([Ok(b"{\"ok\":true}".to_vec())]);
        let err = read_reply(&mut reader, 64, &timed_out, &crashed).expect_err("eof refused");
        assert_eq!(err.code, codes::ART_CRASHED.as_str());

        // Socket timeout maps to art.timeout.
        let mut reader =
            ScriptedReader::new([Err(io::Error::new(io::ErrorKind::TimedOut, "timeout"))]);
        let err = read_reply(&mut reader, 64, &timed_out, &crashed).expect_err("timeout");
        assert_eq!(err.code, codes::ART_TIMEOUT.as_str());
    }

    /// Replies larger than the byte cap fail cleanly before unbounded buffering.
    #[test]
    fn read_reply_enforces_size_limit() {
        let timed_out = || Failure::new(codes::ART_TIMEOUT, "timed out");
        let crashed = |what: String| Failure::new(codes::ART_CRASHED, what);

        // Exact limit before NUL succeeds, even across chunks.
        let mut reader = ScriptedReader::new([Ok(b"12345678".to_vec()), Ok(b"\0".to_vec())]);
        let bytes = read_reply(&mut reader, 8, &timed_out, &crashed).expect("exact limit fits");
        assert_eq!(bytes, b"12345678");

        // One byte past limit in a single NUL-terminated chunk fails.
        let mut reader = ScriptedReader::new([Ok(b"123456789\0".to_vec())]);
        let err = read_reply(&mut reader, 8, &timed_out, &crashed).expect_err("over limit");
        assert_eq!(err.code, codes::ART_CRASHED.as_str());

        // Exceeding the limit across chunks without a NUL fails immediately.
        let mut reader = ScriptedReader::new([
            Ok(b"12345".to_vec()),
            Ok(b"6789".to_vec()),
            Ok(b"\0".to_vec()),
        ]);
        let err = read_reply(&mut reader, 8, &timed_out, &crashed).expect_err("over limit");
        assert_eq!(err.code, codes::ART_CRASHED.as_str());
    }

    /// Invalid JSON and non-object JSON replies fail with art.crashed; token refusal maps to
    /// art.refused.
    #[test]
    fn parse_reply_rejects_invalid_and_non_object_json() {
        let crashed = |what: String| Failure::new(codes::ART_CRASHED, what);

        for invalid in [
            b"{bad".as_slice(),
            br#"{"ok":NaN}"#,
            b"null",
            b"[]",
            b"123",
            b"\"hi\"",
            b"true",
        ] {
            let err = parse_reply(invalid, 4242, &crashed).expect_err("invalid reply refused");
            assert_eq!(err.code, codes::ART_CRASHED.as_str(), "{invalid:?}");
        }

        let refused = parse_reply(
            br#"{"ok":false,"error":{"type":"token","message":"a wrong token"}}"#,
            4242,
            &crashed,
        )
        .expect_err("token refused");
        assert_eq!(refused.code, codes::ART_REFUSED.as_str());

        let ok = parse_reply(br#"{"ok":true,"result":42}"#, 4242, &crashed).expect("valid object");
        assert_eq!(ok["result"], json!(42));
    }

    /// `list_in` skips non-regular/unowned `.json` entries without deleting them, while pruning
    /// malformed owned records.
    #[test]
    fn list_in_skips_non_owned_entries_without_deleting_them() {
        let dir = std::env::temp_dir().join(format!("gg-art-worker-list-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        gg_api::private::create_dir_all(&dir).expect("private dir");
        // A directory with `.json` extension yields `Ok(None)` from `read_owned` and must stay.
        let non_file = dir.join("9999.json");
        fs::create_dir(&non_file).expect("dir entry");
        // A corrupt owned record is pruned.
        let corrupt = dir.join("8888.json");
        let mut file = gg_api::private::create_new(&corrupt).expect("owned corrupt file");
        file.write_all(b"{bad json").expect("written");
        drop(file);

        let listed = list_in(&dir).expect("listed");
        assert!(listed.is_empty());
        assert!(
            non_file.is_dir(),
            "entries skipped by read_owned must not be deleted"
        );
        assert!(!corrupt.exists(), "corrupt owned record is pruned");
        let _ = fs::remove_dir_all(&dir);
    }
}
