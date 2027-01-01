//! Bound the issuer's output and the time spent waiting for either operator program.

use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::super::pem::LIMIT;

pub(super) fn issue(command: Command) -> io::Result<Vec<u8>> {
    invoke(command, None, Duration::from_secs(300))
        .map_err(|e| io::Error::other(format!("requesting certificate: {e}")))
}

pub(super) fn confirm(command: Command, fingerprint: &str) -> io::Result<()> {
    invoke(command, Some(fingerprint), Duration::from_secs(30))
        .map(|_| ())
        .map_err(|e| io::Error::other(format!("confirming active certificate: {e}")))
}

fn invoke(
    mut command: Command,
    fingerprint: Option<&str>,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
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
    const POLL: Duration = Duration::from_millis(10);
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    };
    let mut bytes = Vec::new();
    if let Some(mut socket) = output {
        // On macOS, setting a read timeout after the issuer closes stdout fails
        // with EINVAL even when the socket still holds the complete bundle.
        socket.set_nonblocking(true)?;
        let mut chunk = [0; 8192];
        loop {
            left()?;
            match socket.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) if bytes.len() + n <= LIMIT as usize => bytes.extend_from_slice(&chunk[..n]),
                Ok(_) => return Err(io::Error::other("issuer output exceeds 1 MiB")),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(left()?.min(POLL));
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
        thread::sleep(left()?.min(POLL));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewal_reads_buffered_output_after_the_issuer_exits() {
        let (reader, writer) = UnixStream::pair().unwrap();
        let mut child = Command::new("/bin/echo")
            .arg("bundle")
            .stdout(OwnedFd::from(writer))
            .spawn()
            .unwrap();
        assert!(child.wait().unwrap().success());
        let deadline = Instant::now() + Duration::from_secs(10);
        assert_eq!(
            collect(&mut child, Some(reader), deadline).unwrap(),
            b"bundle\n"
        );

        // A descendant can keep stdout open even after the issuer exits.
        let (reader, _writer) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + Duration::from_millis(50);
        let error = collect(&mut child, Some(reader), deadline).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn renewal_bounds_issuer_output_and_kills_a_stalled_program() {
        let error =
            invoke(Command::new("/usr/bin/yes"), None, Duration::from_secs(10)).unwrap_err();
        assert!(error.to_string().contains("exceeds"));
        let error = invoke(
            Command::new("/bin/sleep"),
            Some("10"),
            Duration::from_millis(50),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
