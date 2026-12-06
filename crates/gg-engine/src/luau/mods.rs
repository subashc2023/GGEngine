//! Mods: scripts a player installs, as [`Mods`] says.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::rc::{Rc, Weak};

use gg_core::{Error, Result};
use serde::Deserialize;
use tracing::{info, warn};

use super::data::{self, Staged};
use super::{Held, Host, SharedData};
use crate::grant::Grant;
use crate::{Context, Data, World};

/// The most memory a mod's VM may hold. An allocation past it fails as an error.
const MEMORY: usize = 64 << 20;

/// A layer's mods: scripts a player installs, and those a game ships.
///
/// Mods run like a game's own [`Scripts`](super::Scripts), each mod in a VM of its own.
/// docs/LUAU.md's Mods and The sandbox sections are the reference.
///
/// A mod is a folder holding `mod.ron` and the scripts it lists, as source:
///
/// ```ron
/// (
///     name: "rainbow",
///     version: "1.0.0",
///     game: "Shards",
///     capabilities: ["read:Shard", "write:Sprite"],
///     dependencies: [],
///     data: [],
///     scripts: ["rainbow.luau"],
/// )
/// ```
///
/// A windowed run's installed mods are those in `mods` in the game's per-user folder. A run given
/// `--mods <DIR>` has that folder's mods instead, and a replay runs its recording's. A game's own
/// mods, compiled into it ([`GameMod`]), come before those installed.
///
/// [`load`](Self::load) loads them in two stages, as Factorio does:
///
/// - **Order.** A mod loads after the mods it names in `dependencies`, and otherwise in name
///   order. A mod whose dependency isn't there, is refused or depends back on it is refused
///   (`mod.dependency`).
/// - **The data stage.** Each mod's `data` scripts run in that order, in one VM, declaring
///   prototypes such as recipes. A later mod reads and changes what earlier ones declared. What's
///   left is frozen as the run's [`Data`] ([`data`](Self::data)), and its digest is in each
///   lockstep hello: a host refuses a peer whose data differs.
/// - **The control stage.** Each mod's `scripts` load in that order, each mod in a VM of its own.
///   They read the data (`gg.data`) and hear the world's events through their hooks.
///
/// It warns of each mod it refuses, and the game runs without that mod and those that depend on
/// it. [`run`](Self::run) runs them where the layer's tick chooses.
///
/// A mod asks for `read` and `write`, of the whole world or of named component types
/// (`read:Shard`). Its scripts are kept to what it asks for. `gg.component` refuses a type they may
/// neither read nor write (`mod.ungranted`), and a field access fails unless allowed. Types a mod
/// declares are its own, and a name another script declared is refused. A mod reaches the game's
/// entities through a component of its own riding on one of the game's (`gg.declare`'s `on`). The
/// data stage reaches no world: its scripts are granted nothing.
///
/// A game registers its component types before loading mods, because a mod may declare any free
/// name. Once a world has loaded mods, it refuses a Rust type's registration
/// (`ecs.registered_late`), at any set of installed mods. A spawn of an unregistered type then
/// panics.
///
/// Each mod's VM holds at most 64 MiB. It fails at the same allocation on every platform, for runs
/// that went alike. A mod's calls in a tick share one budget of a million Luau interrupts. Past
/// that budget, they fail until the next tick. A mod prints at most 32 lines a second of ticks, and
/// `mod.unprinted` warns of the rest. The data stage's VM is held alike, with a budget per chunk.
///
/// A run's mods go whole into its snapshots and recording, data scripts included. So a lockstep
/// joiner runs its host's mods, and a replay runs its recording's, each granted no more than its
/// own game grants. A run restored from a snapshot loads those installed.
pub struct Mods {
    set: Rc<RefCell<Set>>,
}

/// A mod a game ships in its code, which [`Mods::load_with`] loads before those installed.
///
/// It's held like an installed mod: to the game's grant, its manifest's checks and its VM's
/// limits. A game compiles it in, as with `include_str!`, because a package leaves mods' folders
/// out.
#[derive(Clone, Copy, Debug)]
pub struct GameMod<'a> {
    /// Its `mod.ron`'s text.
    pub manifest: &'a str,
    /// Each file its manifest lists, data scripts first: its path in the mod's folder, and its
    /// text.
    pub files: &'a [(&'a str, &'a str)],
}

/// A mod as it travels in a snapshot or a recording.
///
/// It holds its manifest's text, and each file its manifest lists (path in its folder, text): its
/// data scripts', then its scripts', in manifest order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ModText {
    pub(crate) manifest: String,
    pub(crate) files: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    name: String,
    version: String,
    game: String,
    capabilities: Vec<String>,
    /// The mods it loads after, by name.
    #[serde(default)]
    dependencies: Vec<String>,
    /// Its data stage's scripts.
    #[serde(default)]
    data: Vec<String>,
    #[serde(default)]
    scripts: Vec<String>,
}

impl Manifest {
    /// Each file it lists: its data scripts, then its scripts.
    fn files(&self) -> impl Iterator<Item = &String> {
        self.data.iter().chain(&self.scripts)
    }
}

/// What a [`Mods`] holds: the game's name, the most it grants any mod, the loaded mods in load
/// order, and their data.
struct Set {
    game: String,
    limits: Grant,
    mods: Vec<Loaded>,
    /// The context's, which its hosts read.
    data: SharedData,
}

struct Loaded {
    text: ModText,
    name: String,
    version: String,
    host: Host,
}

/// A run's mods, kept in its context.
///
/// It holds where the mods come from, and the [`Mods`] its layers loaded. A lockstep joiner's
/// [`take`](Self::take) reaches the loaded ones.
#[derive(Default)]
pub(crate) struct RunMods {
    /// The game's name, which a mod's manifest must name.
    pub(crate) game: String,
    /// The folder of the run's installed mods, if it reads any.
    pub(crate) dir: Option<PathBuf>,
    /// A replay's recorded mods, run in place of those installed.
    pub(crate) recorded: Option<Vec<ModText>>,
    sets: Vec<Weak<RefCell<Set>>>,
}

impl Mods {
    /// Loads the run's mods into `cx`'s world, as [`Mods`] says.
    ///
    /// Their scripts declare their components in that world. Each mod is granted what it asks for
    /// if `limits` allows. Warns of each mod it refuses:
    ///
    /// - `mod.unreadable`: files that can't be read, or scripts past 16 MiB each or 64 MiB
    ///   together.
    /// - `mod.bad`: a manifest that doesn't read or lists a file twice, a file path that isn't a
    ///   `.luau` file inside its folder, a capability of the tool API's, or a name another mod has.
    /// - `grant.unknown`: a capability that doesn't exist.
    /// - `mod.wrong_game`: another game's mod.
    /// - `mod.ungranted`: more than `limits`, or a chunk reaching past what it asked for.
    /// - `mod.dependency`: a dependency that isn't there or was refused, or a cycle of them.
    /// - `data.bad`: its data stage failing or leaving what isn't data, naming the key.
    /// - `reflect.name_taken`: a declared component type another script declared.
    /// - A script's load failing.
    pub fn load(cx: &mut Context, limits: Grant) -> Self {
        Self::load_with(cx, limits, &[])
    }

    /// Loads the game's own mods, `own`, then the run's installed mods, like [`load`](Self::load).
    ///
    /// A replay runs its recording's, which hold the game's own as they were.
    pub fn load_with(cx: &mut Context, limits: Grant, own: &[GameMod<'_>]) -> Self {
        let texts = match &cx.mods.recorded {
            Some(recorded) => recorded.clone(),
            None => {
                let own = own.iter().map(|own| ModText {
                    manifest: own.manifest.to_owned(),
                    files: (own.files.iter())
                        .map(|&(path, text)| (path.to_owned(), text.to_owned()))
                        .collect(),
                });
                let installed = cx.mods.dir.as_deref().map(installed).unwrap_or_default();
                own.chain(installed).collect()
            }
        };
        let mut set = Set {
            game: cx.mods.game.clone(),
            limits,
            mods: Vec::new(),
            data: cx.hosts.data.clone(),
        };
        set.load(cx.world_mut(), texts);
        let set = Rc::new(RefCell::new(set));
        cx.mods.sets.retain(|kept| kept.strong_count() > 0);
        cx.mods.sets.push(Rc::downgrade(&set));
        Self { set }
    }

    /// Runs each mod's scripts like [`Scripts::run`](super::Scripts::run), the mods in load order.
    pub fn run(&mut self, world: &mut World) {
        for loaded in &mut self.set.borrow_mut().mods {
            loaded.host.run(world);
        }
    }

    /// The data the mods' data stage froze: empty if no mod declared any.
    ///
    /// A lockstep joiner's data becomes its host's as it takes the host's mods.
    pub fn data(&self) -> Data {
        self.set.borrow().data.borrow().clone()
    }
}

impl Set {
    /// Loads `texts`' mods, as [`Mods::load`] says, in place of those it held.
    fn load(&mut self, world: &mut World, texts: Vec<ModText>) {
        world.mods_loaded();
        self.mods.clear();
        let mut read: Vec<(Manifest, ModText)> = Vec::new();
        for text in texts {
            let manifest = match manifest(&text.manifest) {
                Ok(manifest) => manifest,
                Err(error) => {
                    warn!(code = error.code(), "{error:#}; the game runs without it");
                    continue;
                }
            };
            match self.check(&read, &manifest, &text) {
                Ok(()) => read.push((manifest, text)),
                Err(error) => refuse(&manifest.name, &error),
            }
        }
        let mut order = ordered(read);
        loop {
            let staged: Vec<Staged<'_>> = (order.iter())
                .map(|(manifest, text)| Staged {
                    name: &manifest.name,
                    files: &text.files[..manifest.data.len()],
                })
                .collect();
            let data = match data::stage(&staged) {
                Ok(data) => data,
                Err((at, error)) => {
                    let name = order[at].0.name.clone();
                    refuse(&name, &error);
                    without(&mut order, &name);
                    continue;
                }
            };
            *self.data.borrow_mut() = data;
            self.mods.clear();
            let mut failed = None;
            for (manifest, text) in &order {
                match self.load_one(world, manifest, text.clone()) {
                    Ok(loaded) => self.mods.push(loaded),
                    Err(error) => {
                        refuse(&manifest.name, &error);
                        failed = Some(manifest.name.clone());
                        break;
                    }
                }
            }
            // Loaded again without it and its dependents, data stage first, so no mod keeps what
            // it read of their data.
            match failed {
                Some(name) => without(&mut order, &name),
                None => break,
            }
        }
        for loaded in &self.mods {
            let grant = loaded.host.shared.held.as_ref().map(|held| &held.grant);
            info!(
                "mod" = loaded.name,
                version = loaded.version,
                grant = %grant.expect("a mod's host holds its grant"),
                "Mod loaded"
            );
        }
        let data = self.data.borrow();
        if !data.is_empty() {
            info!(
                prototypes = data.len(),
                digest = format!("{:016x}", data.digest()),
                "Mods' data frozen"
            );
        }
    }

    /// Checks mod `text`, whose manifest is `manifest`, before it's ordered among `read`.
    fn check(
        &self,
        read: &[(Manifest, ModText)],
        manifest: &Manifest,
        text: &ModText,
    ) -> Result<()> {
        let name = &manifest.name;
        let bad = |what: String| Error::new("mod.bad", format!("mod `{name}`: {what}"));
        if read.iter().any(|(other, _)| other.name == *name) {
            return Err(bad("another mod of its name has loaded".to_owned()));
        }
        if manifest.game != self.game {
            return Err(Error::new(
                "mod.wrong_game",
                format!(
                    "mod `{name}` is for `{}`, not `{}`",
                    manifest.game, self.game
                ),
            ));
        }
        let grant = Grant::parse(&manifest.capabilities)?;
        if let Some(capability) = grant.iter().find(|capability| !capability.of_the_world()) {
            return Err(bad(format!(
                "it asks for `{capability}`, the tool API's: a mod asks for `read` and `write`"
            )));
        }
        let beyond: Vec<String> = grant
            .beyond(&self.limits)
            .map(ToString::to_string)
            .collect();
        if !beyond.is_empty() {
            return Err(Error::new(
                "mod.ungranted",
                format!(
                    "mod `{name}` asks for `{}`, more than the game grants a mod, `{}`",
                    beyond.join("`, `"),
                    self.limits
                ),
            ));
        }
        let listed = text.files.iter().map(|(path, _)| path);
        if !listed.eq(manifest.files()) {
            return Err(bad("its files aren't those its manifest lists".to_owned()));
        }
        if let Some(path) = manifest.files().find(|path| !inside(path)) {
            return Err(bad(format!(
                "its script `{path}` isn't a `.luau` file's path inside its folder"
            )));
        }
        Ok(())
    }

    /// Loads the scripts of the mod `text` holds, whose manifest is `manifest`.
    fn load_one(&self, world: &mut World, manifest: &Manifest, text: ModText) -> Result<Loaded> {
        let name = &manifest.name;
        let grant = Grant::parse(&manifest.capabilities)?;
        let mut host = Host::new(Some((Held::new(name.clone(), grant), MEMORY)))?;
        *host.shared.data.borrow_mut() = self.data.clone();
        for (path, script) in &text.files[manifest.data.len()..] {
            host.load(world, &format!("{name}/{path}"), script.clone())?;
        }
        Ok(Loaded {
            text,
            name: name.clone(),
            version: manifest.version.clone(),
            host,
        })
    }
}

/// Warns that mod `name` is refused for `error`.
fn refuse(name: &str, error: &Error) {
    warn!(
        code = error.code(),
        "mod" = name,
        "{error:#}; the game runs without the mod"
    );
}

/// `read` in load order: each mod after its dependencies, the rest in name order.
///
/// Refuses (`mod.dependency`), with a warning, each mod whose dependency isn't among them or is
/// refused, and each mod of a cycle.
fn ordered(mut read: Vec<(Manifest, ModText)>) -> Vec<(Manifest, ModText)> {
    read.sort_by(|(a, _), (b, _)| a.name.cmp(&b.name));
    let names: BTreeSet<String> = (read.iter())
        .map(|(manifest, _)| manifest.name.clone())
        .collect();
    // Each mod refused for a dependency, with that dependency.
    let mut refused: BTreeMap<String, String> = BTreeMap::new();
    for (manifest, _) in &read {
        let mut dependencies = manifest.dependencies.iter();
        if let Some(absent) = dependencies.find(|dependency| !names.contains(*dependency)) {
            refused.insert(manifest.name.clone(), absent.clone());
        }
    }
    let mut placed: Vec<(Manifest, ModText)> = Vec::with_capacity(read.len());
    let mut left = read;
    loop {
        // A mod whose dependency is refused is refused too.
        let mut spread = true;
        while spread {
            spread = false;
            for (manifest, _) in &left {
                if refused.contains_key(&manifest.name) {
                    continue;
                }
                let mut dependencies = manifest.dependencies.iter();
                if let Some(gone) =
                    dependencies.find(|dependency| refused.contains_key(*dependency))
                {
                    refused.insert(manifest.name.clone(), gone.clone());
                    spread = true;
                }
            }
        }
        let ready = left.iter().position(|(manifest, _)| {
            !refused.contains_key(&manifest.name)
                && manifest
                    .dependencies
                    .iter()
                    .all(|dependency| (placed.iter()).any(|(placed, _)| placed.name == *dependency))
        });
        let Some(ready) = ready else {
            break;
        };
        placed.push(left.remove(ready));
    }
    for (manifest, _) in &left {
        let name = &manifest.name;
        let why = match refused.get(name) {
            Some(gone) if names.contains(gone) => {
                format!("mod `{name}` depends on `{gone}`, which is refused")
            }
            Some(gone) => format!("mod `{name}` depends on `{gone}`, which isn't installed"),
            None => format!("mod `{name}` depends on mods that depend back on it"),
        };
        refuse(name, &Error::new("mod.dependency", why));
    }
    placed
}

/// Takes mod `name` out of `order`, and the mods that depend on it, directly or not, refusing each
/// of those with `mod.dependency`.
fn without(order: &mut Vec<(Manifest, ModText)>, name: &str) {
    let mut gone = vec![name.to_owned()];
    order.retain(|(manifest, _)| {
        if manifest.name == name {
            return false;
        }
        let mut dependencies = manifest.dependencies.iter();
        let Some(dependency) = dependencies.find(|dependency| gone.contains(*dependency)) else {
            return true;
        };
        let why = format!(
            "mod `{}` depends on `{dependency}`, which is refused",
            manifest.name
        );
        refuse(&manifest.name, &Error::new("mod.dependency", why));
        gone.push(manifest.name.clone());
        false
    });
}

impl RunMods {
    /// The mods the run's layers loaded, as they came, without duplicates.
    pub(crate) fn applied(&self) -> Vec<ModText> {
        let mut applied: Vec<ModText> = Vec::new();
        for set in self.sets.iter().filter_map(Weak::upgrade) {
            for loaded in &set.borrow().mods {
                if !applied.contains(&loaded.text) {
                    applied.push(loaded.text.clone());
                }
            }
        }
        applied
    }

    /// Has each of the run's [`Mods`] run `mods` in place of those it loaded, unless they're the
    /// same.
    ///
    /// A lockstep joiner or a server's client calls this, because the other run's mods come with
    /// its world. Their data stage runs again, so the run's data becomes the other run's.
    pub(crate) fn take(&self, world: &mut World, mods: &[ModText]) {
        for set in self.sets.iter().filter_map(Weak::upgrade) {
            let mut set = set.borrow_mut();
            if set.mods.iter().map(|loaded| &loaded.text).eq(mods) {
                continue;
            }
            set.load(world, mods.to_vec());
        }
    }
}

/// Reads the manifest in `text`, a `mod.ron`'s.
///
/// Fails with `mod.bad` if it isn't one, or if it lists a file twice, which would be read and run
/// again for each listing.
fn manifest(text: &str) -> Result<Manifest> {
    let manifest: Manifest = ron::from_str(text).map_err(|error| {
        Error::new(
            "mod.bad",
            format!("a mod's `mod.ron` doesn't read as one: {error}"),
        )
    })?;
    // Compared by parts, because `s//x.luau` and `s/./x.luau` name `s/x.luau`. `s/x.luau/` has the
    // same parts, so it's refused beside it too.
    let mut listed = BTreeSet::new();
    let twice = (manifest.files())
        .find(|path| !listed.insert(Path::new(*path).components().collect::<Vec<_>>()));
    if let Some(path) = twice {
        let what = format!("mod `{}` lists `{path}` twice", manifest.name);
        return Err(Error::new("mod.bad", what));
    }
    Ok(manifest)
}

/// Whether `path`, a script's path in a manifest, is a `.luau` file inside the mod's folder.
///
/// The path must be relative and `/`-separated, so every platform reads it alike.
fn inside(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty()
        && !path.to_str().is_some_and(|path| path.contains('\\'))
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && path
            .extension()
            .is_some_and(|extension| extension == "luau")
}

/// The most bytes of a mod's manifest.
const MOST_MANIFEST: u64 = 1 << 20;

/// The most bytes of each of a mod's scripts.
const MOST_SCRIPT: u64 = 16 << 20;

/// The most bytes of a mod's scripts together. A file listed through several links, hard or not,
/// counts once for each.
const MOST_MOD: u64 = 64 << 20;

/// The UTF-8 text of the regular file at `path`, of at most `most` bytes.
///
/// A mod comes from a stranger, and its files are read before its VM's memory limit applies. So a
/// link to a FIFO or a device such as /dev/zero can neither hang the read nor fill memory.
fn read_text(path: &Path, most: u64) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind};
    let bytes = crate::dirs::read_file(path, most + 1)?;
    if bytes.len() as u64 > most {
        let why = format!("it's past the most a mod's file may have, {most} bytes");
        return Err(Error::new(ErrorKind::InvalidData, why));
    }
    String::from_utf8(bytes).map_err(|_| Error::new(ErrorKind::InvalidData, "it isn't UTF-8"))
}

/// The mods installed in `dir`, one folder each, in folder-name order. None if `dir` isn't there.
///
/// Warns `mod.unreadable` of a mod whose files can't be read, aren't regular files, aren't UTF-8
/// or are past [`MOST_MANIFEST`] or [`MOST_SCRIPT`] bytes, or [`MOST_MOD`] together. Warns
/// `mod.bad` of one whose manifest doesn't read, lists a file twice, or names a script outside its
/// folder, as a link out of it does.
fn installed(dir: &Path) -> Vec<ModText> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = (entries.filter_map(|entry| Some(entry.ok()?.path())))
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    let read = |folder: &Path| -> Result<ModText> {
        let unreadable = |path: &Path, error: std::io::Error| {
            let what = format!("can't read {}", path.display());
            Error::new("mod.unreadable", what).with_source(error)
        };
        let at = folder.join("mod.ron");
        let text = read_text(&at, MOST_MANIFEST).map_err(|error| unreadable(&at, error))?;
        let listed = manifest(&text).map_err(|error| {
            let message = format!("{}: {error}", at.display());
            error.with_message(message)
        })?;
        let within = fs::canonicalize(folder).map_err(|error| unreadable(folder, error))?;
        let mut files = Vec::new();
        let mut total = 0;
        for path in listed.files().cloned().collect::<Vec<_>>() {
            let file = folder.join(&path);
            // A link may lead out of the folder, though the path stays inside.
            let resolved = fs::canonicalize(&file).ok();
            let out = resolved.is_some_and(|resolved| !resolved.starts_with(&within));
            if !inside(&path) || out {
                let what = format!(
                    "{}: its script `{path}` isn't a `.luau` file's path inside its folder",
                    at.display()
                );
                return Err(Error::new("mod.bad", what));
            }
            let script = read_text(&file, MOST_SCRIPT).map_err(|error| unreadable(&file, error))?;
            total += script.len() as u64;
            if total > MOST_MOD {
                let what = format!(
                    "can't read {}: its scripts are past the most a mod's may have together, \
                     {MOST_MOD} bytes",
                    folder.display()
                );
                return Err(Error::new("mod.unreadable", what));
            }
            files.push((path, script));
        }
        Ok(ModText {
            manifest: text,
            files,
        })
    };
    let mut mods = Vec::new();
    for folder in folders {
        match read(&folder) {
            Ok(text) => mods.push(text),
            Err(error) => warn!(code = error.code(), "{error:#}; the game runs without it"),
        }
    }
    mods
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Component;
    use crate::DataValue;
    use crate::dirs::tests::Scratch;
    use crate::reflect::Value;

    /// What the mods' scripts reach: a count, and a mark only a whole-world write grant reaches.
    #[derive(Clone, Component)]
    struct Counter {
        count: u32,
        mark: u32,
    }

    /// Counts each counter, riding on it.
    const COUNTING: &str = "local Counter = gg.component(\"Counter\")\n\
        local Counting = gg.declare(\"Counting\", { by = 1 }, { on = \"Counter\" })\n\
        function Counting.tick(entity, dt)\n\
            entity[Counter.count] = entity[Counter.count] + entity[Counting.by]\n\
        end\n\
        return Counting\n";

    /// Writes mod `name` of `script` in `dir`, for `game`, asking for `capabilities`.
    fn install(dir: &Path, name: &str, game: &str, capabilities: &str, script: &str) {
        let folder = dir.join(name);
        fs::create_dir_all(&folder).expect("a directory");
        let manifest = format!(
            "(name: \"{name}\", version: \"1.0.0\", game: \"{game}\", \
             capabilities: [{capabilities}], scripts: [\"{name}.luau\"])"
        );
        fs::write(folder.join("mod.ron"), manifest).expect("written");
        fs::write(folder.join(format!("{name}.luau")), script).expect("written");
    }

    /// A context of game `Modded` with mods installed in `dir`, `Counter` registered and `counters`
    /// spawned.
    fn modded(dir: &Path, counters: usize) -> (Context, Vec<crate::Entity>) {
        let mut cx = Context::seeded(1);
        cx.mods.game = "Modded".to_owned();
        cx.mods.dir = Some(dir.to_owned());
        let world = cx.world_mut();
        world.register::<Counter>().expect("described");
        let counters = (0..counters).map(|_| world.spawn(Counter { count: 0, mark: 0 }));
        let counters = counters.collect();
        (cx, counters)
    }

    /// The names of the mods that loaded.
    fn names(cx: &Context) -> Vec<String> {
        let applied = cx.mods.applied();
        applied
            .iter()
            .map(|text| manifest(&text.manifest).expect("read").name)
            .collect()
    }

    /// Mods load in name order, each held to what it asks for and the game grants.
    ///
    /// These mods are refused:
    ///
    /// - one asking for more (`mod.ungranted`);
    /// - another game's;
    /// - one asking for a tool API capability;
    /// - one whose chunk reaches an ungranted type;
    /// - one declaring another mod's component type.
    ///
    /// A tick writing what it isn't granted fails there with a warning, and the game goes on.
    #[test]
    fn mods_load_held_to_what_they_ask_for_and_the_game_grants() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-grants");
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "b-counting", "Modded", both, COUNTING);
        // Another mod's component type, which it would take as its own.
        install(&dir.0, "c-taking", "Modded", both, COUNTING);
        let marking = COUNTING
            .replace("Counting", "Marking")
            .replace("Counter.count", "Counter.mark");
        install(&dir.0, "a-marking", "Modded", "\"read\"", &marking);
        install(&dir.0, "greedy", "Modded", "\"write\"", COUNTING);
        install(&dir.0, "other", "Other", both, COUNTING);
        install(&dir.0, "viewer", "Modded", "\"view\"", COUNTING);
        let reaching = "local Counter = gg.component(\"Counter\")\nreturn gg.declare(\"R\", {})";
        install(&dir.0, "reaching", "Modded", "\"read:Nope\"", reaching);
        let (mut cx, counters) = modded(&dir.0, 2);
        let limits = Grant::parse(["read", "write:Counter"]).expect("a grant");
        let mut mods = Mods::load(&mut cx, limits);
        assert_eq!(names(&cx), ["a-marking", "b-counting"]);
        mods.run(cx.world_mut());
        mods.run(cx.world_mut());
        for counter in counters {
            let counted = cx.world().get::<Counter>(counter).expect("a counter");
            assert_eq!((counted.count, counted.mark), (2, 0));
        }
        let codes: Vec<String> = logged
            .codes
            .try_iter()
            .filter(|code| !code.is_empty())
            .collect();
        assert_eq!(
            codes,
            // Manifests are checked before any mod runs, in name order; then chunks run.
            [
                "mod.ungranted",
                "mod.wrong_game",
                "mod.bad",
                "reflect.name_taken",
                "mod.ungranted",
                "script.error"
            ]
        );
    }

    /// A mod is held to its budget, its prints and its memory.
    ///
    /// - A mod's calls in a tick share one budget until the next tick.
    /// - Prints past 32 a second of ticks go unprinted.
    /// - Allocations past its memory fail, and the next tick goes on.
    ///
    /// The memory its VM holds after loading a script that allocates is alike on every platform.
    #[test]
    fn a_mod_is_held_to_its_budget_its_prints_and_its_memory() {
        let dir = Scratch::new("mods-limits");
        let busy = "local Counter = gg.component(\"Counter\")\n\
            local Busy = gg.declare(\"Busy\", { turns = 400000, megabytes = 0 },\n\
                { on = \"Counter\" })\n\
            local kept = {}\n\
            for i = 1, 1000 do kept[i] = tostring(i) end\n\
            function Busy.tick(entity, dt)\n\
                for i = 1, entity[Busy.turns] do end\n\
                for i = 1, 40 do print(i) end\n\
                local held = {}\n\
                for i = 1, entity[Busy.megabytes] do held[i] = string.rep(\"x\", 1048576) end\n\
                entity[Counter.count] = entity[Counter.count] + 1\n\
                local _ = kept\n\
            end\n\
            return Busy\n";
        install(
            &dir.0,
            "busy",
            "Modded",
            "\"read:Counter\", \"write:Counter\"",
            busy,
        );
        let (mut cx, counters) = modded(&dir.0, 3);
        let counters: [crate::Entity; 3] = counters.try_into().expect("three");
        let mut mods = Mods::load(&mut cx, Grant::all());
        let held = |mods: &Mods| {
            let set = mods.set.borrow();
            let host = &set.mods[0].host;
            let held = host.shared.held.as_ref().expect("a mod's");
            (held.unprinted.get(), host.lua.used_memory())
        };
        // A reference value. A Luau or mlua change may move it (object sizes, a VM's startup), and
        // so may a function added to `gg`, as its table grows; a platform never.
        assert_eq!(
            held(&mods).1,
            527_184,
            "the memory the mod's VM holds as it has loaded"
        );
        let counts = |cx: &Context| {
            counters.map(|counter| cx.world().get::<Counter>(counter).expect("a counter").count)
        };
        mods.run(cx.world_mut());
        assert_eq!(counts(&cx), [1, 1, 0], "the third past the tick's budget");
        // Each printed 40 of the 32 a second of ticks has.
        assert_eq!(held(&mods).0, 40 + 40 - 32);
        mods.run(cx.world_mut());
        assert_eq!(counts(&cx), [2, 2, 0]);
        let world = cx.world_mut();
        for counter in counters {
            world
                .set_field(counter, "Busy", "turns", &Value::F64(0.0))
                .expect("set");
        }
        let much = Value::F64(80.0);
        world
            .set_field(counters[0], "Busy", "megabytes", &much)
            .expect("set");
        mods.run(cx.world_mut());
        assert_eq!(counts(&cx), [2, 3, 1], "the first past its memory");
        assert!(held(&mods).1 <= MEMORY, "{}", held(&mods).1);
        cx.world_mut()
            .set_field(counters[0], "Busy", "megabytes", &Value::F64(8.0))
            .expect("set");
        mods.run(cx.world_mut());
        assert_eq!(counts(&cx), [3, 4, 2]);
    }

    /// Once a world has loaded mods, it refuses registering a Rust type or inserting an
    /// unregistered one.
    ///
    /// The refusal holds whether or not a mod declared the type's name, in the world and its
    /// copies. Types registered before go on as ever.
    #[test]
    fn a_type_that_registers_after_mods_load_is_refused_whatever_is_installed() {
        /// A type the game registers late. A mod declares its name.
        #[derive(Clone, Component)]
        struct Late {
            at: u32,
        }
        let dir = Scratch::new("mods-late");
        for installed in [false, true] {
            if installed {
                let taking = "return gg.declare(\"Late\", { at = 1 })";
                install(&dir.0, "taking", "Modded", "\"read\"", taking);
            }
            let (mut cx, counters) = modded(&dir.0, 1);
            let before = cx.world().clone();
            let _mods = Mods::load(&mut cx, Grant::all());
            assert_eq!(names(&cx).len(), usize::from(installed));
            let world = cx.world_mut();
            let late = |world: &mut World| world.register::<Late>().map_err(|e| e.code());
            assert_eq!(late(world), Err("ecs.registered_late"), "{installed}");
            let inserted = world.insert(counters[0], Late { at: 2 });
            assert_eq!(inserted.map_err(|e| e.code()), Err("ecs.registered_late"));
            let counter = Counter { count: 5, mark: 0 };
            world
                .insert(counters[0], counter)
                .expect("registered before");
            // A copy taken before, cloned into the world, has the same types without a mod's.
            let mut copy = before.clone();
            copy.clone_from(cx.world());
            assert_eq!(late(&mut copy), Err("ecs.registered_late"), "{installed}");
        }
    }

    /// Writes mod `name` for game `Modded`, granted `Counter`, loading after `dependencies`, with
    /// `data` as its data script and `script` as its script.
    fn install_staged(dir: &Path, name: &str, dependencies: &[&str], data: &str, script: &str) {
        let folder = dir.join(name);
        fs::create_dir_all(&folder).expect("a directory");
        let dependencies: Vec<String> = dependencies
            .iter()
            .map(|name| format!("{name:?}"))
            .collect();
        let manifest = format!(
            "(name: \"{name}\", version: \"1.0.0\", game: \"Modded\", \
             capabilities: [\"read:Counter\", \"write:Counter\"], dependencies: [{}], \
             data: [\"data.luau\"], scripts: [\"{name}.luau\"])",
            dependencies.join(", ")
        );
        fs::write(folder.join("mod.ron"), manifest).expect("written");
        fs::write(folder.join("data.luau"), data).expect("written");
        fs::write(folder.join(format!("{name}.luau")), script).expect("written");
    }

    /// A script counting by `by`, an expression its chunk reads as it loads, under type `name`.
    fn counting_by(name: &str, by: &str) -> String {
        COUNTING
            .replace("Counting", name)
            .replace("{ by = 1 }", &format!("{{ by = {by} }}"))
    }

    /// The codes logged, of events that have one.
    fn codes(logged: &crate::testing::Logged) -> Vec<String> {
        let codes = logged.codes.try_iter().filter(|code| !code.is_empty());
        codes.collect()
    }

    /// Mods load after their dependencies, and otherwise in name order. A later mod's data script
    /// reads and changes what earlier ones declared; scripts read the frozen data as they load.
    ///
    /// A mod whose dependency is missing or loops back is refused (`mod.dependency`), and so is
    /// one depending on a refused mod. Their data never reaches the frozen data.
    #[test]
    fn mods_load_after_their_dependencies_and_change_earlier_data() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-data");
        let base = "data.extend({\n\
                {type = \"item\", name = \"ore\", color = vector.create(0.8, 0.5, 0.25)},\n\
                {type = \"item\", name = \"plate\"},\n\
                {type = \"recipe\", name = \"plate\", time = 1,\n\
                    inputs = {ore = 1}, outputs = {plate = 1}},\n\
            })\n";
        // Named first, loaded after `z-base`, whose recipe it changes.
        let tweak = "assert(data.raw.recipe.plate.time == 1)\n\
            data.raw.recipe.plate.time = 2\n\
            data.raw.recipe.plate.inputs.ore = 3\n";
        let tweaked = counting_by("Tweaked", "gg.data(\"recipe\", \"plate\").time");
        install_staged(&dir.0, "a-tweak", &["z-base"], tweak, &tweaked);
        let based = counting_by("Based", "gg.item_kind(\"plate\")");
        install_staged(&dir.0, "z-base", &[], base, &based);
        let ghost = "data.extend({{type = \"item\", name = \"ghost\"}})\n";
        let none = &counting_by("None", "0");
        install_staged(&dir.0, "b-orphan", &["missing"], ghost, none);
        install_staged(&dir.0, "c-loop", &["d-loop"], ghost, none);
        install_staged(&dir.0, "d-loop", &["c-loop"], ghost, none);
        install_staged(&dir.0, "e-after", &["b-orphan"], ghost, none);
        let (mut cx, counters) = modded(&dir.0, 1);
        let mut mods = Mods::load(&mut cx, Grant::all());
        assert_eq!(names(&cx), ["z-base", "a-tweak"]);
        let data = mods.data();
        assert_eq!(data.len(), 3);
        let plate = data.get("recipe", "plate").expect("the recipe");
        assert_eq!(plate.get("time"), Some(&DataValue::Number(2.0)));
        let inputs = plate.get("inputs").and_then(DataValue::table);
        let ore = inputs.and_then(|inputs| inputs.get("ore"));
        assert_eq!(ore, Some(&DataValue::Number(3.0)));
        let kinds = (data.item_kind("ore"), data.item_kind("plate"));
        assert_eq!(kinds, (Some(0), Some(1)));
        assert_eq!(
            (data.item_kind("ghost"), data.item_name(1)),
            (None, Some("plate"))
        );
        mods.run(cx.world_mut());
        let counted = cx.world().get::<Counter>(counters[0]).expect("a counter");
        // `z-base` counts by plate's kind, 1; `a-tweak` by the recipe's time as changed, 2.
        assert_eq!(counted.count, 1 + 2);
        assert_eq!(codes(&logged), ["mod.dependency"; 4]);
    }

    /// A mod whose data doesn't read is refused with its dependents (`data.bad`), and the data
    /// stage runs again without them: what they changed is gone.
    #[test]
    fn a_mod_s_bad_data_is_refused_with_its_dependents() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-bad-data");
        let base = "data.extend({{type = \"item\", name = \"ore\"},\n\
            {type = \"recipe\", name = \"ore\", time = 1, outputs = {ore = 1}}})\n";
        install_staged(&dir.0, "a-base", &[], base, &counting_by("Based", "1"));
        let zero = "data.raw.recipe.ore.time = 0\n";
        install_staged(
            &dir.0,
            "b-zero",
            &["a-base"],
            zero,
            &counting_by("Zero", "1"),
        );
        let after = "data.raw.recipe.ore.time = 5\n";
        install_staged(
            &dir.0,
            "c-after",
            &["b-zero"],
            after,
            &counting_by("After", "1"),
        );
        let gold =
            "data.extend({{type = \"recipe\", name = \"x\", time = 1, outputs = {gold = 1}}})\n";
        install_staged(&dir.0, "d-gold", &[], gold, &counting_by("Gold", "1"));
        let (mut cx, _) = modded(&dir.0, 0);
        let mods = Mods::load(&mut cx, Grant::all());
        assert_eq!(names(&cx), ["a-base"]);
        let ore = mods.data().get("recipe", "ore").cloned();
        assert_eq!(
            ore.and_then(|ore| ore.get("time").cloned()),
            Some(DataValue::Number(1.0))
        );
        let mut codes = codes(&logged);
        codes.sort();
        assert_eq!(codes, ["data.bad", "data.bad", "mod.dependency"]);
    }

    /// A lockstep joiner taking its host's mods runs those in place of its own. Taking the same
    /// mods again changes nothing.
    #[test]
    fn a_joiner_runs_its_host_s_mods_in_place_of_its_own() {
        let dir = Scratch::new("mods-joiner");
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "counting", "Modded", both, COUNTING);
        let (mut cx, counters) = modded(&dir.0, 1);
        let mut mods = Mods::load(&mut cx, Grant::all());
        let theirs = cx.mods.applied();
        let by_ten = COUNTING
            .replace("by = 1", "by = 10")
            .replace("Counting", "Tens");
        let host = vec![ModText {
            manifest: theirs[0].manifest.replace("counting", "tens"),
            files: vec![("tens.luau".to_owned(), by_ten)],
        }];
        let (manifest, script) = (&host[0].manifest, &host[0].files[0].1);
        assert!(manifest.contains("tens.luau") && script.contains("10"));
        let run_mods = std::mem::take(&mut cx.mods);
        run_mods.take(cx.world_mut(), &host);
        run_mods.take(cx.world_mut(), &host);
        cx.mods = run_mods;
        assert_eq!(names(&cx), ["tens"]);
        mods.run(cx.world_mut());
        let counted = cx.world().get::<Counter>(counters[0]).expect("a counter");
        assert_eq!(counted.count, 10);
    }

    /// A mod's script casts rays and finds paths only if its mod may read the whole world.
    ///
    /// The reason is that a collider's position tells of every entity with one. A mod granted one
    /// type's reads fails at its cast or path with a warning, and the game goes on.
    #[test]
    fn a_mod_casts_and_finds_paths_only_reading_the_whole_world() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-casts");
        let reading = |name: &str, reads: &str| {
            format!(
                "local Counter = gg.component(\"Counter\")\n\
                 local {name} = gg.declare(\"{name}\", {{}}, {{ on = \"Counter\" }})\n\
                 function {name}.tick(entity, dt)\n\
                     {reads}\n\
                     entity[Counter.count] = entity[Counter.count] + 1\n\
                 end\n\
                 return {name}\n"
            )
        };
        let cast = "local hit = gg.cast_ray(vector.create(0, 5, 0), vector.create(0, -1, 0))";
        let path = "local path = gg.find_path(vector.create(0, 1, 0), vector.create(3, 1, 0))";
        let writing = "\"write:Counter\"";
        install(
            &dir.0,
            "a-reader",
            "Modded",
            &format!("\"read\", {writing}"),
            &reading("Reader", &format!("{cast}\n{path}")),
        );
        let narrow = format!("\"read:Counter\", {writing}");
        install(
            &dir.0,
            "b-narrow",
            "Modded",
            &narrow,
            &reading("Narrow", cast),
        );
        install(
            &dir.0,
            "c-pathless",
            "Modded",
            &narrow,
            &reading("Pathless", path),
        );
        let (mut cx, counters) = modded(&dir.0, 1);
        let limits = Grant::parse(["read", "write:Counter"]).expect("a grant");
        let mut mods = Mods::load(&mut cx, limits);
        assert_eq!(names(&cx), ["a-reader", "b-narrow", "c-pathless"]);
        mods.run(cx.world_mut());
        let counted = cx.world().get::<Counter>(counters[0]).expect("a counter");
        assert_eq!(counted.count, 1, "the reader's tick alone ran through");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let failed = codes.iter().filter(|code| *code == "script.error");
        assert_eq!(failed.count(), 2, "{codes:?}");
    }

    /// A mod's script tweens a field only if its mod may write the field and `Tweens`.
    ///
    /// `Tweens` holds the tween. A mod without that grant fails at its tween with a warning, and
    /// the game goes on.
    #[test]
    fn a_mod_tweens_only_writing_tweens() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-tweens");
        let tweening = |name: &str| {
            format!(
                "local Counter = gg.component(\"Counter\")\n\
                 local {name} = gg.declare(\"{name}\", {{ glow = 0 }}, {{ on = \"Counter\" }})\n\
                 function {name}.tick(entity, dt)\n\
                     gg.tween(entity, {name}.glow, 1, 1)\n\
                     entity[Counter.count] = entity[Counter.count] + 1\n\
                 end\n\
                 return {name}\n"
            )
        };
        let counting = "\"read:Counter\", \"write:Counter\"";
        let granted = format!("{counting}, \"write:Tweens\"");
        install(
            &dir.0,
            "a-tweener",
            "Modded",
            &granted,
            &tweening("Tweener"),
        );
        install(&dir.0, "b-still", "Modded", counting, &tweening("Still"));
        let (mut cx, counters) = modded(&dir.0, 1);
        let limits = Grant::parse(["read:Counter", "write:Counter", "write:Tweens"]);
        let mut mods = Mods::load(&mut cx, limits.expect("a grant"));
        assert_eq!(names(&cx), ["a-tweener", "b-still"]);
        mods.run(cx.world_mut());
        let world = cx.world();
        let counted = world.get::<Counter>(counters[0]).expect("a counter");
        assert_eq!(counted.count, 1, "the tweener's tick alone ran through");
        let tweens = &world.get::<crate::Tweens>(counters[0]).expect("tweens").0;
        let tweened: Vec<_> = tweens
            .iter()
            .map(|tween| tween.component.as_str())
            .collect();
        assert_eq!(tweened, ["Tweener"]);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(codes.iter().any(|code| code == "script.error"), "{codes:?}");
    }

    /// A mod's files are read only as regular UTF-8 files inside its folder, within the most bytes.
    ///
    /// A script past the most, a script that isn't UTF-8, a FIFO and a link out of the folder are
    /// each refused, and the game runs without that mod.
    #[test]
    fn a_mod_s_files_are_read_only_as_regular_text_within_its_folder_and_size() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-files");
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "a-counting", "Modded", both, COUNTING);
        install(&dir.0, "b-long", "Modded", both, "");
        let long = dir.0.join("b-long/b-long.luau");
        fs::write(&long, vec![b' '; MOST_SCRIPT as usize + 1]).expect("written");
        install(&dir.0, "c-binary", "Modded", both, "");
        fs::write(dir.0.join("c-binary/c-binary.luau"), [0xff, 0xfe]).expect("written");
        #[cfg(unix)]
        {
            install(&dir.0, "d-fifo", "Modded", both, "");
            let fifo = dir.0.join("d-fifo/d-fifo.luau");
            fs::remove_file(&fifo).expect("removed");
            let made = std::process::Command::new("mkfifo").arg(&fifo).status();
            assert!(made.expect("mkfifo runs").success());
            install(&dir.0, "e-linked", "Modded", both, "");
            fs::write(dir.0.join("outside.luau"), COUNTING).expect("written");
            let link = dir.0.join("e-linked/e-linked.luau");
            fs::remove_file(&link).expect("removed");
            std::os::unix::fs::symlink(dir.0.join("outside.luau"), &link).expect("linked");
        }
        // The FIFO and the link are made only on Unix.
        let refused: &[&str] = if cfg!(unix) {
            &[
                "mod.unreadable",
                "mod.unreadable",
                "mod.unreadable",
                "mod.bad",
            ]
        } else {
            &["mod.unreadable", "mod.unreadable"]
        };
        let (mut cx, _) = modded(&dir.0, 1);
        let limits = Grant::parse(["read", "write:Counter"]).expect("a grant");
        let _mods = Mods::load(&mut cx, limits);
        assert_eq!(names(&cx), ["a-counting"]);
        let codes: Vec<String> = logged
            .codes
            .try_iter()
            .filter(|code| code.starts_with("mod."))
            .collect();
        assert_eq!(codes, refused);
    }

    /// A mod's files are read once each, and within the most bytes they may hold together.
    ///
    /// A manifest listing a file twice is refused (`mod.bad`). So is a mod whose files, hard links
    /// to one file, pass the most together (`mod.unreadable`).
    #[test]
    fn a_mod_s_files_are_read_once_each_and_within_the_most_together() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-listed");
        // Writes mod `name`, listing `data` as its data scripts, with `first` in `data.luau`.
        let staging = |name: &str, data: &[String], first: &[u8]| {
            let folder = dir.0.join(name);
            fs::create_dir_all(&folder).expect("a directory");
            let data: Vec<String> = data.iter().map(|path| format!("{path:?}")).collect();
            let manifest = format!(
                "(name: \"{name}\", version: \"1.0.0\", game: \"Modded\", capabilities: [], \
                 data: [{}])",
                data.join(", ")
            );
            fs::write(folder.join("mod.ron"), manifest).expect("written");
            fs::write(folder.join("data.luau"), first).expect("written");
        };
        install(&dir.0, "a-counting", "Modded", "\"read\"", COUNTING);
        staging("b-twice", &vec!["data.luau".to_owned(); 2], b"local _ = 1");
        let size = MOST_SCRIPT as usize - 1;
        let mut linked = vec!["data.luau".to_owned()];
        for at in 1..(MOST_MOD as usize).div_ceil(size) {
            linked.push(format!("{at}.luau"));
        }
        staging("c-linked", &linked, &vec![b' '; size]);
        let folder = dir.0.join("c-linked");
        for path in &linked[1..] {
            fs::hard_link(folder.join("data.luau"), folder.join(path)).expect("linked");
        }
        let (mut cx, _) = modded(&dir.0, 1);
        let _mods = Mods::load(&mut cx, Grant::all());
        assert_eq!(names(&cx), ["a-counting"]);
        let codes: Vec<String> = logged
            .codes
            .try_iter()
            .filter(|code| code.starts_with("mod."))
            .collect();
        assert_eq!(codes, ["mod.bad", "mod.unreadable"]);
    }

    /// A manifest lists a file twice however it spells it: `s//x.luau` and `s/./x.luau` name
    /// `s/x.luau` on every platform. `s/x.luau/`, of the same parts, is refused beside it too.
    #[test]
    fn a_manifest_lists_a_file_twice_by_its_parts() {
        let listing = |data: &str, script: &str| {
            manifest(&format!(
                "(name: \"m\", version: \"1.0.0\", game: \"Modded\", capabilities: [], \
                 data: [\"{data}\"], scripts: [\"{script}\"])"
            ))
        };
        assert!(listing("s/x.luau", "s/y.luau").is_ok());
        for alias in ["s/x.luau", "s//x.luau", "s/./x.luau", "s/x.luau/"] {
            let refused = listing("s/x.luau", alias).err().map(|error| error.code());
            assert_eq!(refused, Some("mod.bad"), "{alias}");
        }
    }
}
