//! Finding Blender, and telling its version.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use gg_api::Failure;

use crate::codes;

/// The oldest Blender workers run on: `tools/blender` is written against its Python API, which
/// changes between releases.
pub const OLDEST: (u32, u32) = (5, 3);

/// A Blender found, and its version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blender {
    pub path: PathBuf,
    /// Major, minor and patch, as `--version` prints them.
    pub version: (u32, u32, u32),
}

impl Blender {
    /// The Blender workers run: `GG_BLENDER` where set, else the OS's usual install, else
    /// `blender` on the PATH.
    ///
    /// # Errors
    ///
    /// - `art.no_blender`: none of those runs. The message names where it looked.
    /// - `art.old_blender`: it's older than [`OLDEST`].
    pub fn find() -> Result<Self, Failure> {
        let mut tried = Vec::new();
        for path in candidates() {
            match version(&path) {
                Some(version) => {
                    let blender = Self { path, version };
                    return blender.check();
                }
                None => tried.push(path.display().to_string()),
            }
        }
        let message = format!(
            "no Blender: tried {}. Install Blender {}.{} or later, or set GG_BLENDER to its \
             executable",
            tried.join(", "),
            OLDEST.0,
            OLDEST.1
        );
        Err(Failure::new(codes::ART_NO_BLENDER, message))
    }

    fn check(self) -> Result<Self, Failure> {
        let (major, minor, _) = self.version;
        if (major, minor) < OLDEST {
            let message = format!(
                "{} is Blender {major}.{minor}, older than {}.{}, which workers need",
                self.path.display(),
                OLDEST.0,
                OLDEST.1
            );
            return Err(Failure::new(codes::ART_OLD_BLENDER, message));
        }
        Ok(self)
    }

    /// The version as text, such as `5.3.0`.
    pub fn version_text(&self) -> String {
        let (major, minor, patch) = self.version;
        format!("{major}.{minor}.{patch}")
    }
}

/// Where Blender may be, in the order tried.
fn candidates() -> Vec<PathBuf> {
    if let Some(path) = std::env::var_os("GG_BLENDER") {
        return vec![PathBuf::from(path)];
    }
    let mut found = Vec::new();
    if cfg!(target_os = "macos") {
        found.push(PathBuf::from(
            "/Applications/Blender.app/Contents/MacOS/Blender",
        ));
        if let Some(home) = std::env::var_os("HOME") {
            found.push(Path::new(&home).join("Applications/Blender.app/Contents/MacOS/Blender"));
        }
    }
    if cfg!(windows) {
        // The installer's folder is `Blender X.Y`: the newest first.
        let root = Path::new(r"C:\Program Files\Blender Foundation");
        let mut versions: Vec<_> = (std::fs::read_dir(root).into_iter().flatten())
            .filter_map(|entry| Some(entry.ok()?.path()))
            .collect();
        versions.sort();
        found.extend(
            versions
                .into_iter()
                .rev()
                .map(|dir| dir.join("blender.exe")),
        );
    }
    found.push(PathBuf::from(if cfg!(windows) {
        "blender.exe"
    } else {
        "blender"
    }));
    found
}

/// The version `path --version` prints, or None if it doesn't run or prints no version.
fn version(path: &Path) -> Option<(u32, u32, u32)> {
    let output = Command::new(path).arg("--version").output().ok()?;
    parse_version(&String::from_utf8_lossy(&output.stdout))
}

/// The version in `--version`'s first line, `Blender 5.3.0`.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let line = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Blender "))?;
    let mut parts = line.split_whitespace().next()?.split('.');
    let mut next = || parts.next().and_then(|part| part.parse().ok());
    Some((next()?, next()?, next().unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_from_the_first_line() {
        let text = "Blender 5.3.0\n\tbuild date: 2026-11-10\n";
        assert_eq!(parse_version(text), Some((5, 3, 0)));
        assert_eq!(parse_version("Blender 4.2 LTS\n"), Some((4, 2, 0)));
        assert_eq!(parse_version("Color management: ...\n"), None);
    }

    #[test]
    fn older_blenders_are_refused() {
        let old = Blender {
            path: PathBuf::from("blender"),
            version: (4, 5, 2),
        };
        assert_eq!(
            old.check().expect_err("old").code,
            codes::ART_OLD_BLENDER.as_str()
        );
        let new = Blender {
            path: PathBuf::from("blender"),
            version: (5, 3, 1),
        };
        assert_eq!(new.clone().check(), Ok(new));
    }
}
