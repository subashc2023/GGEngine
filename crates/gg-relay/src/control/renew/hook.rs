//! Bound the issuer's output and the time spent waiting for either operator program.

use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::super::pem::LIMIT;

pub(super) fn issue(program: &Path) -> io::Result<Vec<u8>> {
    invoke(program, None, Duration::from_secs(300))
        .map_err(|e| io::Error::other(format!("requesting certificate: {e}")))
}

pub(super) fn confirm(program: &Path, fingerprint: &str) -> io::Result<()> {
    invoke(program, Some(fingerprint), Duration::from_secs(30))
        .map(|_| ())
        .map_err(|e| io::Error::other(format!("confirming active certificate: {e}")))
}

fn invoke(program: &Path, fingerprint: Option<&str>, timeout: Duration) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut command = Command::new(program);
    // A socket gives reads a deadline even if a descendant inherits stdout.
    let output = if let Some(fingerprint) = fingerprint {
        command.arg(fingerprint).stdout(Stdio::null());
        None
    } else {
        let (reader, writer) = UnixStream::pair()?;
        command.stdout(OwnedFd::from(writer));
        Some(reader)
    };
    let mut child = command.stdin(Stdio::null()).stderr(Stdio::null()).spawn()?;
    drop(command);
    let result = collect(&mut child, output, deadline);
    if result.is_err() {
        // The process may already have exited. Reap it even if sending the signal fails.
        drop(child.kill());
        drop(child.wait());
    }
    result
}

fn collect(
    child: &mut Child,
    output: Option<UnixStream>,
    deadline: Instant,
) -> io::Result<Vec<u8>> {
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    };
    let mut bytes = Vec::new();
    if let Some(mut socket) = output {
        let mut chunk = [0; 8192];
        loop {
            socket.set_read_timeout(Some(left()?))?;
            match socket.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) if bytes.len() + n <= LIMIT as usize => bytes.extend_from_slice(&chunk[..n]),
                Ok(_) => return Err(io::Error::other("issuer output exceeds 1 MiB")),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                Err(e) => return Err(e),
            }
        }
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(bytes)
            } else {
                Err(io::Error::other(format!("program failed with {status}")))
            };
        }
        thread::sleep(left()?.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewal_bounds_issuer_output_and_kills_a_stalled_program() {
        let error = invoke(Path::new("/usr/bin/yes"), None, Duration::from_secs(10)).unwrap_err();
        assert!(error.to_string().contains("exceeds"));
        let error = invoke(
            Path::new("/bin/sleep"),
            Some("10"),
            Duration::from_millis(50),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
