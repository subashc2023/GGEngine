//! Run one scheduled certificate check outside the relay and the game.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::ExitCode;

use rustls::pki_types::{ServerName, UnixTime};
use tracing::{error, info};

use super::{invalid, trust::Hex};
use crate::codes;

mod bundle;
mod hook;
#[cfg(test)]
mod tests;
mod validate;

const HELP: &str = "\
Usage: gg-relay renew --bundle FILE --ca FILE (--relay-name NAME | --host)
                      --before SECONDS --issuer PROGRAM [--confirm PROGRAM]

Check one installed PEM bundle. Run on a timer as the owner of the file and directory.
Use absolute paths. The relay or game reads the same file for the chain and key.

  --bundle FILE       Private regular file, mode 0600 or 0640, in a directory
                      only the operator can write. Renewal replaces it by rename.
  --ca FILE           Independent PEM trust roots, up to 1 MiB.
  --relay-name NAME   Verify a relay certificate for this DNS name or IP address.
  --host              Verify a game host's TLS client certificate instead.
  --before SECONDS    Renew within this many seconds of the first chain expiry.
                      Choose a positive value shorter than the new lifetime.
  --issuer PROGRAM    When due, run with no arguments. Write only the PEM leaf,
                      intermediates and unencrypted key to stdout, in that order.
                      Maximum 1 MiB and 5 minutes. Omit roots.
  --confirm PROGRAM   On every successful check, verify the live service within
                      30 seconds. The only argument is the expected leaf SHA-256
                      fingerprint in lowercase hex. Exit 0 on a match.

Both programs get GG_RENEW_ROLE (relay or host), GG_RENEW_BUNDLE, GG_RENEW_CA
and GG_RENEW_BEFORE (seconds). Only relay jobs set GG_RENEW_RELAY_NAME.
Programs run directly without a shell. Their diagnostics are discarded.
Watch relay.renewal. Publication alone does not confirm a live rotation.
Exits 2 on bad arguments, 1 on failure and 0 on success. A failed confirmation
leaves the published file in place and the next check tries confirmation again.
";

enum Role {
    Host,
    Relay(ServerName<'static>),
}

struct Job {
    role: Role,
    bundle: PathBuf,
    ca: PathBuf,
    before: i64,
    issuer: PathBuf,
    confirm: Option<PathBuf>,
}

impl Job {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Self>, &'static str> {
        let (mut bundle, mut ca, mut issuer, mut confirm) = (None, None, None, None);
        let (mut before, mut role) = (None, None);
        while let Some(arg) = args.next() {
            let arg = arg.to_str().ok_or("expected a flag")?;
            match arg {
                "-h" | "--help" => return Ok(None),
                "--host" if role.is_none() => role = Some(Role::Host),
                "--relay-name" if role.is_none() => {
                    let name = args
                        .next()
                        .and_then(|s| s.into_string().ok())
                        .and_then(|s| ServerName::try_from(s).ok())
                        .ok_or("--relay-name needs a DNS name or IP address")?;
                    role = Some(Role::Relay(name));
                }
                "--before" if before.is_none() => {
                    before = Some(
                        args.next()
                            .and_then(|s| s.to_str()?.parse::<i64>().ok())
                            .filter(|&s| s > 0)
                            .ok_or("--before needs a positive number of seconds")?,
                    );
                }
                "--bundle" | "--ca" | "--issuer" | "--confirm" => {
                    let field = match arg {
                        "--bundle" => &mut bundle,
                        "--ca" => &mut ca,
                        "--issuer" => &mut issuer,
                        _ => &mut confirm,
                    };
                    let path = args
                        .next()
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                        .ok_or("files and programs need absolute paths")?;
                    if field.replace(path).is_some() {
                        return Err("repeated renewal option");
                    }
                }
                _ => return Err("unknown, conflicting or repeated renewal option"),
            }
        }
        Ok(Some(Self {
            role: role.ok_or("choose --host or --relay-name")?,
            bundle: bundle.ok_or("missing --bundle")?,
            ca: ca.ok_or("missing --ca")?,
            before: before.ok_or("missing --before")?,
            issuer: issuer.ok_or("missing --issuer")?,
            confirm,
        }))
    }

    fn role(&self) -> &'static str {
        match self.role {
            Role::Relay(_) => "relay",
            Role::Host => "host",
        }
    }

    // Bind both programs to the same identity the job validates. A host must
    // never inherit a relay name from the scheduler.
    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("GG_RENEW_ROLE", self.role())
            .env("GG_RENEW_BEFORE", self.before.to_string())
            .env("GG_RENEW_BUNDLE", &self.bundle)
            .env("GG_RENEW_CA", &self.ca);
        match &self.role {
            Role::Host => cmd.env_remove("GG_RENEW_RELAY_NAME"),
            Role::Relay(name) => cmd.env("GG_RENEW_RELAY_NAME", name.to_str().as_ref()),
        };
        cmd
    }

    fn check(&self) -> io::Result<()> {
        let file = bundle::Bundle::open(&self.bundle)?;
        let roots = validate::roots(&self.ca)?;
        let (current, expiry) = validate::current(file.bytes())?;
        let role = self.role();
        let code = codes::RELAY_RENEWAL.as_str();
        let now = UnixTime::now();
        let fingerprint = if expiry.saturating_sub(now.as_secs() as i64) > self.before {
            validate::validate(file.bytes(), &self.role, &roots, now)?;
            info!(code, role, status = "current", fingerprint = %Hex(&current), expiry,
                "Certificate renewal is not due");
            current
        } else {
            info!(code, role, status = "due", fingerprint = %Hex(&current), expiry,
                "Requesting a replacement certificate");
            let pem = hook::issue(self.command(&self.issuer))?;
            // Issuance can take minutes. Check validity and the next deadline at publication.
            let now = UnixTime::now();
            let (next, renewed) = validate::validate(&pem, &self.role, &roots, now)?;
            if renewed <= expiry || renewed.saturating_sub(now.as_secs() as i64) <= self.before {
                return Err(invalid("replacement chain already needs renewal"));
            }
            file.publish(&pem)?;
            info!(code, role, status = "published", fingerprint = %Hex(&next), expiry = renewed,
                "Published the replacement certificate and key");
            next
        };
        if let Some(program) = &self.confirm {
            hook::confirm(self.command(program), &Hex(&fingerprint).to_string())?;
            info!(code, role, status = "confirmed", fingerprint = %Hex(&fingerprint),
                "The activation check confirmed the live certificate");
        }
        Ok(())
    }
}

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    let job = match Job::parse(args) {
        Ok(Some(job)) => job,
        Ok(None) => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Err(why) => {
            eprintln!("error: {why}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    gg_core::log::init("relay", None, true);
    match job.check() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(code = codes::RELAY_RENEWAL.as_str(), role = job.role(), status = "failed",
                bundle = %job.bundle.display(), %error, "Certificate renewal check failed");
            ExitCode::FAILURE
        }
    }
}
