//! Development builds' watch of the layers' script files.
//!
//! The watch reloads a script as it's saved, through an edit, like scene files.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use tracing::warn;

use crate::Context;
use crate::layer::Stack;

/// The least time between looks, the same as scene files'.
const LOOK: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(crate) struct Files {
    files: Vec<File>,
    looked: Option<Instant>,
    /// When the last look that read every file saved before it started, by the wall clock.
    looked_at: Option<SystemTime>,
}

struct File {
    /// Its path from the project's root. Its edits name it by this path.
    name: String,
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
    /// Its text as last read.
    text: String,
}

impl Files {
    /// Watches the script at `path`, named `name`, whose text is `text`.
    pub(crate) fn watch(&mut self, name: String, path: &Path, text: String) {
        self.files.retain(|file| file.name != name);
        self.files.push(File {
            name,
            path: path.to_owned(),
            stamp: stamp(path),
            text,
        });
    }

    /// Counts each text of `applied` (a path and text) as last read for its watched script.
    ///
    /// The script's file counts as not yet read. The next look offers the file as a save if it
    /// holds another text. This is for a lockstep host restarted in place, which took its scripts
    /// from its snapshot.
    pub(crate) fn applied(&mut self, applied: &[(String, String)]) {
        for (name, text) in applied {
            for file in self.files.iter_mut().filter(|file| file.name == *name) {
                file.text.clone_from(text);
                file.stamp = None;
            }
        }
    }

    /// When the last look that read every script saved before it started, by the wall clock.
    ///
    /// Each of those scripts has reloaded since, or warned why not. `None` before such a look.
    pub(crate) fn looked_at(&self) -> Option<SystemTime> {
        self.looked_at
    }
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    fs::metadata(path)
        .and_then(|meta| Ok((meta.modified()?, meta.len())))
        .ok()
}

/// Reloads the scripts saved since the last look, between ticks, as a frame starts.
///
/// Each reload goes through an edit. A recording keeps the edit, so a replay reloads the script at
/// the same point. A lockstep host offers the edit for a tick, and both peers apply it before that
/// tick ([`Stack::offer_script`]). A script that doesn't [`compile`](super::compiles) warns and
/// runs as it did. A lockstep joiner doesn't look, because it runs its host's scripts.
pub(crate) fn look(cx: &mut Context, stack: &mut Stack) {
    let now = Instant::now();
    let files = &mut cx.dev.scripts;
    if !stack.watches_files()
        || files.files.is_empty()
        || files.looked.is_some_and(|looked| now - looked < LOOK)
    {
        return;
    }
    files.looked = Some(now);
    let started = SystemTime::now();
    let mut read_all = true;
    let mut saves = Vec::new();
    for file in &mut files.files {
        let stamp = stamp(&file.path);
        if stamp.is_none() || stamp == file.stamp {
            continue;
        }
        // The file is being written, or held by its writer. A later look reads it, because its
        // kept stamp stays unchanged.
        let Ok(text) = fs::read_to_string(&file.path) else {
            read_all = false;
            continue;
        };
        file.stamp = stamp;
        if text == file.text {
            continue;
        }
        file.text.clone_from(&text);
        if let Err(error) = super::compiles(&file.name, &text) {
            warn!(
                code = error.code(),
                script = file.name,
                "{error:#}; the script runs as it did"
            );
            continue;
        }
        saves.push((file.name.clone(), text));
    }
    if read_all {
        files.looked_at = Some(started);
    }
    for (path, text) in saves {
        stack.offer_script(cx, path, text);
    }
}
