//! A game's Luau definitions for luau-lsp, beside its project's manifest.
//!
//! `gg types --luau` writes them, and `gg run` as each game it runs starts serving. gg-api's
//! `luau` module makes them.

use std::fs;
use std::path::{Path, PathBuf};

use gg_api::{Client, Failure, Types};
use serde_json::{Value, json};

use crate::codes;

/// The definitions' file, beside the project's manifest. Projects keep it out of git: it's written.
pub(crate) const FILE: &str = "gg.d.luau";

/// Writes the definitions of the types of `client`'s game beside the project manifest `manifest`.
///
/// Answers the file's path and how many component types it holds. Fails like the call to
/// `types`, or with `gg.io`.
pub(crate) fn write(client: &mut Client, manifest: &Path) -> Result<Value, Failure> {
    let types: Types = client.call_as("types", Value::Null)?;
    let path = manifest.with_file_name(FILE);
    write_text(&path, &gg_api::luau::definitions(&types))?;
    Ok(json!({"written": path, "components": types.components.len()}))
}

/// Writes `text` to `path`, unless the file holds it already, so an editor watching it reloads
/// only on a change.
fn write_text(path: &Path, text: &str) -> Result<(), Failure> {
    if fs::read_to_string(path).is_ok_and(|held| held == text) {
        return Ok(());
    }
    fs::write(path, text).map_err(|error| {
        let path = PathBuf::from(path);
        Failure::new(
            codes::GG_IO,
            format!("can't write {}: {error}", path.display()),
        )
    })
}
