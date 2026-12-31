//! Mods: scripts a player installs, as [`Mods`] says.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gg_core::{Error, Result};
use gg_world::WorldInternal;
use serde::Deserialize;
use tracing::{info, warn};

use super::compile::Compiles;
use super::data::{self, Short, Staged};
use super::{BUDGET, Common, DEADLINE, Gone, Held, Host, ModPool, SharedData};
use crate::codes;
use crate::grant::Grant;
use crate::hang::{self, Region};
use crate::mods_in_play::Record;
use crate::reflect::shown;
use crate::{Context, Data, World};

/// The first eight mods keep the full VM limit even when more mods load after them.
const MEMORY: usize = 64 << 20;
const FULL_VMS: usize = 8;
const LATER_MEMORY: usize = 8 << 20;

/// A rerun can start the data VM while the previous run's control VMs still live.
const _: () =
    assert!(data::MEMORY + FULL_VMS * MEMORY + (MOST_MODS - FULL_VMS) * LATER_MEMORY <= 1 << 30);

/// The most bytes of a mod's name.
///
/// Errors a mod's scripts get name the mod, and so do its lines in the log. A name as long as a
/// manifest's 1 MiB would make each of them as long. The manifest's checks, the name's among them,
/// name a mod by its first bytes ([`shown`]), and so does each refusal's `mod` field.
const MOST_NAME: usize = 128;

/// The most mods a load takes.
const MOST_MODS: usize = 64;

/// The most files a mod's manifest lists, data scripts and scripts together.
const MOST_FILES: usize = 256;

/// The budgets of interrupts one load's reruns spend at most, together ([`Set::settle`]).
const RERUN_BUDGETS: u64 = 16;

/// Interrupts charged to the rerun pool for starting a mod or data VM during a rerun. A budget of
/// VM starts lasted 0.55 to 0.7 times a loop's.
pub(super) const RERUN_VM_START: u64 = 65_536;

/// Interrupts charged to the rerun pool for loading `bytes` of compiled bytecode during a rerun. A
/// budget of string-heavy and code-heavy bytecode loads lasted 0.16 to 0.9 times a loop's.
pub(super) fn rerun_bytecode(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4)
}

/// Spends `cost` interrupts directly from `reruns` when running a rerun (`Some`), returning
/// `false` and draining `reruns` to 0 when `cost` exceeds what remains. Free (`true`) on first run.
pub(super) fn spend_rerun(reruns: Option<&mut u64>, cost: u64) -> bool {
    let Some(left) = reruns else {
        return true;
    };
    if *left < cost {
        *left = 0;
        return false;
    }
    *left -= cost;
    true
}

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
/// A load's VMs hold at most 1 GiB together. The data stage gets 64 MiB. In load order, the first
/// eight mods get 64 MiB each and the rest get 8 MiB each. A refused mod takes no place. An
/// allocation past a VM's limit fails at the same point on every platform for runs that went alike.
///
/// A mod's calls in a tick share one budget of a million Luau interrupts. Past
/// that budget, they fail until the next tick. Calls that run past a deadline by the clock turn the
/// mod off for the rest of the run, as below. What a mod's calls add to the world fails past 1 GiB
/// of world (`script.world_full`), as docs/LUAU.md's sandbox says. A mod prints at most 32 lines a
/// second of ticks, and `mod.unprinted` warns of the rest. The data stage's VM is held alike.
///
/// A mod's calls in a tick take at most 1 s by the clock, or 10 s in a build with debug assertions.
/// It's a backstop for work that takes far longer than it pays for. Past it, the call under way
/// fails, the mod's hooks run no more in the run, and `mod.deadline` warns, naming the tick. The
/// mod's components, types and data stay, and other mods run on.
///
/// - Clocks differ, so a lockstep or rollback peer leaves its session as the tick ends and plays on
///   alone (`net.mod_deadline`). It starts and joins no other ([`Context::host`]).
/// - A server plays on without the mod, and so does a client. The server's states correct clients.
/// - A recording notes it, and a replay stops before that tick (`replay.deadline`).
/// - A load, a replay and a SyncTest have no deadline.
///
/// A mod's load takes a budget a stage: its data scripts share one, and its scripts' chunks
/// another. A refusal runs the load again without the mod, unless it and the mods leaving with it
/// list no data scripts, which leaves the data as it was. However many mods are refused, the others
/// load, within two pools:
///
/// - The reruns spend at most 16 budgets together: a mod's stage gets what they have left, if less
///   than a budget.
/// - The reads of the data after each mod with data scripts, in all the load's runs, make at most
///   16 full reads' values and strings together.
///
/// Past either, every installed mod left is refused (`mod.budget`): those the load hasn't settled,
/// and those its last run had loaded, since they loaded beside data of mods now refused. The game's
/// own mods then load again without those installed, with whole pools of their own. They're refused
/// alike only if their own load passes a pool. A refused mod's component types leave the world.
/// So what a run has is what a load of its mods alone gives a lockstep joiner or a replay.
///
/// A load takes at most 64 mods, each named by at most 128 bytes and listing at most 256 files,
/// wherever the mods come from. Each is held to installed mods' bytes: 1 MiB of manifest, and
/// 16 MiB of files together. The mods a load takes hold 16 MiB of files together, the game's own
/// first: a mod whose files would pass that is refused (`mod.budget`). Each file compiles once a
/// load, however many times the load runs it, and keeps its bytecode by its mod and path: two
/// mods' files never share it. A refused mod's bytecode goes.
///
/// A run's mods go whole into its snapshots and recording, data scripts included. So a lockstep
/// joiner runs its host's mods, and a replay runs its recording's, each granted no more than its
/// own game grants.
///
/// A run restored from a snapshot, such as a restart, loads those installed. One that the snapshot
/// held and the load refuses loads as the snapshot held it, beside the others' files, warning with
/// the refusal's code. So the world keeps its components of the mod's types.
///
/// - Where that still refuses one that the snapshot held, as one that reads data another's edit
///   took out, they all load as held.
/// - Of these loads, the first that refuses the fewest of the snapshot's mods stands. A mod it
///   refuses leaves the world with its components, as one taken out does.
pub struct Mods {
    set: Common<Set>,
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
    /// How many component types the world had before this set loaded its mods.
    base_types: usize,
    /// The context's, which its hosts read.
    data: SharedData,
    /// Shared wakeup clock and rolling combined budget for all mods in the run.
    pool: Common<ModPool>,
    /// How long each mod's calls in a tick may take, if they have a deadline ([`Held::limit`]).
    deadline: Option<Duration>,
}

struct Loaded {
    text: ModText,
    name: String,
    version: String,
    host: Host,
}

/// The run's mods, for a tick on the tick thread to tell which went past their deadline
/// ([`RunMods::lend_deadlines`]).
///
/// The main thread doesn't reach the mods while the tick thread holds these, because a mod's set
/// is borrowed by one thread at a time.
#[derive(Default)]
pub(crate) struct Deadlines(Vec<Gone<Set>>);

impl Deadlines {
    /// Like [`RunMods::any_off`].
    pub(crate) fn any_off(&self) -> bool {
        any_off(&self.0)
    }

    /// Like [`RunMods::take_off`].
    pub(crate) fn take_off(&self) -> Vec<String> {
        take_off(&self.0)
    }
}

/// Runs `f` on each loaded mod's [`Held`], in `sets`.
fn each_held(sets: &[Gone<Set>], mut f: impl FnMut(&Held)) {
    for set in sets.iter().filter_map(Gone::upgrade) {
        for loaded in &set.borrow().mods {
            f((loaded.host.shared.held.as_ref()).expect("a mod's host holds it"));
        }
    }
}

fn any_off(sets: &[Gone<Set>]) -> bool {
    let mut off = false;
    each_held(sets, |held| off |= held.off.get());
    off
}

fn take_off(sets: &[Gone<Set>]) -> Vec<String> {
    let mut names = Vec::new();
    each_held(sets, |held| {
        if held.off.get() && !held.told.replace(true) {
            names.push(held.name.clone());
        }
    });
    names
}

/// A run's mods, kept in its context.
///
/// It holds where the mods come from, and the [`Mods`] its layers loaded. A lockstep joiner's
/// [`load_taken`](Self::load_taken) reaches the loaded ones.
#[derive(Default)]
pub(crate) struct RunMods {
    /// The game's name, which a mod's manifest must name.
    pub(crate) game: String,
    /// The folder of the run's installed mods, if it reads any.
    pub(crate) dir: Option<PathBuf>,
    /// A replay's recorded mods, run in place of those installed.
    pub(crate) recorded: Option<Vec<ModText>>,
    /// As a local run restores, its snapshot's mods, for mods whose files fail to load. Empty
    /// otherwise.
    pub(crate) kept: Vec<ModText>,
    /// The record of installed mods in play, in a run that keeps one.
    pub(crate) record: Option<Arc<Record>>,
    /// Whether a SyncTest runs each tick again, so its mods have no deadline by the clock.
    pub(crate) sync_tested: bool,
    /// Shared wakeup clock and rolling combined budget across all [`Mods`] sets in this run.
    /// Lazily initialized when a mod is loaded so runs without mods start no clock thread.
    pool: Option<Common<ModPool>>,
    sets: Vec<Gone<Set>>,
}

impl RunMods {
    /// Returns the run's shared mod wakeup pool, creating it on first use.
    fn pool(&mut self) -> Common<ModPool> {
        self.pool
            .get_or_insert_with(|| Common::new(ModPool::global()))
            .clone()
    }

    /// Replaces the run's shared mod wakeup pool, for deterministic manual-clock tests.
    #[cfg(test)]
    fn set_pool(&mut self, pool: Common<ModPool>) {
        self.pool = Some(pool);
    }
}

impl Mods {
    /// Loads the run's mods into `cx`'s world, as [`Mods`] says.
    ///
    /// Their scripts declare their components in that world. Each mod is granted what it asks for
    /// if `limits` allows. Warns of each mod it refuses:
    ///
    /// - `mod.unreadable`: installed files that can't be read, or scripts past 16 MiB together.
    /// - `mod.held`: an installed mod that ran as the game last ended badly, which this run starts
    ///   without: the player chose so, or didn't answer.
    /// - `mod.bad`: a manifest that doesn't read, is past 1 MiB, lists a file twice or more than
    ///   256 files, a file path that isn't a `.luau` file inside its folder, a capability of the
    ///   tool API's, or a name past 128 bytes or another mod has. Also files past 16 MiB together,
    ///   and mods past the 64th, wherever they come from: one warning names the first.
    /// - `grant.unknown`: a capability that doesn't exist.
    /// - `mod.wrong_game`: another game's mod.
    /// - `mod.ungranted`: more than `limits`, or a chunk reaching past what it asked for.
    /// - `mod.dependency`: a dependency that isn't there or was refused, or a cycle of them.
    /// - `data.bad`: its data stage failing or leaving what isn't data, naming the key.
    /// - `reflect.name_taken`: a declared component type another script declared.
    /// - `mod.budget`: files that would take the load's past 16 MiB together; or the load's reruns
    ///   spent their 16 budgets, or its reads of the data passed 16 full reads, before it settled
    ///   the mod. A game's own mod is refused so only if a load without those installed stops too.
    /// - A script's load failing.
    pub fn load(cx: &mut Context, limits: Grant) -> Self {
        Self::load_with(cx, limits, &[])
    }

    /// Loads the game's own mods, `own`, then the run's installed mods, like [`load`](Self::load).
    ///
    /// A replay runs its recording's, which hold the game's own as they were.
    pub fn load_with(cx: &mut Context, limits: Grant, own: &[GameMod<'_>]) -> Self {
        let _region = hang::region(Region::Mods);
        let own = own.iter().map(|own| ModText {
            manifest: own.manifest.to_owned(),
            files: (own.files.iter())
                .map(|&(path, text)| (path.to_owned(), text.to_owned()))
                .collect(),
        });
        let own: Vec<ModText> = own.collect();
        // Says which mods that aren't the game's own are about to run.
        let record = cx.script.mods.record.clone();
        let play = |others: &[ModText]| {
            let names = names(others);
            hang::mods(&names);
            if let Some(record) = &record {
                record.play(&names);
            }
        };
        let mut refused = Vec::new();
        let (own, others) = match &cx.script.mods.recorded {
            Some(recorded) => {
                hang::mods(&names(recorded.iter().filter(|text| !own.contains(text))));
                (Vec::new(), recorded.clone())
            }
            None => {
                // The game's own mods take the load's bytes first, as `Set::check` counts them.
                let taken: u64 = (own.iter().flat_map(|own| &own.files))
                    .map(|(_, text)| text.len() as u64)
                    .sum();
                let room = MOST_MODS.saturating_sub(own.len());
                let left = MOST_LOAD.saturating_sub(taken);
                let installed = (cx.script.mods.dir.as_deref())
                    .map(|dir| installed(dir, room, left, record.as_deref(), &mut refused))
                    .unwrap_or_default();
                play(&installed);
                (own, installed)
            }
        };
        // A replay's ticks and a SyncTest's reruns must go as the ticks went, however long they
        // take here.
        let as_ordered = cx.script.mods.recorded.is_some();
        let timed = !as_ordered && !cx.script.mods.sync_tested;
        let base_types = cx.world().component_types().len();
        let pool = cx.script.mods.pool();
        let mut set = Set {
            game: cx.script.mods.game.clone(),
            limits,
            mods: Vec::new(),
            base_types,
            data: cx.script.hosts.data.clone(),
            pool,
            deadline: timed.then_some(DEADLINE),
        };
        // One the player starts without stays out, but none of the game's own is held.
        let ours = names(&own);
        let holds = |name: &String| {
            let record = record.as_deref().filter(|_| !ours.contains(name));
            record.is_some_and(|record| record.holds(name))
        };
        let kept = cx.script.mods.kept.iter().filter(|_| !as_ordered);
        let kept: Vec<(String, ModText)> = kept
            .filter_map(|text| Some((manifest(&text.manifest).ok()?.name, text.clone())))
            .filter(|(name, _)| !holds(name))
            .collect();
        let files = (!kept.is_empty()).then(|| [own.clone(), others.clone()]);
        let world = cx.world_mut();
        refused.extend(set.load_ordered(world, own, others, as_ordered));
        if let Some(files) = files {
            set.load_held(world, files, kept, &mut refused, play);
        }
        set.tell(&refused);
        let set = Common::new(set);
        cx.script.mods.sets.retain(|kept| kept.strong_count() > 0);
        cx.script.mods.sets.push(set.downgrade());
        Self { set }
    }

    /// Runs each mod's scripts like [`Scripts::run`](super::Scripts::run), the mods in load order.
    ///
    /// It first makes the world's grids and generated maps that aren't made, once for all the mods,
    /// and numbers its items, as [`Scripts::run`](super::Scripts::run) does.
    pub fn run(&mut self, world: &mut World) {
        let Set { mods, data, .. } = &mut *self.set.borrow_mut();
        if mods.iter().any(|loaded| !loaded.host.scripts.is_empty()) {
            super::made_for_scripts(world, &data.borrow());
        }
        for loaded in mods {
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
    /// Loads the game's `own` mods and `others`, as [`Mods::load`] says, in place of those it held.
    /// Returns those it refused.
    ///
    /// When `as_ordered` is false, `own` mods load before `others` (dependencies first, then by
    /// name). A recording's mods and another run's pass `as_ordered` true: they're already in the
    /// settled load order of the run they came from. Where a load stops at a pool, it loads `own`
    /// again without `others`.
    fn load_ordered(
        &mut self,
        world: &mut World,
        own: Vec<ModText>,
        others: Vec<ModText>,
        as_ordered: bool,
    ) -> Vec<Refused> {
        world.mods_loaded();
        self.mods.clear();
        let mut refused = Vec::new();
        let types = world.component_types().len();
        let beside = !others.is_empty();
        let own_len = own.len();
        let past = (own_len + others.len()).saturating_sub(MOST_MODS);
        let mut texts = own.iter().cloned().chain(others).enumerate();
        let mut read: Vec<(usize, Manifest, ModText)> = Vec::new();
        for (at, text) in texts.by_ref().take(MOST_MODS) {
            let manifest = match manifest(&text.manifest) {
                Ok(manifest) => manifest,
                Err(error) => {
                    let files = Some(Files::Given(text.files));
                    refused.push(Refused::unnamed(files, error));
                    continue;
                }
            };
            let rank = if as_ordered {
                at
            } else {
                usize::from(at >= own_len)
            };
            match self.check(&read, &manifest, &text) {
                Ok(()) => read.push((rank, manifest, text)),
                Err(error) => refused.push(Refused::new(&manifest.name, error)),
            }
        }
        if let Some((_, first)) = texts.next() {
            let first = match manifest(&first.manifest) {
                Ok(manifest) => format!("mod `{}`", shown(&manifest.name)),
                Err(_) => "a mod whose manifest doesn't read".to_owned(),
            };
            warn!(
                code = codes::MOD_BAD.as_str(),
                "{past} mods are past the most a load takes, {MOST_MODS}, from {first} on; the \
                 game runs without them"
            );
        }
        let mut order = ordered(read, &mut refused);
        if let Err(stopped) = self.settle(world, &mut order, &mut refused) {
            // The mods its last run loaded read data of mods it didn't settle. What's left is a
            // load of no mods, as a lockstep joiner or a replay would load it.
            self.mods.clear();
            world.forget_types(types);
            *self.data.borrow_mut() = Data::freeze(BTreeMap::new());
            let why = match stopped {
                Stopped::Spent => format!(
                    "the mods' load's runs after refusals spent their {RERUN_BUDGETS} budgets of \
                     {BUDGET} of Luau's interrupts"
                ),
                Stopped::Read => format!(
                    "the mods' load's reads of their data, one after each mod with data scripts, \
                     passed {} full reads, the most a load makes",
                    data::READS
                ),
            };
            let again = if beside { own } else { Vec::new() };
            for (manifest, _) in order.iter().filter(|(_, text)| !again.contains(text)) {
                let name = &manifest.name;
                let why = format!("{why} before it settled mod `{}`", shown(name));
                refused.push(Refused::new(name, Error::new(codes::MOD_BUDGET, why)));
            }
            if !again.is_empty() {
                refused.extend(self.load_ordered(world, again, Vec::new(), false));
            }
        }
        refused
    }

    /// Loads the mods of `kept`, a restore's snapshot's by name, that the load of `files`, the
    /// game's own mods and the others, `refused`, as [`Mods`] says of a restore. Else the world
    /// restored would lose its components of their types.
    ///
    /// Tells `play` the mods that aren't the game's own before each load. `refused` then says how
    /// each mod of `kept` in it loads all the same, and has those that only the last load refused.
    /// It has no other mod that the last load loaded.
    fn load_held(
        &mut self,
        world: &mut World,
        files: [Vec<ModText>; 2],
        mut kept: Vec<(String, ModText)>,
        refused: &mut Vec<Refused>,
        play: impl Fn(&[ModText]),
    ) {
        let lost = self.lost(&kept, refused);
        if lost.is_empty() {
            return;
        }
        // One neither loaded nor refused was taken out.
        kept.retain(|(name, _)| lost.contains(name) || self.has(name));
        let names: Vec<String> = kept.iter().map(|(name, _)| name.clone()).collect();
        let [mut own, mut others] = files.clone();
        let (mut own_kept, mut others_kept) = (Vec::new(), Vec::new());
        for (name, text) in kept {
            let ours = own.iter().position(|own| match manifest(&own.manifest) {
                Ok(manifest) => manifest.name == name,
                Err(_) => same_file(&own.files, &text),
            });
            if lost.contains(&name) {
                match ours {
                    Some(at) => own[at] = text.clone(),
                    None => {
                        others.retain(|other| {
                            manifest(&other.manifest).is_ok_and(|other| other.name != name)
                        });
                        others.push(text.clone());
                    }
                }
            }
            match ours {
                Some(_) => own_kept.push(text),
                None => others_kept.push(text),
            }
        }
        let ways = [
            (files, "the game runs without it"),
            ([own, others], "it loads as the snapshot held it"),
            (
                [own_kept, others_kept],
                "the mods load as the snapshot held them",
            ),
        ];
        let mut load = |set: &mut Self, way: usize| {
            let [own, others] = ways[way].0.clone();
            play(&others);
            world.forget_types(set.base_types);
            set.load_ordered(world, own, others, false)
        };
        let (mut loaded, mut last) = (0, Vec::new());
        let (mut best, mut fewest) = (0, lost.len());
        for way in 1..ways.len() {
            (loaded, last) = (way, load(self, way));
            let missing = names.iter().filter(|name| !self.has(name)).count();
            if missing < fewest {
                (best, fewest) = (way, missing);
            }
            if missing == 0 {
                break;
            }
        }
        if loaded != best {
            last = load(self, best);
        }
        // One that needed a mod of `lost` may load beside that one as held.
        refused.retain(|refused| match &refused.name {
            Some(name) if self.has(name) && !lost.contains(name) => {
                last.iter().any(|last| last.name == refused.name)
            }
            _ => true,
        });
        last.retain(|last| !refused.iter().any(|refused| refused.name == last.name));
        for refused in refused.iter_mut() {
            let name = refused.name.as_ref();
            if name.is_some_and(|name| lost.contains(name) && self.has(name)) {
                refused.then = ways[best].1;
            }
        }
        refused.append(&mut last);
    }

    /// The names of the mods of `kept` that the last load `refused`.
    ///
    /// One whose manifest doesn't read is the mod of its folder's name, else one that had a file as
    /// it has it now. It gets that mod's name.
    fn lost(&self, kept: &[(String, ModText)], refused: &mut [Refused]) -> Vec<String> {
        let mut lost: Vec<String> = Vec::new();
        let ways: [fn(&Refused, &str, &ModText) -> bool; 3] = [
            |refused, name, _| refused.name.as_deref() == Some(name),
            |refused, name, _| refused.name.is_none() && refused.is_in(name),
            |refused, _, text| refused.name.is_none() && refused.has_file_of(text),
        ];
        for is in ways {
            for (name, text) in kept {
                if self.has(name) || lost.contains(name) {
                    continue;
                }
                if let Some(refused) = refused.iter_mut().find(|refused| is(refused, name, text)) {
                    refused.name = Some(name.clone());
                    lost.push(name.clone());
                }
            }
        }
        lost
    }

    /// Whether the mod called `name` has loaded.
    fn has(&self, name: &str) -> bool {
        self.mods.iter().any(|loaded| loaded.name == name)
    }

    /// Logs the mods `refused`, then those loaded and their data.
    fn tell(&self, refused: &[Refused]) {
        for refused in refused {
            refused.warn();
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

    /// Loads the mods of `order`, in it, as [`Mods`] says: the data stage, then the control stage,
    /// again after a refusal of a mod with data. Each refused mod leaves `order`, with those that
    /// depend on it. So it ends: it runs again at most once for each of `order`'s [`MOST_MODS`].
    /// Reruns also charge their pool for each VM start ([`RERUN_VM_START`]) and bytecode load
    /// ([`rerun_bytecode`]), so many large refusals stop cleanly with `mod.budget`.
    ///
    /// The types a refused mod declared leave `world`, and so do a run's as the load runs again. A
    /// later mod could reach them otherwise, and a joiner or a replay, which loads only the mods
    /// that loaded, would refuse it.
    ///
    /// Stops with the mods it hasn't settled left in `order` once its reruns have spent
    /// [`RERUN_BUDGETS`] budgets, or its reads of the data have passed their pool ([`data::Pool`]),
    /// in every run together.
    fn settle(
        &mut self,
        world: &mut World,
        order: &mut Vec<(Manifest, ModText)>,
        refused: &mut Vec<Refused>,
    ) -> std::result::Result<(), Stopped> {
        let compiles = Compiles::default();
        // A refused mod's bytecode goes, as the load won't run it again.
        let forget = |order: &[(Manifest, ModText)]| {
            compiles.keep(|name| order.iter().any(|(manifest, _)| manifest.name == name));
        };
        // What the reads of the data have left, in every run of the load.
        let mut pool = data::Pool::load();
        // Once the load has run again: the interrupts its reruns have left.
        let mut reruns: Option<u64> = None;
        let pooled = RERUN_BUDGETS * u64::from(BUDGET);
        let types = world.component_types().len();
        'load: loop {
            let staged: Vec<Staged<'_>> = (order.iter())
                .map(|(manifest, text)| Staged {
                    name: &manifest.name,
                    files: &text.files[..manifest.data.len()],
                })
                .collect();
            let data = match data::stage(&staged, &compiles, reruns.as_mut(), &mut pool) {
                Ok(data) => data,
                Err((_, Short::Spent)) => return Err(Stopped::Spent),
                Err((_, Short::Read)) => return Err(Stopped::Read),
                Err((at, Short::Failed(error))) => {
                    let name = order[at].0.name.clone();
                    refused.push(Refused::new(&name, error));
                    without(order, &name, refused);
                    forget(order);
                    reruns.get_or_insert(pooled);
                    continue;
                }
            };
            *self.data.borrow_mut() = data;
            self.mods.clear();
            world.forget_types(types);
            let mut at = 0;
            while let Some((manifest, text)) = order.get(at) {
                let before = world.component_types().len();
                let left = reruns.as_mut();
                match self.load_one(world, manifest, text.clone(), &compiles, left)? {
                    Ok(loaded) => {
                        self.mods.push(loaded);
                        at += 1;
                    }
                    Err(error) => {
                        let name = manifest.name.clone();
                        refused.push(Refused::new(&name, error));
                        world.forget_types(before);
                        // Mods that leave without data scripts leave the data as it was, so the
                        // mods loaded keep what they read: the load goes on. Else it runs again
                        // without them, data stage first, so no mod keeps what it read of theirs.
                        let data = without(order, &name, refused);
                        forget(order);
                        if data {
                            reruns.get_or_insert(pooled);
                            continue 'load;
                        }
                    }
                }
            }
            return Ok(());
        }
    }

    /// Checks mod `text`, whose manifest is `manifest`, before it's ordered among `read`.
    ///
    /// Its errors quote what the manifest gives, the mod's name first, by their first bytes
    /// ([`shown`]): a stranger's manifest holds up to 1 MiB.
    fn check(
        &self,
        read: &[(usize, Manifest, ModText)],
        manifest: &Manifest,
        text: &ModText,
    ) -> Result<()> {
        let name = shown(&manifest.name);
        let bad = |what: String| Error::new(codes::MOD_BAD, format!("mod `{name}`: {what}"));
        if manifest.name.len() > MOST_NAME {
            return Err(bad(format!(
                "its name is past the most a mod's may have, {MOST_NAME} bytes"
            )));
        }
        if read.iter().any(|(_, other, _)| other.name == manifest.name) {
            return Err(bad("another mod of its name has loaded".to_owned()));
        }
        if manifest.game != self.game {
            return Err(Error::new(
                codes::MOD_WRONG_GAME,
                format!(
                    "mod `{name}` is for `{}`, not `{}`",
                    shown(&manifest.game),
                    self.game
                ),
            ));
        }
        let grant = Grant::parse(&manifest.capabilities)?;
        if let Some(capability) = grant.iter().find(|capability| !capability.of_the_world()) {
            return Err(bad(format!(
                "it asks for `{capability}`, the tool API's: a mod asks for `read` and `write`"
            )));
        }
        let mut beyond = grant.beyond(&self.limits).peekable();
        if beyond.peek().is_some() {
            return Err(Error::new(
                codes::MOD_UNGRANTED,
                format!(
                    "mod `{name}` asks for {}, more than the game grants a mod, `{}`",
                    crate::reflect::list(beyond),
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
                "its script `{}` isn't a `.luau` file's path inside its folder",
                shown(path)
            )));
        }
        // Installed mods are read within these, and a snapshot's, a recording's or another run's
        // are held to them alike.
        let long = text
            .files
            .iter()
            .find(|(_, script)| script.len() as u64 > MOST_SCRIPT);
        if let Some((path, _)) = long {
            return Err(bad(format!(
                "its file `{}` is past the most a mod's file may have, {MOST_SCRIPT} bytes",
                shown(path)
            )));
        }
        let total: u64 = (text.files.iter())
            .map(|(_, script)| script.len() as u64)
            .sum();
        if total > MOST_MOD {
            return Err(bad(format!(
                "its files are past the most a mod's may have together, {MOST_MOD} bytes"
            )));
        }
        // A load compiles the files of each mod it takes, the game's own first.
        let taken = (read.iter().flat_map(|(_, _, text)| &text.files))
            .map(|(_, script)| script.len() as u64)
            .sum::<u64>();
        if taken + total > MOST_LOAD {
            return Err(Error::new(
                codes::MOD_BUDGET,
                format!(
                    "mod `{name}`: its files would take those of the mods the load takes past \
                     {MOST_LOAD} bytes, the most a load compiles"
                ),
            ));
        }
        Ok(())
    }

    /// Loads the scripts of the mod `text` holds, whose manifest is `manifest`, from one budget.
    ///
    /// In a rerun of the load, the budget is what the reruns have `left` if that's less, and what
    /// its chunks spend comes off it. Each script compiles once in `compiles`.
    ///
    /// Returns the mod loaded, or the error it's refused for. Stops the load
    /// ([`Stopped::Spent`]) where it ran past what the reruns had left.
    fn load_one(
        &self,
        world: &mut World,
        manifest: &Manifest,
        text: ModText,
        compiles: &Compiles,
        mut left: Option<&mut u64>,
    ) -> std::result::Result<Result<Loaded>, Stopped> {
        let name = &manifest.name;
        if !spend_rerun(left.as_deref_mut(), RERUN_VM_START) {
            return Err(Stopped::Spent);
        }
        let host = Grant::parse(&manifest.capabilities).and_then(|grant| {
            let held = Held::with_pool(name.clone(), grant, self.pool.clone());
            held.limit.set(self.deadline);
            // Joiners and replays see only accepted mods. Their order survives a refusal,
            // while the number of candidates and the heaps' garbage can differ.
            let memory = if self.mods.len() < FULL_VMS {
                MEMORY
            } else {
                LATER_MEMORY
            };
            Host::new(Some((held, memory)))
        });
        let mut host = match host {
            Ok(host) => host,
            Err(error) => return Ok(Err(error)),
        };
        *host.shared.data.borrow_mut() = self.data.clone();
        let scripts = &text.files[manifest.data.len()..];
        let mut mod_left = BUDGET;
        for (path, script) in scripts {
            let compiled = match compiles.get(name, path, script) {
                Ok(compiled) => compiled,
                Err(error) => return Ok(Err(error)),
            };
            if !spend_rerun(left.as_deref_mut(), rerun_bytecode(compiled.bytecode.len())) {
                return Err(Stopped::Spent);
            }
            let cap = match left.as_deref() {
                Some(&rem) => u32::try_from(rem).map_or(mod_left, |rem| rem.min(mod_left)),
                None => mod_left,
            };
            if cap == 0 && left.is_some() && mod_left > 0 {
                return Err(Stopped::Spent);
            }
            host.shared.budget.set(cap);
            let path = format!("{name}/{path}");
            let loaded =
                (host.load_compiled(world, &path, script.clone(), Some(&compiled))).map(drop);
            let unspent = host.shared.budget.get();
            let used = cap - unspent;
            let before_mod = mod_left;
            mod_left -= used;
            if let Some(rem) = left.as_deref_mut() {
                *rem = rem.saturating_sub(u64::from(used));
            }
            if let Err(error) = loaded {
                // Past less than its own budget left, it ran past what the reruns had left.
                return match unspent == 0 && cap < before_mod {
                    true => Err(Stopped::Spent),
                    false => Ok(Err(error)),
                };
            }
        }
        Ok(Ok(Loaded {
            text,
            name: name.clone(),
            version: manifest.version.clone(),
            host,
        }))
    }
}

/// A mod a load refused, and why. Its name isn't known if its manifest doesn't read.
struct Refused {
    name: Option<String>,
    /// Where its files are, for one whose name may not be known.
    files: Option<Files>,
    error: Error,
    /// What happens then, for its warning.
    then: &'static str,
}

/// The files of a mod whose manifest may not read.
enum Files {
    /// An installed mod's folder.
    Folder(PathBuf),
    /// Each file's path and text.
    Given(Vec<(String, String)>),
}

impl Refused {
    fn new(name: &str, error: Error) -> Self {
        Self {
            name: Some(name.to_owned()),
            ..Self::unnamed(None, error)
        }
    }

    fn unnamed(files: Option<Files>, error: Error) -> Self {
        Self {
            name: None,
            files,
            error,
            then: "the game runs without it",
        }
    }

    /// Whether it's installed in a folder called `name`.
    fn is_in(&self, name: &str) -> bool {
        match &self.files {
            Some(Files::Folder(folder)) => folder.file_name().is_some_and(|at| at == name),
            _ => false,
        }
    }

    /// Whether it has a file as `kept` has it.
    fn has_file_of(&self, kept: &ModText) -> bool {
        match &self.files {
            Some(Files::Folder(folder)) => kept.files.iter().any(|(path, text)| {
                let now = || read_text(&folder.join(path), text.len() as u64, &mut 0);
                !text.is_empty() && inside(path) && now().is_ok_and(|now| now == *text)
            }),
            Some(Files::Given(files)) => same_file(files, kept),
            None => false,
        }
    }

    /// Warns of it. Its name shows by its first bytes, as [`Set::check`] may refuse it for its
    /// length.
    fn warn(&self) {
        struct Hex(u64);
        impl std::fmt::Display for Hex {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{:016x}", self.0)
            }
        }
        let error = &self.error;
        let about = error.about();
        warn!(
            code = error.code().as_str(),
            entity = about
                .and_then(|about| about.entity)
                .map(|id| tracing::field::display(Hex(id))),
            asset = about
                .and_then(|about| about.asset)
                .map(|id| tracing::field::display(Hex(id))),
            path = about.and_then(|about| about.path.as_deref()),
            line = about.and_then(|about| about.line),
            column = about.and_then(|about| about.column),
            component = about.and_then(|about| about.component.as_deref()),
            field = about.and_then(|about| about.field.as_deref()),
            "mod" = self.name.as_deref().map(shown),
            "{error:#}; {}",
            self.then
        );
    }
}

/// Whether one of `files` (path, text) is as `kept` has it. An empty one tells nothing.
fn same_file(files: &[(String, String)], kept: &ModText) -> bool {
    let mut files = files.iter().filter(|(_, text)| !text.is_empty());
    files.any(|file| kept.files.contains(file))
}

/// `read` in load order: each mod after its dependencies, the rest in name order.
///
/// Adds to `out` (`mod.dependency`) each mod whose dependency isn't among them or is refused, and
/// each mod of a cycle.
fn ordered(
    mut read: Vec<(usize, Manifest, ModText)>,
    out: &mut Vec<Refused>,
) -> Vec<(Manifest, ModText)> {
    read.sort_by(|(a_rank, a, _), (b_rank, b, _)| (a_rank, &a.name).cmp(&(b_rank, &b.name)));
    let read: Vec<(Manifest, ModText)> = read
        .into_iter()
        .map(|(_, manifest, text)| (manifest, text))
        .collect();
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
        // A dependency's name is the manifest's to give, as long as it is.
        let shown_name = shown(name);
        let why = match refused.get(name) {
            Some(gone) if names.contains(gone) => {
                let gone = shown(gone);
                format!("mod `{shown_name}` depends on `{gone}`, which is refused")
            }
            Some(gone) => {
                let gone = shown(gone);
                format!("mod `{shown_name}` depends on `{gone}`, which isn't installed")
            }
            None => format!("mod `{shown_name}` depends on mods that depend back on it"),
        };
        out.push(Refused::new(name, Error::new(codes::MOD_DEPENDENCY, why)));
    }
    placed
}

/// Why a load stopped before it settled its mods ([`Set::settle`]).
enum Stopped {
    /// Its reruns spent their [`RERUN_BUDGETS`] budgets.
    Spent,
    /// Its reads of the data passed their pool ([`data::Pool`]).
    Read,
}

/// Takes mod `name` out of `order`, and the mods that depend on it, directly or not, adding each
/// of those to `refused` (`mod.dependency`). Returns whether any of them lists data scripts.
fn without(order: &mut Vec<(Manifest, ModText)>, name: &str, refused: &mut Vec<Refused>) -> bool {
    let mut gone = vec![name.to_owned()];
    let mut data = false;
    order.retain(|(manifest, _)| {
        if manifest.name == name {
            data |= !manifest.data.is_empty();
            return false;
        }
        let mut dependencies = manifest.dependencies.iter();
        let Some(dependency) = dependencies.find(|dependency| gone.contains(*dependency)) else {
            return true;
        };
        let why = format!(
            "mod `{}` depends on `{}`, which is refused",
            shown(&manifest.name),
            shown(dependency)
        );
        refused.push(Refused::new(
            &manifest.name,
            Error::new(codes::MOD_DEPENDENCY, why),
        ));
        data |= !manifest.data.is_empty();
        gone.push(manifest.name.clone());
        false
    });
    data
}

impl RunMods {
    /// The mods the run's layers loaded, as they came, without duplicates.
    pub(crate) fn applied(&self) -> Vec<ModText> {
        let mut applied: Vec<ModText> = Vec::new();
        for set in self.sets.iter().filter_map(Gone::upgrade) {
            for loaded in &set.borrow().mods {
                if !applied.contains(&loaded.text) {
                    applied.push(loaded.text.clone());
                }
            }
        }
        applied
    }

    /// Whether a mod of the run is off, its calls in a tick past their deadline ([`Held::late`]).
    pub(crate) fn any_off(&self) -> bool {
        any_off(&self.sets)
    }

    /// The names of the mods turned off since this was last called. It allocates nothing without
    /// any.
    pub(crate) fn take_off(&self) -> Vec<String> {
        take_off(&self.sets)
    }

    /// Has `deadlines` reach the run's mods, for ticks on the tick thread. It allocates nothing
    /// while the mods stay.
    pub(crate) fn lend_deadlines(&self, deadlines: &mut Deadlines) {
        deadlines.0.clone_from(&self.sets);
    }

    /// Gives the calls of each mod loaded `deadline` in a tick in place of [`DEADLINE`], or none,
    /// for a test. Past one of zero, the first look at the clock is late.
    #[cfg(test)]
    pub(crate) fn limit_deadline(&self, deadline: Option<Duration>) {
        each_held(&self.sets, |held| held.limit.set(deadline));
    }

    /// Whether the run has mods, and none has a deadline.
    #[cfg(test)]
    pub(crate) fn untimed(&self) -> bool {
        let (mut mods, mut timed) = (0, 0);
        each_held(&self.sets, |held| {
            mods += 1;
            timed += u32::from(held.limit.get().is_some());
        });
        mods > 0 && timed == 0
    }

    /// Whether any of the run's [`Mods`] loaded other mods than `mods`.
    pub(crate) fn differs(&self, mods: &[ModText]) -> bool {
        let sets: Vec<_> = self.sets.iter().filter_map(Gone::upgrade).collect();
        !(sets.iter()).all(|set| set.borrow().mods.iter().map(|loaded| &loaded.text).eq(mods))
    }

    /// Forgets the component types declared since the first [`Mods`] loaded.
    pub(crate) fn forget_loaded(&self, world: &mut World) {
        if let Some(first) = self.sets.iter().find_map(Gone::upgrade) {
            world.forget_types(first.borrow().base_types);
        }
    }

    /// Loads `mods`, in settled order, into each of the run's [`Mods`].
    pub(crate) fn load_taken(&self, world: &mut World, mods: &[ModText]) {
        let _region = hang::region(Region::Mods);
        let sets: Vec<_> = self.sets.iter().filter_map(Gone::upgrade).collect();
        hang::mods(&names(mods));
        for set in sets {
            let mut set = set.borrow_mut();
            set.base_types = world.component_types().len();
            let refused = set.load_ordered(world, Vec::new(), mods.to_vec(), true);
            set.tell(&refused);
        }
    }

    /// Has each of the run's [`Mods`] run `mods` in place of those it loaded, unless they're the
    /// same.
    ///
    /// A lockstep joiner or a server's client calls this through [`crate::layer::ScriptPart::take`],
    /// because the other run's mods come with its world. Their data stage runs again, so the run's
    /// data becomes the other run's.
    #[cfg(test)]
    pub(crate) fn take(&self, world: &mut World, mods: &[ModText]) {
        if self.differs(mods) {
            self.forget_loaded(world);
            self.load_taken(world, mods);
        }
    }
}

/// The names of the mods of `texts` that a load may run: its first [`MOST_MODS`], except those
/// whose manifests don't read or whose names are too long, which it refuses.
fn names<'a>(texts: impl IntoIterator<Item = &'a ModText>) -> Vec<String> {
    (texts.into_iter().take(MOST_MODS))
        .filter_map(|text| Some(manifest(&text.manifest).ok()?.name))
        .filter(|name| name.len() <= MOST_NAME)
        .collect()
}

/// Reads the manifest in `text`, a `mod.ron`'s.
///
/// Fails with `mod.bad` if it's past [`MOST_MANIFEST`] bytes or isn't one, or if it lists more
/// than [`MOST_FILES`] files, or a file twice, which would be read and run again for each listing.
/// Its errors name the mod, and a path, by their first bytes, as [`Set::check`] has yet to check
/// the name, and show RON's error by its first [`RON_SHOWN`] bytes.
fn manifest(text: &str) -> Result<Manifest> {
    if text.len() as u64 > MOST_MANIFEST {
        return Err(Error::new(
            codes::MOD_BAD,
            format!(
                "a mod's `mod.ron` is past the most a manifest may have, {MOST_MANIFEST} bytes"
            ),
        ));
    }
    let manifest: Manifest = ron::from_str(text).map_err(|error| {
        let error = error.to_string();
        let shown = &error[..error.floor_char_boundary(RON_SHOWN)];
        Error::new(
            codes::MOD_BAD,
            format!("a mod's `mod.ron` doesn't read as one: {shown}"),
        )
    })?;
    if manifest.files().count() > MOST_FILES {
        let what = format!(
            "mod `{}` lists more than {MOST_FILES} files, the most a mod's manifest lists",
            shown(&manifest.name)
        );
        return Err(Error::new(codes::MOD_BAD, what));
    }
    // Compared by parts, because `s//x.luau` and `s/./x.luau` name `s/x.luau`. `s/x.luau/` has the
    // same parts, so it's refused beside it too.
    let mut listed = BTreeSet::new();
    let twice = (manifest.files())
        .find(|path| !listed.insert(Path::new(*path).components().collect::<Vec<_>>()));
    if let Some(path) = twice {
        let (name, path) = (shown(&manifest.name), shown(path));
        let what = format!("mod `{name}` lists `{path}` twice");
        return Err(Error::new(codes::MOD_BAD, what));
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

/// The most folders in the installed mods directory a load inspects.
const MOST_FOLDERS: usize = 256;

/// The most bytes of `mod.ron` manifests one load reads across installed folders.
const MOST_MANIFESTS: u64 = 64 << 20;

/// The most bytes of RON's error that a refusal of a manifest shows.
///
/// RON's error quotes what the manifest gives, such as a field's name, which may fill the
/// manifest. Its other words take under 200 bytes, so the error of a manifest of short names shows
/// whole.
const RON_SHOWN: usize = 512;

/// The most bytes of each of a mod's scripts.
const MOST_SCRIPT: u64 = 16 << 20;

/// The most bytes of the files of the mods one load takes, together, which it compiles.
///
/// Each file compiles once a load, at 16 to 28 MB/s on the main thread, and its bytecode, 0.5 to
/// 2.8 times its text, stays until the load ends. So a load compiles for about a second at most.
const MOST_LOAD: u64 = 16 << 20;

/// The most bytes of a mod's scripts together: a load's. A file listed through several links, hard
/// or not, counts once for each.
const MOST_MOD: u64 = MOST_LOAD;

/// The UTF-8 text of the regular file at `path`, of at most `most` bytes. Adds the bytes it read to
/// `read`, whether the text is refused or not: up to `most` and one more, which finds it past.
///
/// A mod comes from a stranger, and its files are read before its VM's memory limit applies. So a
/// link to a FIFO or a device such as /dev/zero can neither hang the read nor fill memory.
fn read_text(path: &Path, most: u64, read: &mut u64) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind};
    let mut bytes = Vec::new();
    let result = crate::dirs::read_file_into(path, most + 1, &mut bytes);
    *read = read.saturating_add(bytes.len() as u64);
    #[cfg(test)]
    READ_BYTES.with(|read| read.set(read.get() + bytes.len() as u64));
    result?;
    if bytes.len() as u64 > most {
        let why = format!("it's past the most a mod's file may have, {most} bytes");
        return Err(Error::new(ErrorKind::InvalidData, why));
    }
    String::from_utf8(bytes).map_err(|_| Error::new(ErrorKind::InvalidData, "it isn't UTF-8"))
}

#[cfg(test)]
thread_local! {
    /// The bytes [`read_text`] has read on this thread.
    static READ_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The mods installed in `dir`, one folder each, in folder-name order, at most `most` of them,
/// whose scripts take at most `left` bytes together. None if `dir` isn't there.
///
/// It reads a mod's scripts only where their sizes fit what's left of `left`, and each file only
/// within what's left. Each byte read takes from what's left, though the mod is refused: for a
/// file that isn't UTF-8 or a later file missing, or by the load later, such as for another game's.
/// So it reads at most `left` bytes of scripts, as many as the load compiles, and a byte more of
/// each file that grew past what's left since its size was read.
///
/// Warns `mod.unreadable` of a mod whose files can't be read, aren't regular files, aren't UTF-8
/// or are past [`MOST_MANIFEST`] or [`MOST_SCRIPT`] bytes, or [`MOST_MOD`] together. Warns
/// `mod.budget` of one whose scripts are past what's left of `left`. Warns `mod.bad` of one whose
/// manifest doesn't read, lists a file twice or more than [`MOST_FILES`], or names a script
/// outside its folder, as a link out of it does. Warns `mod.bad` once of the folders past the
/// `most`th mod, which it doesn't read.
///
/// Adds each mod it refuses to `refused`: `mod.held` for a mod that `record` holds, whose scripts it
/// doesn't read.
fn installed(
    dir: &Path,
    most: usize,
    left: u64,
    record: Option<&Record>,
    refused: &mut Vec<Refused>,
) -> Vec<ModText> {
    installed_within(
        dir,
        most,
        MOST_FOLDERS,
        MOST_MANIFESTS,
        left,
        record,
        refused,
    )
}

fn installed_within(
    dir: &Path,
    most: usize,
    most_folders: usize,
    most_manifests: u64,
    mut left: u64,
    record: Option<&Record>,
    refused: &mut Vec<Refused>,
) -> Vec<ModText> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = (entries.filter_map(|entry| Some(entry.ok()?.path())))
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    let read = |folder: &Path,
                name: &mut Option<String>,
                manifests_left: &mut u64,
                left: &mut u64|
     -> Result<ModText> {
        let unreadable = |path: &Path, error: std::io::Error| {
            let what = format!("can't read {}", path.display());
            Error::new(codes::MOD_UNREADABLE, what)
                .with_about(crate::assets::about_file(None, path))
                .with_source(error)
        };
        let at = folder.join("mod.ron");
        let cap = MOST_MANIFEST.min(*manifests_left);
        let mut manifest_read = 0;
        let text = read_text(&at, cap, &mut manifest_read);
        *manifests_left = manifests_left.saturating_sub(manifest_read);
        if manifest_read > cap && cap < MOST_MANIFEST {
            let what = format!(
                "{}: reading it passed the most bytes of manifests a load reads, {most_manifests} \
                 bytes",
                at.display()
            );
            return Err(Error::new(codes::MOD_BUDGET, what));
        }
        let text = text.map_err(|error| unreadable(&at, error))?;
        let listed = manifest(&text).map_err(|error| {
            let message = format!("{}: {error}", at.display());
            error.with_message(message)
        })?;
        *name = Some(listed.name.clone());
        if record.is_some_and(|record| record.holds(&listed.name)) {
            let what = format!(
                "mod `{}` ran as the game last ended badly, so this run starts without it",
                shown(&listed.name)
            );
            return Err(Error::new(codes::MOD_HELD, what));
        }
        let within = fs::canonicalize(folder).map_err(|error| unreadable(folder, error))?;
        let past_most = || {
            let what = format!(
                "can't read {}: its scripts are past the most a mod's may have together, \
                 {MOST_MOD} bytes",
                folder.display()
            );
            Error::new(codes::MOD_UNREADABLE, what)
        };
        let past_left = || {
            let what = format!(
                "mod `{}`: its files would take those of the mods the load takes past \
                 {MOST_LOAD} bytes, the most a load compiles",
                shown(&listed.name)
            );
            Error::new(codes::MOD_BUDGET, what)
        };
        // Their sizes first, so scripts past what's left go unread.
        let (mut listed_files, mut sizes) = (Vec::new(), 0_u64);
        for path in listed.files().cloned().collect::<Vec<_>>() {
            let file = folder.join(&path);
            // A link may lead out of the folder, though the path stays inside.
            let resolved = fs::canonicalize(&file).ok();
            let out = resolved.is_some_and(|resolved| !resolved.starts_with(&within));
            if !inside(&path) || out {
                let what = format!(
                    "{}: its script `{}` isn't a `.luau` file's path inside its folder",
                    at.display(),
                    shown(&path)
                );
                return Err(Error::new(codes::MOD_BAD, what));
            }
            sizes = sizes.saturating_add(fs::metadata(&file).map_or(0, |file| file.len()));
            listed_files.push((path, file));
        }
        if sizes > MOST_MOD {
            return Err(past_most());
        }
        if sizes > *left {
            return Err(past_left());
        }
        let mut files = Vec::new();
        let mut total = 0;
        for (path, file) in listed_files {
            // Read within what's left, as a file may have grown since its size was read. What it
            // read takes from what's left, though the mod is refused.
            let most = MOST_SCRIPT.min(*left);
            let mut read = 0;
            let script = read_text(&file, most, &mut read);
            *left = left.saturating_sub(read);
            if read > most && most < MOST_SCRIPT {
                return Err(past_left());
            }
            // Named by the path's first bytes, as the manifest gives it.
            let script = script.map_err(|error| unreadable(&folder.join(shown(&path)), error))?;
            total += script.len() as u64;
            if total > MOST_MOD {
                return Err(past_most());
            }
            files.push((path, script));
        }
        Ok(ModText {
            manifest: text,
            files,
        })
    };
    let mut mods = Vec::new();
    let mut manifests_left = most_manifests;
    for (at, folder) in folders.iter().enumerate() {
        if mods.len() == most {
            warn!(
                code = codes::MOD_BAD.as_str(),
                "{} installed mods' folders are past the most a load takes, {MOST_MODS}, from {} \
                 on; the game runs without them",
                folders.len() - at,
                folder.display()
            );
            break;
        }
        if at == most_folders {
            warn!(
                code = codes::MOD_BAD.as_str(),
                "{} installed mods' folders are past the most a load inspects, {most_folders}, \
                 from {} on; the game runs without them",
                folders.len() - at,
                folder.display()
            );
            break;
        }
        if manifests_left == 0 {
            warn!(
                code = codes::MOD_BUDGET.as_str(),
                "{} installed mods' folders go unread, from {} on: reading manifests passed \
                 {most_manifests} bytes, the most a load reads; the game runs without them",
                folders.len() - at,
                folder.display()
            );
            break;
        }
        let mut name = None;
        match read(folder, &mut name, &mut manifests_left, &mut left) {
            Ok(text) => mods.push(text),
            Err(error) => {
                let files = Some(Files::Folder(folder.clone()));
                refused.push(Refused {
                    name,
                    ..Refused::unnamed(files, error)
                });
            }
        }
    }
    mods
}

#[cfg(test)]
mod tests {
    use gg_core::math::libm;

    use super::super::ModClock;
    use super::*;
    use crate::DataValue;
    use crate::dirs::tests::Scratch;
    use crate::happenings::WorldHappenings;
    use crate::reflect::Value;
    use crate::{Component, WorldSleep};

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
        cx.script.mods.game = "Modded".to_owned();
        cx.script.mods.dir = Some(dir.to_owned());
        let world = cx.world_mut();
        world.register::<Counter>().expect("described");
        let counters = (0..counters).map(|_| world.spawn(Counter { count: 0, mark: 0 }));
        let counters = counters.collect();
        (cx, counters)
    }

    /// The mods `read` gives, once each it refuses has been warned of.
    fn warned(read: impl FnOnce(&mut Vec<Refused>) -> Vec<ModText>) -> Vec<ModText> {
        let mut refused = Vec::new();
        let mods = read(&mut refused);
        for refused in &refused {
            refused.warn();
        }
        mods
    }

    /// The names of the mods that loaded.
    fn names(cx: &Context) -> Vec<String> {
        let applied = cx.script.mods.applied();
        applied
            .iter()
            .map(|text| manifest(&text.manifest).expect("read").name)
            .collect()
    }

    /// Review new Luau globals and library functions before exposing them to scripts.
    /// Only game scripts have `require`. Only data scripts have `data`, outside the shared globals.
    #[test]
    fn scripts_see_only_the_reviewed_globals_and_libraries() {
        let check = r#"
local function check(name, t, expected)
    assert(table.isfrozen(t), name)
    local keys = {}
    for key in pairs(t) do table.insert(keys, key) end
    table.sort(keys)
    local found = table.concat(keys, " ")
    assert(found == expected, name .. ": " .. found)
end
check("_G", _G, "_G _VERSION assert bit32 buffer coroutine error getmetatable gg ipairs math "
    .. "next pairs pcall print rawequal rawget rawlen rawset require select setmetatable string "
    .. "table tonumber tostring type typeof unpack utf8 vector xpcall")
check("bit32", bit32, "arshift band bnot bor btest bxor byteswap countlz countrz "
    .. "extract lrotate lshift replace rrotate rshift")
check("buffer", buffer, "copy create fill fromstring len readbits readf32 readf64 readi16 "
    .. "readi32 readi8 readstring readu16 readu32 readu8 tostring writebits writef32 writef64 "
    .. "writei16 writei32 writei8 writestring writeu16 writeu32 writeu8")
check("coroutine", coroutine, "close create isyieldable resume running status wrap yield")
check("math", math, "abs acos asin atan atan2 ceil clamp cos cosh deg e exp floor fmod frexp "
    .. "huge isfinite isinf isnan ldexp lerp log log10 map max min modf nan noise phi pi pow "
    .. "rad random round sign sin sinh sqrt sqrt2 tan tanh tau")
check("string", string, "byte char find format gmatch gsub len lower match pack packsize "
    .. "rep reverse split sub unpack upper")
check("table", table, "clear clone concat create find foreach foreachi freeze getn insert "
    .. "isfrozen maxn move pack remove sort unpack")
check("utf8", utf8, "char charpattern codepoint codes len offset")
check("vector", vector, "abs ceil clamp create cross dot floor lerp magnitude max min "
    .. "normalize one sign zero")
"#;
        let script = "assert(data == nil)\nreturn gg.declare(\"Checked\", {})";
        let mut game = Host::new(None).expect("Luau starts");
        game.load(
            &mut World::default(),
            "game.luau",
            format!("{check}{script}"),
        )
        .expect("the game's globals");

        let dir = Scratch::new("mods-globals");
        let check = check.replace("require ", "");
        let data = format!("{check}check('data', data, 'extend raw')");
        install_staged(&dir.0, "checked", &[], &data, &format!("{check}{script}"));
        let (mut cx, _) = modded(&dir.0, 0);
        let _mods = Mods::load(&mut cx, Grant::all());
        assert_eq!(names(&cx), ["checked"]);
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
    /// Its megabytes are buffers, whose zeros cost an interrupt for 256 bytes: a string's bytes
    /// cost one for 16, made by `string.rep` or by `..`, so 64 MiB of them would run past the
    /// budget.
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
                for i = 1, entity[Busy.megabytes] do held[i] = buffer.create(1048576) end\n\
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
        // so may a function added to `gg`, as its table grows; a platform never. Luau takes small
        // objects' memory a page at a time, 16,360 bytes (luau0-src's `kSmallPageSize`), so a few
        // objects more of one size can move it by a page.
        assert_eq!(
            held(&mods).1,
            562_992,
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

    /// The eighth accepted mod can allocate 8 MiB. The ninth can't, and a smaller one still runs.
    /// A restore, a joiner and a replay keep those limits.
    #[test]
    fn a_load_gives_its_first_eight_accepted_mods_the_full_vm_limit() {
        let dir = Scratch::new("mods-vm-limits");
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "bad", "Modded", "", "error('no')");
        for at in 1..=7 {
            let script = format!("return gg.declare(\"Small{at}\", {{}})");
            install(&dir.0, &format!("m{at}"), "Modded", "", &script);
        }
        for name in ["m8", "m9"] {
            let script = format!("buffer.create(8388608)\nreturn gg.declare(\"Big{name}\", {{}})");
            install(&dir.0, name, "Modded", "", &script);
        }
        install(&dir.0, "small", "Modded", both, COUNTING);
        let load = |kept| {
            let (mut cx, counters) = modded(&dir.0, 1);
            cx.script.mods.kept = kept;
            let mut mods = Mods::load(&mut cx, Grant::all());
            let wanted = ["m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8", "small"];
            assert_loads_again(&cx, &mods, &wanted, 0);
            mods.run(cx.world_mut());
            let counted = cx.world().get::<Counter>(counters[0]).expect("a counter");
            assert_eq!(counted.count, 1);
            cx.script.mods.applied()
        };
        let kept = load(Vec::new());
        // The broken edit gives m9 the eighth place until m8 loads as the snapshot held it.
        install(&dir.0, "m8", "Modded", "", "error('typo')");
        assert_eq!(load(kept.clone()), kept);
    }

    /// A mod's tick that loops library calls on a long buffer fails past the tick's budget, as a
    /// loop that never ends does, and its next tick goes on.
    ///
    /// Where a call cost one interrupt at any size, the loop ran through: 64 fills of 16 MiB.
    #[test]
    fn a_mod_s_library_calls_pay_from_its_tick_s_budget() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-charged");
        let filling = "local Counter = gg.component(\"Counter\")\n\
            local Filling = gg.declare(\"Filling\", { fills = 64 }, { on = \"Counter\" })\n\
            function Filling.tick(entity, dt)\n\
                local b = buffer.create(16777216)\n\
                for i = 1, entity[Filling.fills] do buffer.fill(b, 0, 7) end\n\
                entity[Counter.count] = entity[Counter.count] + 1\n\
            end\n\
            return Filling\n";
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "filling", "Modded", both, filling);
        let (mut cx, counters) = modded(&dir.0, 1);
        let mut mods = Mods::load(&mut cx, Grant::all());
        mods.run(cx.world_mut());
        let count = |cx: &Context| {
            cx.world()
                .get::<Counter>(counters[0])
                .expect("a counter")
                .count
        };
        assert_eq!(count(&cx), 0, "the fills ran past the tick's budget");
        assert_eq!(codes(&logged), ["script.error"]);
        let few = Value::F64(4.0);
        (cx.world_mut()
            .set_field(counters[0], "Filling", "fills", &few))
        .expect("set");
        mods.run(cx.world_mut());
        assert_eq!(count(&cx), 1, "four fills fit the next tick's budget");
    }

    /// A mod's tick raises to powers with `^`, with libm's bits, and can't escape its budget by
    /// them: a loop of them that never ends, and one of long straight-line code, each fail past the
    /// tick's budget, and the mod's next tick goes on.
    #[test]
    fn a_mod_s_powers_are_libm_s_and_pay_from_its_tick_s_budget() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-powers");
        let raising = format!(
            "local Counter = gg.component(\"Counter\")\n\
             local Raising = gg.declare(\"Raising\", {{ endless = 0, power = 0, turns = 0 }},\n\
                 {{ on = \"Counter\" }})\n\
             function Raising.tick(entity, dt)\n\
                 local endless, x = entity[Raising.endless], 1.1\n\
                 while endless == 1 do x = x ^ 1.0001 end\n\
                 while endless == 2 do\n\
                     entity[Raising.turns] += 1\n{}\
                 end\n\
                 entity[Raising.power] = x ^ 2.4\n\
                 entity[Counter.count] = entity[Counter.count] + 1\n\
             end\n\
             return Raising\n",
            "x ^= 1.0001\n".repeat(8000)
        );
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "raising", "Modded", both, &raising);
        let (mut cx, counters) = modded(&dir.0, 1);
        let mut mods = Mods::load(&mut cx, Grant::all());
        let number = |cx: &Context, field| match cx.world().get_field(counters[0], "Raising", field)
        {
            Ok(Value::F64(x)) => x,
            other => panic!("`{field}` is a number: {other:?}"),
        };
        let count = |cx: &Context| cx.world().get::<Counter>(counters[0]).expect("one").count;
        mods.run(cx.world_mut());
        assert_eq!(count(&cx), 1);
        for (endless, counted) in [(1.0, 1), (2.0, 1), (0.0, 2)] {
            (cx.world_mut())
                .set_field(counters[0], "Raising", "endless", &Value::F64(endless))
                .expect("set");
            mods.run(cx.world_mut());
            assert_eq!(count(&cx), counted, "endless: {endless}");
        }
        assert_eq!(codes(&logged), ["script.error"]);
        assert_eq!(number(&cx, "power"), libm::pow(1.1, 2.4));
        // A turn's 8,000 powers cost 3 interrupts for 8 instructions plus `hooks::POW` each.
        let turns = number(&cx, "turns");
        let per_turn = 3000.0 + 8000.0 * super::super::hooks::POW as f64;
        let most = f64::from(BUDGET) / per_turn;
        assert!((most - 2.0..=most + 1.0).contains(&turns), "{turns} turns");
    }

    /// A mod's scripts' chunks share one budget as it loads, however many it lists. Two that each
    /// spend most of one get the mod refused, as one that never ends would, naming the mod's load.
    #[test]
    fn a_mod_s_scripts_share_one_budget_as_it_loads() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-load-budget");
        let spending = |name: &str| {
            format!(
                "local n = 0\nfor i = 1, 600000 do n += 1 end\n\
                 return gg.declare(\"{name}\", {{ n = n }})\n"
            )
        };
        let folder = dir.0.join("spender");
        fs::create_dir_all(&folder).expect("a directory");
        let manifest = "(name: \"spender\", version: \"1.0.0\", game: \"Modded\", \
             capabilities: [], scripts: [\"a.luau\", \"b.luau\"])";
        fs::write(folder.join("mod.ron"), manifest).expect("written");
        fs::write(folder.join("a.luau"), spending("SpentA")).expect("written");
        fs::write(folder.join("b.luau"), spending("SpentB")).expect("written");
        install(&dir.0, "single", "Modded", "", &spending("SpentOnce"));
        let (mut cx, _) = modded(&dir.0, 0);
        let _mods = Mods::load(&mut cx, Grant::all());
        assert_eq!(names(&cx), ["single"]);
        assert_eq!(codes(&logged), ["script.bad"]);
        // What the load says, as a mod's host has it.
        let held = Held::new("spender".to_owned(), Grant::default());
        let mut host = Host::new(Some((held, MEMORY))).expect("Luau starts");
        let mut world = World::default();
        host.load(&mut world, "spender/a.luau", spending("SpentA"))
            .expect("the first loads");
        let error = (host.load(&mut world, "spender/b.luau", spending("SpentB")))
            .expect_err("the second runs past the budget");
        let message = error.to_string();
        assert!(
            message.contains("spender/b.luau:2: the mod's load ran past its budget"),
            "{message}"
        );
    }

    /// A mod list past what a load takes is refused with `mod.bad`, wherever it comes from: past
    /// 64 mods, 256 files a manifest, a manifest's 1 MiB, or a file's or a mod's 16 MiB. One
    /// warning tells of the mods past the 64th. Installed mods' folders past the room the game's
    /// own mods leave aren't read.
    ///
    /// The game's own mods stand for any list here: a snapshot's, a recording's or another run's
    /// are held to the same.
    #[test]
    fn a_mod_list_past_what_a_load_takes_is_refused() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-caps");
        let manifest = |name: &str, data: &[String], padding: usize| {
            let data: Vec<String> = data.iter().map(|path| format!("{path:?}")).collect();
            format!(
                "(name: \"{name}\", version: \"1.0.0\", game: \"Modded\", capabilities: [], \
                 data: [{}]){}",
                data.join(", "),
                " ".repeat(padding)
            )
        };
        let paths =
            |count: usize| -> Vec<String> { (0..count).map(|at| format!("{at}.luau")).collect() };
        let long = " ".repeat(MOST_SCRIPT as usize + 1);
        let big = " ".repeat(13 << 20);
        // Each mod: its manifest, and its files' paths, each with the text given.
        let lists: Vec<(String, Vec<String>, &str)> = vec![
            (manifest("files", &paths(257), 0), paths(257), ""),
            (manifest("long", &paths(1), 0), paths(1), &long),
            (manifest("together", &paths(5), 0), paths(5), &big),
            (
                manifest("padded", &[], MOST_MANIFEST as usize),
                Vec::new(),
                "",
            ),
        ];
        let many: Vec<String> = (0..MOST_MODS + 1)
            .map(|at| manifest(&format!("m{at:02}"), &[], 0))
            .collect();
        let files: Vec<Vec<(&str, &str)>> = (lists.iter())
            .map(|(_, paths, text)| paths.iter().map(|path| (path.as_str(), *text)).collect())
            .collect();
        let own: Vec<GameMod<'_>> = (lists.iter().zip(&files))
            .map(|((manifest, _, _), files)| GameMod { manifest, files })
            .collect();
        let (mut cx, _) = modded(&dir.0, 0);
        let mods = Mods::load_with(&mut cx, Grant::all(), &own);
        assert_eq!(names(&cx), Vec::<String>::new());
        assert_eq!(codes(&logged), ["mod.bad"; 4]);
        drop(mods);
        let many: Vec<GameMod<'_>> = (many.iter())
            .map(|manifest| GameMod {
                manifest,
                files: &[],
            })
            .collect();
        let mods = Mods::load_with(&mut cx, Grant::all(), &many);
        assert_eq!(names(&cx).len(), MOST_MODS);
        assert_eq!(codes(&logged), ["mod.bad"]);
        drop(mods);
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "a", "Modded", both, &counting_by("A", "1"));
        // Unread, so its missing script is no `mod.unreadable`.
        install(&dir.0, "b", "Modded", both, "");
        fs::remove_file(dir.0.join("b/b.luau")).expect("removed");
        let _mods = Mods::load_with(&mut cx, Grant::all(), &many[..MOST_MODS - 1]);
        let names = names(&cx);
        assert_eq!(
            (names.len(), names.last()),
            (MOST_MODS, Some(&"a".to_owned()))
        );
        assert_eq!(codes(&logged), ["mod.bad"]);
    }

    /// A mod named by more than 128 bytes is refused (`mod.bad`), and one named by 128 loads.
    ///
    /// The refusal names the mod by its first bytes, though its name fills its manifest's 1 MiB.
    /// So do the refusals before the name's check, and those quoting a game's, a capability's or a
    /// dependency's name as long. So does RON's refusal of a field it doesn't know, named as long,
    /// and an installed mod's warning that it can't read a script of a 64 KiB path. Each warning
    /// is under 1 KiB.
    ///
    /// Where the name went unchecked, a mod of a 1 MiB name loaded, and its warnings, its errors
    /// and its lines in the log named it whole. RON's refusal and the path's warning quoted them
    /// whole.
    #[test]
    fn a_mod_named_past_128_bytes_is_refused_naming_it_by_its_first_bytes() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-names");
        let folder = dir.0.join("pathed");
        fs::create_dir_all(&folder).expect("a directory");
        let path = format!("{}.luau", "p".repeat((64 << 10) - 5));
        let listing = format!(
            "(name: \"pathed\", version: \"1.0.0\", game: \"Modded\", capabilities: [], \
             scripts: [{path:?}])"
        );
        fs::write(folder.join("mod.ron"), listing).expect("written");
        // A manifest of `fields`, its `LONG` filling it to the most a manifest may have.
        let filling = |fields: &str| {
            let manifest = |long: &str| {
                let fields = fields.replace("LONG", long);
                format!("(version: \"1.0.0\", {fields})")
            };
            let room = MOST_MANIFEST as usize - manifest("").len();
            manifest(&"n".repeat(room))
        };
        let named = |name: &str| format!("name: \"{name}\", game: \"Modded\", capabilities: []");
        let most = "m".repeat(MOST_NAME);
        let manifests = [
            filling(&named("LONG")),
            filling(&format!(
                "{}, data: [\"a.luau\", \"a.luau\"]",
                named("LONG")
            )),
            filling("name: \"game\", game: \"LONG\", capabilities: []"),
            filling("name: \"unknown\", game: \"Modded\", capabilities: [\"LONG\"]"),
            filling("name: \"beyond\", game: \"Modded\", capabilities: [\"read:LONG\"]"),
            filling(&format!("{}, dependencies: [\"LONG\"]", named("dependent"))),
            filling(&format!("{}, LONG: 1", named("field"))),
            format!("(version: \"1.0.0\", {})", named(&format!("{most}m"))),
            format!("(version: \"1.0.0\", {})", named(&most)),
        ];
        let own: Vec<GameMod<'_>> = (manifests.iter())
            .map(|manifest| GameMod {
                manifest,
                files: &[],
            })
            .collect();
        let (mut cx, _) = modded(&dir.0, 0);
        let limits = Grant::parse(["read:Counter", "write:Counter"]).expect("a grant");
        let _mods = Mods::load_with(&mut cx, limits, &own);
        assert_eq!(names(&cx), [most]);
        let codes: Vec<String> = (logged.codes.try_iter())
            .filter(|code| !code.is_empty())
            .collect();
        // The installed mod is read first.
        let refused = [
            "mod.unreadable",
            "mod.bad",
            "mod.bad",
            "mod.wrong_game",
            "grant.unknown",
            "mod.ungranted",
            "mod.bad",
            "mod.bad",
            "mod.dependency",
        ];
        assert_eq!(codes, refused);
        let longest = logged.bytes.try_iter().max();
        assert!(
            longest.is_some_and(|bytes| bytes < 1 << 10),
            "{longest:?} bytes"
        );
    }

    /// A mod's scripts catch errors that name the file loading by its path's first bytes. A mod
    /// taken as text, as a client takes its server's, may list a path as long as its manifest
    /// allows, with no disk to bound it. Each error its chunk or its tick catches is under 1 KiB:
    /// an engine error names the line that called by the path's first 64 bytes, and holds no
    /// traceback. Where `gg.declare`'s refusals named the path whole, each held all 64 KiB of it.
    #[test]
    fn a_mod_s_errors_name_its_long_path_by_its_first_bytes() {
        let dir = Scratch::new("mods-long-path");
        let path = format!("{}.luau", "p".repeat((64 << 10) - 5));
        let manifest = format!(
            "(name: \"long\", version: \"1.0.0\", game: \"Modded\", \
             capabilities: [\"read:Counter\", \"write:Counter\"], scripts: [{path:?}])"
        );
        // Each call fails, else the chunk does. The count is the longest error's bytes.
        let script = "local function length(ok, error)\n\
                assert(not ok, \"refused\")\n\
                return #tostring(error)\n\
            end\n\
            local loading = math.max(\n\
                length(pcall(gg.declare, \"Bad\", { x = {} })),\n\
                length(pcall(gg.declare, \"Bad\", { x = 1 }, { nope = 1 })),\n\
                length(pcall(gg.declare, \"bad name\", {})),\n\
                length(pcall(gg.declare, \"Counter\", {})),\n\
                length(pcall(gg.spawn, {})),\n\
                length(pcall(gg.component, \"Nope\")),\n\
                length(pcall(function() error(\"as it loads\") end))\n\
            )\n\
            local Counter = gg.component(\"Counter\")\n\
            local Long = gg.declare(\"Long\", { loading = loading }, { on = \"Counter\" })\n\
            function Long.tick(entity, dt)\n\
                local ticking = math.max(\n\
                    length(pcall(gg.action.held, \"jump\")),\n\
                    length(pcall(gg.ui.set, \"hud\", \"label\", \"x\")),\n\
                    length(pcall(function() error(\"as it ticks\") end))\n\
                )\n\
                entity[Counter.count] = math.max(entity[Long.loading], ticking)\n\
            end\n\
            return Long\n";
        let theirs = [ModText {
            manifest,
            files: vec![(path, script.to_owned())],
        }];
        let (mut cx, counters) = modded(&dir.0, 1);
        let mut mods = Mods::load(&mut cx, Grant::all());
        let run_mods = std::mem::take(&mut cx.script.mods);
        run_mods.take(cx.world_mut(), &theirs);
        cx.script.mods = run_mods;
        assert_eq!(names(&cx), ["long"]);
        mods.run(cx.world_mut());
        let counter = cx.world().get::<Counter>(counters[0]).expect("a counter");
        let longest = counter.count;
        assert!(longest > 0 && longest < 1 << 10, "{longest} bytes");
    }

    /// A data script that spends `spends` interrupts and adds the item `name`.
    fn adding(name: &str, spends: u32) -> String {
        format!(
            "local n = 0\nfor i = 1, {spends} do n += 1 end\n\
             data.extend({{ {{ type = \"item\", name = \"{name}\" }} }})\n"
        )
    }

    /// The names of the mods a fresh run loads of `applied`, as a replay loads its recording's and
    /// a lockstep joiner its host's, and the data they leave. The two load alike.
    fn loaded_again(applied: Vec<ModText>) -> (Vec<String>, Data) {
        let fresh = |recorded: Option<Vec<ModText>>| {
            let mut cx = Context::seeded(1);
            cx.script.mods.game = "Modded".to_owned();
            cx.script.mods.recorded = recorded;
            cx.world_mut().register::<Counter>().expect("described");
            let mods = Mods::load(&mut cx, Grant::all());
            (cx, mods)
        };
        let (mut joiner, joined) = fresh(None);
        let run_mods = std::mem::take(&mut joiner.script.mods);
        run_mods.take(joiner.world_mut(), &applied);
        joiner.script.mods = run_mods;
        let (replay, replayed) = fresh(Some(applied));
        assert_eq!(names(&joiner), names(&replay));
        assert_eq!(joined.data().digest(), replayed.data().digest());
        (names(&replay), replayed.data())
    }

    /// Checks that a run loading the mods `cx` has gets the same mods in the same order, named
    /// `wanted`, with the same data, of `items` items ([`loaded_again`]).
    fn assert_loads_again(cx: &Context, mods: &Mods, wanted: &[&str], items: usize) {
        assert_eq!(names(cx), wanted);
        let (again, data) = loaded_again(cx.script.mods.applied());
        assert_eq!(again, wanted);
        assert_eq!(mods.data().items(), items);
        assert_eq!(mods.data().digest(), data.digest());
    }

    /// A load that runs again after refusals stops once its reruns have spent 16 budgets, and
    /// refuses each mod it hasn't settled (`mod.budget`). A good mod its last run had loaded goes
    /// too, because it read data of mods now refused. So the run's mods and data are what a load
    /// of its mods leaves, as a lockstep joiner or a replay loads them.
    ///
    /// Each failing mod's data spends 0.9 of a budget, and its script fails, so each refusal runs
    /// the data of the mods left again. The first run is free. The reruns' data spends 5.4, 4.5 and
    /// 3.6 budgets; the fourth rerun's runs out. Without the bound, the load spent 25 budgets.
    ///
    /// The game's own mods then load again without those installed, though one of them had been
    /// refused: `a-own` declares the type that `a-good` declared before it.
    #[test]
    fn a_load_s_reruns_after_refusals_spend_at_most_16_budgets() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-reruns");
        let good = counting_by("Good", "1");
        install_staged(&dir.0, "a-good", &[], &adding("a", 0), &good);
        for at in 0..7 {
            let name = format!("m{at}");
            install_staged(&dir.0, &name, &[], &adding(&name, 900_000), "error(\"no\")");
        }
        let (mut cx, _) = modded(&dir.0, 0);
        let mods = Mods::load(&mut cx, Grant::all());
        let expected = [["script.bad"; 4].as_slice(), &["mod.budget"; 4]].concat();
        assert_eq!(codes(&logged), expected);
        assert_loads_again(&cx, &mods, &[], 0);
        drop(mods);
        // Beside the game's own mods, the last of which would load after every failing mod.
        let (a, z) = (staged_manifest("a-own", &[]), staged_manifest("z-own", &[]));
        let (a_data, z_data) = (adding("a-own", 0), adding("z-own", 0));
        let z_script = counting_by("Own", "1");
        let own = [
            GameMod {
                manifest: &z,
                files: &[("data.luau", &z_data), ("z-own.luau", &z_script)],
            },
            GameMod {
                manifest: &a,
                files: &[("data.luau", &a_data), ("a-own.luau", &good)],
            },
        ];
        let (mut cx, counters) = modded(&dir.0, 1);
        let mut mods = Mods::load_with(&mut cx, Grant::all(), &own);
        // `a-good`'s refusal (its name is taken by `a-own`, which loads first) runs the load
        // again too, so the reruns' data spends 6.3 and 5.4 budgets, and the third rerun's runs
        // out with 5 installed mods left.
        let expected = [
            ["reflect.name_taken"].as_slice(),
            &["script.bad"; 2],
            &["mod.budget"; 5],
        ];
        assert_eq!(codes(&logged), expected.concat());
        assert_loads_again(&cx, &mods, &["a-own", "z-own"], 2);
        mods.run(cx.world_mut());
        let counter = cx.world().get::<Counter>(counters[0]).expect("a counter");
        assert_eq!(counter.count, 2, "both count");
        drop(mods);
        // Within the bound, the good mod loads, with its data alone.
        let dir = Scratch::new("mods-rerun");
        install_staged(&dir.0, "a-good", &[], &adding("a", 0), &good);
        install_staged(&dir.0, "m0", &[], &adding("m0", 900_000), "error(\"no\")");
        let (mut cx, _) = modded(&dir.0, 0);
        let mods = Mods::load(&mut cx, Grant::all());
        assert_loads_again(&cx, &mods, &["a-good"], 1);
    }

    /// Broken mods don't take down a working one, however many they are: a load of 64 mods refuses
    /// 63 with data scripts, running again after each, and the good one loads. A refusal of mods
    /// without data scripts leaves the data as it was, so the load goes on without running again.
    ///
    /// Where a load ran again at most 16 times, 17 broken mods got the good one refused.
    #[test]
    fn broken_mods_leave_a_working_one_loaded_however_many_they_are() {
        let logged = crate::testing::logged();
        for staged in [true, false] {
            let dir = Scratch::new("mods-broken");
            for at in 0..MOST_MODS - 1 {
                let name = format!("f{at:02}");
                match staged {
                    true => {
                        install_staged(&dir.0, &name, &[], &adding(&name, 0), "error(\"no\")");
                    }
                    false => install(&dir.0, &name, "Modded", "", "error(\"no\")"),
                }
            }
            let good = counting_by("Good", "1");
            install_staged(&dir.0, "z-good", &[], &adding("z", 0), &good);
            let (mut cx, _) = modded(&dir.0, 0);
            let mods = Mods::load(&mut cx, Grant::all());
            assert_eq!(codes(&logged), ["script.bad"; MOST_MODS - 1]);
            assert_loads_again(&cx, &mods, &["z-good"], 1);
        }
    }

    /// A refused mod's component types leave the world, so a run's mods are those a joiner or a
    /// replay loads of them.
    ///
    /// `a` declares `Left`, then fails. `b`, which rides on `Left`, is refused as it would be
    /// without `a`, and `c` declares a `Left` of its own. Where `Left` stayed, `b` loaded here and
    /// a replay refused it, and `c` was refused for a type no mod of the run had.
    #[test]
    fn a_refused_mod_s_types_leave_the_world() {
        let logged = crate::testing::logged();
        // The load goes on after `a` without data scripts, and runs again after `a` with them.
        for staged in [false, true] {
            let dir = Scratch::new("mods-left-types");
            let folder = dir.0.join("a");
            fs::create_dir_all(&folder).expect("a directory");
            let data = if staged { "\"data.luau\"" } else { "" };
            let manifest = format!(
                "(name: \"a\", version: \"1.0.0\", game: \"Modded\", capabilities: [], \
                 data: [{data}], scripts: [\"a.luau\", \"b.luau\"])"
            );
            fs::write(folder.join("mod.ron"), manifest).expect("written");
            fs::write(folder.join("data.luau"), adding("a", 0)).expect("written");
            let left = "return gg.declare(\"Left\", { n = 1 })";
            fs::write(folder.join("a.luau"), left).expect("written");
            fs::write(folder.join("b.luau"), "error(\"no\")").expect("written");
            let riding = "return gg.declare(\"Riding\", {}, { on = \"Left\" })";
            install(&dir.0, "b", "Modded", "\"read\"", riding);
            install(&dir.0, "c", "Modded", "", left);
            let (mut cx, _) = modded(&dir.0, 0);
            let mods = Mods::load(&mut cx, Grant::all());
            assert_eq!(codes(&logged), ["script.bad"; 2]);
            assert_loads_again(&cx, &mods, &["c"], 0);
            let types: Vec<&str> = cx.world().component_types().collect();
            let declared = types.iter().filter(|name| **name == "Left").count();
            assert_eq!((declared, types.contains(&"Riding")), (1, false));
        }
    }

    /// A load compiles each of its mods' files once, however many times its reruns run them. A
    /// script that declares no component, which a mod's load refuses, compiles once too.
    #[test]
    fn a_load_compiles_each_file_once() {
        let dir = Scratch::new("mods-compiles");
        for name in ["a", "b", "c"] {
            install_staged(&dir.0, name, &[], &adding(name, 0), "error(\"no\")");
        }
        install_staged(&dir.0, "d", &[], &adding("d", 0), &counting_by("Good", "1"));
        install_staged(&dir.0, "e", &[], &adding("e", 0), "return {}");
        let (mut cx, _) = modded(&dir.0, 0);
        let compiled = || super::super::compile::COMPILED.with(std::cell::Cell::get);
        let before = compiled();
        let _mods = Mods::load(&mut cx, Grant::all());
        assert_eq!(names(&cx), ["d"]);
        // Five mods of two files each, though the data scripts ran many times.
        assert_eq!(compiled() - before, 10);
    }

    /// A load compiles at most 16 MiB of its mods' files together, the game's own mods' first. A
    /// mod whose files would take it past is refused (`mod.budget`) before any of them compiles,
    /// and a later mod that fits loads.
    ///
    /// Where a load took each mod within its own 64 MiB, 64 mods compiled 4 GiB, for minutes.
    #[test]
    fn a_load_compiles_at_most_16_mib_of_files() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-load-cap");
        let manifest = |name: &str, data: &str, scripts: &str| {
            format!(
                "(name: \"{name}\", version: \"1.0.0\", game: \"Modded\", \
                 capabilities: [\"read:Counter\", \"write:Counter\"], data: [{data}], \
                 scripts: [{scripts}])"
            )
        };
        let big = " ".repeat(15 << 20);
        let (a, a_files) = (
            manifest("a", "\"a.luau\", \"big.luau\"", ""),
            [("a.luau", "error(\"no\")"), ("big.luau", big.as_str())],
        );
        let padded = format!("{}{}", counting_by("Padded", "1"), " ".repeat(2 << 20));
        let (b, b_files) = (manifest("b", "", "\"b.luau\""), [("b.luau", &*padded)]);
        let good = counting_by("Good", "1");
        let (c, c_files) = (manifest("c", "", "\"c.luau\""), [("c.luau", &*good)]);
        let own = [
            GameMod {
                manifest: &a,
                files: &a_files,
            },
            GameMod {
                manifest: &b,
                files: &b_files,
            },
            GameMod {
                manifest: &c,
                files: &c_files,
            },
        ];
        let (mut cx, _) = modded(&dir.0, 0);
        let compiled = || super::super::compile::COMPILED.with(std::cell::Cell::get);
        let before = compiled();
        let _mods = Mods::load_with(&mut cx, Grant::all(), &own);
        assert_eq!(names(&cx), ["c"]);
        assert_eq!(codes(&logged), ["mod.budget", "data.bad"]);
        // `a`'s first data script, which fails, and `c`'s script.
        assert_eq!(compiled() - before, 2);
    }

    /// Installed mods' scripts are read only within what's left of the load's bytes, the game's own
    /// mods' first. A mod whose scripts' sizes pass it is refused unread (`mod.budget`), and a
    /// later mod that fits is read.
    ///
    /// Where each mod was read before the load refused it, 64 mods read 1 GiB from disk.
    #[test]
    fn installed_mods_are_read_within_the_load_s_bytes() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-read-cap");
        let both = "\"read:Counter\", \"write:Counter\"";
        let padded = |name: &str, bytes: usize| {
            let script = format!("{}{}", counting_by(name, "1"), " ".repeat(bytes));
            install(&dir.0, name, "Modded", both, &script);
        };
        padded("a", 400 << 10);
        padded("b", 400 << 10);
        padded("c", 400 << 10);
        padded("d", 100 << 10);
        let read = || READ_BYTES.with(std::cell::Cell::get);
        let before = read();
        let mods = warned(|refused| installed(&dir.0, MOST_MODS, 1 << 20, None, refused));
        let manifests: u64 = mods.iter().map(|text| text.manifest.len() as u64).sum();
        let names: Vec<String> = (mods.iter())
            .map(|text| manifest(&text.manifest).expect("read").name)
            .collect();
        assert_eq!(names, ["a", "b", "d"]);
        assert_eq!(codes(&logged), ["mod.budget"]);
        let scripts = read() - before - manifests;
        // `c`'s manifest is read, and its script isn't.
        assert!(scripts < 1 << 20, "{scripts} bytes of scripts read");
    }

    /// Each byte read of an installed mod's scripts takes from what's left of the load's bytes,
    /// whatever becomes of the mod. Mods of 300 KiB whose script isn't UTF-8, or whose later
    /// script is missing, are read until what's left runs short; those after are refused unread
    /// (`mod.budget`), and a small mod that fits what's left still loads.
    ///
    /// Where only a mod read whole took its bytes, these 8 mods read 2.5 MB of a load's 1 MiB, and
    /// 64 such mods of 16 MiB read 1 GiB.
    #[test]
    fn installed_mods_that_fail_are_read_within_the_load_s_bytes() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-read-failing");
        for at in 0..8 {
            let name = format!("m{at}");
            let folder = dir.0.join(&name);
            fs::create_dir_all(&folder).expect("a directory");
            let manifest = format!(
                "(name: \"{name}\", version: \"1.0.0\", game: \"Modded\", capabilities: [], \
                 scripts: [\"a.luau\", \"b.luau\"])"
            );
            fs::write(folder.join("mod.ron"), manifest).expect("written");
            let script = match at % 2 {
                // Not UTF-8.
                0 => vec![0xff; 300 << 10],
                // Read whole, before `b.luau`, which is missing.
                _ => vec![b' '; 300 << 10],
            };
            fs::write(folder.join("a.luau"), script).expect("written");
            if at % 2 == 0 {
                fs::write(folder.join("b.luau"), "local _ = 1").expect("written");
            }
        }
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "z", "Modded", both, &counting_by("Z", "1"));
        let manifests: u64 = (fs::read_dir(&dir.0).expect("listed"))
            .map(|entry| entry.expect("listed").path().join("mod.ron"))
            .map(|manifest| fs::metadata(manifest).expect("written").len())
            .sum();
        let read = || READ_BYTES.with(std::cell::Cell::get);
        let before = read();
        let mods = warned(|refused| installed(&dir.0, MOST_MODS, 1 << 20, None, refused));
        let names: Vec<String> = (mods.iter())
            .map(|text| manifest(&text.manifest).expect("read").name)
            .collect();
        let scripts = read() - before - manifests;
        assert!(scripts <= 1 << 20, "{scripts} bytes of scripts read");
        assert_eq!(names, ["z"]);
        let mut wanted = vec!["mod.unreadable"; 3];
        wanted.extend(["mod.budget"; 5]);
        assert_eq!(codes(&logged), wanted);
    }

    /// The reads of the data after each mod share a pool of 16 full reads a load. Past it, every
    /// installed mod is refused (`mod.budget`), as past the reruns' budgets, and the game's own
    /// load again without them, from a pool of their own. Past that too, they're refused. A mod
    /// without data scripts leaves the data as it was, unread.
    ///
    /// The pool here holds three reads of a mod's data, a small scale of the load's. Where each
    /// read had a full read's room, 64 mods after one that left a million values read 64 million.
    #[test]
    fn a_load_s_reads_of_its_data_share_a_pool() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-reads");
        let many = "data.extend({ { type = \"item\", name = \"many\", \
                    values = table.create(1000, 1) } })";
        install_staged(&dir.0, "a", &[], many, &counting_by("A", "1"));
        let both = "\"read:Counter\", \"write:Counter\"";
        for name in ["b", "c", "d", "e", "f"] {
            install(
                &dir.0,
                name,
                "Modded",
                both,
                &counting_by(&name.to_uppercase(), "1"),
            );
        }
        let read = || super::super::data::READ.with(std::cell::Cell::get);
        let (mut cx, _) = modded(&dir.0, 0);
        let before = read();
        let _mods = Mods::load(&mut cx, Grant::all());
        assert_eq!(names(&cx).len(), 6);
        let once = read() - before;
        assert!((1000..1100).contains(&once), "{once} values read");
        drop(_mods);
        // Mods with data scripts read the data after each.
        let dir = Scratch::new("mods-reads-pooled");
        install_staged(&dir.0, "a", &[], many, &counting_by("A", "1"));
        for name in ["b", "c", "d", "e", "f"] {
            let counting = counting_by(&name.to_uppercase(), "1");
            install_staged(&dir.0, name, &[], "local _ = 1", &counting);
        }
        let pooled = |own: &[GameMod<'_>]| {
            let (mut cx, _) = modded(&dir.0, 0);
            super::super::data::POOLED.set(Some(3 * once));
            let mods = Mods::load_with(&mut cx, Grant::all(), own);
            super::super::data::POOLED.set(None);
            (cx, mods)
        };
        let (cx, mods) = pooled(&[]);
        assert_eq!(codes(&logged), ["mod.budget"; 6]);
        assert_loads_again(&cx, &mods, &[], 0);
        // The game's own mod reads the data `a` left, until it loads without `a`.
        let manifest = staged_manifest("own", &[]);
        let script = counting_by("Own", "1");
        let small = adding("own", 0);
        let files = [("data.luau", &*small), ("own.luau", &*script)];
        let own = GameMod {
            manifest: &manifest,
            files: &files,
        };
        let (cx, mods) = pooled(&[own]);
        assert_eq!(codes(&logged), ["mod.budget"; 6]);
        assert_loads_again(&cx, &mods, &["own"], 1);
        // The game's own mods that pass the pool alone are refused once, after those installed.
        let manifests = ["o0", "o1", "o2", "o3"].map(|name| staged_manifest(name, &[]));
        let files = ["o0.luau", "o1.luau", "o2.luau", "o3.luau"]
            .map(|path| [("data.luau", many), (path, "return {}")]);
        let own: Vec<GameMod<'_>> = (manifests.iter().zip(&files))
            .map(|(manifest, files)| GameMod { manifest, files })
            .collect();
        let (cx, mods) = pooled(&own);
        assert_eq!(codes(&logged), ["mod.budget"; 6 + 4]);
        assert_loads_again(&cx, &mods, &[], 0);
    }

    /// Each mod runs its own scripts under its own grant, though two of them name files whose
    /// joined paths are alike: mod `a`'s `b/c.luau` and mod `a/b`'s `c.luau`.
    ///
    /// - `a`, granted nothing, is refused for reaching `Counter`. `a/b` runs its own script, which
    ///   counts by 1, not `a`'s, which would set 999.
    /// - Both granted, each counts by its own script: 10 and 1.
    ///
    /// Where a load kept bytecode by the joined path, `a/b` ran `a`'s.
    #[test]
    fn mods_whose_paths_join_alike_run_their_own_scripts() {
        let manifest = |name: &str, capabilities: &str, script: &str| {
            format!(
                "(name: \"{name}\", version: \"1.0.0\", game: \"Modded\", \
                 capabilities: [{capabilities}], scripts: [\"{script}\"])"
            )
        };
        let both = "\"read:Counter\", \"write:Counter\"";
        let setting = "local Counter = gg.component(\"Counter\")\n\
            local Setting = gg.declare(\"Setting\", {}, { on = \"Counter\" })\n\
            function Setting.tick(entity, dt) entity[Counter.count] = 999 end\n\
            return Setting\n";
        let (by_one, by_ten) = (counting_by("ByOne", "1"), counting_by("ByTen", "10"));
        for (granted, own, count) in [("", setting, 1), (both, by_ten.as_str(), 11)] {
            let dir = Scratch::new("mods-joined");
            let a = manifest("a", granted, "b/c.luau");
            let ab = manifest("a/b", both, "c.luau");
            let (a_files, ab_files) = ([("b/c.luau", own)], [("c.luau", by_one.as_str())]);
            let own = [
                GameMod {
                    manifest: &a,
                    files: &a_files,
                },
                GameMod {
                    manifest: &ab,
                    files: &ab_files,
                },
            ];
            let (mut cx, counters) = modded(&dir.0, 1);
            let mut mods = Mods::load_with(&mut cx, Grant::all(), &own);
            mods.run(cx.world_mut());
            let counter = cx.world().get::<Counter>(counters[0]).expect("a counter");
            assert_eq!(counter.count, count, "granted [{granted}]");
        }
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
            let late = |world: &mut World| world.register::<Late>().map_err(|e| e.code().as_str());
            assert_eq!(late(world), Err("ecs.registered_late"), "{installed}");
            let inserted = world.insert(counters[0], Late { at: 2 });
            assert_eq!(
                inserted.map_err(|e| e.code().as_str()),
                Err("ecs.registered_late")
            );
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
        let manifest = staged_manifest(name, dependencies);
        fs::write(folder.join("mod.ron"), manifest).expect("written");
        fs::write(folder.join("data.luau"), data).expect("written");
        fs::write(folder.join(format!("{name}.luau")), script).expect("written");
    }

    /// The manifest [`install_staged`] writes.
    fn staged_manifest(name: &str, dependencies: &[&str]) -> String {
        let dependencies: Vec<String> = dependencies
            .iter()
            .map(|name| format!("{name:?}"))
            .collect();
        format!(
            "(name: \"{name}\", version: \"1.0.0\", game: \"Modded\", \
             capabilities: [\"read:Counter\", \"write:Counter\"], dependencies: [{}], \
             data: [\"data.luau\"], scripts: [\"{name}.luau\"])",
            dependencies.join(", ")
        )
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

    /// A game's layer that loads its installed mods, and starts with a counter that has a `Shelf`
    /// and a `Cart` of theirs.
    struct Modding(Option<Mods>);

    impl crate::Layer for Modding {
        fn load(&mut self, cx: &mut Context) -> Result<()> {
            cx.world_mut().register::<Counter>()?;
            self.0 = Some(Mods::load(cx, Grant::all()));
            Ok(())
        }

        fn attach(&mut self, cx: &mut Context) {
            let world = cx.world_mut();
            let entity = world.spawn(Counter { count: 0, mark: 0 });
            for name in ["Shelf", "Cart"] {
                world.add_default(entity, name).expect("added");
            }
        }
    }

    /// Where a mod of a restored run's snapshot fails to load, the mods load as the snapshot held
    /// them, so the world keeps its components of their types. The next snapshot holds those mods
    /// again, and the files load once repaired.
    ///
    /// A mod taken out goes, and its components with it. So does one that also fails as the
    /// snapshot held it.
    #[test]
    fn a_restore_loads_the_mods_as_its_snapshot_held_them_where_one_fails() {
        use crate::snapshot::{self, Run, Snapshot};

        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-restore");
        let [shelf, cart] = ["shelf", "cart"].map(|name| dir.0.join(name));
        let data = "data.extend({ { type = \"item\", name = \"ore\", by = 3 } })";
        let install_all = || {
            install_staged(&dir.0, "shelf", &[], data, &counting_by("Shelf", "1"));
            let by = "gg.data(\"item\", \"ore\").by";
            install_staged(&dir.0, "cart", &["shelf"], "", &counting_by("Cart", by));
        };
        install_all();
        let start = |snapshot: Option<&Snapshot>| {
            let mut cx = Context::seeded(1).mods("Modded", &dir.0);
            let mut stack = crate::layer::Stack::default();
            stack.push_layer(Modding(None));
            match snapshot {
                Some(snapshot) => {
                    (stack.restore(&mut cx, snapshot, false)).expect("restored");
                }
                None => stack.attach(&mut cx).expect("attached"),
            }
            (cx, stack)
        };
        let snapshot = |cx: &Context, mods: &[ModText]| {
            let of = snapshot::Of {
                world: cx.world(),
                scenes: &[],
                cached: &[],
                open: &crate::scene_files::Open::default(),
                scripts: &[],
                mods,
                seen: None,
                took: false,
                sent: false,
                exposure: None,
            };
            let text = snapshot::write(&of, &Run::Playing, "Modded", &["Modding"], 0);
            let snapshot = Snapshot::parse(text.expect("written"), "kept".to_owned(), "Modded");
            snapshot.expect("read")
        };
        // What the one entity's `Shelf` and `Cart` count by, and the codes logged.
        let after = |cx: &Context| {
            let entity = cx.world().query::<(crate::Entity, &Counter)>().next();
            let (entity, _) = entity.expect("a counter");
            let by = ["Shelf", "Cart"].map(|name| cx.world().get_field(entity, name, "by").ok());
            (by, codes(&logged))
        };
        let (cx, _stack) = start(None);
        let held = cx.script.mods.applied();
        let first = snapshot(&cx, &held);
        let kept = [Some(Value::F64(1.0)), Some(Value::F64(3.0))];
        assert_eq!(after(&cx), (kept.clone(), Vec::new()));

        for (file, broken, code) in [
            (shelf.join("data.luau"), "error(1)", "data.bad"),
            (shelf.join("shelf.luau"), "return", "script.bad"),
            (shelf.join("mod.ron"), "(name: \"shelf\"", "mod.bad"),
            (cart.join("cart.luau"), "return", "script.bad"),
        ] {
            fs::write(&file, broken).expect("written");
            let (cx, _stack) = start(Some(&first));
            let (by, logged) = after(&cx);
            assert_eq!(
                (by, &*logged[0]),
                (kept.clone(), code),
                "{}",
                file.display()
            );
            assert!(
                !logged.contains(&"snapshot.changed".to_owned()),
                "{logged:?}"
            );
            assert_eq!(cx.script.mods.applied(), held);
            // A second restart, the file broken still.
            let again = snapshot(&cx, &cx.script.mods.applied());
            let (cx, _stack) = start(Some(&again));
            assert_eq!(after(&cx).0, kept);
            install_all();
        }
        // Repaired, the files load again.
        let script = counting_by("Cart", "9");
        fs::write(cart.join("cart.luau"), &script).expect("written");
        let (cx, _stack) = start(Some(&first));
        assert_eq!(after(&cx), (kept.clone(), Vec::new()));
        assert!((cx.script.mods.applied().iter()).any(|text| text.files[1].1 == script));

        // Broken as the snapshot held it too, a mod goes alone, and the other loads from its files.
        fs::write(shelf.join("shelf.luau"), "return").expect("written");
        fs::write(shelf.join("data.luau"), data).expect("written");
        install_staged(&dir.0, "cart", &[], "", &counting_by("Cart", "9"));
        let mut broken = held.clone();
        broken[0].files[1].1 = "return".to_owned();
        let (cx, _stack) = start(Some(&snapshot(&cx, &broken)));
        let (by, logged) = after(&cx);
        assert_eq!(by, [None, kept[1].clone()]);
        assert_eq!(logged, ["script.bad", "snapshot.changed"]);
        // Taken out, it goes.
        fs::remove_dir_all(&shelf).expect("removed");
        let (cx, _stack) = start(Some(&first));
        assert_eq!(
            after(&cx),
            ([None, kept[1].clone()], vec!["snapshot.changed".to_owned()])
        );
    }

    /// A restore loads a refused mod as its snapshot held it beside the others' files, and all as
    /// held where another's edit broke one. A mod taken out stays out, whatever else is refused.
    #[test]
    fn a_restore_loads_a_refused_mod_as_held_beside_the_others_files() {
        let logged = crate::testing::logged();
        let ore = "data.extend({ { type = \"item\", name = \"ore\", by = 3 } })";
        let of_old = "gg.component(\"Old\") and 1";
        let edited = &counting_by("Cart", "7");
        // The files of `cart` and `shelf` as the snapshot held them, `cart` counting by `by`, then
        // as `edit` leaves them. Which mods load, and whether as held.
        let restored = |by: &str, edit: &dyn Fn(&Path)| {
            let dir = Scratch::new("mods-as-held");
            install_staged(&dir.0, "cart", &[], "", &counting_by("Cart", by));
            install_staged(&dir.0, "shelf", &[], ore, &counting_by("Shelf", "1"));
            let kept = installed(&dir.0, MOST_MODS, MOST_LOAD, None, &mut Vec::new());
            edit(&dir.0);
            let (mut cx, _) = modded(&dir.0, 0);
            cx.script.mods.kept.clone_from(&kept);
            let _mods = Mods::load(&mut cx, Grant::all());
            let loaded = cx.script.mods.applied().into_iter();
            let held = loaded.map(|text| kept.contains(&text));
            let loaded: Vec<(String, bool)> = names(&cx).into_iter().zip(held).collect();
            (loaded, codes(&logged))
        };
        let write = |path: PathBuf, text: &str| fs::write(path, text).expect("written");
        let cart = |dir: &Path| write(dir.join("cart/cart.luau"), edited);
        let mods = |mods: &[(&str, bool)], code: &str| {
            let mods = mods.iter().map(|&(name, held)| (name.to_owned(), held));
            (mods.collect::<Vec<_>>(), vec![code.to_owned()])
        };
        let one = mods(&[("cart", false), ("shelf", true)], "data.bad");
        // `cart`'s old text names a type the code dropped, or loads.
        for by in ["1", of_old] {
            let typo = restored(by, &|dir| {
                cart(dir);
                write(dir.join("shelf/data.luau"), "error(1)");
            });
            assert_eq!(typo, one, "{by}");
        }
        // Its folder needn't have its name.
        let named = restored("1", &|dir| {
            cart(dir);
            fs::rename(dir.join("shelf"), dir.join("shelf-1.0")).expect("renamed");
            write(dir.join("shelf-1.0/mod.ron"), "");
        });
        assert_eq!(named, mods(&[("cart", false), ("shelf", true)], "mod.bad"));
        let gone = restored("1", &|dir| {
            cart(dir);
            fs::remove_dir_all(dir.join("shelf")).expect("removed");
            fs::create_dir(dir.join("notes")).expect("made");
        });
        assert_eq!(gone, mods(&[("cart", false)], "mod.unreadable"));
        let gone = restored("1", &|dir| {
            fs::remove_dir_all(dir.join("shelf")).expect("removed");
            write(dir.join("cart/data.luau"), "error(1)");
        });
        assert_eq!(gone, mods(&[("cart", true)], "data.bad"));
        // `cart` reads the ore that `shelf` no longer declares.
        let read = restored("gg.data(\"item\", \"ore\").by", &|dir| {
            write(dir.join("shelf/data.luau"), "");
        });
        assert_eq!(read, mods(&[("cart", true), ("shelf", true)], "script.bad"));
        // A mod new since loads beside the one it needs, so only that one is warned of.
        let new = |script: &str| {
            restored("1", &|dir| {
                write(dir.join("shelf/data.luau"), "error(1)");
                install_staged(dir, "tray", &["shelf"], "", script);
            })
        };
        let all = [("cart", true), ("shelf", true), ("tray", false)];
        assert_eq!(new(&counting_by("Tray", "1")), mods(&all, "data.bad"));
        let (loaded, codes) = new("return");
        assert_eq!(loaded, mods(&all[..2], "").0);
        assert_eq!(codes, ["data.bad", "mod.dependency"]);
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
        let theirs = cx.script.mods.applied();
        let by_ten = COUNTING
            .replace("by = 1", "by = 10")
            .replace("Counting", "Tens");
        let host = vec![ModText {
            manifest: theirs[0].manifest.replace("counting", "tens"),
            files: vec![("tens.luau".to_owned(), by_ten)],
        }];
        let (manifest, script) = (&host[0].manifest, &host[0].files[0].1);
        assert!(manifest.contains("tens.luau") && script.contains("10"));
        let run_mods = std::mem::take(&mut cx.script.mods);
        run_mods.take(cx.world_mut(), &host);
        run_mods.take(cx.world_mut(), &host);
        cx.script.mods = run_mods;
        assert_eq!(names(&cx), ["tens"]);
        mods.run(cx.world_mut());
        let counted = cx.world().get::<Counter>(counters[0]).expect("a counter");
        assert_eq!(counted.count, 10);
    }

    /// A mod the player started without is refused (`mod.held`) before its scripts are read, and so
    /// is one that depends on it (`mod.dependency`). The run's record then names the installed mods
    /// it loaded, one whose script failed too, beside those held. The game's own mods are neither
    /// held nor recorded. A restore's refused mods load as its snapshot held them beside it all.
    #[test]
    fn a_held_mod_stays_out_and_those_loaded_are_recorded() {
        let logged = crate::testing::logged();
        let (dir, state) = (Scratch::new("mods-held"), Scratch::new("mods-held-state"));
        install_staged(&dir.0, "bad", &[], "", &counting_by("Bad", "1"));
        install_staged(&dir.0, "on-bad", &["bad"], "", &counting_by("OnBad", "1"));
        install_staged(&dir.0, "good", &[], "", &counting_by("Good", "1"));
        // A snapshot of a run that had these, which the restored run's refusals fall back to.
        let mut kept = installed(&dir.0, MOST_MODS, MOST_LOAD, None, &mut Vec::new());
        let manifest = "(name: \"own\", version: \"1.0.0\", game: \"Modded\", \
                        capabilities: [], data: [\"data.luau\"])";
        kept.push(ModText {
            manifest: manifest.to_owned(),
            files: vec![("data.luau".to_owned(), String::new())],
        });
        fs::write(dir.0.join("good/mod.ron"), "").expect("written");
        install_staged(&dir.0, "failing", &[], "", "error(1)");
        // Were its scripts read, it would be refused as unreadable.
        fs::remove_file(dir.0.join("bad").join("data.luau")).expect("removed");
        let (mut record, _) = Record::open(&state.0, false).expect("the record");
        record.hold(["bad".to_owned(), "own".to_owned()].into(), true);
        let (mut cx, _) = modded(&dir.0, 0);
        cx.script.mods.record = Some(Arc::new(record));
        cx.script.mods.kept = kept;
        let own = [GameMod {
            manifest,
            files: &[("data.luau", "error(1)")],
        }];
        let _mods = Mods::load_with(&mut cx, Grant::all(), &own);
        assert_eq!(names(&cx), ["own", "good"]);
        let codes = codes(&logged);
        let first = ["mod.held", "mod.bad", "mod.dependency"];
        assert_eq!(codes[..3], first, "{codes:?}");
        drop(cx);
        // It waits, because a process another test starts may hold the lock for a moment.
        let (_, found) = Record::open(&state.0, true).expect("the record");
        let found: Vec<String> = found.into_iter().collect();
        assert_eq!(found, ["bad", "failing", "good", "on-bad", "own"]);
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
            let refused = listing("s/x.luau", alias)
                .err()
                .map(|error| error.code().as_str());
            assert_eq!(refused, Some("mod.bad"), "{alias}");
        }
    }

    /// A mod whose calls in a tick run past their deadline is off for the rest of the run, and
    /// `mod.deadline` warns once.
    ///
    /// - The call under way fails, though it catches the failure, and no other hook runs.
    /// - Its components, its texts and the data stay, and the other mods run on.
    /// - Neither later ticks nor the same mods taken again, as a joiner takes its host's, run it.
    /// - Until then its ticks run whole, and its load has no deadline.
    #[test]
    fn a_mod_past_its_deadline_is_off_for_the_run() {
        let dir = Scratch::new("mods-deadline");
        let caught = "local Counter = gg.component(\"Counter\")\n\
            for i = 1, 5000 do local x = math.sin(i) end\n\
            local Caught = gg.declare(\"Caught\", { ran = 0 }, { on = \"Counter\" })\n\
            function Caught.tick(entity, dt)\n\
                for _ = 1, 3 do pcall(function() for i = 1, 5000 do end end) end\n\
                entity[Caught.ran] = entity[Caught.ran] + 1\n\
                entity[Counter.mark] = entity[Counter.mark] + 1\n\
            end\n\
            return Caught\n";
        let both = "\"read:Counter\", \"write:Counter\"";
        install(&dir.0, "a-caught", "Modded", both, caught);
        install(&dir.0, "b-counting", "Modded", both, COUNTING);
        let (mut cx, counters) = modded(&dir.0, 2);
        let mut mods = Mods::load(&mut cx, Grant::all());
        let counted = |cx: &Context| {
            let counted = counters.iter().map(|&counter| {
                let counter = cx.world().get::<Counter>(counter).expect("a counter");
                (counter.count, counter.mark)
            });
            counted.collect::<Vec<_>>()
        };
        mods.run(cx.world_mut());
        assert_eq!(counted(&cx), [(1, 1), (1, 1)]);
        assert!(!cx.script.mods.any_off() && cx.script.mods.take_off().is_empty());

        let texts = cx.script.mods.applied();
        let digest = mods.data().digest();
        {
            let set = mods.set.borrow();
            let held = set.mods[0].host.shared.held.as_ref().expect("a mod's");
            held.limit.set(Some(Duration::ZERO));
        }
        let logged = crate::testing::logged();
        cx.world_mut().set_now(7);
        mods.run(cx.world_mut());
        assert_eq!(counted(&cx), [(2, 1), (2, 1)], "only the other mod ran");
        assert_eq!(codes(&logged), ["script.error", "mod.deadline"]);
        assert!(cx.script.mods.any_off());
        assert_eq!(cx.script.mods.take_off(), ["a-caught"]);
        assert!(cx.script.mods.take_off().is_empty(), "told once");

        let run_mods = std::mem::take(&mut cx.script.mods);
        run_mods.take(cx.world_mut(), &texts);
        cx.script.mods = run_mods;
        mods.run(cx.world_mut());
        assert_eq!(counted(&cx), [(3, 1), (3, 1)], "off for the run");
        assert_eq!(codes(&logged), [""; 0]);
        assert_eq!(cx.script.mods.applied(), texts);
        assert_eq!(mods.data().digest(), digest);
        let ran = cx.world().get_field(counters[0], "Caught", "ran");
        assert_eq!(ran.expect("its component stays"), Value::F64(1.0));
    }

    /// A call that runs past the deadline fails as it returns, and whichever hook it's in, no other
    /// hook of the mod runs after it, in that tick or later.
    ///
    /// Each hook here writes its number once, a call without an interrupt. The first hook of the
    /// pass writes its own, and the rest write nothing.
    #[test]
    fn no_hook_of_a_mod_runs_past_its_deadline() {
        let script = "local Counter = gg.component(\"Counter\")\n\
            local H = gg.declare(\"H\", {})\n\
            function H.removed(entity) entity[Counter.mark] = 1 end\n\
            function H.added(entity) entity[Counter.mark] = 2 end\n\
            function H.received(entity) entity[Counter.mark] = 3 end\n\
            function H.crafted(entity) entity[Counter.mark] = 4 end\n\
            function H.tick(entity) entity[Counter.mark] = 5 end\n\
            return H\n";
        let dir = Scratch::new("mods-deadline-hooks");
        install(&dir.0, "hooks", "Modded", "\"read\", \"write\"", script);
        // Two counters are each due every hook from `first` on, in the order a pass runs them.
        for first in 1..=5 {
            let (mut cx, counters) = modded(&dir.0, 2);
            let mut mods = Mods::load(&mut cx, Grant::all());
            let world = cx.world_mut();
            for &counter in &counters {
                world.add_default(counter, "H").expect("added");
            }
            world.listen();
            // `added` runs in the pass only for a component the script hasn't come to.
            if first != 2 {
                mods.run(world);
            }
            for &counter in &counters {
                world.get_mut::<Counter>(counter).expect("a counter").mark = 0;
                if first <= 3 {
                    world
                        .send_value(counter, "e", Value::Struct(Vec::new()))
                        .expect("sent");
                }
                if first <= 4 {
                    world.happened(crate::happenings::Happening::Crafted { machine: counter });
                }
            }
            world.turn_events();
            world.turn_happenings();
            if first == 1 {
                world.remove_named(counters[0], "H").expect("had it");
            }
            cx.script.mods.limit_deadline(Some(Duration::ZERO));
            for _ in 0..3 {
                mods.run(cx.world_mut());
            }
            let marked = [counters[0], counters[1]].map(|counter| {
                let counter = cx.world().get::<Counter>(counter).expect("a counter");
                counter.mark
            });
            assert_eq!(marked, [first, 0], "from hook {first}");
        }
    }

    /// What leaves the components of a mod that's off doesn't pile up in the world. A server's
    /// states would carry it to clients, whose own copy of the mod would run `removed` for it again
    /// at each correction.
    #[test]
    fn what_leaves_an_off_mod_s_components_doesn_t_pile_up() {
        let script = "local H = gg.declare(\"H\", {})\n\
            function H.tick(entity) end\n\
            return H\n";
        let dir = Scratch::new("mods-deadline-gone");
        install(&dir.0, "hooks", "Modded", "\"read\", \"write\"", script);
        let (mut cx, counters) = modded(&dir.0, 2);
        let mut mods = Mods::load(&mut cx, Grant::all());
        for &counter in &counters {
            cx.world_mut().add_default(counter, "H").expect("added");
        }
        mods.run(cx.world_mut());
        cx.script.mods.limit_deadline(Some(Duration::ZERO));
        mods.run(cx.world_mut());
        assert!(cx.script.mods.any_off());
        let gone = |cx: &Context| {
            let gone = cx.world().resource::<crate::ecs::Gone>();
            gone.map_or(0, crate::ecs::Gone::bytes)
        };
        let before = gone(&cx);
        cx.world_mut().despawn(counters[0]).expect("alive");
        assert!(gone(&cx) > before, "what left waits for the mod's pass");
        mods.run(cx.world_mut());
        assert_eq!(gone(&cx), before);
    }

    /// Work that runs past its mod's deadline ends at the deadline rather than its interrupt budget:
    /// advancing the manual clock every 500 loop iterations stops fewer than half the turns run
    /// without a deadline.
    #[test]
    fn a_mod_s_slow_work_ends_at_its_deadline() {
        let slow = "local Counter = gg.component(\"Counter\")\n\
            local Slow = gg.declare(\"Slow\", {}, { on = \"Counter\" })\n\
            function Slow.tick(entity, dt)\n\
                for i = 1, 1e6 do\n\
                    if i % 500 == 0 then step_clock(1) end\n\
                    if i % 8 == 0 then entity[Counter.count] = i end\n\
                end\n\
            end\n\
            return Slow\n";
        let dir = Scratch::new("mods-deadline-slow");
        install(&dir.0, "slow", "Modded", "\"read\", \"write\"", slow);
        let turns = |deadline: Option<Duration>| {
            let (mut cx, counters) = modded(&dir.0, 1);
            let (mut mods, clock, _) = clocked(&mut cx, 512);
            cx.script.mods.limit_deadline(deadline);
            mods.run(cx.world_mut());
            assert_eq!(cx.script.mods.any_off(), deadline.is_some());
            let turns = cx.world().get::<Counter>(counters[0]).expect("one").count;
            let wakeups = clock.now();
            (turns, wakeups)
        };
        let (whole, wakeups) = turns(None);
        assert!(
            whole > 0 && wakeups >= 10,
            "{whole} turns, {wakeups} wakeups"
        );
        let allowed = (wakeups / 10).max(1);
        let (cut, elapsed) = turns(Some(super::super::WAKEUP * allowed as u32));
        assert_eq!(elapsed, allowed);
        assert!(cut < whole / 2, "{cut} of {whole} ({wakeups} wakeups)");
    }

    /// Many large-bytecode refusals drain the rerun pool via VM start and bytecode load charges
    /// and stop cleanly with `mod.budget` instead of rerunning all mods to completion.
    #[test]
    fn many_large_bytecode_refusals_stop_with_mod_budget() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-rerun-large-bytecode");
        let payload = "x".repeat(500 * 1024);
        for at in 0..30 {
            let name = format!("b{at:02}");
            let data = format!("local _ = \"{payload}\"\n{}", adding(&name, 0));
            install_staged(&dir.0, &name, &[], &data, "error(\"no\")");
        }
        let (mut cx, _) = modded(&dir.0, 0);
        let mods = Mods::load(&mut cx, Grant::all());
        let seen = codes(&logged);
        assert!(
            seen.iter().any(|code| code == "mod.budget"),
            "large bytecode reruns should hit mod.budget: {seen:?}"
        );
        let script_bad = seen.iter().filter(|code| *code == "script.bad").count();
        assert!(
            script_bad < 30,
            "should stop before refusing all 30 mods one by one: {seen:?}"
        );
        assert_loads_again(&cx, &mods, &[], 0);
    }

    /// A fair large mod whose compiled bytecode load costs more than one mod `BUDGET` survives
    /// 2 refusals of broken mods because rerun bytecode loads charge the rerun pool directly.
    #[test]
    fn fair_large_mod_survives_few_refusals() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-rerun-fair-large");
        // ~9 MiB string literal -> bytecode > 9 MiB -> rerun_bytecode > BUDGET (1M), yet well
        // within the 16M rerun pool across 2 refusals.
        let big_script = format!(
            "local _ = \"{}\"\n{}",
            "x".repeat(9 << 20),
            counting_by("Big", "1")
        );
        install_staged(&dir.0, "a-big", &[], &adding("big", 0), &big_script);
        for at in 0..2 {
            let name = format!("f{at}");
            install_staged(&dir.0, &name, &[], &adding(&name, 0), "error(\"no\")");
        }
        let (mut cx, counters) = modded(&dir.0, 1);
        let mut mods = Mods::load(&mut cx, Grant::all());
        assert_eq!(codes(&logged), ["script.bad", "script.bad"]);
        assert_loads_again(&cx, &mods, &["a-big"], 1);
        mods.run(cx.world_mut());
        assert_eq!(
            cx.world().get::<Counter>(counters[0]).expect("one").count,
            1
        );
    }

    /// Broken mod folders stop at the load's folder cap and manifest byte pool, instead of
    /// parsing unbounded `mod.ron` files.
    #[test]
    fn broken_mod_folders_stop_at_the_folder_and_manifest_caps() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-manifest-pool");
        for at in 0..8 {
            let folder = dir.0.join(format!("m{at:02}"));
            fs::create_dir_all(&folder).expect("a directory");
            let broken = format!("({}", " ".repeat(4096));
            fs::write(folder.join("mod.ron"), broken).expect("written");
        }
        let read = || READ_BYTES.with(std::cell::Cell::get);
        let before = read();
        let mods = warned(|refused| {
            installed_within(&dir.0, MOST_MODS, 16, 10 << 10, MOST_LOAD, None, refused)
        });
        assert!(mods.is_empty());
        assert!(
            read() - before <= (10 << 10) + 1,
            "{} bytes read",
            read() - before
        );
        assert_eq!(
            codes(&logged),
            ["mod.budget", "mod.bad", "mod.bad", "mod.budget"]
        );

        let dir = Scratch::new("mods-folder-cap");
        for at in 0..6 {
            let folder = dir.0.join(format!("f{at:02}"));
            fs::create_dir_all(&folder).expect("a directory");
            fs::write(folder.join("mod.ron"), "(").expect("written");
        }
        let mods = warned(|refused| {
            installed_within(
                &dir.0,
                MOST_MODS,
                4,
                MOST_MANIFESTS,
                MOST_LOAD,
                None,
                refused,
            )
        });
        assert!(mods.is_empty());
        assert_eq!(codes(&logged), ["mod.bad"; 5]);
    }

    /// A game's own mod loads before installed mods even when its name sorts after theirs, and
    /// `RunMods::take` forgets the replaced mods' declared types even after entities used them.
    #[test]
    fn own_mods_load_first_and_take_forgets_replaced_mod_types() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("mods-own-first");
        let both = "\"read:Counter\", \"write:Counter\"";
        install(
            &dir.0,
            "a-installed",
            "Modded",
            both,
            &counting_by("Shared", "10"),
        );
        let own_manifest = format!(
            "(name: \"z-own\", version: \"1.0.0\", game: \"Modded\", capabilities: [{both}], \
             scripts: [\"z.luau\"])"
        );
        let own_script = counting_by("Shared", "1");
        let own = [GameMod {
            manifest: &own_manifest,
            files: &[("z.luau", &own_script)],
        }];
        let (mut host_cx, host_counters) = modded(&dir.0, 1);
        let mut host_mods = Mods::load_with(&mut host_cx, Grant::all(), &own);
        assert_eq!(codes(&logged), ["reflect.name_taken"]);
        assert_loads_again(&host_cx, &host_mods, &["z-own"], 0);
        host_mods.run(host_cx.world_mut());
        assert_eq!(
            host_cx
                .world()
                .get::<Counter>(host_counters[0])
                .expect("one")
                .count,
            1
        );

        // Joiner starts with its own installed mod `a-installed` declaring `Shared`, and ticks it
        // so entities and tables hold `Shared`, then takes the host's mod `host-shared` declaring
        // `Shared`.
        let (mut joiner_cx, joiner_counters) = modded(&dir.0, 1);
        let mut joiner_mods = Mods::load(&mut joiner_cx, Grant::all());
        joiner_cx
            .world_mut()
            .add_default(joiner_counters[0], "Shared")
            .expect("declared by joiner");
        joiner_mods.run(joiner_cx.world_mut());
        let host_mod = [ModText {
            manifest: format!(
                "(name: \"host-shared\", version: \"1.0.0\", game: \"Modded\", \
                 capabilities: [{both}], scripts: [\"h.luau\"])"
            ),
            files: vec![("h.luau".to_owned(), counting_by("Shared", "7"))],
        }];
        let run_mods = std::mem::take(&mut joiner_cx.script.mods);
        run_mods.take(joiner_cx.world_mut(), &host_mod);
        joiner_cx.script.mods = run_mods;
        assert_eq!(names(&joiner_cx), ["host-shared"]);
        assert!(codes(&logged).is_empty());

        // A game script declared after `Mods::load` stays declared across `ScriptPart::take`, and a
        // host game script taking a name the joiner's replaced mod held succeeds.
        let project_dir = Scratch::new("mods-peer-project");
        let (mut peer_cx, _) = modded(&dir.0, 1);
        peer_cx.project.root = Some(project_dir.0.clone());
        let scripts_dir = project_dir.0.join("scripts");
        fs::create_dir_all(&scripts_dir).expect("scripts dir");
        fs::write(scripts_dir.join("late.luau"), counting_by("LateGame", "3")).expect("late");
        let _peer_mods = Mods::load(&mut peer_cx, Grant::all());
        let mut peer_scripts = crate::Scripts::new().expect("Luau");
        peer_scripts
            .load_folder(&mut peer_cx, &scripts_dir)
            .expect("late script");
        assert!(peer_cx.world().component_named("Shared").is_some());
        assert!(peer_cx.world().component_named("LateGame").is_some());

        let host_scripts = vec![
            ("scripts/late.luau".to_owned(), counting_by("LateGame", "3")),
            ("scripts/shared.luau".to_owned(), counting_by("Shared", "5")),
        ];
        let (mut world, script) = (
            std::mem::take(peer_cx.world_mut()),
            std::mem::take(&mut peer_cx.script),
        );
        script.take(&mut world, Some(&host_scripts), &[], true);
        *peer_cx.world_mut() = world;
        peer_cx.script = script;
        let seen = codes(&logged);
        assert!(seen.is_empty(), "{seen:?}");
        assert!(peer_cx.world().component_named("LateGame").is_some());
        assert!(peer_cx.world().component_named("Shared").is_some());
    }

    /// Loads mods with a shared manual clock. A hook can advance wakeups or sleep independently.
    fn clocked(cx: &mut Context, window: u64) -> (Mods, ModClock, Common<ModPool>) {
        let clock = ModClock::manual();
        let pool = Common::new(ModPool::with_clock(clock.clone(), window, window));
        cx.script.mods.set_pool(pool.clone());
        let mods = Mods::load(cx, Grant::all());
        for loaded in &mods.set.borrow().mods {
            let globals = loaded.host.lua.globals();
            globals.set_readonly(false);
            let c = clock.clone();
            let step = super::super::hooks::function(&loaded.host.lua, move |_, n: u64| {
                c.advance(n);
                Ok(())
            })
            .expect("step_clock");
            let sleep = super::super::hooks::function(&loaded.host.lua, |_, ms: u64| {
                std::thread::sleep(Duration::from_millis(ms));
                Ok(())
            })
            .expect("sleep_ms");
            globals.raw_set("step_clock", step).expect("set");
            globals.raw_set("sleep_ms", sleep).expect("set");
            globals.set_readonly(true);
        }
        (mods, clock, pool)
    }

    fn counting_after(work: &str) -> String {
        format!(
            "local Counter = gg.component('Counter')\n\
             local Watch = gg.declare('Watch', {{}}, {{ on = 'Counter' }})\n\
             function Watch.tick(entity)\n\
                 {work}\n\
                 entity[Counter.count] += 1\n\
             end\n\
             return Watch\n"
        )
    }

    /// A debugger or OS suspension can pause the mod and its clock together.
    #[test]
    fn wall_sleep_without_wakeup_advance_does_not_kill_mod() {
        let dir = Scratch::new("mods-clock-sleep");
        let script = counting_after("sleep_ms(60)");
        install(&dir.0, "nap", "Modded", "\"read\", \"write\"", &script);
        let (mut cx, counters) = modded(&dir.0, 1);
        let (mut mods, clock, pool) = clocked(&mut cx, 10);
        cx.script
            .mods
            .limit_deadline(Some(Duration::from_millis(20)));

        mods.run(cx.world_mut());
        assert_eq!((clock.now(), pool.borrow_mut().spent()), (0, 0));
        assert!(!cx.script.mods.any_off(), "no wakeups elapsed during sleep");
        assert_eq!(
            cx.world().get::<Counter>(counters[0]).expect("one").count,
            1
        );
    }

    /// Slow mods share a rolling limit. A fast mod still runs once the pool is spent.
    #[test]
    fn combined_rolling_mod_pool_caps_slow_mods_spares_fast_and_expires() {
        let dir = Scratch::new("mods-clock-pool");
        let slow_script = |ty: &str| {
            format!(
                "local Counter = gg.component(\"Counter\")\n\
                 local {ty} = gg.declare(\"{ty}\", {{ ticks = 0 }}, {{ on = \"Counter\" }})\n\
                 function {ty}.tick(entity)\n\
                     for _ = 1, 4 do\n\
                         step_clock(1)\n\
                         entity[{ty}.ticks] = entity[{ty}.ticks] + 1\n\
                     end\n\
                     entity[Counter.count] = entity[Counter.count] + 1\n\
                 end\n\
                 return {ty}\n"
            )
        };
        let fast_script = "local Counter = gg.component(\"Counter\")\n\
            local Fast = gg.declare(\"Fast\", {}, { on = \"Counter\" })\n\
            function Fast.tick(entity)\n\
                entity[Counter.mark] = entity[Counter.mark] + 1\n\
            end\n\
            return Fast\n";
        let grant = "\"read:Counter\", \"write:Counter\"";
        let types = ["Slow1", "Slow2", "Slow3", "Slow4"];
        for (name, ty) in ["a-slow1", "b-slow2", "c-slow3", "d-slow4"]
            .into_iter()
            .zip(types)
        {
            install(&dir.0, name, "Modded", grant, &slow_script(ty));
        }
        install(&dir.0, "e-fast", "Modded", grant, fast_script);

        let (mut cx, counters) = modded(&dir.0, 1);
        let (mut mods, clock, pool) = clocked(&mut cx, 10);
        cx.script
            .mods
            .limit_deadline(Some(Duration::from_millis(200)));
        let counts = |cx: &Context| {
            let counter = cx.world().get::<Counter>(counters[0]).expect("one");
            let ticks = types.map(|ty| cx.world().get_field(counters[0], ty, "ticks").expect(ty));
            (counter.count, counter.mark, ticks)
        };

        // Two mods spend four wakeups each. The third stops on its second and the fourth on its first.
        mods.run(cx.world_mut());
        assert_eq!(cx.script.mods.take_off(), ["c-slow3", "d-slow4"]);
        assert_eq!(counts(&cx), (2, 1, [4., 4., 1., 0.].map(Value::F64)));
        assert_eq!((clock.now(), pool.borrow_mut().spent()), (11, 10));

        clock.advance(10);
        assert_eq!(pool.borrow_mut().spent(), 0);
        mods.run(cx.world_mut());
        assert!(cx.script.mods.take_off().is_empty());
        assert_eq!(counts(&cx), (4, 2, [8., 8., 1., 0.].map(Value::F64)));
        assert_eq!(pool.borrow_mut().spent(), 8);

        // A partial window retains only the last wakeup until it too leaves the window.
        clock.advance(9);
        assert_eq!(pool.borrow_mut().spent(), 1);
        clock.advance(1);
        assert_eq!(pool.borrow_mut().spent(), 0);
    }

    /// Replay and SyncTest runs leave mods untimed: advancing wakeups never turns them off or
    /// charges the pool.
    #[test]
    fn replay_and_sync_test_mods_stay_untimed_under_manual_clock() {
        let dir = Scratch::new("mods-clock-untimed");
        let script = counting_after("step_clock(5000)");
        install(&dir.0, "slow", "Modded", "\"read\", \"write\"", &script);

        for sync_tested in [true, false] {
            let (mut cx, counters) = modded(&dir.0, 1);
            if sync_tested {
                cx.script.mods.sync_tested = true;
            } else {
                // Simulate a replay by loading recorded mod texts.
                let loaded = installed(&dir.0, MOST_MODS, MOST_LOAD, None, &mut Vec::new());
                cx.script.mods.recorded = Some(loaded);
            }
            let (mut mods, clock, pool) = clocked(&mut cx, 10);
            assert!(cx.script.mods.untimed());
            mods.run(cx.world_mut());
            assert_eq!(clock.now(), 5_000);
            assert!(!cx.script.mods.any_off(), "sync_tested={sync_tested}");
            assert_eq!(
                cx.world().get::<Counter>(counters[0]).expect("one").count,
                1
            );
            assert_eq!(pool.borrow_mut().spent(), 0);
        }
    }
}
