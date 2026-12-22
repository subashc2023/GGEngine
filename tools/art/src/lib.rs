//! `gg art`'s work: headless Blenders as workers, and the files they read and write
//! (ARCHITECTURE.md's Art).
//!
//! - [`blender`] finds Blender and tells its version.
//! - [`worker`] starts, lists, calls and stops workers: Blenders running
//!   `tools/blender/serve.py`, which runs code sent over the loopback.
//! - [`lint`] finds what in a glTF model the engine or its baker would read wrongly.
//! - [`recipe`] reads recipes, `art/<name>.art`, and tells from their stamps which are stale.
//! - [`draw`] draws pixel art from text, `art/<name>.px`, into sprite sheets.
//! - [`pixel`] makes pictures pixel art: hard alpha, one palette, outlines, normals cut to a few.
//! - [`view`] shows art as a player sees it, and measures how it reads and moves.
//! - [`craft`] drives the Craft apps headless over their MCP servers.
//!
//! Python runs only inside Blender. Everything here is Rust, and nothing links Blender or the Craft
//! apps: both run as programs.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

pub mod blender;
/// The codes of gg-art's failures and lints.
pub mod codes;
pub mod craft;
pub mod draw;
pub mod lint;
pub mod pixel;
pub mod recipe;
mod rules;
pub mod view;
pub mod worker;

use std::{
    ffi::OsString,
    io::Write as _,
    path::{Path, PathBuf},
};

use gg_api::Failure;

/// The engine's `tools/blender`, whose `serve.py` workers run and whose `gg_blender` their code
/// reaches as `gg`.
///
/// It's `GG_BLENDER_SCRIPTS` where set, else the folder in the engine checkout this crate was
/// built from, so scripts and engine stay one version.
///
/// # Errors
///
/// - `art.no_scripts`: the folder has no `serve.py`.
pub fn scripts() -> Result<PathBuf, Failure> {
    let dir = match std::env::var_os("GG_BLENDER_SCRIPTS") {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../blender"),
    };
    let dir = dir.canonicalize().unwrap_or(dir);
    if !dir.join("serve.py").is_file() {
        let message = format!(
            "no serve.py in {}: set GG_BLENDER_SCRIPTS to an engine checkout's tools/blender",
            dir.display()
        );
        return Err(Failure::new(codes::ART_NO_SCRIPTS, message));
    }
    Ok(dir)
}

/// The folder `gg art` keeps its own state in, for this user: workers' records and logs.
///
/// # Errors
///
/// - `art.no_home`: the variables it's made from, HOME or LOCALAPPDATA on Windows, are unset.
pub fn state_dir() -> Result<PathBuf, Failure> {
    user_dir("art")
}

/// `gg setup`'s tools folder, where it installs the Craft apps' command-line tools.
///
/// # Errors
///
/// - `art.no_home`: as [`state_dir`].
pub fn tools_dir() -> Result<PathBuf, Failure> {
    user_dir("tools")
}

fn user_dir(name: &str) -> Result<PathBuf, Failure> {
    base_in(std::env::consts::OS, &|name| std::env::var_os(name))
        .map(|base| base.join(name))
        .ok_or_else(|| {
            let message =
                "can't tell the user's folders: HOME, or LOCALAPPDATA on Windows, is unset";
            Failure::new(codes::ART_NO_HOME, message)
        })
}

/// The base of the engine's folders for this user, as `gg setup`'s `tools_in` makes it.
fn base_in(os: &str, var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let path = |name: &str| {
        let value = PathBuf::from(var(name)?);
        value.is_absolute().then_some(value)
    };
    let base = match os {
        "windows" => path("LOCALAPPDATA")?.join("GGEngine"),
        "macos" => path("HOME")?.join("Library/Application Support/GGEngine"),
        _ => (path("XDG_DATA_HOME"))
            .or_else(|| Some(path("HOME")?.join(".local/share")))?
            .join("ggengine"),
    };
    Some(base)
}

/// Whether test `test` runs, which needs the program `find` looks for: Blender or a Craft app.
///
/// `skip`, an environment variable such as `GG_SKIP_BLENDER_TESTS`, skips it, as CI's jobs set it.
/// Without it, a program not found skips the test, saying why, except in CI (`CI` set).
///
/// # Panics
///
/// - In CI, if the program isn't found and `skip` isn't set.
pub fn test_runs<T>(test: &str, skip: &str, find: impl FnOnce() -> Result<T, Failure>) -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set(skip) {
        println!("{test} skipped: {skip} is set");
        return false;
    }
    let Err(failure) = find() else {
        return true;
    };
    let message = failure.message;
    assert!(!set("CI"), "{message}; {skip} skips it");
    // Past libtest's capture, which keeps a passing test's prints.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stderr leaves nowhere to report to"
    )]
    let _ = writeln!(std::io::stderr(), "{test} skipped: {message}");
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_is_beside_setups_tools() {
        // A home absolute on the host, as `base_in` asks: `/home/a` isn't on Windows.
        let root = std::env::temp_dir().join("home-a");
        let home = |name: &str| (name == "HOME").then(|| root.clone().into_os_string());
        assert_eq!(
            base_in("linux", &home),
            Some(root.join(".local/share/ggengine"))
        );
        assert_eq!(
            base_in("macos", &home),
            Some(root.join("Library/Application Support/GGEngine"))
        );
        assert_eq!(base_in("linux", &|_| None), None);
    }

    #[test]
    fn the_engines_scripts_are_found() {
        let dir = scripts().expect("found");
        assert!(dir.join("gg_blender").join("__init__.py").is_file());
    }
}
