//! Development builds' watch of the layers' script files.
//!
//! The watch reloads a script as it's saved, through an edit, like scene files. It loads a script
//! added to a folder whose scripts load through the same edit.

use std::collections::{HashMap, HashSet};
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
    /// holds another text, and finds again a file that `hosts` dropped, as one just added. This is
    /// for a lockstep host restarted in place, which took its scripts from its snapshot.
    pub(crate) fn applied(&mut self, applied: &[(String, String)], hosts: &super::Hosts) {
        self.files.retain(|file| hosts.text(&file.name).is_some());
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

/// Watches each script found in the watched folders that isn't watched yet, and adds its name to
/// `saves` unless it fails to compile.
///
/// The scripts go in the order [`Scripts::load_folder`](super::Scripts::load_folder) loads them.
/// Returns whether every folder and new script could be read. A script that couldn't is found again
/// by a later look.
fn added(files: &mut Files, saves: &mut Vec<String>) -> bool {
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
            let compiles = super::compiles(&name, &text);
            files.files.push(File {
                name: name.clone(),
                path,
                stamp,
                text,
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
            saves.push(name);
        }
    }
    read_all
}

/// Adds to `saves` the modules each requires that aren't watched yet, and those they require, read
/// from the disk. Watches each.
///
/// A module that can't be read is watched as missing, so it's offered as it's saved. One that
/// doesn't [`compile`](super::compiles) warns, and is offered once it's saved and compiles.
fn with_modules(files: &mut Files, saves: &mut Vec<String>) {
    let mut next = 0;
    while let Some(name) = saves.get(next) {
        next += 1;
        let file = files.files.iter().find(|file| file.name == *name);
        let file = file.expect("a file saved is watched");
        let from = file.path.clone();
        for (spec, module) in super::modules::required(name, &file.text) {
            if files.files.iter().any(|file| file.name == module) {
                continue;
            }
            let path = super::modules::path_of(&from, &spec);
            let stamp = stamp(&path);
            let read = fs::read_to_string(&path);
            let missing = read.is_err();
            let text = read.unwrap_or_default();
            let compiles = super::compiles(&module, &text);
            files.files.push(File {
                name: module.clone(),
                path,
                stamp: stamp.filter(|_| !missing),
                text,
                missing,
            });
            if missing {
                continue;
            }
            if let Err(error) = compiles {
                gg_core::log_warn!(
                    error,
                    script = module,
                    "{error:#}; the module loads once it's saved and compiles"
                );
                continue;
            }
            saves.push(module);
        }
    }
}

/// What each watched file's text needs of the others, by their names.
struct Needs<'a> {
    /// The modules it requires, and each script that becomes a module and so lets go of the
    /// component it declares now.
    first: HashMap<&'a str, Vec<String>>,
    /// Those, and the scripts that declare the components it names. For a module whose text is a
    /// script's now, also each file that required it as last run and doesn't now, because a module
    /// that's required [stays one](super::Hosts::reload).
    all: HashMap<&'a str, Vec<String>>,
}

impl<'a> Needs<'a> {
    fn of(files: &'a Files, hosts: &super::Hosts) -> Self {
        let scanned: Vec<(Option<String>, Vec<String>)> = (files.files.iter())
            .map(|file| super::compile::scan_components(&file.text))
            .collect();
        // The component each script declares as last run whose text declares none now.
        let freed: Vec<Option<String>> = (files.files.iter().zip(&scanned))
            .map(|(file, (declares, _))| match declares {
                Some(_) => None,
                None => super::compile::scan_components(&hosts.text(&file.name)?).0,
            })
            .collect();
        let mut needs = Self {
            first: HashMap::new(),
            all: HashMap::new(),
        };
        let requires = |file: &File, text: &str, name: &str| {
            let mut required = super::modules::required(&file.name, text).into_iter();
            required.any(|(_, module)| module == name)
        };
        for (file, (declares, uses)) in files.files.iter().zip(&scanned) {
            let required = super::modules::required(&file.name, &file.text).into_iter();
            let frees = (files.files.iter().zip(&freed))
                .filter(|(_, freed)| freed.is_some() && *freed == declares)
                .map(|(other, _)| other.name.clone());
            let first: Vec<String> = required.map(|(_, module)| module).chain(frees).collect();
            let ran = declares.as_ref().and_then(|_| hosts.text(&file.name));
            let turns = ran.is_some_and(|ran| super::compile::scan_components(&ran).0.is_none());
            let let_go = (files.files.iter())
                .filter(|other| turns && !requires(other, &other.text, &file.name))
                .filter(|other| {
                    let ran = hosts.text(&other.name);
                    ran.is_some_and(|ran| requires(other, &ran, &file.name))
                })
                .map(|other| other.name.clone());
            let declarers = (files.files.iter().zip(&scanned))
                .filter(|(_, (declares, _))| declares.as_ref().is_some_and(|it| uses.contains(it)))
                .map(|(declarer, _)| declarer.name.clone());
            let all = (declarers.chain(let_go))
                .chain(first.iter().cloned())
                .collect();
            needs.first.insert(&file.name, first);
            needs.all.insert(&file.name, all);
        }
        needs
    }

    /// The files among `saves`, other than `name`, that `name` needs by `needs`, directly or
    /// through any others.
    fn among(needs: &HashMap<&str, Vec<String>>, name: &str, saves: &[String]) -> HashSet<String> {
        let mut reached = HashSet::from([name]);
        let mut left = vec![name];
        while let Some(from) = left.pop() {
            for need in needs.get(from).into_iter().flatten() {
                if reached.insert(need) {
                    left.push(need);
                }
            }
        }
        reached.remove(name);
        let saved = saves.iter().filter(|save| reached.contains(&***save));
        saved.cloned().collect()
    }
}

/// Adds to `saves` each other watched file that needs one of them and doesn't run its text: a save
/// refused earlier, which may load now. One that doesn't compile stays out, and so does one no
/// longer on the disk, as after a rename.
fn refused(files: &Files, needs: &Needs, hosts: &super::Hosts, saves: &mut Vec<String>) {
    let mut again = Vec::new();
    for file in &files.files {
        if !file.missing
            && !saves.contains(&file.name)
            && hosts.text(&file.name).as_ref() != Some(&file.text)
            && !Needs::among(&needs.all, &file.name, saves).is_empty()
            && super::compiles(&file.name, &file.text).is_ok()
            && stamp(&file.path).is_some()
        {
            again.push(file.name.clone());
        }
    }
    saves.append(&mut again);
}

/// Puts each of `saves` after those it needs, as [`order_by`](super::order_by) says.
fn ordered(needs: &Needs, saves: &[String]) -> Vec<String> {
    let [first, all] = [&needs.first, &needs.all].map(|needs| {
        let needed = |name: &String| {
            let among = Needs::among(needs, name, saves).into_iter().collect();
            (name.clone(), among)
        };
        saves.iter().map(needed).collect::<Vec<_>>()
    });
    let order = super::order_by(&first, &all).into_iter();
    order.map(|at| saves[at].clone()).collect()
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
///
/// The files saved since go in the order they need each other. With them goes each file whose text
/// was refused and that needs one of them, because what it lacked may be there now.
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
        let appeared = mem::take(&mut file.missing);
        if text == file.text && !appeared {
            continue;
        }
        file.text = text;
        if let Err(error) = super::compiles(&file.name, &file.text) {
            gg_core::log_warn!(
                error,
                script = file.name,
                "{error:#}; the game keeps the text it last loaded"
            );
            continue;
        }
        saves.push(file.name.clone());
    }
    read_all &= added(files, &mut saves);
    if read_all {
        files.looked_at = Some(started);
    }
    if saves.is_empty() {
        return;
    }
    with_modules(files, &mut saves);
    let needs = Needs::of(files, &cx.script.hosts);
    refused(files, &needs, &cx.script.hosts, &mut saves);
    let saves: Vec<(String, String)> = (ordered(&needs, &saves).into_iter())
        .map(|name| {
            let file = files.files.iter().find(|file| file.name == name);
            let text = file.expect("a file saved is watched").text.clone();
            (name, text)
        })
        .collect();
    let names = saves.iter().map(|(name, _)| name.clone());
    cx.script.hosts.saves(names);
    for (path, text) in saves {
        stack.offer_script(cx, path, text);
    }
}
