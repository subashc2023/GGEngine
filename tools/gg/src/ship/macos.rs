//! macOS app signatures and optional notarization.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gg_api::Failure;
use serde_json::Value;

use crate::{cli, codes};

pub(crate) enum Signing {
    AdHoc,
    Developer {
        fingerprint: String,
        profile: Option<String>,
    },
}

impl Signing {
    pub(crate) fn new(
        fingerprint: Option<String>,
        profile: Option<String>,
    ) -> Result<Self, Failure> {
        let Some(fingerprint) = fingerprint else {
            if profile.is_some() {
                return Err(cli::bad("`--notarize` needs `--developer-id`".to_owned()));
            }
            return Ok(Self::AdHoc);
        };
        if fingerprint.len() != 40 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(cli::bad(
                "`--developer-id` takes the Developer ID Application certificate's 40 hex digits"
                    .to_owned(),
            ));
        }
        if profile.as_ref().is_some_and(|name| {
            name.trim().is_empty() || name.starts_with('-') || name.contains(char::is_control)
        }) {
            return Err(cli::bad(
                "`--notarize` takes a notarytool Keychain profile name".to_owned(),
            ));
        }
        Ok(Self::Developer {
            fingerprint,
            profile,
        })
    }

    /// Check the tools and identity before the build. Only an explicit flag can request an upload.
    pub(super) fn check(&self) -> Result<(), Failure> {
        let Self::Developer {
            fingerprint,
            profile,
        } = self
        else {
            return Ok(());
        };
        if !cfg!(target_os = "macos") {
            return Err(failed("`--developer-id` requires macOS"));
        }
        let identities = run(
            Command::new("/usr/bin/security").args(["find-identity", "-v", "-p", "codesigning"]),
            "security find-identity",
        )?;
        if !has_identity(&identities, fingerprint) {
            return Err(failed(
                "no valid Developer ID Application identity matches `--developer-id` in the Keychain",
            ));
        }
        if profile.is_some() {
            for tool in ["notarytool", "stapler"] {
                run(Command::new("/usr/bin/xcrun").args(["--find", tool]), tool)?;
            }
        }
        Ok(())
    }

    pub(super) fn sign(
        &self,
        app: &Path,
        libraries: &[PathBuf],
    ) -> Result<Option<String>, Failure> {
        self.sign_with(app, libraries, run)
    }

    fn sign_with(
        &self,
        app: &Path,
        libraries: &[PathBuf],
        mut execute: impl FnMut(&mut Command, &str) -> Result<Vec<u8>, Failure>,
    ) -> Result<Option<String>, Failure> {
        // Sign inside out. The hardened runtime loads bundled libraries signed by the same team.
        for path in libraries.iter().map(PathBuf::as_path).chain([app]) {
            let mut sign = Command::new("/usr/bin/codesign");
            sign.arg("--force");
            match self {
                Self::AdHoc => sign.args(["--sign", "-"]),
                Self::Developer { fingerprint, .. } => {
                    sign.args(["--options", "runtime", "--timestamp", "--sign", fingerprint])
                }
            };
            execute(sign.arg(path), "codesign")?;
        }
        let mut verify = Command::new("/usr/bin/codesign");
        verify.args(["--verify", "--deep", "--strict", "--verbose=2"]);
        if let Self::Developer { fingerprint, .. } = self {
            // Match the chosen certificate and require an Apple trust anchor before uploading.
            verify.arg(format!(
                r#"-R=anchor apple generic and certificate leaf = H"{fingerprint}""#
            ));
        }
        execute(verify.arg(app), "codesign --verify")?;
        let Self::Developer {
            profile: Some(profile),
            ..
        } = self
        else {
            return Ok(None);
        };

        // Apple takes a ZIP but staples the app itself. Never ship the pre-stapling archive.
        // https://developer.apple.com/documentation/security/customizing-the-notarization-workflow
        let zip = app.with_extension("zip");
        execute(
            Command::new("/usr/bin/ditto")
                .args(["-c", "-k", "--keepParent"])
                .arg(app)
                .arg(&zip),
            "ditto",
        )?;
        let answer = execute(
            Command::new("/usr/bin/xcrun")
                .args(["notarytool", "submit"])
                .arg(&zip)
                .args([
                    "--keychain-profile",
                    profile,
                    "--wait",
                    "--timeout",
                    "1h",
                    "--output-format",
                    "json",
                ]),
            "notarytool submit",
        )?;
        fs::remove_file(&zip).map_err(|error| failed(format!("can't remove the ZIP: {error}")))?;
        let id = accepted(&answer)?;
        for action in ["staple", "validate"] {
            execute(
                Command::new("/usr/bin/xcrun")
                    .args(["stapler", action])
                    .arg(app),
                &format!("stapler {action}"),
            )?;
        }
        execute(&mut verify, "codesign --verify")?;
        execute(
            Command::new("/usr/bin/syspolicy_check")
                .arg("distribution")
                .arg(app),
            "syspolicy_check distribution",
        )?;
        Ok(Some(id))
    }
}

fn has_identity(list: &[u8], fingerprint: &str) -> bool {
    String::from_utf8_lossy(list).lines().any(|line| {
        let Some((entry, name)) = line.split_once('"') else {
            return false;
        };
        name.starts_with("Developer ID Application: ")
            && entry
                .split_whitespace()
                .next_back()
                .is_some_and(|hash| hash.eq_ignore_ascii_case(fingerprint))
    })
}

/// Only the submission ID may pass from the tool's output to gg's diagnostics.
fn accepted(answer: &[u8]) -> Result<String, Failure> {
    let response: Value =
        serde_json::from_slice(answer).map_err(|_| failed("notarytool returned invalid JSON"))?;
    let id = response["id"]
        .as_str()
        .filter(|id| {
            id.len() == 36
                && id.bytes().enumerate().all(|(index, byte)| {
                    if matches!(index, 8 | 13 | 18 | 23) {
                        byte == b'-'
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                })
        })
        .ok_or_else(|| failed("notarytool returned no submission ID"))?;
    if response["status"] != "Accepted" {
        return Err(failed(format!(
            "Apple didn't accept the app. Check `xcrun notarytool log {id} --keychain-profile PROFILE`"
        )));
    }
    Ok(id.to_owned())
}

fn failed(message: impl Into<String>) -> Failure {
    Failure::new(codes::GG_SIGN, message.into())
}

/// Don't echo arguments or output. Keychain tools may name accounts or credentials.
fn run(command: &mut Command, step: &str) -> Result<Vec<u8>, Failure> {
    let output = command
        .output()
        .map_err(|error| failed(format!("can't run {step}: {error}")))?;
    if !output.status.success() {
        return Err(failed(format!("{step} failed ({})", output.status)));
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CERT: &str = "aaaabbbbccccddddeeeeffff0000111122223333";
    const ID: &str = "0a0b0c0d-0000-1111-2222-333344445555";

    #[test]
    fn a_developer_id_must_match_the_application_certificate_exactly() {
        let identities = format!(
            "  1) {} \"Developer ID Application: Example (TEAM)\"\n  1 valid identities found\n",
            CERT.to_uppercase()
        );
        assert!(has_identity(identities.as_bytes(), CERT));
        let installer = identities.replace("Application", "Installer");
        assert!(!has_identity(installer.as_bytes(), CERT));
        assert!(!has_identity(
            identities.as_bytes(),
            &CERT.replace('a', "f")
        ));
        for profile in ["", "   ", "--password", "test\nkey"] {
            assert!(Signing::new(Some(CERT.into()), Some(profile.into())).is_err());
        }
    }

    #[test]
    fn a_local_build_never_submits_an_app_to_apple() {
        for cert in [None, Some(CERT)] {
            let signing = Signing::new(cert.map(String::from), None).expect("sign locally");
            let mut steps = Vec::new();
            let id = signing.sign_with(Path::new("Shards.app"), &[], |command, step| {
                steps.push(step.to_owned());
                if step == "codesign" {
                    let identity = command
                        .get_args()
                        .skip_while(|arg| *arg != "--sign")
                        .nth(1)
                        .unwrap();
                    assert_eq!(identity, cert.unwrap_or("-"));
                }
                Ok(Vec::new())
            });
            assert_eq!(id, Ok(None));
            assert_eq!(steps, ["codesign", "codesign --verify"]);
        }
    }

    #[test]
    fn only_an_accepted_app_is_stapled_and_checked_for_distribution() {
        let signing = Signing::new(Some(CERT.into()), Some("private profile".into())).unwrap();
        let dir = super::super::tests::scratch("notarize");
        let app = dir.join("Shards.app");
        let libraries = [app.join("Contents/Frameworks/loader.dylib")];
        for status in ["Accepted", "Invalid", "In Progress"] {
            let mut steps = Vec::new();
            let mut signed = Vec::new();
            let result = signing.sign_with(&app, &libraries, |command, step| {
                steps.push(step.to_owned());
                let args: Vec<_> = command
                    .get_args()
                    .map(|arg| arg.to_str().unwrap())
                    .collect();
                match step {
                    "codesign" => {
                        assert!(args.contains(&"--timestamp"));
                        assert!(args.windows(2).any(|pair| pair == ["--options", "runtime"]));
                        signed.push(PathBuf::from(args.last().unwrap()));
                    }
                    "codesign --verify" => {
                        assert!(args.contains(&"--strict") && args.contains(&"--deep"));
                        assert!(args.iter().any(|arg| arg.contains(CERT)));
                    }
                    "ditto" => fs::write(args.last().unwrap(), b"zip").unwrap(),
                    "notarytool submit" => {
                        assert!(
                            args.windows(2)
                                .any(|pair| pair == ["--keychain-profile", "private profile"])
                        );
                        assert!(args.contains(&"--wait"));
                        let answer =
                            serde_json::json!({"id":ID, "status":status, "message":"private"});
                        return Ok(answer.to_string().into_bytes());
                    }
                    _ => {}
                }
                Ok(Vec::new())
            });
            assert_eq!(signed, [libraries[0].clone(), app.clone()]);
            assert!(!app.with_extension("zip").exists());
            if status == "Accepted" {
                assert_eq!(result, Ok(Some(ID.to_owned())));
                assert_eq!(
                    &steps[5..],
                    [
                        "stapler staple",
                        "stapler validate",
                        "codesign --verify",
                        "syspolicy_check distribution"
                    ]
                );
            } else {
                let error = result.unwrap_err();
                assert!(error.message.contains(ID));
                assert!(!error.message.contains("private"));
                assert_eq!(steps.last().unwrap(), "notarytool submit");
            }
        }
        fs::remove_dir(dir).unwrap();
        for answer in ["private", r#"{"status":"Accepted","id":"private"}"#] {
            assert!(
                !accepted(answer.as_bytes())
                    .unwrap_err()
                    .message
                    .contains("private")
            );
        }
    }
}
