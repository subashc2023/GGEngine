//! The pipeline cache's file, in the OS's per-user cache directory.
//!
//! Windowed and embedded runs (the editor's game restarts at each change `gg run` can't patch in)
//! load it at start and save it at end. So where the driver keeps no cache, earlier pipelines are
//! rebuilt in a fraction of the time. Other headless runs and replays, like most tests, keep no
//! cache, so startup times compare across runs. There's one file per app: a run on another GPU
//! starts empty and saves its own.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use gg_core::Error;
use gg_renderer::Renderer;
use tracing::{debug, warn};

use crate::codes;
use crate::dirs::{self, Kind};

/// The most a cache file may hold.
///
/// A cache keeps every pipeline it's given, those of shaders since changed too, and drivers have no
/// way to prune one. So a run starts over where the file holds more: it makes its pipelines again
/// and saves only those. A scene of the showcase's takes 40 MB on an M5 Max, and what's made ahead
/// of play 70 MB more.
const MAX_FILE: u64 = 256 << 20;

/// App `app`'s cache file, in [`dirs::dir`]'s cache directory. `os` is [`std::env::consts::OS`];
/// `var` reads the environment. `None` without the variables.
pub(crate) fn path(app: &str, os: &str, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    Some(dirs::dir(app, Kind::Cache, os, var)?.join("pipelines.bin"))
}

/// The file's bytes, which the renderer checks before any driver sees them.
///
/// Empty if there's no file yet, or it exceeds [`MAX_FILE`]. Empty with an `engine.pipeline_cache`
/// warning if the file can't be read or isn't a regular file.
pub(crate) fn load(path: &Path) -> Vec<u8> {
    let _zone = gg_core::zone!();
    // One byte past the limit, so a longer file shows.
    let problem = match dirs::read_file(path, MAX_FILE + 1) {
        Ok(data) if data.len() as u64 <= MAX_FILE => return data,
        Ok(_) => {
            debug!(path = %path.display(), "Pipeline cache starts over: the file grew too large");
            return Vec::new();
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => error.to_string(),
    };
    warn!(
        code = codes::ENGINE_PIPELINE_CACHE.as_str(),
        path = %path.display(),
        "can't load the pipeline cache from {}: {problem}; pipelines are made anew",
        path.display()
    );
    Vec::new()
}

/// Saves `renderer`'s pipeline cache to `path` with [`dirs::write`], so a crash mid-write leaves
/// the last file whole. A failure warns. A renderer whose cache holds only what it [`load`]ed, as
/// most runs' do, or that has none, saves nothing.
pub(crate) fn save(path: &Path, renderer: &Renderer) {
    let _zone = gg_core::zone!();
    if !renderer.pipeline_cache_grew() {
        return;
    }
    let saved = renderer.pipeline_cache().and_then(|data| {
        let Some(data) = data else {
            return Ok(());
        };
        dirs::write(path, &data).map_err(|e| {
            let message = format!("can't save the pipeline cache to {}", path.display());
            Error::new(codes::ENGINE_PIPELINE_CACHE, message)
                .with_about(crate::assets::about_file(None, path))
                .with_source(e)
        })?;
        debug!(path = %path.display(), bytes = data.len(), "Pipeline cache saved");
        Ok(())
    });
    if let Err(error) = saved {
        gg_core::log_warn!(
            error,
            path = %path.display(),
            "{error:#}; the next run loads what was saved before"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dirs::tests::Scratch;

    #[test]
    fn a_saved_cache_loads_as_it_was_and_none_is_empty() {
        let home = |name: &str| (name == "HOME").then(|| OsString::from("/home/ada"));
        assert_eq!(
            path("Sandbox", "linux", home),
            Some(Path::new("/home/ada/.cache/ggengine/Sandbox/pipelines.bin").to_owned())
        );
        let dir = Scratch::new("pipelines");
        let file = dir.0.join("Sandbox/pipelines.bin");
        assert!(load(&file).is_empty(), "there's no file yet");
        dirs::write(&file, b"cached").expect("the cache is written");
        assert_eq!(load(&file), b"cached");
        // What isn't a regular file holds nothing.
        assert!(load(&dir.0).is_empty());
    }
}
