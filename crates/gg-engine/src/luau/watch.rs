//! Development builds' watch of the layers' script files.
//!
//! The watch reloads a script as it's saved, through an edit, like scene files. It loads a script
//! added to a folder whose scripts load through the same edit.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use std::{fs, mem};

use crate::Context;
use crate::layer::Stack;

/// The least time between looks, the same as scene files'.
const LOOK: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(crate) struct Files {
    files: Vec<File>,
    /// The folders whose scripts load, each by its path from the project's root and on the disk. A
    /// look lists each again, and offers a script not yet watched as a save.
    folders: Vec<(String, PathBuf)>,
    looked: Option<Instant>,
    /// When the last look that read every file saved before it started, by the wall clock.
    looked_at: Option<SystemTime>,
}

#[derive(Clone)]
pub(crate) struct File {
    /// Its path from the project's root. Its edits name it by this path.
    name: String,
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
    /// Its text as last read.
    text: String,
    /// Whether it's a module a script requires that wasn't there as it was last looked for.
    missing: bool,
}

impl Files {
    /// Watches the script at `path`, named `name`, whose text is `text`.
    ///
    /// A text a restore's snapshot `held` in place of the file's has the next look read the file.
    pub(crate) fn watch(&mut self, name: String, path: &Path, text: String, held: bool) {
        self.files.retain(|file| file.name != name);
        self.files.push(File {
            name,
            path: path.to_owned(),
            stamp: if held { None } else { stamp(path) },
            text,
            missing: false,
        });
    }

    /// Watches the folder at `path`, named `name`, for scripts added to it.
    pub(crate) fn watch_folder(&mut self, name: String, path: &Path) {
        if !self.folders.iter().any(|(kept, _)| *kept == name) {
            self.folders.push((name, path.to_owned()));
        }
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

    pub(crate) fn snapshot(&self) -> Vec<File> {
        self.files.clone()
    }

    pub(crate) fn restore(&mut self, files: Vec<File>) {
        self.files = files;
    }
}

/// Watches each script found in the watched folders that isn't watched yet, and adds it to
/// `saves` (a path and text) unless it fails to compile.
///
/// The scripts go in the order [`Scripts::load_folder`](super::Scripts::load_folder) loads them.
/// Returns whether every folder and new script could be read. A script that couldn't is found again
/// by a later look.
fn added(files: &mut Files, saves: &mut Vec<(String, String)>, appeared: &mut Vec<String>) -> bool {
    let mut read_all = true;
    for (folder, at) in &files.folders {
        let Ok(found) = crate::assets::files_in(at, super::is_script) else {
            read_all = false;
            continue;
        };
        let mut found: Vec<(String, PathBuf)> = (found.into_iter())
            .map(|path| {
                let within = crate::assets::name_of(Some(at), &path);
                let name = match folder.as_str() {
                    "" => within.to_string(),
                    folder => format!("{folder}/{within}"),
                };
                (name, path)
            })
            .filter(|(name, _)| !files.files.iter().any(|file| file.name == *name))
            .collect();
        found.sort();
        for (name, path) in found {
            let stamp = stamp(&path);
            let Ok(text) = fs::read_to_string(&path) else {
                read_all = false;
                continue;
            };
            appeared.push(name.clone());
            let compiles = super::compiles(&name, &text);
            files.files.push(File {
                name: name.clone(),
                path,
                stamp,
                text: text.clone(),
                missing: false,
            });
            if let Err(error) = compiles {
                gg_core::log_warn!(
                    error,
                    script = name,
                    "{error:#}; the script loads once it's saved and compiles"
                );
                continue;
            }
            saves.push((name, text));
        }
    }
    read_all
}

/// Puts before each of `saves` (a path and text) the modules it requires that aren't watched
/// yet, and those they require, read from the disk. Watches each.
///
/// A module that can't be read is watched as missing, so it's offered as it's saved. One that
/// doesn't [`compile`](super::compiles) warns, and is offered once it's saved and compiles.
fn with_modules(files: &mut Files, saves: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut ordered = Vec::with_capacity(saves.len());
    for (name, text) in saves {
        let path = files.files.iter().find(|file| file.name == name);
        if let Some(path) = path.map(|file| file.path.clone()) {
            modules(files, &name, &path, &text, &mut ordered);
        }
        ordered.push((name, text));
    }
    ordered
}

/// Adds to `ordered` the modules the text `text`, of the file named `name` at `path`, requires
/// that aren't watched yet, as [`with_modules`] says.
fn modules(
    files: &mut Files,
    name: &str,
    path: &Path,
    text: &str,
    ordered: &mut Vec<(String, String)>,
) {
    for (spec, module) in super::modules::required(name, text) {
        if files.files.iter().any(|file| file.name == module) {
            continue;
        }
        let at = super::modules::path_of(path, &spec);
        let stamp = stamp(&at);
        let read = fs::read_to_string(&at);
        let missing = read.is_err();
        let text = read.unwrap_or_default();
        files.files.push(File {
            name: module.clone(),
            path: at.clone(),
            stamp: stamp.filter(|_| !missing),
            text: text.clone(),
            missing,
        });
        if missing {
            continue;
        }
        if let Err(error) = super::compiles(&module, &text) {
            gg_core::log_warn!(
                error,
                script = module,
                "{error:#}; the module loads once it's saved and compiles"
            );
            continue;
        }
        modules(files, &module, &at, &text, ordered);
        ordered.push((module, text));
    }
}

/// Puts after `saves` each watched file not among them whose text requires one of `appeared`, the
/// files just found. A script saved before the module it requires was there loads so.
fn requiring(files: &Files, saves: &mut Vec<(String, String)>, appeared: &[String]) {
    if appeared.is_empty() {
        return;
    }
    for file in &files.files {
        if file.missing || saves.iter().any(|(name, _)| *name == file.name) {
            continue;
        }
        let required = super::modules::required(&file.name, &file.text);
        if required.iter().any(|(_, module)| appeared.contains(module)) {
            saves.push((file.name.clone(), file.text.clone()));
        }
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
        || (files.files.is_empty() && files.folders.is_empty())
        || files.looked.is_some_and(|looked| now - looked < LOOK)
    {
        return;
    }
    files.looked = Some(now);
    let started = SystemTime::now();
    let mut read_all = true;
    let mut saves = Vec::new();
    let mut appeared = Vec::new();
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
        if mem::take(&mut file.missing) {
            appeared.push(file.name.clone());
        }
        if text == file.text {
            continue;
        }
        file.text.clone_from(&text);
        if let Err(error) = super::compiles(&file.name, &text) {
            gg_core::log_warn!(
                error,
                script = file.name,
                "{error:#}; the game keeps the text it last loaded"
            );
            continue;
        }
        saves.push((file.name.clone(), text));
    }
    read_all &= added(files, &mut saves, &mut appeared);
    let mut saves = with_modules(files, saves);
    requiring(files, &mut saves, &appeared);
    if read_all {
        files.looked_at = Some(started);
    }
    for (path, text) in saves {
        stack.offer_script(cx, path, text);
    }
}
