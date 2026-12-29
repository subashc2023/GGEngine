//! Luau scripts and mods.
//!
//! Scripts declare components that act for the entity they're on at their layer's ticks
//! ([`Scripts`]). Mods are scripts a player installs ([`Mods`]).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(feature = "dev")]
use std::ffi::c_int;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

#[cfg(feature = "dev")]
use gg_api::StopReason;
use gg_core::{Error, Result};
use gg_diag::Code;
use mlua::{Function, Lua, LuaString, Table};
use tracing::{info, warn};

use crate::codes;
use crate::ecs::{ComponentId, Kind};
use crate::grant::{Capability, Grant};
use crate::reflect::{Ident, Shape, Type, Types, Value};
use crate::{Context, Entity, Tick, World};

#[cfg(doc)]
use api::NAMES;
pub(crate) use common::{Common, Gone};
#[cfg(doc)]
use fields::handle_of;

mod action;
mod api;
mod bytecode;
mod clock;
mod common;
mod compile;
mod contacts;
mod data;
#[cfg(feature = "dev")]
mod debugger;
mod entities;
mod events;
mod factory;
mod fields;
mod finding;
mod hooks;
mod host;
mod levels;
pub(crate) mod modeler;
mod mods;
mod modules;
mod patterns;
#[cfg(test)]
mod powers;
#[cfg(test)]
mod probe;
mod random;
#[cfg(test)]
mod reference;
mod room;
pub(crate) mod saves;
mod ui;

#[cfg(feature = "dev")]
pub(crate) use action::Known;
#[cfg(feature = "dev")]
pub(crate) use compile::compiles;
#[cfg(feature = "dev")]
pub(crate) use debugger::Debugger;
pub(crate) use mods::{Deadlines, ModText, RunMods};
pub use mods::{GameMod, Mods};
pub(crate) use modules::required;
pub(crate) use random::Random;
pub(crate) use room::beside;

// A script's light userdata, a pointer, holds an entity's 64 bits.
const _: () = assert!(
    usize::BITS == 64,
    "scripts hold an entity's 64 bits in a pointer"
);

scoped_tls::scoped_thread_local! {
    /// What scripts reach as they run or load, for the functions Luau calls.
    static SHARED: Shared
}

/// The most Luau interrupts a mod's calls in a tick, or a stage of its load, take before they fail.
///
/// Luau interrupts once per call and loop turn, and the engine's patch of it charges more for its
/// own work by its size ([`hooks`]). The budget is far above a tick's work, yet a loop that never
/// ends fails soon, even in a debug build: in about 2.4 ms in a release build on an M5 Max.
///
/// A call into a game's script passes at most as many of Luau's safepoints, its calls, returns and
/// loop turns, however much each costs ([`Shared::turns`]). So such a loop fails as soon there.
const BUDGET: u32 = 1_000_000;

/// The most Luau interrupts a call into a game's script takes before it fails, as [`Scripts`] says.
///
/// It's far above [`BUDGET`], because a game's own work is as large as its world. It loads the
/// largest save: a million values at 32 interrupts each, and 64 MiB of strings at one for 16 bytes,
/// are about 36 million. All of it lasts about 130 ms in a release build.
const GAME_BUDGET: u32 = 64 * BUDGET;

/// How long a mod's calls in a tick may take by the clock. Past it, the mod is off for the run
/// ([`Held::late`]).
///
/// It ends what the budget misses: calls that take far longer than they pay for. A whole budget
/// lasts milliseconds, so a mod that pays for its work never nears it. A build with debug
/// assertions gives ten times as long, because it runs scripts about ten times slower.
const DEADLINE: Duration = Duration::from_secs(if cfg!(debug_assertions) { 10 } else { 1 });

/// The most interrupts a mod's budget counts between its interrupts' reads of the clock.
const LOOK: u32 = 1024;

/// The calls a mod makes of the engine's and the checked library functions between their reads of
/// the clock. A read after each made cheap calls up to a quarter slower.
const CALLS: u32 = 64;

thread_local! {
    /// The calls left until one looks at the clock as it returns ([`looks`]). A game's calls count
    /// it down too, round from 0, and read no clock.
    ///
    /// It isn't in [`Held`], because finding that through `SHARED` at each call made cheap ones a
    /// tenth slower.
    static CALLS_LEFT: Cell<u32> = const { Cell::new(0) };
}

/// A layer's Luau scripts, loaded from files in the layer's `load`.
///
/// docs/LUAU.md is the reference for what scripts can do. This doc says what the Rust side
/// guarantees.
///
/// A script declares a component type. [`run`](Self::run) runs each script's pass, where the
/// layer's tick chooses. Scripts go in the order of their components' names. A pass runs the
/// script's hooks, each optional:
///
/// - `removed`, for each component its script came to that has left an entity since, in the order
///   they left. The world keeps what left as it left, with its fields and its entity's place.
/// - `received`, for each event sent in the tick before to an entity with the component, in the
///   order they were sent ([`World::send`]). `added` runs first if the script hasn't come to the
///   entity before.
/// - Then, for each entity with the component in query order: `added` if the script hasn't come to
///   it before, then `tick`.
///
/// The world keeps which entities each script came to, what left, and the events sent, as saved
/// resources. So snapshots, rollback and lockstep joiners keep them, and a replay runs the hooks
/// where the run did. The VM moves to the tick thread with the layers' tickers, and one thread at a
/// time runs the passes.
///
/// In a development build, a saved file reloads between ticks. The reload goes through an edit
/// that a recording keeps and a replay applies at the same point. Both peers of a lockstep session
/// apply the edit at one tick. A script added to a folder that [`load_folder`](Self::load_folder)
/// loaded loads through the same edit. A world from before it loaded, such as one restored, gets
/// its type. A reload may change fields, not the name. Each component keeps the
/// fields whose name and kind it had, and the rest take their defaults. A restored world and
/// components an undo puts back migrate the same way. A changed default reaches only components
/// added after the reload. An undo doesn't take a reload back. Saving the file as it was does, and
/// dropped fields return at their defaults.
///
/// A game's scripts share code through modules, which `require` returns (docs/LUAU.md). A module
/// is a file whose chunk declares no component.
///
/// - A script's load reads the modules it requires by a string literal, and those they require,
///   where it reads the script. Each is read once, into a store the context's hosts share.
/// - The store changes only through loads and edits. A module's save is the edit a script's is,
///   by the module's path. It reloads each script that requires the module, directly or not,
///   once the module has run alone. So recordings and lockstep peers reload alike.
/// - Each VM runs a module once until its text, or a module it requires, changes. The chunk is
///   refused like a script's, and what it returns freezes as the chunk's globals do.
/// - A lockstep joiner, or a restart in place, takes the modules before the scripts.
///
/// A restored run, such as a restart, loads its scripts and modules from their files. If a file's
/// text fails, or a module it requires fails, the script and its modules load as the snapshot
/// held them, warning with the failure's code. A folder's script whose file now returns nothing
/// loads so too, unless its old text fails: then its file is a module. A development build then
/// offers each file whose text differs, as a save. So a fixed file reloads, and a broken one warns
/// again and is refused.
///
/// A script keeps state in its components, because no snapshot, reload or joining peer keeps a
/// chunk's locals. Once the chunk has run, every table it keeps is frozen, globals included.
/// `script.state` refuses a script whose functions assign a local of its chunk, as its bytecode
/// shows. It also refuses a script whose chunk keeps a coroutine, a buffer, a `string.gmatch`
/// iterator, or a function that assigns a local it holds, or makes a function that does. A counter
/// that a function the chunk called made is such a function. A counter a tick makes and drops is
/// not, because its local lives only for that call.
///
/// ```lua
/// local Shard = gg.component("Shard")
/// local Spin = gg.declare("Spin", { speed = 1.5 })
///
/// function Spin.tick(entity, dt)
///     entity[Shard.angle] = (entity[Shard.angle] + entity[Spin.speed] * dt) % (2 * math.pi)
/// end
///
/// return Spin
/// ```
///
/// `gg.spawn`, `gg.despawn`, `gg.add`, `gg.remove` and `gg.teleport` change the world at once. This
/// VM's scripts start on what these calls spawn or give an entity at the next tick. Another VM's
/// scripts that run later in the tick, such as a mod's, start on it as it comes. A chunk calls none
/// of these functions, nor `gg.tween`, `gg.play`, `gg.set_param`, `gg.play_sound`,
/// `gg.play_music`, `gg.set_volume`, `gg.rumble`, `gg.change_scene`, `gg.open_level` and the calls
/// beside it, `gg.set_time_scale`, `gg.time_scale`, `gg.save`, `gg.load`, `gg.quit`, `gg.ui`'s,
/// `gg.action`'s or `math.random`, and writes no field (`script.loading`). The reason is that a
/// chunk runs again as a lockstep joiner loads it. Failures keep the engine's codes, such as
/// `ecs.no_entity` for a despawned entity and `script.bad_argument` for an argument of another
/// kind. A script gets each as a string, `path:line: [code] message`, which its VM's memory holds.
///
/// `gg.quat`, the casts, `gg.find_path`, `gg.tween`, `gg.play` and `gg.set_param` work like
/// [`World::cast_ray`](crate::WorldPhysics::cast_ray),
/// [`World::cast_shape`](crate::WorldPhysics::cast_shape),
/// [`World::cast_ray_2d`](crate::WorldPhysics::cast_ray_2d),
/// [`World::cast_shape_2d`](crate::WorldPhysics::cast_shape_2d),
/// [`World::find_path`](crate::WorldNavigation::find_path),
/// [`World::tween`](crate::WorldAnimation::tween), [`World::play`](crate::WorldAnimation::play) and
/// [`World::set_param`](crate::WorldAnimation::set_param). `gg.change_scene` asks like
/// [`World::change_scene`], and `gg.open_level`, `gg.restart_level`, `gg.leave_level`,
/// `gg.roll_credits`, `gg.unlock_level` and `gg.set_unsaved` like the `World`'s of their names.
/// `gg.set_time_scale` sets like [`World::set_time_scale`]. `gg.srgb` and `gg.hex` make linear
/// colors like [`gg_core::math::srgb`] and [`gg_core::math::hex`]. `gg.each`, `gg.has` and
/// `gg.find` find entities by component and by [`Name`](crate::Name), ordered by ID.
/// `gg.play_sound` queues a sound by the name a layer added it as, like
/// [`World::play_sound`](crate::WorldAudio::play_sound) queues one by handle. `gg.play_music` and
/// `gg.set_volume` queue like [`World::play_music`](crate::WorldAudio::play_music) and
/// [`World::set_volume`](crate::WorldAudio::set_volume), and `gg.rumble` like
/// [`World::rumble`](crate::WorldRumble::rumble). `gg.send`'s `after` waits like
/// [`World::send_after`]. `gg.save` keeps a save in the world, which `gg.load` reads, and asks the
/// run to write the saves; `gg.quit` asks the run to end. `gg.ui`'s sets queue what they set of the
/// UIs a layer added, by name. They apply once the tick has run. `gg.ui.pressed`,
/// `gg.ui.pressed_item` and `gg.ui.changed` read what players did to those UIs since the last tick,
/// which is the tick's input. `gg.action`'s calls read the actions a layer shares
/// ([`Actions::event_shared`](crate::Actions::event_shared)). A mod neither sets nor reads a UI,
/// and reads no action. A call that takes a name allocates nothing once its VM keeps that name: it
/// keeps up to 1024 until a chunk runs. `gg.ui.changed` of a text field makes its string, and
/// `gg.ui.pressed_item` its key's. Each UI's node and action read is queued once for the run to
/// check, which warns of names nothing has and never feeds the world.
///
/// Scripts run alike on every platform, because the simulation must. docs/LUAU.md's sandbox lists
/// what is gone or checked.
///
/// - Luau's C++ is built, by `.cargo/config.toml`, to fuse no multiplication into an addition.
/// - libm provides the `math` functions whose precision would be the platform's. The compiler is
///   told they aren't builtins, or it would call the C library's.
/// - `^` gives `math.pow`'s bits, libm's, whether the compiler folds it or the VM runs it. The
///   engine's patch of Luau calls libm's `pow` in place of the C library's.
/// - `--!optimize` and `--!native` are refused, because they set how a script compiles.
/// - A NaN's sign and payload are the platform's, as arithmetic leaves them, `^` included. The
///   world's hash and diffs take every NaN as one, and `tostring` writes it as one. Only `buffer`
///   and `string.pack` show a script its bits (docs/DEFECTS.md).
/// - Library functions that cast a number to an integer in C fail as an error before they run, at
///   a number past the integer's range or not finite. C leaves such a cast undefined, and
///   platforms differ. `string.format` fails the same way at a number its conversion would cast
///   so, or would write as a non-finite float, because C libraries each write those their own
///   way. The iterators `ipairs` and `utf8.codes` return aren't checked, if a script calls one
///   itself.
/// - `math.random` draws from a stream the world holds and its snapshots carry. It doesn't draw
///   from Luau's stream, which is seeded from the clock. `math.randomseed` is gone.
/// - An entity is light userdata of its 64 bits. Tables hash and compare it by those bits, not by
///   an address.
/// - The VM collects garbage at set points, not by Luau's clock. It collects after a chunk runs,
///   and after ticks once the scripts have allocated as much as the VM holds alive. So weak tables
///   hold alike everywhere.
///
/// Each call into a script takes at most 64 million of Luau's interrupts, alike on every platform,
/// and at most a million calls, returns and loop turns. A call is a tick, or a chunk as it loads.
/// So a loop that never ends doesn't hang the game. Luau's own work and a library call pay from the
/// budget for their work, and an engine call for its arguments and what it reads of the world, by
/// their sizes, as docs/LUAU.md's sandbox lists.
/// No script code runs outside such a call: the engine checks what a chunk returns and keeps
/// without calling its metamethods.
///
/// The VM holds at most 1 GiB (`GAME_MEMORY`). An allocation past it fails the call as an error,
/// so a script allocating without end doesn't end the process.
///
/// A development build that serves the tool API debugs scripts through it (see gg-api's `debug`).
/// A script stops inside its tick, and the main thread waits until a client resumes it. A script
/// runs slower while the debugger is armed (a breakpoint placed, a pause or a step asked). It is
/// untouched otherwise.
pub struct Scripts {
    /// Shared with the run's context. The context reloads and migrates through it between ticks,
    /// when only the layer's tick reaches the world.
    host: Common<Host>,
}

/// What runs a layer's scripts, or a mod's.
struct Host {
    lua: Lua,
    shared: Shared,
    /// In the order of their components' names.
    scripts: Vec<Loaded>,
    /// The folders [`Scripts::load_folder`] loaded, by their paths from the project's root. An
    /// edit that adds a script inside one loads it here ([`Hosts::reload`]).
    folders: Vec<String>,
    /// The serial of the world whose component types the handles name, and the types' revision.
    /// Another VM's reload moves the revision on by declaring its type again.
    resolved: Option<(u64, u64)>,
    /// What the VM may hold before the next set point collects garbage.
    goal: usize,
    /// What left a script's component, taken from the world for its `removed`. Kept for its
    /// memory.
    gone: crate::ecs::Gone,
    /// Per-pass event index `(entity.to_bits(), event_index)`, sorted by entity bits.
    event_order: Vec<(u64, usize)>,
    /// Per-pass happening index `(entity.to_bits(), happening_index)`, sorted by entity bits.
    happening_order: Vec<(u64, usize)>,
    /// Scratch indices of events or happenings matching a script's entities, sorted back into
    /// original order before delivery.
    matched: Vec<usize>,
    /// Scratch entity list for scripts with fewer rows than events or happenings.
    entities: Vec<Entity>,
}

/// How often [`ModClock`]'s thread wakes to advance mod deadline time.
const WAKEUP: Duration = Duration::from_millis(20);

/// Ring slots for [`ModPool`]'s rolling window (a power of two at least [`POOL_WINDOW`]).
const POOL_RING: usize = 512;

/// Default rolling window and combined mod budget in [`WAKEUP`]s (1 s release, 10 s debug).
const POOL_WINDOW: u64 = if cfg!(debug_assertions) { 500 } else { 50 };

/// Wakeups covering `duration`: `0` for zero, otherwise rounded up to at least `1`.
fn wakeups_of(duration: Duration) -> u64 {
    if duration.is_zero() {
        0
    } else {
        u64::try_from(duration.as_nanos().div_ceil(WAKEUP.as_nanos()))
            .unwrap_or(u64::MAX)
            .max(1)
    }
}

/// Wakeup-counted clock for mod deadlines.
///
/// Advances only when its background thread wakes and no script is paused in the debugger, so
/// native debuggers, OS suspension, and machine sleep do not kill mods.
#[derive(Clone)]
pub(super) struct ModClock(Arc<AtomicU64>);

impl ModClock {
    /// Returns the process-wide wakeup clock, lazily starting `"gg-mod-clock"` once.
    fn global() -> Self {
        static CLOCK: OnceLock<Arc<AtomicU64>> = OnceLock::new();
        let counter = CLOCK.get_or_init(|| {
            let counter = Arc::new(AtomicU64::new(0));
            let ticked = Arc::clone(&counter);
            let ready = Arc::new(AtomicBool::new(false));
            let started = Arc::clone(&ready);
            if thread::Builder::new()
                .name("gg-mod-clock".to_owned())
                .spawn(move || {
                    started.store(true, Ordering::Release);
                    loop {
                        thread::sleep(WAKEUP);
                        if !crate::api::script_waits() {
                            ticked.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                })
                .is_ok()
            {
                while !ready.load(Ordering::Acquire) {
                    thread::yield_now();
                }
            }
            counter
        });
        Self(Arc::clone(counter))
    }

    /// Creates a deterministic manual clock that advances only via [`Self::advance`].
    #[cfg(test)]
    pub(super) fn manual() -> Self {
        Self(Arc::new(AtomicU64::new(0)))
    }

    /// Advances a manual clock by `wakeups`.
    #[cfg(test)]
    pub(super) fn advance(&self, wakeups: u64) {
        self.0.fetch_add(wakeups, Ordering::Relaxed);
    }

    /// Current wakeup count, lock-free.
    #[inline]
    fn now(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Combined rolling-window wakeup budget shared across all mods in a run.
pub(super) struct ModPool {
    clock: ModClock,
    /// Rolling window length in wakeups (`1..=POOL_RING`).
    window: u64,
    /// Combined wakeup budget allowed across all mods within `window`.
    budget: u64,
    /// Most recent wakeup timestamp reflected in `buckets` and `total`.
    head: u64,
    /// Total mod wakeups recorded across the active window ending at `head`.
    total: u64,
    buckets: [u32; POOL_RING],
}

impl ModPool {
    /// Creates a pool on the global wakeup clock with the default window and budget.
    pub(super) fn global() -> Self {
        Self::new(ModClock::global(), POOL_WINDOW, POOL_WINDOW)
    }

    /// Creates a pool on `clock` with rolling `window` and combined `budget` in wakeups.
    fn new(clock: ModClock, window: u64, budget: u64) -> Self {
        debug_assert!(window >= 1 && window <= POOL_RING as u64);
        let head = clock.now();
        Self {
            clock,
            window: window.clamp(1, POOL_RING as u64),
            budget,
            head,
            total: 0,
            buckets: [0; POOL_RING],
        }
    }

    /// Creates a test pool on a manual clock with custom `window` and `budget` in wakeups.
    #[cfg(test)]
    pub(super) fn with_clock(clock: ModClock, window: u64, budget: u64) -> Self {
        Self::new(clock, window, budget)
    }

    /// Advances the rolling window to `now`, expiring buckets older than `window`.
    fn advance(&mut self, now: u64) {
        if now <= self.head {
            return;
        }
        let delta = now - self.head;
        if delta >= self.window {
            self.buckets.fill(0);
            self.total = 0;
            self.head = now;
            return;
        }
        for t in (self.head + 1)..=now {
            if t >= self.window {
                let expired = t - self.window;
                let slot = (expired as usize) & (POOL_RING - 1);
                let count = self.buckets[slot];
                if count != 0 {
                    self.total = self.total.saturating_sub(u64::from(count));
                    self.buckets[slot] = 0;
                }
            }
        }
        self.head = now;
    }

    /// Records elapsed wakeups `(start + 1)..=now` (clamped to `window`) into the rolling ring.
    fn record(&mut self, start: u64, now: u64) {
        self.advance(now);
        if now <= start {
            return;
        }
        let oldest = now.saturating_sub(self.window - 1);
        let from = (start + 1).max(oldest);
        for t in from..=now {
            let slot = (t as usize) & (POOL_RING - 1);
            self.buckets[slot] = self.buckets[slot].saturating_add(1);
            self.total = self.total.saturating_add(1);
        }
    }

    /// Total wakeups currently accounted in the rolling window (after advancing to `now`).
    #[cfg(test)]
    pub(super) fn spent(&mut self) -> u64 {
        let now = self.clock.now();
        self.advance(now);
        self.total
    }
}

/// What a mod's scripts are held to ([`Mods`]).
///
/// `own` holds the component types its scripts declared. `spawns` counts the entities its calls
/// may still spawn this tick. `prints` counts the prints left this second of ticks, and
/// `unprinted` the prints it went without.
struct Held {
    name: String,
    grant: Grant,
    own: RefCell<BTreeSet<String>>,
    spawns: Cell<u32>,
    prints: Cell<u32>,
    unprinted: Cell<u32>,
    ticks: Cell<u32>,
    /// Lock-free wakeup clock shared with `pool`.
    clock: ModClock,
    /// Shared rolling-window budget across all mods in the run.
    pool: Common<ModPool>,
    /// How long its calls in a tick may take: [`DEADLINE`], or `None` in a replay and a SyncTest,
    /// whose ticks must go as they went, whatever this machine's clock says.
    limit: Cell<Option<Duration>>,
    /// `(start, until)` wakeup counts for the tick under way. `None` outside a tick's pass or when
    /// untimed, so a load, replay, or SyncTest has no deadline.
    until: Cell<Option<(u64, u64)>>,
    /// What's left of the budget as an interrupt next reads the clock ([`LOOK`]).
    look: Cell<u32>,
    /// Whether its calls ran past their deadline. Its hooks then run no more. Its types, its
    /// components, its data and its texts stay, so no other run's check of them fails.
    off: Cell<bool>,
    /// Whether the stack has heard that it's off ([`RunMods::take_off`]).
    told: Cell<bool>,
}

/// The most entities a mod's calls spawn in a tick.
const SPAWNS: u32 = 512;

/// The most lines a mod prints a second of ticks.
const PRINTS: u32 = 32;

/// The ticks of a second.
const TICKS_A_SECOND: u32 = (1_000_000_000 / Tick::DT.as_nanos()) as u32;

impl Held {
    fn new(name: String, grant: Grant) -> Self {
        Self::with_pool(name, grant, Common::new(ModPool::global()))
    }

    /// Creates mod constraints sharing `pool`'s wakeup clock and rolling combined budget.
    fn with_pool(name: String, grant: Grant, pool: Common<ModPool>) -> Self {
        let clock = pool.borrow().clock.clone();
        Self {
            name,
            grant,
            own: RefCell::new(BTreeSet::new()),
            spawns: Cell::new(SPAWNS),
            prints: Cell::new(PRINTS),
            unprinted: Cell::new(0),
            ticks: Cell::new(0),
            clock,
            pool,
            limit: Cell::new(Some(DEADLINE)),
            until: Cell::new(None),
            look: Cell::new(0),
            off: Cell::new(false),
            told: Cell::new(false),
        }
    }

    /// Starts the deadline of a tick's calls from `pool`'s remaining combined budget, if timed.
    fn begin_tick(&self) {
        let until = self.limit.get().map(|limit| {
            let mut pool = self.pool.borrow_mut();
            let now = pool.clock.now();
            pool.advance(now);
            let own = wakeups_of(limit);
            if own == 0 {
                (now, now)
            } else {
                let rem = pool.budget.saturating_sub(pool.total);
                let allowed = own.min(rem.max(1));
                (now, now.saturating_add(allowed))
            }
        });
        self.until.set(until);
        self.look.set(BUDGET);
        self.spawns.set(SPAWNS);
        CALLS_LEFT.set(0);
    }

    /// Whether its calls this tick have run past their deadline, read lock-free from [`ModClock`],
    /// with `budget` interrupts left. Once past it, the mod is off, and this stays true.
    ///
    /// Says when the clock is next read, so work that pays for little of its time ends soon after
    /// the deadline, and a mod that pays for its work reads it rarely:
    ///
    /// - by an interrupt once as many are spent again as the tick has spent, at most [`LOOK`];
    /// - by a call [`CALLS`] on;
    /// - by every interrupt and call once a look has found a tenth of the allowed wakeups gone.
    ///
    /// The clock differs between runs, so what it decides may reach the world only of a run that no
    /// other run or replay must follow. `Stack::run` sees to that.
    fn late(&self, budget: u32) -> bool {
        if self.off.get() {
            CALLS_LEFT.set(0);
            return true;
        }
        let (look, calls) = match self.until.get() {
            Some((start, until)) => {
                let now = self.clock.now();
                let past = start == until || now >= until;
                self.off.set(past);
                let allowed = until.saturating_sub(start);
                let left = until.saturating_sub(now);
                match past || left <= allowed.saturating_sub(allowed / 10) {
                    true => (budget, 0),
                    false => {
                        let spent = BUDGET.saturating_sub(budget);
                        (budget.saturating_sub(spent.clamp(1, LOOK)), CALLS)
                    }
                }
            }
            None => (0, u32::MAX),
        };
        self.look.set(look);
        CALLS_LEFT.set(calls);
        self.off.get()
    }

    /// Ends a tick's calls: checks the clock once more, records elapsed wakeups into `pool`, and
    /// warns `mod.deadline` if the mod turned off at `tick`.
    fn end_tick(&self, tick: u64) {
        let late = self.late(0);
        if let Some((start, _)) = self.until.take() {
            let now = self.clock.now();
            self.pool.borrow_mut().record(start, now);
        }
        if late {
            let deadline = self.limit.get().unwrap_or(DEADLINE);
            warn!(
                code = codes::MOD_DEADLINE.as_str(),
                "mod" = self.name,
                tick,
                "The mod's calls in tick {tick} ran past their deadline of {deadline:?}: the mod \
                 is off for the rest of the run, and its components and data stay as they are"
            );
        }
    }

    /// Counts a print, and says whether it prints.
    fn prints(&self) -> bool {
        let left = self.prints.get();
        if left == 0 {
            self.unprinted.set(self.unprinted.get() + 1);
        }
        self.prints.set(left.saturating_sub(1));
        left > 0
    }

    /// Counts a tick. As a second of ticks ends, prints start again, and a `mod.unprinted`
    /// warning counts those that went unprinted.
    fn ticked(&self) {
        let ticks = self.ticks.get() + 1;
        self.ticks.set(ticks % TICKS_A_SECOND);
        if ticks < TICKS_A_SECOND {
            return;
        }
        self.prints.set(PRINTS);
        let unprinted = self.unprinted.replace(0);
        if unprinted > 0 {
            warn!(
                code = codes::MOD_UNPRINTED.as_str(),
                "mod" = self.name,
                unprinted,
                "The mod printed more than {PRINTS} lines in a second of ticks: the {unprinted} \
                 past them went unprinted"
            );
        }
    }
}

/// The layers' script hosts, and the run's debugger.
///
/// A context reloads scripts and migrates a restored world through the hosts, as [`Scripts`] says.
/// Each host gets the debugger if the run serves the tool API.
#[derive(Default)]
pub(crate) struct Hosts {
    hosts: Vec<Gone<Host>>,
    /// The modules' texts, which every host here shares.
    store: modules::Store,
    /// The mods' data, which every host here reads ([`Mods`]).
    pub(crate) data: SharedData,
    /// What the world's measures keep for the mods' rooms, which every host here shares.
    measured: room::Kept,
    /// As a run restores, its snapshot's scripts and modules (path, text), for a file whose text
    /// fails to load. Empty otherwise.
    kept: BTreeMap<String, String>,
    /// The scripts and modules saved together that haven't reloaded yet ([`saves`](Self::saves)).
    saves: RefCell<HashSet<String>>,
    /// Each script that failed as a module it requires reloaded and hasn't loaded since, by its
    /// path, with the module's path and why. [`warn_failed`](Self::warn_failed) empties it.
    failed: RefCell<BTreeMap<String, (String, Error)>>,
    #[cfg(feature = "dev")]
    debugger: Option<Arc<Debugger>>,
}

/// The mods' frozen data, which a context's hosts share: what `gg.data` reads.
pub(crate) type SharedData = Common<crate::Data>;

/// What the functions Luau calls and its hooks reach.
///
/// As scripts run or load, `world` holds the world lent to them, in place of the one kept here.
struct Shared {
    world: RefCell<World>,
    /// Handles indexed by their 32-bit handle bits in ascending order.
    fields: RefCell<BTreeMap<u32, FieldRef>>,
    /// The names each type's tables of handles name, one list a type, by the type's name, the
    /// copy the list keeps ([`fields::Named`]).
    named: RefCell<BTreeMap<Arc<str>, Arc<fields::Named>>>,
    /// The VM's memory limit: a mod's, or [`GAME_MEMORY`](host::GAME_MEMORY) for a game's.
    limit: Cell<usize>,
    /// The bytes the VM keeps outside its heap for as long as it lives, which its memory limit
    /// holds less by ([`Shared::keeps`]): its handles, and its types' lists of names.
    outside: Cell<usize>,
    /// The same handles' bits, by their type's name, as `fields` keeps it, and then their field's
    /// ([`fields::Handled`]). So a table of handles finds each without a scan.
    handled: RefCell<BTreeMap<Arc<str>, fields::Handled>>,
    /// Whether a mod's search for a path in this pass refreshed the navmesh ([`api::find_path`]):
    /// its later searches in the pass plan on the navmesh that left. Each lend of the world starts
    /// a pass.
    navigated: Cell<bool>,
    loading: RefCell<Option<Loading>>,
    /// Deferred `gg.component` tables and `{ on = ... }` checks while [`Scripts::load_files`] runs.
    batch: RefCell<Option<Batch>>,
    /// What `budget` starts with: [`GAME_BUDGET`] for a game's call, or [`BUDGET`] for a mod's
    /// calls in a tick.
    whole: u32,
    /// The budget the current call started with: `whole`, or `whole.min(BUDGET)` for a game call
    /// after an earlier call in the same pass exhausted its budget ([`Self::capped`]).
    call_whole: Cell<u32>,
    /// Whether a game script call in this pass exhausted its budget. Remaining game calls in the
    /// pass clamp to [`BUDGET`] until the next pass clears it in `lent`.
    capped: Cell<bool>,
    /// The interrupts left of the running call's budget. For a mod, the interrupts left of its
    /// calls this tick, or of its load's stage.
    budget: Cell<u32>,
    /// The safepoints a game's running call has left, of [`BUDGET`]. A mod's stays whole, because
    /// each safepoint takes at least one interrupt of its budget.
    turns: Cell<u32>,
    /// Digests of `TerrainGen` makers already charged in this pass, most recently used last,
    /// capped at `MOST_KEPT_MAKERS` and cleared at each pass (`lent`).
    terrain_makers: RefCell<Vec<u64>>,
    /// Reusable scratch buffer of `TileWorld` entities sorted by ID for the maker charges of
    /// `gg.carve` and the 2D casts.
    carve_worlds: RefCell<Vec<Entity>>,
    /// `None` for a game's own scripts, which reach everything.
    held: Option<Held>,
    /// At most [`NAMES`] names scripts gave calls that take one (`gg.set_param`, `gg.each`,
    /// `gg.play_sound`…), by their interned strings' addresses. A chunk's run clears it.
    ///
    /// Each entry is the Luau string and its text. The string is held so its address stays its
    /// own. A call naming one again finds the text by the interned string's address, because
    /// reading a Luau string's text through mlua allocates. It's never iterated, so its order
    /// counts for nothing.
    names: RefCell<HashMap<usize, (LuaString, Arc<str>)>>,
    /// Whether `script.names` warned since `names` was last cleared.
    names_full: Cell<bool>,
    /// What `gg.find` and `gg.each` keep between calls, for the world they last read.
    index: RefCell<finding::Index>,
    /// The serial of the world `gg.find` last looked `Name`'s type up in, and that type, once
    /// registered ([`Shared::name_id`]). A world's Rust types keep their ids while its serial
    /// stays. Those scripts declare may not
    /// ([`World::forget_types`](gg_world::WorldInternal::forget_types)).
    name_id: Cell<Option<(u64, ComponentId)>>,
    /// The UIs' nodes and the actions the scripts read, each queued once for the run to check.
    read: RefCell<ui::Read>,
    /// What the scripts last started that only `step_animation` moves (`gg.tween`, `gg.play`,
    /// `gg.set_param`), such as "a tween", until the next pass checks a layer steps it.
    ///
    /// Taken by the pass, which warns `script.unanimated` once a VM if the world's animation was
    /// never stepped.
    animating: Cell<Option<&'static str>>,
    unanimated_warned: Cell<bool>,
    /// The player whose run alone applies the UI sets of the running call, while a table of
    /// `gg.ui.of(player)` makes it.
    ui_player: Cell<Option<u8>>,
    /// What the scripts gave entities this run ([`entities`]).
    ///
    /// No tick runs for these until the scripts run again. It holds each spawned entity with
    /// `None`, and each given component with its type and those riding on it. It's never iterated,
    /// so its order counts for nothing. It's cleared in place, so it allocates only as it outgrows
    /// its past.
    fresh: RefCell<HashSet<(Entity, Option<ComponentId>)>>,
    /// The modules' texts, shared with the context's other hosts once [`Hosts`] keeps this one.
    store: RefCell<modules::Store>,
    /// The mods' data, shared with the context's other hosts once [`Hosts`] keeps this one.
    data: RefCell<SharedData>,
    /// The modules this VM has run.
    modules: RefCell<Vec<modules::Module>>,
    /// The room a mod's scripts have to add to the world.
    room: room::Room,
    #[cfg(feature = "dev")]
    hooked: debugger::Hooked,
}

#[cfg(test)]
thread_local! {
    /// The looks of `Name`'s type up by its Rust type ([`Shared::name_id`]), for tests of what
    /// name lookups cost.
    static NAMES_LOOKED: Cell<u64> = const { Cell::new(0) };
}

impl Shared {
    /// The texts of the names kept, sorted. For tests.
    #[cfg(test)]
    fn kept(&self) -> Vec<String> {
        let names = self.names.borrow();
        let mut kept: Vec<String> = names.values().map(|(_, name)| name.to_string()).collect();
        kept.sort();
        kept
    }

    /// The world's [`Name`](crate::Name) type, if registered, cached once per world serial.
    fn name_id(&self, world: &World) -> Option<ComponentId> {
        let serial = world.serial();
        if let Some((of, id)) = self.name_id.get()
            && of == serial
        {
            return Some(id);
        }
        #[cfg(test)]
        NAMES_LOOKED.with(|looked| looked.set(looked.get() + 1));
        let id = world.component::<crate::Name>()?;
        self.name_id.set(Some((serial, id)));
        Some(id)
    }

    /// Whether the scripts may read, and may write, components of type `component`.
    ///
    /// A mod's scripts may reach those its grant names and its own.
    fn may(&self, component: &str) -> (bool, bool) {
        match &self.held {
            None => (true, true),
            Some(held) if held.own.borrow().contains(component) => (true, true),
            Some(held) => (held.grant.reads(component), held.grant.writes(component)),
        }
    }

    /// Fails with `mod.ungranted` unless the scripts are a game's or their mod has `capability`.
    ///
    /// `what` needs the capability. Both are made only for a mod's scripts, so a game's calls
    /// allocate nothing.
    fn needs(
        &self,
        capability: impl FnOnce() -> Capability,
        what: impl FnOnce() -> String,
    ) -> mlua::Result<()> {
        let Some(held) = &self.held else {
            return Ok(());
        };
        let capability = capability();
        if held.grant.has(&capability) {
            return Ok(());
        }
        Err(denied(&capability.to_string(), &what()))
    }

    /// Counts `bytes` more that the VM keeps outside its heap for as long as it lives, lowering
    /// `lua`'s memory limit by them.
    fn keeps(&self, lua: &Lua, bytes: usize) {
        let outside = self.outside.get().saturating_add(bytes);
        self.outside.set(outside);
        // A limit of 0 would lift it.
        let limit = self.limit.get().saturating_sub(outside).max(1);
        // It fails only for a VM without mlua's allocator.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "fails only for a VM without mlua's allocator"
        )]
        let _ = lua.set_memory_limit(limit);
    }

    /// Whether the scripts are a mod's that is off, past its deadline ([`Held::late`]).
    fn off(&self) -> bool {
        self.held.as_ref().is_some_and(|held| held.off.get())
    }

    /// Gives a game's call, or a mod's calls in a tick, their whole budget.
    ///
    /// Once a game's call in this pass has exhausted its budget (`capped`), later game calls in the
    /// same pass receive at most [`BUDGET`].
    fn refill(&self) {
        let whole = match self.held.is_none() && self.capped.get() {
            true => self.whole.min(BUDGET),
            false => self.whole,
        };
        self.call_whole.set(whole);
        self.budget.set(whole);
        self.turns.set(BUDGET);
        if let Some(held) = &self.held {
            held.spawns.set(SPAWNS);
        }
    }

    /// Fails with `mod.spawns` if a mod's calls have no spawns left this tick.
    ///
    /// Checked before a spawn measures room or resolves assets, without taking a spawn yet, so a
    /// refused call takes none.
    fn can_spawn(&self) -> mlua::Result<()> {
        if let Some(held) = &self.held
            && held.spawns.get() == 0
        {
            return Err(spawns_full());
        }
        Ok(())
    }

    /// Takes `count` entities from a mod's spawns left this tick.
    ///
    /// Past what's left, sets the spawns left to 0 so later calls in the tick can't churn smaller
    /// spawns, and fails with `mod.spawns`.
    fn spawned(&self, count: u32) -> mlua::Result<()> {
        let Some(held) = &self.held else {
            return Ok(());
        };
        let left = held.spawns.get();
        if count <= left {
            held.spawns.set(left - count);
            return Ok(());
        }
        held.spawns.set(0);
        Err(spawns_full())
    }

    /// Takes `interrupts` from the running call's budget, for work an engine call does on a
    /// script's values, such as walking a table's pairs. So a call refused after its walk has paid
    /// for it.
    ///
    /// Fails as the budget's interrupt fails, past what's left of it, leaving the budget spent.
    /// `doing` says what costs them, for the error.
    fn spend(&self, interrupts: usize, doing: impl FnOnce() -> String) -> mlua::Result<()> {
        let left = self.budget.get();
        let spent = u32::try_from(interrupts).ok();
        if let Some(after) = spent.and_then(|spent| left.checked_sub(spent)) {
            self.budget.set(after);
            return Ok(());
        }
        self.budget.set(0);
        if self.held.is_none() {
            self.capped.set(true);
        }
        let what = match self.held {
            Some(_) => "the mod's calls this tick ran past their",
            None => "the call into the script ran past its",
        };
        Err(mlua::Error::runtime(format!(
            "{what} budget of {} of Luau's interrupts: {}",
            self.call_whole.get(),
            doing()
        )))
    }
}

enum Interrupt {
    Go,
    /// Fails the call, which ran past its budget, or a mod's past its deadline.
    Over,
    #[cfg(feature = "dev")]
    Pause,
}

/// Counts `interrupts` against the running call's budget: a safepoint's own, and those of the work
/// it pays for, such as a callee's code ([`hooks`]).
///
/// The call fails past its budget, which it leaves empty. So does a game's call past its
/// [`turns`](Shared::turns), and a mod's past its deadline, if the clock is due a look
/// ([`Held::late`]). In a development build, it stops there if a pause is asked. Script code
/// outside any call into a script has no budget, so it fails at once.
fn interrupted(interrupts: u32) -> Interrupt {
    if !SHARED.is_set() {
        return Interrupt::Over;
    }
    SHARED.with(|shared| {
        let after = shared.budget.get().checked_sub(interrupts);
        let within = after.filter(|&after| match &shared.held {
            None => {
                let turns = shared.turns.get();
                shared.turns.set(turns.saturating_sub(1));
                turns > 0
            }
            Some(held) => after > held.look.get() || !held.late(after),
        });
        shared.budget.set(within.unwrap_or(0));
        if within.is_none() {
            if shared.held.is_none() {
                shared.capped.set(true);
            }
            return Interrupt::Over;
        }
        #[cfg(feature = "dev")]
        if shared.hooked.pausing() {
            return Interrupt::Pause;
        }
        Interrupt::Go
    })
}

/// Counts a call of an engine's or a checked library's function as it returns ([`hooks`]), and says
/// whether [`late`] is due a look at the clock, as it is at one in [`CALLS`].
///
/// So calls that take far longer than they pay for fail soon, not [`LOOK`] interrupts later, and so
/// do those that a library function makes of them without an interrupt, as a sort's comparisons.
#[inline]
fn looks() -> bool {
    CALLS_LEFT.with(|calls| {
        let left = calls.get();
        calls.set(left.wrapping_sub(1));
        left == 0
    })
}

/// Whether the running calls are a mod's past their deadline, by the clock read now
/// ([`Held::late`]). A game's own calls, and those outside any call into a script, have none.
#[cold]
fn late() -> bool {
    if !SHARED.is_set() {
        return false;
    }
    SHARED.with(|shared| match &shared.held {
        Some(held) => held.late(shared.budget.get()),
        None => false,
    })
}

/// Takes `interrupts` from the running call's budget, for what a library function does
/// ([`hooks`]).
///
/// False past the budget, which it leaves empty. Outside any call into a script it takes nothing,
/// because only Rust reaches a library function there: script code fails at its first interrupt.
fn spend(interrupts: u64) -> bool {
    if interrupts == 0 || !SHARED.is_set() {
        return true;
    }
    SHARED.with(|shared| {
        let left = shared.budget.get();
        match u32::try_from(interrupts) {
            Ok(interrupts) if interrupts <= left => {
                shared.budget.set(left - interrupts);
                true
            }
            _ => {
                shared.budget.set(0);
                if shared.held.is_none() {
                    shared.capped.set(true);
                }
                false
            }
        }
    })
}

/// Takes up to `interrupts` from the running call's budget, all it holds if less, for work whose
/// cost a library function learns only once it has run, or that Luau owes where it may raise no
/// error ([`hooks`]). Returns what it took, of which [`refund`] gives back what the work didn't
/// cost.
///
/// So work that fails pays what was taken, and a call that took more than its budget held has none
/// left. Outside any call into a script it takes nothing, as [`spend`] pays any.
fn take(interrupts: u64) -> u64 {
    if !SHARED.is_set() {
        return 0;
    }
    SHARED.with(|shared| {
        let left = shared.budget.get();
        let taken = u32::try_from(interrupts).map_or(left, |interrupts| interrupts.min(left));
        shared.budget.set(left - taken);
        u64::from(taken)
    })
}

/// Gives back `interrupts` of those [`take`] took from the running call's budget.
fn refund(interrupts: u64) {
    if SHARED.is_set() {
        SHARED.with(|shared| {
            let refund = u32::try_from(interrupts).unwrap_or(u32::MAX);
            shared
                .budget
                .set(shared.budget.get().saturating_add(refund));
        });
    }
}

/// Whether the running call has spent its budget, as owed work may ([`take`]): its next interrupt
/// fails it. Outside any call into a script, false, as [`take`] takes nothing there.
fn spent() -> bool {
    SHARED.is_set() && SHARED.with(|shared| shared.budget.get() == 0)
}

/// The interrupts left of the running call's budget: none outside a call into a script.
fn left() -> u64 {
    match SHARED.is_set() {
        true => SHARED.with(|shared| u64::from(shared.budget.get())),
        false => 0,
    }
}

/// Takes `interrupts` from the running call's budget for the work of a Rust function scripts call,
/// such as `data.extend`'s for each prototype.
///
/// Fails as an interrupt fails the call past the budget ([`over_budget`]), naming the line of the
/// script that called it, so the script gets it as it is ([`script_error`]).
fn charge(lua: &Lua, interrupts: u64) -> mlua::Result<()> {
    if spend(interrupts) {
        return Ok(());
    }
    let (script, line) = caller(lua);
    Err(mlua::Error::runtime(over_budget(&script, line)))
}

/// The script and line the innermost Lua function `lua` runs is at, the way an error names them. A
/// Rust or library function, which has neither, is passed over for the script that called it.
fn caller(lua: &Lua) -> (String, u32) {
    for level in 0.. {
        let found = lua.inspect_stack(level, |debug| {
            let source = debug.source();
            let script = source.short_src.map(|script| script.into_owned());
            let line = debug.current_line();
            (source.what != "C").then(|| (script.unwrap_or_default(), line))
        });
        match found {
            None => break,
            Some(None) => continue,
            Some(Some((script, line))) => {
                let line = line.and_then(|line| u32::try_from(line).ok());
                return (script, line.unwrap_or(0));
            }
        }
    }
    (String::new(), 0)
}

/// The error of a call that ran past its budget, or a mod's past its deadline, at `line` of
/// `script`.
///
/// A mod's call runs past its mod's budget for the tick, or for its load's stage. A game's call
/// runs past its budget, or past its safepoints ([`Shared::turns`]). The error also covers script
/// code that ran there outside any call into a script.
///
/// It names `script`, Luau's name of the chunk, up to 255 bytes, by its first
/// [`NAME_SHOWN`](crate::reflect::NAME_SHOWN) bytes, as the engine's other errors name a file
/// loading: a mod's path comes from a stranger.
fn over_budget(script: &str, line: u32) -> String {
    let script = crate::reflect::shown(script);
    if !SHARED.is_set() {
        return format!(
            "{script}:{line}: script code ran outside a call into a script, where alone it has a \
             budget of Luau's interrupts"
        );
    }
    let (held, loading, whole, turns, off) = SHARED.with(|shared| {
        let loading = (shared.loading.try_borrow()).is_ok_and(|loading| loading.is_some());
        let held = shared.held.is_some();
        if !held {
            shared.capped.set(true);
        }
        let (whole, turns) = (shared.call_whole.get(), shared.turns.get());
        (held, loading, whole, turns, shared.off())
    });
    if off {
        return format!(
            "{script}:{line}: the mod's calls this tick ran past their deadline by the clock"
        );
    }
    let what = match (held, loading) {
        (true, true) => "the mod's load ran past its budget",
        (true, false) => "the mod's calls this tick ran past their budget",
        (false, _) => "the call into the script ran past its budget",
    };
    if turns == 0 {
        return format!(
            "{script}:{line}: {what} of {BUDGET} calls, returns and turns of a loop, as a loop \
             that never ends would"
        );
    }
    format!(
        "{script}:{line}: {what} of {whole} of Luau's interrupts, as a loop that never ends \
         would; interrupts come at each call and each turn of a loop, and Luau's own work, library \
         calls and engine calls take them for their work by its size"
    )
}

/// Why the step under way stops at `line`, at stack `depth`, if it does:
/// [`debugger::Hooked::stepped`].
#[cfg(feature = "dev")]
fn stepped(line: c_int, depth: c_int) -> Option<StopReason> {
    if !SHARED.is_set() {
        return None;
    }
    SHARED.with(|shared| shared.hooked.stepped(line, depth))
}

/// Counts a coroutine resume entering (`true`) or leaving (`false`), returning whether the
/// debugger is armed: [`debugger::Hooked::resumed`].
#[cfg(feature = "dev")]
fn resumed(entering: bool) -> bool {
    if !SHARED.is_set() {
        return false;
    }
    SHARED.with(|shared| shared.hooked.resumed(entering))
}

/// Stops the running script at `frames`, stack `depth`, for `why`, until a debugger client says
/// what next, returning whether the debugger stays armed: [`debugger::Hooked::stop`].
#[cfg(feature = "dev")]
fn stopped(why: StopReason, depth: c_int, frames: Vec<hooks::Frame>) -> bool {
    if !SHARED.is_set() {
        return false;
    }
    SHARED.with(|shared| {
        let frames = debugger::shown(frames, &shared.world.borrow());
        shared.hooked.stop(why, depth, frames)
    })
}

/// A field a handle names: field `name` of component type `component`, holding `ty`, and whether
/// the scripts may read and write it ([`Shared::may`]).
struct FieldRef {
    /// One copy for all the type's handles: a script may have declared the name long.
    component: Arc<str>,
    /// The type's id in the world scripts last ran in, and the field's index there; `None` if that
    /// world has no such type or field.
    id: Option<ComponentId>,
    index: u32,
    /// The copy [`Shared`]'s `handled` keys the handle by.
    name: Arc<str>,
    ty: Field,
    reads: bool,
    writes: bool,
}

/// What a field a script reaches holds.
#[derive(Clone, Copy, PartialEq)]
enum Field {
    Bool,
    F32,
    F64,
    Int {
        signed: bool,
    },
    Vec2,
    Vec3,
    Vec4,
    /// An f64 vector, as a translation: a script's f32 vector, stepping 2 mm 16 km from the origin
    /// (docs/LUAU.md).
    DVec3,
    Quat,
    Entity,
    MaybeEntity,
    /// A vector or nil, such as a [`NavAgent`](crate::NavAgent)'s destination.
    MaybeVec3,
    /// A number or nil, such as a [`Light`](crate::Light)'s range.
    MaybeF32,
    /// A `String`, as a Luau string.
    String,
    /// An enum whose variants have no fields, such as a body's kind, as its variant's name.
    Enum,
}

impl Field {
    /// The kind of a field of type `ty`, if scripts reach it, without enums.
    fn of(ty: &Type) -> Option<Self> {
        Some(match ty {
            Type::String => Self::String,
            Type::Bool => Self::Bool,
            Type::F32 => Self::F32,
            Type::F64 => Self::F64,
            &Type::Int { signed, .. } => Self::Int { signed },
            Type::Vec2 => Self::Vec2,
            Type::Vec3 => Self::Vec3,
            Type::Vec4 => Self::Vec4,
            Type::DVec3 => Self::DVec3,
            Type::Quat => Self::Quat,
            Type::Entity => Self::Entity,
            Type::Option(inner) if **inner == Type::Entity => Self::MaybeEntity,
            Type::Option(inner) if **inner == Type::Vec3 => Self::MaybeVec3,
            Type::Option(inner) if **inner == Type::F32 => Self::MaybeF32,
            _ => return None,
        })
    }

    /// Like [`of`](Self::of), with the enums of `types` whose variants have no fields.
    fn of_in(ty: &Type, types: &Types) -> Option<Self> {
        if let &Type::Named(index) = ty
            && let Shape::Enum(variants) = &types.info(index).shape
        {
            return variants
                .iter()
                .all(|variant| variant.fields.is_empty())
                .then_some(Self::Enum);
        }
        Self::of(ty)
    }
}

/// The names a script's component table keeps for its hooks, which no field may take.
const HOOKS: [&str; 7] = [
    "tick", "added", "removed", "received", "crafted", "arrived", "job_done",
];

/// A script's hooks that hear what a factory or colony did in the tick before
/// ([`Happening`](crate::happenings::Happening)).
///
/// A mod's hook is kept only if the mod may read the type it hears of: `crafted` needs
/// `read:Machine`, `arrived` `read:Belt` and `job_done` `read:Job`. Without, it never runs, as
/// `received` without `read` of the whole world. So a mod hears of nothing it couldn't read.
#[derive(Clone, Default)]
struct Heard {
    crafted: Option<Function>,
    arrived: Option<Function>,
    job_done: Option<Function>,
}

impl Heard {
    /// Whether it hears anything.
    fn any(&self) -> bool {
        self.crafted.is_some() || self.arrived.is_some() || self.job_done.is_some()
    }
}

#[derive(Clone)]
struct Loaded {
    /// Its path from the project's root. A reload names it by this path.
    path: String,
    text: String,
    /// The component type it declared, its fields, and its id in the world it last ran in.
    component: String,
    fields: Vec<(Ident, Kind, Value)>,
    id: Option<ComponentId>,
    /// The type it rides on (`gg.declare`'s `on`) and its id there.
    on: Option<String>,
    on_id: Option<ComponentId>,
    tick: Option<Function>,
    added: Option<Function>,
    removed: Option<Function>,
    received: Option<Function>,
    heard: Heard,
    /// The component's table, which `gg.declare` returned: its fields' handles by name.
    table: Table,
    /// Its [`Chunk`]'s function, which a development build's debugger keeps instead.
    #[cfg(not(feature = "dev"))]
    chunk: Function,
    /// The modules it reached through `require` as it last loaded, directly or not.
    requires: Vec<String>,
    /// Whether it has failed since it last loaded. A failure warns only once.
    failed: bool,
}

struct Loading {
    path: String,
    /// The component it declared before, if it's reloading.
    before: Option<String>,
    declared: Option<Declaring>,
    /// Why a function it called refused it.
    refused: Option<Error>,
    /// The modules whose chunks are running, each requiring the next. A module declares no
    /// component.
    modules: Vec<String>,
    /// The modules it reached through `require`, directly or not, in the order they finished.
    required: Vec<String>,
    /// Whether a module's chunk called `gg.declare`, as only a script's does.
    declares: bool,
}

impl Loading {
    fn new(path: &str, before: Option<&str>) -> Self {
        Self {
            path: path.to_owned(),
            before: before.map(str::to_owned),
            declared: None,
            refused: None,
            modules: Vec::new(),
            required: Vec::new(),
            declares: false,
        }
    }

    /// Its path as its errors name it: the first [`NAME_SHOWN`](crate::reflect::NAME_SHOWN) bytes.
    ///
    /// A mod's path is its name, then a path its manifest lists, which comes from a stranger, as a
    /// server's mods reach its clients, with no disk to bound it.
    fn shown(&self) -> &str {
        crate::reflect::shown(&self.path)
    }
}

struct Batch {
    will_declare: HashSet<String>,
    components: Vec<(String, String, Table)>,
    riders: Vec<(String, String, String)>,
}

/// The component type a loading script declared.
///
/// `changed` says its fields differ from the world's type of that name. The world's type takes the
/// fields once the script has loaded.
struct Declaring {
    id: ComponentId,
    component: String,
    table: Table,
    fields: Vec<(Ident, Kind, Value)>,
    changed: bool,
    on: Option<String>,
}

/// A script's chunk, after it has run.
///
/// Its function lives as long as the script in every build, so the VM holds as much in all
/// builds. A development build's debugger keeps the function to place breakpoints.
struct Chunk {
    component: String,
    fields: Vec<(Ident, Kind, Value)>,
    id: ComponentId,
    on: Option<String>,
    tick: Option<Function>,
    added: Option<Function>,
    removed: Option<Function>,
    received: Option<Function>,
    heard: Heard,
    table: Table,
    function: Function,
    requires: Vec<String>,
}

impl Scripts {
    /// A VM for scripts.
    ///
    /// Fails with `script.vm` if Luau can't start, as for want of memory.
    pub fn new() -> Result<Self> {
        Ok(Self {
            host: Common::new(Host::new(None)?),
        })
    }

    /// Loads the script at `path` and declares its component type in `cx`'s world.
    ///
    /// A relative `path` is from the asset root ([`Context::resolve_path`]). Returns the type's
    /// name. [`World::add_default`] takes the name to give an entity the script. A development
    /// build reloads the file as it's saved ([`Scripts`]), unless the run reads its game's package
    /// ([`App::project`](crate::App::project)), which holds it. Loading the same path again takes
    /// the script's own place. Register the Rust component types a script names first, because its
    /// chunk finds only those already registered.
    ///
    /// # Errors
    ///
    /// - `script.unreadable`: the file can't be read, isn't a regular file or isn't UTF-8.
    /// - `script.header`: refused as [`Scripts`] says.
    /// - `script.bad`: it doesn't compile, fails as its chunk runs (as by naming a type not yet
    ///   registered), or returns other than the component `gg.declare` returned.
    /// - `script.no_module`: a module it requires can't be read, or isn't there.
    /// - `script.module_cycle`: modules it requires require each other.
    /// - `reflect.name_taken`: another has the component type.
    /// - Any error of declaring the type.
    pub fn load(&mut self, cx: &mut Context, path: impl AsRef<Path>) -> Result<String> {
        let path = cx.resolve_path(path);
        let loaded = self.load_any(cx, &path, false)?;
        Ok(loaded.expect("a script loaded by its path declares a component"))
    }

    /// Loads the file at `path` as [`load`](Self::load) does, or as a module if it's in a folder
    /// (`folder`) and declares no component. Returns `None` for a module.
    ///
    /// As a run restores, a file that fails loads again from its snapshot's texts ([`Scripts`]).
    /// So does a script's file that now returns nothing, unless its old text fails.
    fn load_any(&mut self, cx: &mut Context, path: &Path, folder: bool) -> Result<Option<String>> {
        let name = crate::assets::name_of(cx.project.root.as_deref(), path).to_string();
        cx.script.hosts.add(&self.host);
        let failed = match self.load_from(cx, &name, path, folder, false) {
            Ok(None) if self.emptied(cx, &name) => return self.load_emptied(cx, &name, path),
            Ok(loaded) => return Ok(loaded),
            Err(failed) => failed,
        };
        if cx.script.hosts.kept.is_empty() {
            return Err(failed);
        }
        let Ok(loaded) = self.load_from(cx, &name, path, folder, true) else {
            return Err(failed);
        };
        gg_core::log_warn!(
            failed,
            script = name,
            "{failed:#}; the script and its modules load as the snapshot held them"
        );
        Ok(loaded)
    }

    /// Whether the file named `name` loaded as a module that returns nothing, where the restore's
    /// snapshot holds another text of it, a script's. It may have been read as it's written.
    fn emptied(&self, cx: &Context, name: &str) -> bool {
        let kept = cx.script.hosts.kept.get(name);
        kept.is_some_and(|kept| {
            compile::scan_components(kept).0.is_some()
                && self.host.borrow().returned_nothing(name, kept)
        })
    }

    /// Loads the script at `path`, named `name`, as the restore's snapshot held it, in place of the
    /// module its [emptied](Self::emptied) file loaded as. That module stays, with every other as
    /// it was, if the snapshot's text fails or is a module's too.
    fn load_emptied(
        &mut self,
        cx: &mut Context,
        name: &str,
        path: &Path,
    ) -> Result<Option<String>> {
        let failed = host::no_component(name);
        let store = cx.script.hosts.store.borrow().clone();
        #[cfg(feature = "dev")]
        let watched = cx.dev.scripts.snapshot();
        self.host.borrow().forget(name);
        cx.script.hosts.store.borrow_mut().remove(name);
        let held = self.load_from(cx, name, path, true, true);
        if let Ok(Some(component)) = held {
            gg_core::log_warn!(
                failed,
                script = name,
                "{failed:#}; the script and its modules load as the snapshot held them"
            );
            return Ok(Some(component));
        }
        let replaced = std::mem::replace(&mut *cx.script.hosts.store.borrow_mut(), store);
        let store = cx.script.hosts.store.borrow();
        for (module, _) in (replaced.iter()).filter(|(name, text)| store.get(*name) != Some(text)) {
            for host in cx.script.hosts.hosts() {
                host.borrow().forget(module);
            }
        }
        #[cfg(feature = "dev")]
        cx.dev.scripts.restore(watched);
        if held.is_err() {
            gg_core::log_warn!(
                failed,
                script = name,
                "{failed:#}; it loads as a module, because it fails as the snapshot held it too"
            );
        }
        Ok(None)
    }

    /// Loads the file at `path`, named `name`, as [`load_any`](Self::load_any) does: from its
    /// file, or from the restore's snapshot (`kept`) where it holds the file or a module.
    fn load_from(
        &mut self,
        cx: &mut Context,
        name: &str,
        path: &Path,
        folder: bool,
        kept: bool,
    ) -> Result<Option<String>> {
        let held = kept
            .then(|| cx.script.hosts.kept.get(name).cloned())
            .flatten();
        let text = match held.clone() {
            Some(text) => text,
            None => read(cx, path).map_err(|error| {
                Error::new(
                    codes::SCRIPT_UNREADABLE,
                    format!("can't read {}: {error}", path.display()),
                )
            })?,
        };
        preload(cx, name, path, &text, kept)?;
        let mut host = self.host.borrow_mut();
        let loaded = match folder {
            true => host.load_any(cx.world_mut(), name, text.clone(), None)?,
            false => Some(host.load(cx.world_mut(), name, text.clone())?),
        };
        drop(host);
        #[cfg(feature = "dev")]
        if !cx.reads_package() {
            cx.dev
                .scripts
                .watch(name.to_owned(), path, text, held.is_some());
        }
        Ok(loaded)
    }

    /// Loads every script in `folder` and the folders inside it, and returns the component type
    /// names they declare.
    ///
    /// A script is a file whose extension is `luau`, in any case. Each loads after the modules it
    /// requires and the scripts whose components it names, and otherwise in the order of their
    /// paths' bytes, `/` between parts, on every OS. A relative `folder` is from the asset root,
    /// like [`load`](Self::load)'s path. Each loads like [`load`](Self::load). A file whose chunk
    /// declares no component is a module ([`Scripts`]), whether a script requires it or not. A
    /// folder not there holds no scripts.
    ///
    /// In a development build, a script added to the folder later loads between ticks, through the
    /// same edit as a reload ([`Scripts`]). So recordings and lockstep peers take it too. This
    /// holds unless the run reads its game's package, as for [`load`](Self::load). A script taken
    /// out of the folder runs on until the game starts again.
    ///
    /// # Errors
    ///
    /// - `script.unreadable`: the folder, or a folder inside it, can't be read.
    /// - Any error of [`load`](Self::load), at the first script that fails.
    pub fn load_folder(
        &mut self,
        cx: &mut Context,
        folder: impl AsRef<Path>,
    ) -> Result<Vec<String>> {
        let folder = cx.resolve_path(folder);
        let folder = folder.as_path();
        let name = crate::assets::name_of(cx.project.root.as_deref(), folder);
        {
            let mut host = self.host.borrow_mut();
            if !host.folders.iter().any(|kept| **kept == *name) {
                host.folders.push(name.to_string());
            }
        }
        cx.script.hosts.add(&self.host);
        let scripts = cx.files_in(folder, is_script).map_err(|error| {
            Error::new(
                codes::SCRIPT_UNREADABLE,
                format!("can't read the scripts in {}: {error}", folder.display()),
            )
        })?;
        let components = self.load_files(cx, scripts)?;
        #[cfg(feature = "dev")]
        if !cx.reads_package() {
            cx.dev.scripts.watch_folder(name.to_string(), folder);
        }
        Ok(components)
    }

    /// Loads each file of `paths`, given in their order, as [`load_folder`](Self::load_folder)
    /// loads a folder's, and returns the component type names they declare.
    ///
    /// A file whose chunk declares no component is a module ([`Scripts`]). A file a script before
    /// it required as a module isn't loaded again. A game reading its package's files, as the
    /// player does, loads them so.
    ///
    /// # Errors
    ///
    /// - Any error of [`load`](Self::load), at the first file that fails.
    pub fn load_files(
        &mut self,
        cx: &mut Context,
        paths: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Result<Vec<String>> {
        struct ClearBatch(Common<Host>);
        impl Drop for ClearBatch {
            fn drop(&mut self) {
                self.0.borrow().clear_batch();
            }
        }

        // The files' paths, and their names with their texts.
        let (mut files, mut texts) = (Vec::new(), Vec::new());
        for path in paths {
            let path = cx.resolve_path(path);
            let name = crate::assets::name_of(cx.project.root.as_deref(), &path).to_string();
            if cx.script.hosts.store.borrow().contains_key(&name) {
                continue;
            }
            let kept = cx.script.hosts.kept.get(&name);
            let declares = |text: &String| compile::scan_components(text).0.is_some();
            // A script loads as the snapshot held it where its file declares none any more.
            let lost = |text: &String| kept.is_some_and(declares) && !declares(text);
            let text = (read(cx, &path).ok().filter(|text| !lost(text)))
                .or_else(|| kept.cloned())
                .unwrap_or_default();
            files.push(path);
            texts.push((name, text));
        }
        if files.is_empty() {
            return Ok(Vec::new());
        }

        let (order, will_declare) = order_files(&texts);

        cx.script.hosts.add(&self.host);
        let base_types = cx.world().component_types().len();
        let prev_scripts = self.host.borrow().scripts.clone();
        #[cfg(feature = "dev")]
        let prev_hooked = self.host.borrow().shared.hooked.snapshot();
        let prev_store = cx.script.hosts.store.borrow().clone();
        #[cfg(feature = "dev")]
        let prev_watched = cx.dev.scripts.snapshot();

        self.host.borrow().begin_batch(will_declare);
        let _guard = ClearBatch(self.host.clone());
        let result = (|| -> Result<Vec<String>> {
            let mut declared_at: Vec<Option<String>> = vec![None; files.len()];
            for idx in order {
                if (cx.script.hosts.store.borrow()).contains_key(&texts[idx].0) {
                    continue;
                }
                declared_at[idx] = self.load_any(cx, &files[idx], true)?;
            }
            self.host.borrow_mut().finish_batch(cx.world_mut())?;
            Ok(declared_at.into_iter().flatten().collect())
        })();
        if result.is_err() {
            let added_modules: Vec<String> = cx
                .script
                .hosts
                .store
                .borrow()
                .keys()
                .filter(|key| !prev_store.contains_key(*key))
                .cloned()
                .collect();
            *cx.script.hosts.store.borrow_mut() = prev_store;
            for peer in cx.script.hosts.hosts() {
                for module in &added_modules {
                    peer.borrow().forget(module);
                }
            }
            {
                let mut host = self.host.borrow_mut();
                for module in &added_modules {
                    host.forget(module);
                }
                host.scripts = prev_scripts;
                #[cfg(feature = "dev")]
                host.shared.hooked.restore(prev_hooked);
            }
            gg_world::WorldInternal::forget_types(cx.world_mut(), base_types);
            self.host.borrow_mut().migrate(cx.world_mut());
            #[cfg(feature = "dev")]
            cx.dev.scripts.restore(prev_watched);
        }
        result
    }

    /// Runs each script's tick once per entity with its component, as [`Scripts`] says. A failing
    /// script warns `script.error` once until it reloads, and runs on for the other entities.
    /// Allocates nothing the scripts don't.
    ///
    /// It first makes each [`Sand`](crate::Sand) grid and each generated map that isn't made, as a
    /// step would. So the scripts find them alike on every peer, drawn or not. It also numbers the
    /// world's items as the mods' data does ([`ItemNames`](crate::ItemNames)).
    pub fn run(&mut self, world: &mut World) {
        let mut host = self.host.borrow_mut();
        if !host.scripts.is_empty() {
            made_for_scripts(world, &host.shared.data.borrow().borrow());
        }
        host.run(world);
    }
}

/// Makes each [`Sand`](crate::Sand) grid and each map a [`TileGen`](crate::TileGen) or
/// [`TerrainGen`](crate::TerrainGen) generates that isn't made, as a step would, and numbers the
/// world's items as `data` does, whose numbers scripts read.
///
/// A frame makes maps before the next tick, and a headless run, a replay and a peer draw none. So
/// a tick's scripts find them made on every peer, and what their calls read and pay for is alike:
/// only a write in the same pass leaves one to make. It allocates nothing while all are made.
pub(super) fn made_for_scripts(world: &mut World, data: &crate::Data) {
    crate::tile_gen::fill(world);
    crate::sand::fill(world);
    crate::data::number_items(world, data);
}

// Scripts and mods move to the tick thread with the layers' tickers, and the hosts with them.
const _: () = {
    const fn send<T: Send>() {}
    send::<Scripts>();
    send::<Mods>();
    send::<Hosts>();
    send::<RunMods>();
};

impl Hosts {
    /// Keeps `host` unless it's kept already, and gives it the run's debugger if any.
    fn add(&mut self, host: &Common<Host>) {
        self.hosts.retain(|kept| kept.strong_count() > 0);
        if !self.hosts.iter().any(|kept| kept.is(host)) {
            self.hosts.push(host.downgrade());
            *host.borrow().shared.store.borrow_mut() = self.store.clone();
            *host.borrow().shared.data.borrow_mut() = self.data.clone();
            *host.borrow().shared.room.kept.borrow_mut() = self.measured.clone();
        }
        #[cfg(feature = "dev")]
        if let Some(debugger) = &self.debugger {
            host.borrow().shared.hooked.give(debugger);
        }
    }

    fn hosts(&self) -> impl Iterator<Item = Common<Host>> + '_ {
        self.hosts.iter().filter_map(Gone::upgrade)
    }

    /// Has `debugger` debug every host's scripts, including those loaded already.
    #[cfg(feature = "dev")]
    pub(crate) fn debug(&mut self, debugger: Arc<Debugger>) {
        for host in self.hosts() {
            host.borrow().shared.hooked.give(&debugger);
        }
        self.debugger = Some(debugger);
    }

    /// Places the breakpoints again in each host's scripts if they've changed, as a frame starts,
    /// between ticks.
    #[cfg(feature = "dev")]
    pub(crate) fn place(&self) {
        for host in self.hosts() {
            host.borrow().shared.hooked.place();
        }
    }

    /// Whether a script has stopped since this last answered, so no frame's time counts the stop.
    #[cfg(feature = "dev")]
    pub(crate) fn took_stop(&self) -> bool {
        self.debugger
            .as_ref()
            .is_some_and(|debugger| debugger.took_stop())
    }

    /// Always false, because a build without `dev` stops no script.
    #[cfg(not(feature = "dev"))]
    pub(crate) fn took_stop(&self) -> bool {
        false
    }

    /// Whether a script may stop for the debugger: a breakpoint placed, a pause or a step asked.
    #[cfg(feature = "dev")]
    pub(crate) fn armed(&self) -> bool {
        (self.debugger.as_ref()).is_some_and(|debugger| debugger.armed())
    }

    /// Always false, because a build without `dev` stops no script.
    #[cfg(not(feature = "dev"))]
    pub(crate) fn armed(&self) -> bool {
        false
    }

    /// Reloads the script or module at `path` with `text` in `world`, between ticks, as an edit
    /// asks.
    ///
    /// - A script: the host that loaded it reloads it. It runs from the next tick, and fields
    ///   change as [`Scripts`] says. Logs `Script reloaded`. One in a loaded folder becomes a
    ///   module once `text` declares no component and returns something.
    /// - A module: each script that requires it reloads, in every host ([`reload_module`]). One
    ///   that nothing requires, in a loaded folder, becomes a script once `text` declares a
    ///   component.
    /// - Neither: the host that loaded a folder holding `path` adds it there, as a script or a
    ///   module. Outside such folders, it's added as a module ([`add_module`]).
    ///
    /// Logs why it's refused. A refused script or module runs as it did, if it had loaded.
    ///
    /// # Errors
    ///
    /// - `script.unknown`: no layer loaded a script at `path`, nor a folder holding it, and it
    ///   declares a component.
    /// - `script.renamed`: it declares another component.
    /// - Any other failure of a script's or module's load.
    ///
    /// [`reload_module`]: Self::reload_module
    /// [`add_module`]: Self::add_module
    pub(crate) fn reload(&self, world: &mut World, path: &str, text: String) -> Result<()> {
        self.saves.borrow_mut().remove(path);
        let host = self
            .hosts()
            .find(|host| host.borrow().loaded(path).is_some());
        let runs = host.as_ref().is_some_and(|host| {
            let host = host.borrow();
            (host.loaded(path)).is_some_and(|at| host.scripts[at].text == text)
        });
        if !runs {
            // It loads now, or warns why it doesn't.
            self.failed.borrow_mut().remove(path);
        }
        let module = self.store.borrow().contains_key(path);
        let ran = host.is_some();
        let folder = || self.hosts().find(|host| host.borrow().holds(path));
        let reloaded = match host {
            Some(host) => host.borrow_mut().reload(world, path, text),
            None if module => match self.as_script(path, &text) {
                Some(host) => self.turn_script(world, &host, path, text),
                None => self.reload_module(world, path, text),
            },
            None => match folder() {
                Some(host) => host.borrow_mut().add(world, path, text),
                None => self.add_module(world, path, text),
            },
        };
        if let Err(error) = &reloaded {
            let then = match (module, ran) {
                (true, _) => "the module, and the scripts that require it, run as they did",
                (false, true) => "the script runs as it did",
                (false, false) => "it runs nothing until a save of it loads",
            };
            gg_core::log_warn!(error, script = path, "{error:#}; {then}");
        }
        self.warn_failed();
        reloaded
    }

    /// Loads again each script that requires the module at `path`, in every host. Returns how many
    /// there are. Those that fail are kept for [`warn_failed`](Self::warn_failed).
    fn reload_requiring(&self, world: &mut World, path: &str) -> usize {
        let mut scripts = 0;
        for host in self.hosts() {
            for (script, loaded) in host.borrow_mut().reload_requiring(world, path) {
                scripts += 1;
                let mut failed = self.failed.borrow_mut();
                match loaded {
                    Ok(()) => failed.remove(&script),
                    Err(error) => failed.insert(script, (path.to_owned(), error)),
                };
            }
        }
        scripts
    }

    /// Warns of each script that failed as a module reloaded and hasn't loaded since, once every
    /// file saved with the module has reloaded. Until then one of those may have it load.
    fn warn_failed(&self) {
        if !self.saves.borrow().is_empty() {
            return;
        }
        for (script, (module, error)) in self.failed.take() {
            gg_core::log_warn!(
                error,
                script,
                module,
                "{error:#}; the script runs as it did"
            );
        }
    }

    /// The host to load the module at `path` as a script, now that its `text` declares a component:
    /// the one that loaded a folder holding it.
    ///
    /// `None` while a script or another module requires it, because that takes a module. A file
    /// saved first without a component, such as an empty one, is a module until then.
    fn as_script(&self, path: &str, text: &str) -> Option<Common<Host>> {
        compile::scan_components(text).0?;
        let required = |(from, text): (&String, &String)| {
            let mut required = modules::required(from, text).into_iter();
            required.any(|(_, module)| module == path)
        };
        if self.hosts().any(|host| host.borrow().requires(path))
            || self.store.borrow().iter().any(required)
        {
            return None;
        }
        self.hosts().find(|host| host.borrow().holds(path))
    }

    /// Loads the module at `path` in `host` as the script its `text` is now. If it fails, it stays
    /// the module it was.
    fn turn_script(
        &self,
        world: &mut World,
        host: &Common<Host>,
        path: &str,
        text: String,
    ) -> Result<()> {
        let before = self.store.borrow_mut().remove(path);
        for host in self.hosts() {
            host.borrow().forget(path);
        }
        let added = host.borrow_mut().add(world, path, text);
        if added.is_err()
            && let Some(before) = before
        {
            self.store.borrow_mut().insert(path.to_owned(), before);
        }
        added
    }

    /// Changes the module at `path` to `text`, and reloads each script that requires it.
    ///
    /// The module runs alone first, in a host whose scripts require it if any. If it fails, nothing
    /// changes. A script that fails to reload with it runs as it did, and warns why
    /// ([`warn_failed`](Self::warn_failed)). Logs `Module reloaded`, with the count of `scripts`
    /// reloaded.
    fn reload_module(&self, world: &mut World, path: &str, text: String) -> Result<()> {
        let before = self
            .store
            .borrow_mut()
            .insert(path.to_owned(), text.clone());
        if before.as_deref() == Some(&*text) {
            return Ok(());
        }
        for host in self.hosts() {
            host.borrow().forget(path);
        }
        let requiring = self.hosts().find(|host| host.borrow().requires(path));
        if let Some(host) = requiring.or_else(|| self.hosts().next())
            && let Err(error) = host.borrow_mut().check_module(world, path, false)
        {
            let mut store = self.store.borrow_mut();
            match before {
                Some(before) => store.insert(path.to_owned(), before),
                None => store.remove(path),
            };
            return Err(error);
        }
        let scripts = self.reload_requiring(world, path);
        info!(script = path, scripts, "Module reloaded");
        Ok(())
    }

    /// Adds `text` as the module at `path`, outside the folders of scripts, once it runs alone.
    ///
    /// Logs `Module added`. Fails with `script.unknown` if it declares a component, or if no host
    /// is here to run it.
    fn add_module(&self, world: &mut World, path: &str, text: String) -> Result<()> {
        let unknown = || {
            let what = format!("no layer loaded a script at {path}, nor a folder holding it");
            Error::new(codes::SCRIPT_UNKNOWN, what)
        };
        let host = self.hosts().next().ok_or_else(unknown)?;
        self.store.borrow_mut().insert(path.to_owned(), text);
        let checked = host.borrow_mut().check_module(world, path, true);
        if checked.is_err() {
            self.store.borrow_mut().remove(path);
        }
        checked?;
        info!(script = path, "Module added");
        Ok(())
    }

    /// Keeps a restore's snapshot's scripts and modules (path, text) while its layers load, for a
    /// file whose text fails ([`Scripts`]). Empty `applied` ends it.
    pub(crate) fn keep(&mut self, applied: &[(String, String)]) {
        self.kept = applied.iter().cloned().collect();
    }

    /// Has the types the scripts declare in a restored or brought-back `world` hold their fields as
    /// the scripts declare them now ([`Scripts`]).
    pub(crate) fn migrate(&self, world: &mut World) {
        for host in self.hosts() {
            host.borrow_mut().migrate(world);
        }
    }

    /// Notes that the scripts and modules `saves` names, saved together, reload next, each by an
    /// edit of its own. So a script that fails with one of the modules warns only if it hasn't
    /// loaded once they all have.
    #[cfg(feature = "dev")]
    pub(crate) fn saves(&self, saves: impl Iterator<Item = String>) {
        *self.saves.borrow_mut() = saves.collect();
    }

    /// The text the script or module at `path` loaded with, if one did.
    #[cfg(feature = "dev")]
    pub(crate) fn text(&self, path: &str) -> Option<String> {
        let script = self.hosts().find_map(|host| {
            let host = host.borrow();
            let at = host.loaded(path)?;
            Some(host.scripts[at].text.clone())
        });
        script.or_else(|| self.store.borrow().get(path).cloned())
    }

    /// Each script loaded: its path and its text as last applied. A lockstep host sends them with
    /// its world to its joiner.
    ///
    /// The modules come first, in the order of their paths, so the scripts find them.
    pub(crate) fn applied(&self) -> Vec<(String, String)> {
        let store = self.store.borrow();
        let modules = store
            .iter()
            .map(|(path, text)| (path.clone(), text.clone()));
        let mut applied: Vec<(String, String)> = modules.collect();
        for host in self.hosts() {
            let host = host.borrow();
            let scripts = host.scripts.iter();
            applied.extend(scripts.map(|loaded| (loaded.path.clone(), loaded.text.clone())));
        }
        applied
    }

    /// Reloads each of `scripts` (path, text) like [`reload`](Self::reload) does, each after those
    /// it needs ([`order_files`]). Scripts whose text is unchanged stay.
    ///
    /// Those loaded here that aren't among them have been [dropped](Self::drop_others).
    ///
    /// A development build's lockstep joiner runs its host's scripts in place of its own files'.
    /// The host's scripts come with the host's world. A joiner without `dev` leaves a host whose
    /// scripts differ from its own before this. A server's client keeps its own, because a server
    /// is a stranger (ARCHITECTURE.md's Trust).
    pub(crate) fn take(&self, world: &mut World, scripts: &[(String, String)]) {
        struct ClearHostsBatch(Vec<Common<Host>>);
        impl Drop for ClearHostsBatch {
            fn drop(&mut self) {
                for host in &self.0 {
                    host.borrow().clear_batch();
                }
            }
        }
        // By path, as a folder's load takes them, so those that need each other load alike.
        let mut scripts = scripts.to_vec();
        scripts.sort_unstable();
        let (order, will_declare) = order_files(&scripts);
        let prev_store = self.store.borrow().clone();
        let hosts: Vec<Common<Host>> = self.hosts().collect();
        let prev_scripts: Vec<Vec<Loaded>> = hosts
            .iter()
            .map(|host| host.borrow().scripts.clone())
            .collect();
        #[cfg(feature = "dev")]
        let prev_chunks: Vec<Vec<(String, Function)>> = hosts
            .iter()
            .map(|host| host.borrow().shared.hooked.snapshot())
            .collect();
        for host in &hosts {
            host.borrow().begin_batch(will_declare.clone());
        }
        let _guard = ClearHostsBatch(hosts.clone());
        for idx in order {
            let (path, text) = &scripts[idx];
            #[expect(
                clippy::let_underscore_must_use,
                reason = "`Hosts::reload` warns of each script that fails"
            )]
            let _ = self.reload(world, path, text.clone());
        }
        let mut failed_modules = Vec::new();
        for (idx, host) in hosts.iter().enumerate() {
            for module in host.borrow_mut().finish_take_batch(
                world,
                &prev_scripts[idx],
                #[cfg(feature = "dev")]
                &prev_chunks[idx],
            ) {
                if !failed_modules.contains(&module) {
                    failed_modules.push(module);
                }
            }
        }
        for module in failed_modules {
            let had_before = match prev_store.get(&module) {
                Some(before) => {
                    self.store
                        .borrow_mut()
                        .insert(module.clone(), before.clone());
                    true
                }
                None => {
                    self.store.borrow_mut().remove(&module);
                    false
                }
            };
            for host in &hosts {
                host.borrow().forget(&module);
            }
            if had_before {
                self.reload_requiring(world, &module);
                continue;
            }
            for (idx, host) in hosts.iter().enumerate() {
                host.borrow_mut().rollback_requiring_removed_module(
                    world,
                    &module,
                    &prev_scripts[idx],
                    #[cfg(feature = "dev")]
                    &prev_chunks[idx],
                );
            }
        }
        self.warn_failed();
    }

    /// Drops each script and module loaded here whose path isn't among `scripts` (path, text), a
    /// lockstep session's, and returns the components the scripts dropped declare.
    ///
    /// Such a script would run on this peer only, or keep the session's from declaring its
    /// component in another file. A run that `joins` warns `net.scripts_differ` of it. A host
    /// restarted in place doesn't, because its next look loads the file on both peers.
    ///
    /// - It also drops what a reload may not change into the host's: a script where the host has a
    ///   module or another component's script, and a module where the host has a script.
    /// - A script that a layer loaded by its own path stays, with the modules it requires. Both
    ///   peers run the same code, so both load it, even one that a restart in place brought.
    pub(crate) fn drop_others(&self, scripts: &[(String, String)], joins: bool) -> Vec<String> {
        let theirs: HashMap<&str, (&str, Option<String>)> = (scripts.iter())
            .map(|(path, text)| (&**path, (&**text, compile::scan_components(text).0)))
            .collect();
        let (mut dropped, mut components) = (Vec::new(), Vec::new());
        let mut needed = HashSet::new();
        for host in self.hosts() {
            let host = host.borrow();
            for script in &host.scripts {
                let stays = theirs.get(&*script.path).is_some_and(|(text, declares)| {
                    script.text == *text || declares.as_ref() == Some(&script.component)
                });
                if stays {
                    continue;
                }
                if host.holds(&script.path) {
                    dropped.push(script.path.clone());
                    components.push(script.component.clone());
                } else {
                    needed.extend(script.requires.iter().cloned());
                }
            }
        }
        for (path, ours) in self.store.borrow().iter() {
            let stays = (theirs.get(&**path))
                .is_some_and(|(text, declares)| ours == text || declares.is_none());
            if !stays && !needed.contains(path) {
                dropped.push(path.clone());
            }
        }
        for path in dropped {
            self.store.borrow_mut().remove(&path);
            for host in self.hosts() {
                host.borrow_mut().unload(&path);
            }
            if joins && !theirs.contains_key(&*path) {
                warn!(
                    code = codes::NET_SCRIPTS_DIFFER.as_str(),
                    script = path,
                    "The lockstep session runs its host's scripts, which lack {path}: this run \
                     drops it"
                );
            }
        }
        components
    }

    /// The first path, in path order, at which `scripts` (path, text) and the scripts and modules
    /// loaded here differ: one side lacks it, or holds another text. `None` where none differs.
    pub(crate) fn differs(&self, scripts: &[(String, String)]) -> Option<String> {
        let ours: BTreeMap<String, String> = self.applied().into_iter().collect();
        let theirs: BTreeMap<&str, &str> = (scripts.iter())
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        let mut paths: Vec<&str> = (ours.keys().map(String::as_str))
            .chain(theirs.keys().copied())
            .collect();
        paths.sort_unstable();
        let differs =
            |path: &&str| ours.get(*path).map(String::as_str) != theirs.get(path).copied();
        paths.into_iter().find(differs).map(str::to_owned)
    }
}

/// Orders `files` (path, text) so each goes after the modules it requires and the scripts that
/// declare the components it names, as [`order_by`] says. Also returns the components they declare.
fn order_files(files: &[(String, String)]) -> (Vec<usize>, HashSet<String>) {
    let mut will_declare = HashSet::new();
    let (mut requires, mut needs) = (Vec::new(), Vec::new());
    for (path, text) in files {
        let (declares, mut uses) = compile::scan_components(text);
        let required = modules::required(path, text).into_iter();
        let required: Vec<String> = required.map(|(_, module)| module).collect();
        uses.extend(required.iter().cloned());
        will_declare.extend(declares.clone());
        requires.push((path.clone(), required));
        needs.push((declares.unwrap_or_else(|| path.clone()), uses));
    }
    (order_by(&requires, &needs), will_declare)
}

/// Orders files by the modules each requires (`requires`), then by all it needs (`needs`), like
/// [`order_batch`]. So of files that need each other, a module goes before what requires it.
fn order_by(requires: &[(String, Vec<String>)], needs: &[(String, Vec<String>)]) -> Vec<usize> {
    let order = order_batch(requires);
    let needs: Vec<_> = order.iter().map(|&at| needs[at].clone()).collect();
    let again = order_batch(&needs).into_iter();
    again.map(|at| order[at]).collect()
}

/// Orders a multi-file batch topologically by what each file declares and uses, breaking ties in
/// input order. Those are components' names for scripts, and paths for modules.
///
/// Files that use each other go in input order, after what else they use and before what uses them.
fn order_batch(items: &[(String, Vec<String>)]) -> Vec<usize> {
    let mut declarer: HashMap<&str, usize> = HashMap::new();
    for (idx, (declared, _)) in items.iter().enumerate() {
        declarer.entry(declared).or_insert(idx);
    }
    let n = items.len();
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut needs: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree = vec![0usize; n];
    for (idx, (_, uses)) in items.iter().enumerate() {
        let mut seen = HashSet::new();
        for used in uses {
            if let Some(&dep) = declarer.get(used.as_str())
                && dep != idx
                && seen.insert(dep)
            {
                dependents[dep].push(idx);
                needs[idx].push(dep);
                in_degree[idx] += 1;
            }
        }
    }
    let mut ready: std::collections::BinaryHeap<std::cmp::Reverse<usize>> = (0..n)
        .filter(|&idx| in_degree[idx] == 0)
        .map(std::cmp::Reverse)
        .collect();
    let mut order = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    while order.len() < n {
        let idx = match ready.pop() {
            Some(std::cmp::Reverse(idx)) => idx,
            None => first_of_cycle(&needs, &placed),
        };
        placed[idx] = true;
        order.push(idx);
        for &next in &dependents[idx] {
            in_degree[next] -= 1;
            if in_degree[next] == 0 && !placed[next] {
                ready.push(std::cmp::Reverse(next));
            }
        }
    }
    order
}

/// The first file not `placed` that reaches the fewest others by `needs`.
///
/// Where each file left needs another, it's in a cycle that needs nothing else: a file outside such
/// a cycle reaches all that the cycle does, and itself.
fn first_of_cycle(needs: &[Vec<usize>], placed: &[bool]) -> usize {
    let reached = |from: usize| {
        let mut seen = placed.to_vec();
        seen[from] = true;
        let (mut left, mut count) = (vec![from], 0);
        while let Some(at) = left.pop() {
            count += 1;
            for &need in &needs[at] {
                if !std::mem::replace(&mut seen[need], true) {
                    left.push(need);
                }
            }
        }
        count
    };
    let waiting = (0..needs.len()).filter(|&at| !placed[at]);
    waiting
        .min_by_key(|&at| reached(at))
        .expect("a file is left")
}

/// The most bytes of a script or module file read from the disk or package.
const MOST_SCRIPT: u64 = 16 << 20;

/// The text of the file at `path`, which is UTF-8 and at most [`MOST_SCRIPT`] bytes.
fn read(cx: &Context, path: &Path) -> io::Result<String> {
    read_within(&cx.project.files, path, MOST_SCRIPT)
}

fn read_within(files: &crate::package::Files, path: &Path, most: u64) -> io::Result<String> {
    let cap = if files.packaged().is_some() {
        most
    } else {
        most.saturating_add(1)
    };
    let bytes = files.read(path, cap)?;
    if bytes.len() as u64 > most {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("it's past the most a script file may have, {most} bytes"),
        ));
    }
    String::from_utf8(bytes).map_err(|_| io::Error::other("it isn't UTF-8"))
}

/// Puts each module that the text `text`, of the file at `path` named `name`, requires by a string
/// literal into `cx`'s store, unless it's there, and those they require.
///
/// They're read where `cx` reads files. A development build watches each, as it watches scripts.
/// A path that doesn't [`resolve`](modules::resolve) is left for `require` to refuse.
///
/// Fails with `script.no_module` if a module can't be read.
fn preload(cx: &mut Context, name: &str, path: &Path, text: &str, kept: bool) -> Result<()> {
    for (spec, module) in modules::required(name, text) {
        let held = kept
            .then(|| cx.script.hosts.kept.get(&module).cloned())
            .flatten();
        let stored = cx.script.hosts.store.borrow().get(&module).cloned();
        if stored.is_some() && (held.is_none() || held == stored) {
            continue;
        }
        let at = modules::path_of(path, &spec);
        #[cfg(feature = "dev")]
        let from_kept = held.is_some();
        let text = match held {
            Some(text) => text,
            None => read(cx, &at).map_err(|error| {
                let what = format!(
                    "{name} requires `{spec}`, but {} can't be read: {error}",
                    at.display()
                );
                Error::new(codes::SCRIPT_NO_MODULE, what)
            })?,
        };
        // A snapshot's text in place of the file's: each VM forgets the module and those that
        // required it, as a reload does, so none runs on the text replaced.
        if stored.is_some() {
            for host in cx.script.hosts.hosts() {
                host.borrow().forget(&module);
            }
        }
        (cx.script.hosts.store.borrow_mut()).insert(module.clone(), text.clone());
        preload(cx, &module, &at, &text, kept)?;
        #[cfg(feature = "dev")]
        if !cx.reads_package() {
            cx.dev.scripts.watch(module, &at, text, from_kept);
        }
    }
    Ok(())
}

/// Whether the file at `path` is a script: its extension is `luau`, in any case, and it isn't a
/// `.d.luau` definitions file for luau-lsp.
fn is_script(path: &Path) -> bool {
    let definitions = path.file_name().is_some_and(|name| {
        let bytes = name.as_encoded_bytes();
        bytes.len() >= b".d.luau".len()
            && bytes[bytes.len() - b".d.luau".len()..].eq_ignore_ascii_case(b".d.luau")
    });
    !definitions && crate::assets::has_extension(path, &["luau"])
}

/// The first [`NAME_SHOWN`](crate::reflect::NAME_SHOWN) bytes of `text`, a script's string, as an
/// engine error shows a key, a name, a path or a text it's given.
///
/// A script's string could be as long as its VM's memory, and an error naming it whole would cost
/// as much to make.
fn shown(text: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(&text[..text.len().min(crate::reflect::NAME_SHOWN)])
}

/// Writes `error`, what an engine function failed with, into `text` as a script gets it: after
/// `at`, the script and line that called (`path:line: `), the engine's code and its message,
/// `[code] message`, as gg_core writes them ([`hooks::function`]).
///
/// - An engine error keeps its code. mlua's errors converting an argument or a value are
///   `script.bad_argument`.
/// - Another, such as a call past its budget or an error of a script the call ran, keeps its text
///   without a code, and without the traceback mlua adds. A call past its budget names its line
///   already ([`charge`]), so `at` isn't written again.
fn script_error(error: &mlua::Error, at: Option<&str>, text: &mut String) {
    use std::fmt::Write as _;
    if let Some(engine) = error.downcast_ref::<Error>() {
        text.extend(at);
        write!(text, "[{}] {engine:#}", engine.code()).expect("a string takes any text");
        return;
    }
    match error {
        mlua::Error::CallbackError { cause, .. } | mlua::Error::WithContext { cause, .. } => {
            script_error(cause, at, text);
        }
        mlua::Error::BadArgument { .. } | mlua::Error::FromLuaConversionError { .. } => {
            text.extend(at);
            write!(text, "[script.bad_argument] {error}").expect("a string takes any text");
        }
        mlua::Error::RuntimeError(message) | mlua::Error::MemoryError(message) => {
            let message =
                (message.split_once("\nstack traceback:")).map_or(&**message, |cut| cut.0);
            if !at.is_some_and(|at| message.starts_with(at)) {
                text.extend(at);
            }
            text.push_str(message);
        }
        other => {
            text.extend(at);
            write!(text, "{other}").expect("a string takes any text");
        }
    }
}

/// The engine's code in `message`, a script's error as [`script_error`] writes it: the first
/// `[code] ` on its first line, a code being a dotted name such as `ecs.no_entity`.
///
/// A script may raise such a text itself, so the code is a hint for diagnostics, never a check.
fn code_in(message: &str) -> Option<&str> {
    /// The longest code it reads, so a line of brackets costs a few bytes each.
    const LONGEST: usize = 64;
    let line = message.split('\n').next().unwrap_or_default();
    let mut rest = line;
    while let Some(at) = rest.find('[') {
        rest = &rest[at + 1..];
        let end = rest
            .bytes()
            .take(LONGEST + 1)
            .position(|byte| !matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.'));
        let Some(end) = end else {
            continue;
        };
        let code = &rest[..end];
        let named = code.starts_with(|first: char| first.is_ascii_lowercase());
        let dotted = code.contains('.') && code.split('.').all(|part| !part.is_empty());
        if named && dotted && rest[end..].starts_with("] ") {
            return Some(code);
        }
    }
    None
}

/// The message that a mod isn't granted `capability`, which `what` needs.
fn ungranted(capability: &str, what: &str) -> String {
    format!("the mod isn't granted `{capability}`, which {what} needs")
}

/// [`ungranted`] as the `mod.ungranted` error a script's call fails with.
///
/// A tick's `script.error` names this error as its `cause`.
fn denied(capability: &str, what: &str) -> mlua::Error {
    fail(codes::MOD_UNGRANTED, ungranted(capability, what))
}

/// The `mod.spawns` error for a mod's call spawning past [`SPAWNS`] entities in a tick.
fn spawns_full() -> mlua::Error {
    fail(
        codes::MOD_SPAWNS,
        format!("the mod's calls this tick spawned past their {SPAWNS} entities"),
    )
}

/// The engine's error of `code` saying `message`, which a script's call fails with.
///
/// [`script_error`] writes it as `[code] message`.
fn fail(code: Code, message: impl Into<String>) -> mlua::Error {
    mlua::Error::external(Error::new(code, message))
}

/// Runs `f` on what the functions Luau calls reach; they run only as scripts run or load.
fn shared<R>(f: impl FnOnce(&Shared) -> mlua::Result<R>) -> mlua::Result<R> {
    if !SHARED.is_set() {
        return Err(mlua::Error::runtime(
            "a script reaches the world only as it runs or loads",
        ));
    }
    SHARED.with(f)
}

#[cfg(feature = "dev")]
pub(crate) use watch::{Files, look};

#[cfg(feature = "dev")]
mod watch;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod read_cap_tests {
    use super::*;
    use crate::package::{Files as PackageFiles, Kind as PackageKind, Package, Writer};

    #[test]
    fn oversized_script_files_are_refused_from_disk_and_package() {
        let dir = std::env::temp_dir().join(format!("gg-script-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("made");
        let file = dir.join("big.luau");
        std::fs::write(&file, b"return 0123456789").expect("written");
        let disk = PackageFiles::default();
        let error = read_within(&disk, &file, 16).expect_err("too large");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            read_within(&disk, &file, 17).expect("fits"),
            "return 0123456789"
        );

        let mut writer = Writer::new(".", None, None);
        writer
            .add(
                "big.luau",
                None,
                PackageKind::File,
                b"return 0123456789".to_vec(),
            )
            .expect("added");
        let ggpk = dir.join("game.ggpk");
        writer.write(&ggpk).expect("written");
        let packaged =
            PackageFiles::package(Arc::new(Package::open(&ggpk).expect("opened")), dir.clone());
        let error = read_within(&packaged, &file, 16).expect_err("too large");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            read_within(&packaged, &file, 17).expect("fits"),
            "return 0123456789"
        );
        std::fs::remove_dir_all(&dir).expect("removed");
    }
}
