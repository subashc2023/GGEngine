//! `gg art`'s work: recipes, pixel art, views, comparisons and the Craft apps (ARCHITECTURE.md's Art).
//!
//! - [`lint`] finds what in a glTF model the engine or its baker would read wrongly.
//! - [`recipe`] reads recipes, `art/<name>.art`, and tells from their stamps which are stale.
//! - [`draw`] draws pixel art from text, `art/<name>.px`, into sprite sheets.
//! - [`cells`] finds what scenes show by a sheet's cells' numbers, and what a new layout moved from it.
//! - [`pixel`] makes pictures pixel art: hard alpha, one palette, outlines, normals cut to a few.
//! - [`view`] shows art as a player sees it, and measures how it reads and moves.
//! - [`trim`] cuts a finished sheet's PNGs down to what shows, and gives them back as they were.
//! - [`font`] shows the letters that `.font` files draw, at the sizes games use.
//! - [`pieces`] finds pieces of art in files and folders, and pairs two sets of them by name.
//! - [`compare`] measures how far each piece is from its partner, and shows where.
//! - [`style`] measures how a set of pieces looks, and what sets another apart from it.
//! - [`lineup`] lays pairs out for a judge who doesn't know whose is which, and marks the answers.
//! - [`craft`] drives the Craft apps headless over their MCP servers.
//!
//! Nothing links the Craft apps: they run as programs.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

mod canvas;
pub mod cells;
mod chance;
/// The codes of gg-art's failures and lints.
pub mod codes;
pub mod compare;
pub mod craft;
pub mod draw;
pub mod font;
mod ground;
pub mod lineup;
pub mod lint;
pub mod pieces;
pub mod pixel;
pub mod recipe;
mod rules;
mod shape;
pub mod style;
pub mod trim;
pub mod view;

use std::{ffi::OsString, io::Write as _, path::PathBuf};

use gg_api::Failure;

/// The folder `gg art` keeps its own state in, for this user: what it shows, and Craft's images.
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

/// Whether test `test` runs, which needs the program `find` looks for, a Craft app.
///
/// `skip`, an environment variable such as `GG_SKIP_CRAFT_TESTS`, skips it, as CI's jobs set it.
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
}
