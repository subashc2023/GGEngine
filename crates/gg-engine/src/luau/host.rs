//! A VM of scripts: making it, collecting its garbage, and loading and running scripts.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::{mem, ptr};

use gg_core::math::{DVec3, Quat, libm};
use gg_core::{Error, Result};
use gg_diag::About;
use mlua::chunk::ChunkMode;
use mlua::{
    Function, LightUserData, Lua, LuaOptions, StdLib, Table, Value as Lua_, Variadic, Vector,
};
use tracing::{debug, info, warn};

use super::api::{
    add_field, carve, cast_box, cast_box_2d, cast_capsule, cast_circle_2d, cast_ray, cast_ray_2d,
    cast_sphere, change_scene, field_at, find_path, fits, floor, hex, nearest_swarmer, paint_sand,
    play, play_music, play_sound, print, room_at, room_field, rumble, sand, set_floor, set_param,
    set_tile, set_time_scale, set_volume, srgb, strike, tile, tile_at, tile_middle, tile_seen,
    time_scale, tween, unit_axis, written,
};
use super::bytecode::Assigned;
use super::clock;
use super::compile::{Compiled, compiled, compiler};
#[cfg(feature = "dev")]
use super::debugger;
use super::fields::{
    component, declare, describe, fill_handles, handle, init_metas, quat_of, read, unknown_type,
    vec3_of, vector_of, vector3_of, write,
};
use super::hooks::Code;
use super::{
    BUDGET, Batch, Chunk, Declaring, Field, GAME_BUDGET, Heard, Held, Host, Loaded, Loading,
    SHARED, Shared, action, contacts, data, entities, events, factory, finding, hooks, levels,
    modules, random, room, saves, ui,
};
#[cfg(doc)]
use super::{Hosts, Scripts};
use crate::codes;
use crate::ecs::{ComponentId, Declared, Gone, Kind, Slot};
use crate::grant::Capability;
use crate::happenings::{Happening, WorldHappenings};
use crate::reflect::{Ident, Value, list};
use crate::{Entity, Tick, World, WorldSleep};

/// The least garbage a VM gathers before a set point collects it; see [`Host::collect`]. A VM with
/// a larger live heap lets its garbage grow to the live heap's size.
const LEAST_GARBAGE: usize = 1 << 20;

/// The most memory a game's VM may hold: 1 GiB. An allocation past it fails as an error.
///
/// So a script that allocates without end fails, and the run goes on: one a lockstep host sends
/// its joiner too (ARCHITECTURE.md's Trust). Without a limit, a failed allocation ends the
/// process. The limit bounds only the VM's own heap, not what scripts add to the world.
///
/// A game's scripts keep their state in the world. Their VM holds their code, what their chunks
/// keep, and a tick's garbage until a set point collects it. 1 GiB is far past that, and is the
/// most world a joiner takes, scripts included (`MAX_WORLD`). [`Host::collect`]'s goal stays
/// halfway to the limit, so it collects as it would without one below a live heap of a third of
/// it. Every peer's VM has the limit, so a script fails alike on each, unless their VMs hold
/// different garbage (docs/DEFECTS.md).
///
/// The limit costs time and garbage: mlua makes each string or table that Rust gives a script in
/// a protected call, which leaves two closures of garbage for a set point to collect. So a text
/// field's read allocates, even of a string the VM holds.
pub(super) const GAME_MEMORY: usize = 1 << 30;

/// The globals scripts go without.
///
/// - What reads the clock, the VM's state or garbage.
/// - What loads code or files.
/// - What would let a chunk change how others are compiled.
pub(super) const REMOVED: [&str; 7] = [
    "collectgarbage",
    "gcinfo",
    "getfenv",
    "setfenv",
    "loadstring",
    "newproxy",
    "require",
];

impl Host {
    /// A VM for scripts with the globals [`Scripts`] lists.
    ///
    /// It is a game's VM, held to [`GAME_MEMORY`], or a mod's when `held` and `limit` (the mod's
    /// memory) are given.
    ///
    /// Fails with `script.vm` if Luau can't start, such as for want of memory.
    pub(super) fn new(held: Option<(Held, usize)>) -> Result<Self> {
        let vm =
            |error: mlua::Error| Error::new(codes::SCRIPT_VM, format!("Luau can't start: {error}"));
        let lua = Self::vm(held.is_none()).map_err(vm)?;
        init_metas(&lua).map_err(vm)?;
        let (held, limit) = held.unzip();
        let limit = limit.unwrap_or(GAME_MEMORY);
        let whole = match held {
            Some(_) => BUDGET,
            None => GAME_BUDGET,
        };
        lua.set_memory_limit(limit).map_err(vm)?;
        let mut host = Self {
            shared: Shared {
                world: RefCell::new(World::default()),
                fields: RefCell::new(BTreeMap::new()),
                named: RefCell::default(),
                limit: Cell::new(limit),
                outside: Cell::new(0),
                handled: RefCell::default(),
                navigated: Cell::new(false),
                loading: RefCell::new(None),
                batch: RefCell::new(None),
                whole,
                call_whole: Cell::new(whole),
                capped: Cell::new(false),
                budget: Cell::new(whole),
                turns: Cell::new(BUDGET),
                terrain_makers: RefCell::new(Vec::with_capacity(crate::terrain::MOST_KEPT_MAKERS)),
                carve_worlds: RefCell::new(Vec::new()),
                held,
                names: RefCell::default(),
                names_full: Cell::new(false),
                index: RefCell::default(),
                name_id: Cell::new(None),
                read: RefCell::default(),
                animating: Cell::new(None),
                unanimated_warned: Cell::new(false),
                ui_player: Cell::new(None),
                fresh: RefCell::new(HashSet::new()),
                store: RefCell::default(),
                data: RefCell::default(),
                modules: RefCell::new(Vec::new()),
                room: room::Room::new(),
                #[cfg(feature = "dev")]
                hooked: debugger::Hooked::new(lua.clone()),
            },
            lua,
            scripts: Vec::new(),
            folders: Vec::new(),
            resolved: None,
            goal: 0,
            gone: Gone::default(),
            event_order: Vec::new(),
            happening_order: Vec::new(),
            matched: Vec::new(),
            entities: Vec::new(),
        };
        host.collect(true);
        Ok(host)
    }

    /// The VM's globals, with `require` for a game's VM (`modules`).
    pub(super) fn vm(modules: bool) -> mlua::Result<Lua> {
        let libs = StdLib::COROUTINE
            | StdLib::TABLE
            | StdLib::STRING
            | StdLib::UTF8
            | StdLib::BIT
            | StdLib::MATH
            | StdLib::BUFFER
            | StdLib::VECTOR;
        let lua = Lua::new_with(libs, LuaOptions::default())?;
        lua.set_compiler(compiler());
        let globals = lua.globals();
        for name in REMOVED {
            globals.raw_remove(name)?;
        }
        // Both write like Luau's `tostring`, except what holds an address (see `written`).
        let luau: Function = globals.raw_get("tostring")?;
        let to = luau.clone();
        let print = move |lua: &Lua, values: Variadic<Lua_>| print(lua, &to, &values);
        globals.raw_set("print", hooks::function(&lua, print)?)?;
        let tostring = move |lua: &Lua, value: Lua_| written(lua, &luau, value);
        globals.raw_set("tostring", hooks::function(&lua, tostring)?)?;
        let math: Table = globals.raw_get("math")?;
        // Drawn from the world's stream, whose seed is the run's.
        math.raw_set("random", hooks::function(&lua, random::random)?)?;
        math.raw_remove("randomseed")?;
        exact_math(&lua, &math)?;
        // The function `^` calls.
        let pow = hooks::function(&lua, |lua, (x, y): (f64, f64)| {
            super::charge(lua, hooks::POW)?;
            Ok(hooks::gg_luau_pow(x, y))
        })?;
        math.raw_set("pow", pow)?;
        let vector: Table = globals.raw_get("vector")?;
        vector.raw_remove("angle")?;
        hooks::check_library(&lua)?;

        let entities = lua.create_table()?;
        entities.raw_set("__index", hooks::function(&lua, read)?)?;
        entities.raw_set("__newindex", hooks::function(&lua, write)?)?;
        entities.raw_set("__tostring", hooks::function(&lua, describe)?)?;
        // Every script's entities share it. It's read-only like Luau's sandboxed libraries and
        // vectors.
        entities.set_readonly(true);
        lua.set_type_metatable::<LightUserData>(Some(entities.clone()));

        let gg = lua.create_table()?;
        gg.raw_set("component", hooks::function(&lua, component)?)?;
        gg.raw_set("declare", hooks::function(&lua, declare)?)?;
        gg.raw_set("entity", handle(0))?;
        let quat = lua.create_table()?;
        quat.raw_set("identity", vector_of(Quat::IDENTITY))?;
        let rotation = |rotate: fn(f32) -> Quat| {
            hooks::function(&lua, move |_, angle: f64| {
                Ok(vector_of(rotate(angle as f32)))
            })
        };
        quat.raw_set("from_rotation_x", rotation(Quat::from_rotation_x)?)?;
        quat.raw_set("from_rotation_y", rotation(Quat::from_rotation_y)?)?;
        quat.raw_set("from_rotation_z", rotation(Quat::from_rotation_z)?)?;
        let axis_angle = hooks::function(&lua, |_, (axis, angle): (Vector, f64)| {
            let axis = unit_axis(vec3_of(axis), angle)?;
            Ok(vector_of(Quat::from_axis_angle(axis, angle as f32)))
        })?;
        quat.raw_set("from_axis_angle", axis_angle)?;
        let mul = hooks::function(&lua, |_, (a, b): (Vector, Vector)| {
            Ok(vector_of(quat_of(a) * quat_of(b)))
        })?;
        quat.raw_set("mul", mul)?;
        let rotate = hooks::function(&lua, |_, (q, v): (Vector, Vector)| {
            Ok(vector3_of(quat_of(q) * vec3_of(v)))
        })?;
        quat.raw_set("rotate", rotate)?;
        quat.set_readonly(true);
        gg.raw_set("quat", quat)?;
        gg.raw_set("cast_ray", hooks::function(&lua, cast_ray)?)?;
        gg.raw_set("cast_sphere", hooks::function(&lua, cast_sphere)?)?;
        gg.raw_set("cast_box", hooks::function(&lua, cast_box)?)?;
        gg.raw_set("cast_capsule", hooks::function(&lua, cast_capsule)?)?;
        gg.raw_set("cast_ray_2d", hooks::function(&lua, cast_ray_2d)?)?;
        gg.raw_set("cast_circle_2d", hooks::function(&lua, cast_circle_2d)?)?;
        gg.raw_set("cast_box_2d", hooks::function(&lua, cast_box_2d)?)?;
        gg.raw_set("find_path", hooks::function(&lua, find_path)?)?;
        gg.raw_set("carve", hooks::function(&lua, carve)?)?;
        gg.raw_set("tile", hooks::function(&lua, tile)?)?;
        gg.raw_set("set_tile", hooks::function(&lua, set_tile)?)?;
        gg.raw_set("tile_at", hooks::function(&lua, tile_at)?)?;
        gg.raw_set("tile_seen", hooks::function(&lua, tile_seen)?)?;
        gg.raw_set("tile_middle", hooks::function(&lua, tile_middle)?)?;
        gg.raw_set("floor", hooks::function(&lua, floor)?)?;
        gg.raw_set("set_floor", hooks::function(&lua, set_floor)?)?;
        gg.raw_set("fits", hooks::function(&lua, fits)?)?;
        gg.raw_set("room_at", hooks::function(&lua, room_at)?)?;
        gg.raw_set("field_at", hooks::function(&lua, field_at)?)?;
        gg.raw_set("add_field", hooks::function(&lua, add_field)?)?;
        gg.raw_set("room_field", hooks::function(&lua, room_field)?)?;
        gg.raw_set("sand", hooks::function(&lua, sand)?)?;
        gg.raw_set("paint_sand", hooks::function(&lua, paint_sand)?)?;
        gg.raw_set("tween", hooks::function(&lua, tween)?)?;
        gg.raw_set("play", hooks::function(&lua, play)?)?;
        gg.raw_set("set_param", hooks::function(&lua, set_param)?)?;
        gg.raw_set("play_sound", hooks::function(&lua, play_sound)?)?;
        gg.raw_set("play_music", hooks::function(&lua, play_music)?)?;
        gg.raw_set("set_volume", hooks::function(&lua, set_volume)?)?;
        gg.raw_set("rumble", hooks::function(&lua, rumble)?)?;
        gg.raw_set("change_scene", hooks::function(&lua, change_scene)?)?;
        gg.raw_set("set_time_scale", hooks::function(&lua, set_time_scale)?)?;
        gg.raw_set("time_scale", hooks::function(&lua, time_scale)?)?;
        gg.raw_set("srgb", hooks::function(&lua, srgb)?)?;
        gg.raw_set("hex", hooks::function(&lua, hex)?)?;
        gg.raw_set("strike", hooks::function(&lua, strike)?)?;
        gg.raw_set("nearest_swarmer", hooks::function(&lua, nearest_swarmer)?)?;
        contacts::install(&lua, &gg)?;
        events::install(&lua, &gg)?;
        saves::install(&lua, &gg)?;
        levels::install(&lua, &gg)?;
        entities::register(&lua, &gg)?;
        finding::install(&lua, &gg)?;
        ui::install(&lua, &gg)?;
        action::install(&lua, &gg)?;
        clock::install(&lua, &gg)?;
        factory::install(&lua, &gg)?;
        data::install(&lua, &gg)?;
        hooks::charge_calls(&lua, &gg, &entities)?;
        gg.set_readonly(true);
        globals.raw_set("gg", gg)?;
        if modules {
            modules::install(&lua)?;
        }
        hooks::check_raising(&lua, &entities)?;
        lua.sandbox(true)?;
        hooks::install(&lua)?;
        // Collected only at set points ([`collect`](Self::collect)), because Luau's own pacing uses
        // the clock.
        lua.gc_stop();
        Ok(lua)
    }

    /// A set point, between calls into the scripts: collects the VM's garbage in full.
    ///
    /// It collects `now`, or once the VM holds as much as its [`goal`](Self::goal). The next goal
    /// is the live heap plus as much again, or plus [`LEAST_GARBAGE`] if more. It is at most
    /// halfway to the VM's limit.
    ///
    /// A collection's pause grows with the live heap. Collecting in steps would spread the pause,
    /// once a game's scripts hold enough for it to show.
    fn collect(&mut self, now: bool) {
        if !now && self.lua.used_memory() < self.goal {
            return;
        }
        let _zone = gg_core::zone!();
        // It fails only if a finalizer fails, and scripts make none.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "fails only if a finalizer fails, and scripts make none"
        )]
        let _ = self.lua.gc_collect();
        // A collection restarts Luau's own pacing.
        self.lua.gc_stop();
        let alive = self.lua.used_memory();
        let goal = alive + alive.max(LEAST_GARBAGE);
        let limit = self
            .shared
            .limit
            .get()
            .saturating_sub(self.shared.outside.get());
        self.goal = goal.min(alive.midpoint(limit.max(alive)));
    }

    /// Holds the VM to `limit` bytes in place of its own limit, for a test that passes it. What
    /// the VM keeps outside its heap holds it less by as much ([`Shared::keeps`]).
    #[cfg(test)]
    pub(super) fn limit_memory(&mut self, limit: usize) {
        self.shared.limit.set(limit);
        self.shared.keeps(&self.lua, 0);
        self.collect(true);
    }

    /// Gives a game's calls a mod's budget, [`BUDGET`], for a test of what work pays.
    #[cfg(test)]
    pub(super) fn limit_budget(&mut self) {
        self.shared.whole = BUDGET;
        self.shared.refill();
    }

    /// Loads the script `text` at `name`, a path from the project's root. Returns the component
    /// type name it declares; see [`Scripts::load`].
    pub(super) fn load(&mut self, world: &mut World, name: &str, text: String) -> Result<String> {
        self.load_compiled(world, name, text, None)
    }

    /// Loads the script `text` at `name` like [`load`](Self::load), from its bytecode if it's
    /// `compiled` already.
    pub(super) fn load_compiled(
        &mut self,
        world: &mut World,
        name: &str,
        text: String,
        compiled: Option<&Compiled>,
    ) -> Result<String> {
        let loaded = self.load_any(world, name, text.clone(), compiled)?;
        loaded.ok_or_else(|| {
            // Taken back out, because a script loaded by its own path is a script.
            self.shared.store.borrow().borrow_mut().remove(name);
            no_component(name)
        })
    }

    /// Loads `text` at `name` as a script, or as a module if its chunk declares no component. It's
    /// compiled unless it's `compiled` already.
    ///
    /// Returns the component type name a script declares, or `None` for a module, which then
    /// stays in the store.
    pub(super) fn load_any(
        &mut self,
        world: &mut World,
        name: &str,
        text: String,
        compiled: Option<&Compiled>,
    ) -> Result<Option<String>> {
        let chunk = self.run_chunk(world, name, &text, None, compiled);
        self.resolve(world);
        // A set point, so that a weak table the chunk keeps holds the same everywhere.
        self.collect(true);
        let Some(chunk) = chunk? else {
            // A mod's file, compiled for its load, is no module: a mod's VM has no `require`, and
            // its load refuses the file. Checked as one, it would compile again.
            if compiled.is_some() {
                return Ok(None);
            }
            self.shared
                .store
                .borrow()
                .borrow_mut()
                .insert(name.to_owned(), text);
            let checked = self.check_module(world, name, false);
            if checked.is_err() {
                self.shared.store.borrow().borrow_mut().remove(name);
            }
            return checked.map(|()| None);
        };
        #[cfg(feature = "dev")]
        self.shared.hooked.loaded(name, chunk.function);
        self.scripts.retain(|loaded| loaded.path != name);
        let at = self
            .scripts
            .partition_point(|loaded| loaded.component < chunk.component);
        let component = chunk.component.clone();
        self.scripts.insert(
            at,
            Loaded {
                path: name.to_owned(),
                text,
                component: chunk.component,
                fields: chunk.fields,
                id: Some(chunk.id),
                on_id: (chunk.on.as_deref()).and_then(|on| world.component_named(on)),
                on: chunk.on,
                tick: chunk.tick,
                added: chunk.added,
                removed: chunk.removed,
                received: chunk.received,
                heard: chunk.heard,
                table: chunk.table,
                #[cfg(not(feature = "dev"))]
                chunk: chunk.function,
                requires: chunk.requires,
                failed: false,
            },
        );
        Ok(Some(component))
    }

    /// Runs the module at `path`, from the store, alone to check it loads; see [`modules::check`].
    pub(super) fn check_module(
        &mut self,
        world: &mut World,
        path: &str,
        unknown: bool,
    ) -> Result<()> {
        let (lua, shared) = (&self.lua, &self.shared);
        let checked = lent(shared, world, || modules::check(lua, shared, path, unknown));
        self.resolve(world);
        self.collect(true);
        checked
    }

    /// Forgets each module this VM ran that is `path`'s or requires it, so they run again.
    pub(super) fn forget(&self, path: &str) {
        let mut modules = self.shared.modules.borrow_mut();
        modules.retain(|module| module.path != path && !module.requires.iter().any(|m| m == path));
    }

    /// Takes the script or module at `path` out of this VM. A script's type stays in the world.
    pub(super) fn unload(&mut self, path: &str) {
        self.scripts.retain(|loaded| loaded.path != path);
        self.forget(path);
        #[cfg(feature = "dev")]
        self.shared.hooked.restore_script(path, None);
    }

    /// Whether a script here requires the module at `path`, directly or not.
    pub(super) fn requires(&self, path: &str) -> bool {
        let mut scripts = self.scripts.iter();
        scripts.any(|loaded| loaded.requires.iter().any(|module| module == path))
    }

    /// Loads again each script that requires the module at `path`, directly or not, in their
    /// components' order. Returns how many there are.
    ///
    /// A script that fails warns why, and runs as it did. One that `saves` names, or that requires
    /// a module it names, doesn't warn, because the text saved for either reloads next.
    pub(super) fn reload_requiring(
        &mut self,
        world: &mut World,
        path: &str,
        saves: &HashSet<String>,
    ) -> usize {
        let mut requiring = 0;
        for at in 0..self.scripts.len() {
            if !self.scripts[at]
                .requires
                .iter()
                .any(|module| module == path)
            {
                continue;
            }
            requiring += 1;
            let loaded = &self.scripts[at];
            let (script, text) = (loaded.path.clone(), loaded.text.clone());
            let next =
                saves.contains(&script) || loaded.requires.iter().any(|it| saves.contains(it));
            if let Err(error) = self.reload_at(world, at, text, false) {
                if next {
                    debug!(
                        script,
                        module = path,
                        "{error:#}; the text saved with the module loads next"
                    );
                    continue;
                }
                gg_core::log_warn!(
                    error,
                    script,
                    module = path,
                    "{error:#}; the script runs as it did"
                );
            }
        }
        requiring
    }

    /// The script loaded at `path`, if there's one.
    pub(super) fn loaded(&self, path: &str) -> Option<usize> {
        self.scripts.iter().position(|loaded| loaded.path == path)
    }

    /// Whether `path` is inside a folder this host loaded, so a script added there loads here.
    pub(super) fn holds(&self, path: &str) -> bool {
        self.folders.iter().any(|folder| {
            folder.is_empty()
                || path
                    .strip_prefix(folder.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// Loads `text`, a script just added at `path` inside one of its folders, between ticks.
    ///
    /// A text that declares no component is a module.
    pub(super) fn add(&mut self, world: &mut World, path: &str, text: String) -> Result<()> {
        match self.load_any(world, path, text, None)? {
            Some(component) => info!(script = path, component, "Script added"),
            None => info!(script = path, "Module added"),
        }
        Ok(())
    }

    /// Warns `script.unanimated`, once, if the scripts started an animation in an earlier pass and
    /// no layer has ever stepped the world's animation, so it stays where it started.
    ///
    /// Checked a pass later, because a layer may step animation after its scripts in a tick.
    fn warn_unanimated(&self, world: &World) {
        let shared = &self.shared;
        let Some(started) = shared.animating.take() else {
            return;
        };
        if shared.unanimated_warned.get() || world.resource::<crate::animation::Stepped>().is_some()
        {
            return;
        }
        shared.unanimated_warned.set(true);
        warn!(
            code = codes::SCRIPT_UNANIMATED.as_str(),
            "a script started {started}, but no layer steps this world's animation \
             (`step_animation` in its tick), so it doesn't move"
        );
    }

    pub(super) fn run(&mut self, world: &mut World) {
        let _zone = gg_core::zone!();
        if self.scripts.is_empty() {
            return;
        }
        match self.resolved {
            // The world's types changed in place, such as when another VM's script reloads. Fields
            // may have moved or gone.
            Some((serial, revision)) if serial == world.serial() => {
                if revision != world.types_revision() {
                    self.resolve(world);
                }
            }
            _ => self.migrate(world),
        }
        // A mod past its deadline in an earlier tick. Its types stay declared, another world's too.
        // What left its components is still taken. Else a server's states would hand it to clients
        // at each correction, whose own copy of the mod would run `removed` again for each.
        if self.shared.off() {
            for id in self.scripts.iter().filter_map(|script| script.id) {
                world.take_gone(id, &mut self.gone);
            }
            return;
        }
        self.warn_unanimated(world);
        if self.scripts.iter().any(|script| script.heard.any()) {
            world.listen();
        }
        let dt = Tick::DT.as_secs_f64();
        let mut list = world.take_list();
        let Self {
            shared,
            scripts,
            lua,
            gone,
            event_order,
            happening_order,
            matched,
            entities,
            ..
        } = self;
        // A mod's calls this tick share one budget, one spawn cap and one deadline.
        shared.capped.set(false);
        shared.refill();
        if let Some(held) = &shared.held {
            held.begin_tick();
        }
        shared.room.start();
        shared.fresh.borrow_mut().clear();
        // Events tell of every entity sent one, with values of any type, so a mod receives them
        // only with `read` of the whole world.
        let receives =
            (shared.held.as_ref()).is_none_or(|held| held.grant.has(&Capability::Read(None)));
        event_order.clear();
        if receives {
            let n_events = world.received_events();
            let needs_index = n_events > 0
                && scripts.iter().any(|s| {
                    s.received.is_some()
                        && s.id
                            .is_some_and(|id| should_index(world.rows_of(id) as usize, n_events))
                });
            if needs_index {
                ensure_room(event_order, n_events);
                ensure_room(matched, n_events);
                for at in 0..n_events {
                    if let Some((entity, ..)) = world.received_event(at) {
                        event_order.push((entity.to_bits(), at));
                    }
                }
                event_order.sort_unstable();
            }
        }
        happening_order.clear();
        {
            let n_happenings = world.happenings();
            let needs_index = n_happenings > 0
                && scripts.iter().any(|s| {
                    s.heard.any()
                        && s.id.is_some_and(|id| {
                            should_index(world.rows_of(id) as usize, n_happenings)
                        })
                });
            if needs_index {
                ensure_room(happening_order, n_happenings);
                ensure_room(matched, n_happenings);
                for at in 0..n_happenings {
                    if let Some(happening) = world.happening(at) {
                        happening_order.push((happening.entity().to_bits(), at));
                    }
                }
                happening_order.sort_unstable();
            }
        }
        lent(shared, world, || {
            // Past its deadline, no other hook of a mod runs.
            'pass: for script in scripts.iter_mut() {
                if shared.off() {
                    break;
                }
                let Some(id) = script.id else {
                    continue;
                };
                if let Some(on) = script.on_id {
                    let mut world = shared.world.borrow_mut();
                    world.list_with(on, &mut list);
                    // A mod's rider takes its default where the world has room, counted before
                    // the copy with the table it moves its entity to. The rest wait for a run that
                    // finds room.
                    let mut full = None;
                    for &entity in &list {
                        if !world.has(entity, id) {
                            let bytes = |world: &World, kept: &mut _| {
                                let table = world.table_bytes_gaining(entity, Some(id));
                                world.component_bytes(kept, id).saturating_add(table)
                            };
                            if let Err(error) = room::adds(shared, &world, bytes) {
                                full = Some((entity, error));
                                break;
                            }
                            let added = world.add_default(entity, &script.component);
                            added.expect("an entity alive is given a component it hasn't");
                            entities::rides(shared, entity, on, id);
                        }
                    }
                    // The rider follows its host both ways: it leaves an entity that lost `on`,
                    // so `removed` runs for it below, and no tick reads a host that isn't there.
                    world.list_with(id, &mut list);
                    for &entity in &list {
                        if !world.has(entity, on) {
                            let taken = world.remove_named(entity, &script.component);
                            taken.expect("an entity alive loses a component it has");
                        }
                    }
                    drop(world);
                    if let Some((entity, error)) = full {
                        failing(
                            shared,
                            &script.path,
                            &mut script.failed,
                            Some(entity),
                            Err(error),
                        );
                    }
                }
                let Loaded {
                    path,
                    tick,
                    added,
                    removed,
                    received,
                    heard,
                    table,
                    failed,
                    ..
                } = script;
                // What left the component, in the order it went. Taken even without a hook, so it
                // doesn't pile up.
                shared.world.borrow_mut().take_gone(id, gone);
                if let Some(removed) = removed {
                    // Where the entity was tells what `read:Transform` does. Asked once something
                    // left, because a mod's asking allocates.
                    let mut placed = None;
                    for (entity, then, slots, position) in gone.iter() {
                        if shared.off() {
                            break 'pass;
                        }
                        let placed = *placed.get_or_insert_with(|| shared.may("Transform").0);
                        let position = placed.then_some(position);
                        // The call pays for its table from its budget, as it's made.
                        calling(shared);
                        let last = {
                            let world = shared.world.borrow();
                            last(lua, table, world.declared(id), then, slots, position)
                        };
                        let ran = last
                            .and_then(|last| removed.call::<()>((handle(entity.to_bits()), last)));
                        failing(shared, path, failed, Some(entity), ran);
                    }
                }
                // The events sent the tick before, read by place: those sent now go to the next.
                // Skip in O(1) when there are no events or no entities with this component; pick
                // binary search over `event_order` when `n_rows < n_events`, else scan directly.
                if receives && let Some(received) = received.as_ref() {
                    let (n_events, n_rows) = {
                        let world = shared.world.borrow();
                        (world.received_events(), world.rows_of(id) as usize)
                    };
                    if n_events > 0 && n_rows > 0 {
                        let paid = match shared.held.as_ref() {
                            Some(_) => {
                                let walked =
                                    super::charge(lua, hooks::passed(n_rows.min(n_events) as u64));
                                let failed_walk = walked.is_err();
                                failing(shared, path, failed, None, walked);
                                !failed_walk
                            }
                            None => true,
                        };
                        if paid {
                            let mut deliver = |at: usize| -> bool {
                                if shared.off() {
                                    return false;
                                }
                                let entity = {
                                    let world = shared.world.borrow();
                                    let Some((entity, ..)) = world.received_event(at) else {
                                        return true;
                                    };
                                    if !world.has(entity, id) || entities::fresh(shared, entity, id)
                                    {
                                        return true;
                                    }
                                    entity
                                };
                                if !start(shared, path, added.as_ref(), failed, entity, id) {
                                    return true;
                                }
                                // The call pays for its event's table from its budget, before it's
                                // made.
                                calling(shared);
                                let event = {
                                    let world = shared.world.borrow();
                                    let sent = world.received_event(at);
                                    let (_, name, event) =
                                        sent.expect("a pass reads the events by place");
                                    events::delivered(lua, name, event)
                                };
                                let ran = event.and_then(|(name, event)| {
                                    received.call::<()>((handle(entity.to_bits()), name, event))
                                });
                                failing(shared, path, failed, Some(entity), ran);
                                true
                            };
                            if should_index(n_rows, n_events) {
                                if event_order.is_empty() {
                                    ensure_room(event_order, n_events);
                                    ensure_room(matched, n_events);
                                    let world = shared.world.borrow();
                                    for at in 0..n_events {
                                        if let Some((entity, ..)) = world.received_event(at) {
                                            event_order.push((entity.to_bits(), at));
                                        }
                                    }
                                    event_order.sort_unstable();
                                }
                                entities.clear();
                                ensure_room(entities, n_rows);
                                {
                                    let world = shared.world.borrow();
                                    let tables = world.tables();
                                    for table_idx in world.non_empty_tables_with(id) {
                                        entities.extend_from_slice(
                                            tables[table_idx as usize].entities(),
                                        );
                                    }
                                }
                                matched.clear();
                                for &entity in entities.iter() {
                                    if entities::fresh(shared, entity, id) {
                                        continue;
                                    }
                                    let target = entity.to_bits();
                                    let pos = event_order.partition_point(|&(b, _)| b < target);
                                    for &(b, at) in &event_order[pos..] {
                                        if b != target {
                                            break;
                                        }
                                        matched.push(at);
                                    }
                                }
                                matched.sort_unstable();
                                for &at in matched.iter() {
                                    if !deliver(at) {
                                        break 'pass;
                                    }
                                }
                            } else {
                                for at in 0..n_events {
                                    if !deliver(at) {
                                        break 'pass;
                                    }
                                }
                            }
                        }
                    }
                }
                // What the factory and colony did the tick before, using the same two-branch index.
                if heard.any() {
                    let (n_happenings, n_rows) = {
                        let world = shared.world.borrow();
                        (world.happenings(), world.rows_of(id) as usize)
                    };
                    if n_happenings > 0 && n_rows > 0 {
                        let paid = match shared.held.as_ref() {
                            Some(_) => {
                                let walked = super::charge(
                                    lua,
                                    hooks::passed(n_rows.min(n_happenings) as u64),
                                );
                                let failed_walk = walked.is_err();
                                failing(shared, path, failed, None, walked);
                                !failed_walk
                            }
                            None => true,
                        };
                        if paid {
                            let mut deliver = |at: usize| -> bool {
                                if shared.off() {
                                    return false;
                                }
                                let Some(happening) = shared.world.borrow().happening(at) else {
                                    return true;
                                };
                                let hook = match happening {
                                    Happening::Crafted { .. } => heard.crafted.as_ref(),
                                    Happening::Arrived { .. } => heard.arrived.as_ref(),
                                    Happening::JobDone { .. } => heard.job_done.as_ref(),
                                };
                                let entity = happening.entity();
                                let Some(hook) = hook.filter(|_| {
                                    let world = shared.world.borrow();
                                    world.has(entity, id) && !entities::fresh(shared, entity, id)
                                }) else {
                                    return true;
                                };
                                if !start(shared, path, added.as_ref(), failed, entity, id) {
                                    return true;
                                }
                                calling(shared);
                                let at_entity = handle(entity.to_bits());
                                let ran = match happening {
                                    Happening::Crafted { .. } => hook.call::<()>(at_entity),
                                    Happening::Arrived { kind, .. } => {
                                        hook.call::<()>((at_entity, kind))
                                    }
                                    Happening::JobDone { worker, .. } => {
                                        hook.call::<()>((at_entity, handle(worker.to_bits())))
                                    }
                                };
                                failing(shared, path, failed, Some(entity), ran);
                                true
                            };
                            if should_index(n_rows, n_happenings) {
                                if happening_order.is_empty() {
                                    ensure_room(happening_order, n_happenings);
                                    ensure_room(matched, n_happenings);
                                    let world = shared.world.borrow();
                                    for at in 0..n_happenings {
                                        if let Some(happening) = world.happening(at) {
                                            happening_order
                                                .push((happening.entity().to_bits(), at));
                                        }
                                    }
                                    happening_order.sort_unstable();
                                }
                                entities.clear();
                                ensure_room(entities, n_rows);
                                {
                                    let world = shared.world.borrow();
                                    let tables = world.tables();
                                    for table_idx in world.non_empty_tables_with(id) {
                                        entities.extend_from_slice(
                                            tables[table_idx as usize].entities(),
                                        );
                                    }
                                }
                                matched.clear();
                                for &entity in entities.iter() {
                                    if entities::fresh(shared, entity, id) {
                                        continue;
                                    }
                                    let target = entity.to_bits();
                                    let pos = happening_order.partition_point(|&(b, _)| b < target);
                                    for &(b, at) in &happening_order[pos..] {
                                        if b != target {
                                            break;
                                        }
                                        matched.push(at);
                                    }
                                }
                                matched.sort_unstable();
                                for &at in matched.iter() {
                                    if !deliver(at) {
                                        break 'pass;
                                    }
                                }
                            } else {
                                for at in 0..n_happenings {
                                    if !deliver(at) {
                                        break 'pass;
                                    }
                                }
                            }
                        }
                    }
                }
                shared.world.borrow().list_with(id, &mut list);
                for &entity in &list {
                    if shared.off() {
                        break 'pass;
                    }
                    // Skips an entity gone or stripped of the component since the list was made, or
                    // given it as the scripts ran (see `entities`).
                    if !shared.world.borrow().has(entity, id) || entities::fresh(shared, entity, id)
                    {
                        continue;
                    }
                    if !start(shared, path, added.as_ref(), failed, entity, id) {
                        continue;
                    }
                    if let Some(tick) = tick {
                        calling(shared);
                        let ran = tick.call::<()>((handle(entity.to_bits()), dt));
                        failing(shared, path, failed, Some(entity), ran);
                    }
                }
            }
        });
        world.keep_list(list);
        if let Some(held) = &self.shared.held {
            held.end_tick(world.now());
            held.ticked();
        }
        self.collect(false);
    }

    /// Reloads the script at `path` with `text`, or makes it a module; see [`Hosts::reload`].
    /// Unchanged text changes nothing.
    pub(super) fn reload(&mut self, world: &mut World, path: &str, text: String) -> Result<()> {
        let at = self.loaded(path).expect("the script at `path` has loaded");
        if self.scripts[at].text == text {
            return Ok(());
        }
        self.reload_at(world, at, text, true)
    }

    /// Reloads the script `at` with `text`, changed or not, as [`reload`](Self::reload) does. Only
    /// a text just `saved` makes it a module.
    fn reload_at(&mut self, world: &mut World, at: usize, text: String, saved: bool) -> Result<()> {
        let path = self.scripts[at].path.clone();
        let path = &*path;
        let declared = self.scripts[at].component.clone();
        let chunk = self.run_chunk(world, path, &text, Some(&declared), None);
        // Handles found again, as the chunk ran, and the fields as they are now.
        self.resolve(world);
        self.collect(true);
        let Some(chunk) = chunk? else {
            // A layer that loads it by its own path takes only a script.
            return match saved && self.holds(path) {
                true => self.turn_module(world, path, text),
                false => Err(no_component(path)),
            };
        };
        #[cfg(feature = "dev")]
        self.shared.hooked.loaded(path, chunk.function);
        let loaded = &mut self.scripts[at];
        loaded.text = text;
        loaded.fields = chunk.fields;
        loaded.id = Some(chunk.id);
        loaded.on_id = (chunk.on.as_deref()).and_then(|on| world.component_named(on));
        loaded.on = chunk.on;
        loaded.tick = chunk.tick;
        loaded.added = chunk.added;
        loaded.removed = chunk.removed;
        loaded.received = chunk.received;
        loaded.heard = chunk.heard;
        loaded.table = chunk.table;
        #[cfg(not(feature = "dev"))]
        {
            loaded.chunk = chunk.function;
        }
        loaded.requires = chunk.requires;
        loaded.failed = false;
        info!(
            code = gg_core::codes::SCRIPT_RELOADED.as_str(),
            script = path,
            "Script reloaded"
        );
        Ok(())
    }

    /// Makes the script at `path` the module its `text` is now. If it fails as one, the script stays
    /// as it was. Its type stays in the world, as a script's [taken out](Self::unload) does.
    fn turn_module(&mut self, world: &mut World, path: &str, text: String) -> Result<()> {
        let store = self.shared.store.borrow().clone();
        store.borrow_mut().insert(path.to_owned(), text);
        if let Err(error) = self.check_module(world, path, false) {
            store.borrow_mut().remove(path);
            return Err(error);
        }
        self.scripts.retain(|loaded| loaded.path != path);
        info!(
            script = path,
            "The script is a module now, because it declares no component: the entities that have \
             its component keep it, without its hooks"
        );
        Ok(())
    }

    /// Redeclares each type the scripts declare in `world` whose fields differ from the scripts',
    /// like a reload does, and declares each type `world` lacks. Then [`resolve`](Self::resolve)s.
    ///
    /// Such a world is one from before a reload, or from before a script was added.
    pub(super) fn migrate(&mut self, world: &mut World) {
        for script in &self.scripts {
            let held = self.shared.held.as_ref();
            let Some(id) = world.component_named(&script.component) else {
                let (path, fields) = (&script.path, script.fields.clone());
                if let Err(error) = world.declare(&script.component, &doc(held, path), fields) {
                    gg_core::log_warn!(error, script = path, "{error:#}");
                }
                continue;
            };
            // A Rust type has the name, and the script doesn't run for it.
            if world
                .declared(id)
                .is_none_or(|known| known.declares(&script.fields))
            {
                continue;
            }
            let (path, component) = (&script.path, &script.component);
            let fields = script.fields.clone();
            if let Err(error) = redeclare(world, held, path, id, component, fields, false) {
                gg_core::log_warn!(error, script = path, "{error:#}");
            }
        }
        self.resolve(world);
    }

    /// Runs the chunk of the script `text` at `path`.
    ///
    /// The chunk may declare its component in `world`, or declare it again with other fields. On a
    /// reload, `before` is the component it declared before. The text is compiled unless it's
    /// `ready`. Returns `None` for a chunk that ran and declared no component, as a module's. On a
    /// reload, one that returned nothing fails, because a module returns what scripts share: its
    /// file may be read as it's written.
    fn run_chunk(
        &mut self,
        world: &mut World,
        path: &str,
        text: &str,
        before: Option<&str>,
        ready: Option<&Compiled>,
    ) -> Result<Option<Chunk>> {
        let _zone = gg_core::zone!();
        let fresh;
        let Compiled { bytecode, held } = match ready {
            Some(ready) => ready,
            None => {
                fresh = compiled(path, text)?;
                &fresh
            }
        };
        let env = environment(&self.lua).map_err(|error| bad(path, &error))?;
        *self.shared.loading.borrow_mut() = Some(Loading::new(path, before));
        // Names given before, such as those a reload renamed, go, so they don't fill the VM's.
        self.shared.names.borrow_mut().clear();
        self.shared.names_full.set(false);
        let (lua, shared) = (&self.lua, &self.shared);
        let ran = lent(shared, world, || {
            // Only the engine's compiler's bytecode, from the text, is accepted.
            let chunk = lua.load(&bytecode[..]).set_name(format!("={path}"));
            let chunk = chunk
                .set_mode(ChunkMode::Binary)
                .set_environment(env.clone());
            let function = chunk.into_function()?;
            // A mod's chunks share the budget its host started with, as its load's control stage.
            calling(shared);
            let returned = function.call::<Lua_>(())?;
            Ok((function, returned))
        });
        let loading = self.shared.loading.borrow_mut().take();
        let loading = loading.expect("the script's loading is kept until it's run");
        let (function, returned) = match ran {
            Ok(ran) => ran,
            Err(error) => return Err(loading.refused.unwrap_or_else(|| bad(path, &error))),
        };
        let Some(Declaring {
            id,
            component,
            table,
            fields,
            changed,
            on,
        }) = loading.declared
        else {
            return match before.is_some() && returned.is_nil() {
                true => Err(no_component(path)),
                false => Ok(None),
            };
        };
        let mut requires = loading.required;
        requires.sort();
        requires.dedup();
        let taken = (self.scripts.iter())
            .find(|loaded| loaded.component == component && loaded.path != path);
        if let Some(other) = taken {
            return Err(Error::new(
                gg_world::codes::REFLECT_NAME_TAKEN,
                format!(
                    "{path} declares `{component}`, which {} declares",
                    other.path
                ),
            )
            .with_about(About::default().path(path).component(&*component)));
        }
        let Lua_::Table(returned) = returned else {
            return Err(returns(path, &component));
        };
        // Compared by identity, because `equals` would call the tables' `__eq`. That is the
        // script's code, called outside any call into the script.
        if !ptr::eq(returned.to_pointer(), table.to_pointer()) {
            return Err(returns(path, &component));
        }
        let hook = |name: &str| match table.raw_get::<Lua_>(name) {
            Ok(Lua_::Function(hook)) => Ok(Some(hook)),
            Ok(Lua_::Nil) => Ok(None),
            Ok(other) => Err(Error::new(
                codes::SCRIPT_BAD,
                format!(
                    "{path}: `{component}.{name}` is a {}, where it's a function or nil",
                    other.type_name()
                ),
            )),
            Err(error) => Err(bad(path, &error)),
        };
        let (tick, added) = (hook("tick")?, hook("added")?);
        let (removed, received) = (hook("removed")?, hook("received")?);
        // A mod hears only of what it may read; asked once, as the chunk loads, because a mod's
        // asking allocates.
        let reads = |component: &str| self.shared.may(component).0;
        let heard = Heard {
            crafted: hook("crafted")?.filter(|_| reads("Machine")),
            arrived: hook("arrived")?.filter(|_| reads("Belt")),
            job_done: hook("job_done")?.filter(|_| reads("Job")),
        };
        settle(
            &self.lua,
            &self.shared,
            path,
            held,
            [Lua_::Table(env), Lua_::Table(table.clone())],
        )?;
        if changed {
            let held = self.shared.held.as_ref();
            redeclare(world, held, path, id, &component, fields.clone(), true)?;
        }
        Ok(Some(Chunk {
            component,
            fields,
            id,
            on,
            tick,
            added,
            removed,
            received,
            heard,
            table,
            function,
            requires,
        }))
    }

    /// Finds again by name in `world` the component types the handles and scripts name, and the
    /// handles' fields.
    ///
    /// Another world, restored or loaded, may give other ids. A redeclared type may give other
    /// field places.
    fn resolve(&mut self, world: &World) {
        for field in self.shared.fields.get_mut().values_mut() {
            let found = world.component_named(&field.component).and_then(|id| {
                let mut fields = world.fields_of(id).iter();
                let at = fields.position(|found| {
                    *found.name == *field.name
                        && Field::of_in(&found.ty, world.types()) == Some(field.ty)
                })?;
                Some((id, at))
            });
            field.id = found.map(|(id, _)| id);
            if let Some((_, at)) = found {
                field.index = u32::try_from(at).expect("fewer than 2^32 fields");
            }
        }
        for script in &mut self.scripts {
            script.id = world
                .component_named(&script.component)
                .filter(|&id| world.declared(id).is_some());
            script.on_id = (script.on.as_deref()).and_then(|on| world.component_named(on));
        }
        self.resolved = Some((world.serial(), world.types_revision()));
    }

    /// Starts a multi-file batch whose scripts will declare `will_declare`, allowing mutual
    /// `gg.component` and `{ on = ... }` references among them to resolve in [`Self::finish_batch`].
    pub(super) fn begin_batch(&self, will_declare: HashSet<String>) {
        *self.shared.batch.borrow_mut() = Some(Batch {
            will_declare,
            components: Vec::new(),
            riders: Vec::new(),
        });
    }

    /// Aborts any active multi-file batch without resolving deferred handles.
    pub(super) fn clear_batch(&self) {
        self.shared.batch.borrow_mut().take();
    }

    /// Resolves any deferred `gg.component` tables and `{ on = ... }` riders after a batch loads.
    pub(super) fn finish_batch(&mut self, world: &mut World) -> Result<()> {
        let Some(batch) = self.shared.batch.borrow_mut().take() else {
            return Ok(());
        };
        for (script_path, declared, ridden) in batch.riders {
            if world.component_named(&ridden).is_none() {
                let path_shown = crate::reflect::shown(&script_path);
                let what = format!(
                    "{path_shown}: `{}` rides on `{}`, which isn't another type",
                    super::shown(declared.as_bytes()),
                    super::shown(ridden.as_bytes()),
                );
                return Err(Error::new(codes::SCRIPT_BAD, what)
                    .with_about(About::default().path(script_path)));
            }
        }
        if !batch.components.is_empty() {
            let (lua, shared) = (&self.lua, &self.shared);
            let resolved = lent(shared, world, || -> Result<()> {
                calling(shared);
                for (script_path, name, table) in batch.components {
                    let world_ref = shared.world.borrow();
                    let Some(id) = world_ref.component_named(&name) else {
                        let err = match unknown_type(lua, &world_ref, &name) {
                            Ok(err) | Err(err) => err,
                        };
                        return Err(bad(&script_path, &err));
                    };
                    let fields = (world_ref.fields_of(id).iter())
                        .map(|field| (&field.name, field.ty.clone()));
                    table.set_readonly(false);
                    let filled = fill_handles(
                        lua,
                        shared,
                        &table,
                        &name,
                        id,
                        fields,
                        Some(world_ref.types()),
                    );
                    table.set_readonly(true);
                    filled.map_err(|error| bad(&script_path, &error))?;
                }
                Ok(())
            });
            resolved?;
            self.resolve(world);
            self.collect(true);
        } else {
            self.resolve(world);
        }
        Ok(())
    }

    /// Resolves deferred `gg.component` tables and `{ on = ... }` riders after [`Hosts::take`],
    /// warning and restoring any individual script whose deferred target failed to materialize, and
    /// returning any module paths whose deferred target failed.
    pub(super) fn finish_take_batch(
        &mut self,
        world: &mut World,
        prev_scripts: &[Loaded],
        #[cfg(feature = "dev")] prev_chunks: &[(String, Function)],
    ) -> Vec<String> {
        let Some(batch) = self.shared.batch.borrow_mut().take() else {
            return Vec::new();
        };
        fn record_fail(failed: &mut Vec<(String, Error)>, path: String, err: Error) {
            if !failed.iter().any(|(seen, _)| *seen == path) {
                failed.push((path, err));
            }
        }
        let mut failed: Vec<(String, Error)> = Vec::new();
        for (script_path, declared, ridden) in batch.riders {
            if world.component_named(&ridden).is_none() {
                let path_shown = crate::reflect::shown(&script_path);
                let what = format!(
                    "{path_shown}: `{}` rides on `{}`, which isn't another type",
                    super::shown(declared.as_bytes()),
                    super::shown(ridden.as_bytes()),
                );
                let err = Error::new(codes::SCRIPT_BAD, what)
                    .with_about(About::default().path(script_path.clone()));
                record_fail(&mut failed, script_path, err);
            }
        }
        if !batch.components.is_empty() {
            let (lua, shared) = (&self.lua, &self.shared);
            lent(shared, world, || {
                calling(shared);
                for (script_path, name, table) in batch.components {
                    if failed.iter().any(|(seen, _)| *seen == script_path) {
                        continue;
                    }
                    let world_ref = shared.world.borrow();
                    let Some(id) = world_ref.component_named(&name) else {
                        let err = match unknown_type(lua, &world_ref, &name) {
                            Ok(err) | Err(err) => err,
                        };
                        record_fail(&mut failed, script_path.clone(), bad(&script_path, &err));
                        continue;
                    };
                    let fields = (world_ref.fields_of(id).iter())
                        .map(|field| (&field.name, field.ty.clone()));
                    table.set_readonly(false);
                    let filled = fill_handles(
                        lua,
                        shared,
                        &table,
                        &name,
                        id,
                        fields,
                        Some(world_ref.types()),
                    );
                    table.set_readonly(true);
                    if let Err(error) = filled {
                        record_fail(&mut failed, script_path.clone(), bad(&script_path, &error));
                    }
                }
            });
        }
        let mut failed_modules = Vec::new();
        if !failed.is_empty() {
            let mut scripts_changed = false;
            for (path, error) in failed {
                let is_script = self.scripts.iter().any(|loaded| loaded.path == path)
                    || prev_scripts.iter().any(|loaded| loaded.path == path);
                let then = if is_script {
                    "the script runs as it did"
                } else {
                    "the module, and the scripts that require it, run as they did"
                };
                gg_core::log_warn!(error, script = path, "{error:#}; {then}");
                if is_script {
                    scripts_changed = true;
                    self.restore_script_entry(
                        &path,
                        prev_scripts,
                        #[cfg(feature = "dev")]
                        prev_chunks,
                    );
                } else {
                    failed_modules.push(path);
                }
            }
            if scripts_changed {
                self.migrate(world);
            } else {
                self.resolve(world);
            }
        } else {
            self.resolve(world);
        }
        self.collect(true);
        failed_modules
    }

    /// Restores any scripts requiring newly-added `module` back to `prev_scripts` when `module`
    /// fails deferred batch resolution and had no prior version in the store.
    pub(super) fn rollback_requiring_removed_module(
        &mut self,
        world: &mut World,
        module: &str,
        prev_scripts: &[Loaded],
        #[cfg(feature = "dev")] prev_chunks: &[(String, Function)],
    ) {
        let affected: Vec<String> = self
            .scripts
            .iter()
            .filter(|loaded| loaded.requires.iter().any(|m| m == module))
            .map(|loaded| loaded.path.clone())
            .collect();
        if affected.is_empty() {
            return;
        }
        for path in affected {
            self.restore_script_entry(
                &path,
                prev_scripts,
                #[cfg(feature = "dev")]
                prev_chunks,
            );
        }
        self.migrate(world);
        self.collect(true);
    }

    fn restore_script_entry(
        &mut self,
        path: &str,
        prev_scripts: &[Loaded],
        #[cfg(feature = "dev")] prev_chunks: &[(String, Function)],
    ) {
        self.scripts.retain(|loaded| loaded.path != path);
        if let Some(prev) = prev_scripts.iter().find(|loaded| loaded.path == path) {
            let at = self
                .scripts
                .partition_point(|loaded| loaded.component < prev.component);
            self.scripts.insert(at, prev.clone());
        }
        #[cfg(feature = "dev")]
        {
            let prev_chunk = prev_chunks
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, chunk)| chunk.clone());
            self.shared.hooked.restore_script(path, prev_chunk);
        }
    }
}

/// Whether building a sorted entity index pays off over a linear scan of `items`.
///
/// Sorting and binary-searching costs more per item than a direct `world.has` lookup, so only
/// switch once `items` reaches at least twice the script's row count.
fn should_index(rows: usize, items: usize) -> bool {
    rows > 0 && rows.saturating_mul(2) <= items
}

/// Grows `buf` geometrically with headroom (at least 512 slots on first use) so phase-alignment
/// spikes in steady-state ticks do not trigger reallocations.
fn ensure_room<T>(buf: &mut Vec<T>, needed: usize) {
    if buf.capacity() < needed {
        let target = needed
            .saturating_mul(2)
            .max(512)
            .checked_next_power_of_two()
            .unwrap_or(needed);
        buf.reserve(target.saturating_sub(buf.len()));
    }
}

/// A script's or module's own globals, falling back to the VM's, like Luau's sandbox gives each
/// thread.
///
/// The table is safe-env, so the compiler's imports and builtins go fast. The VM's read-only
/// globals keep that true.
pub(super) fn environment(lua: &Lua) -> mlua::Result<Table> {
    let env = lua.create_table()?;
    let meta = lua.create_table()?;
    meta.raw_set("__index", lua.globals())?;
    meta.set_readonly(true);
    env.set_metatable(Some(meta))?;
    env.set_safeenv(true);
    Ok(env)
}

/// Puts libm's functions in place of those of `math` whose precision is the platform's, except
/// `pow`.
pub(super) fn exact_math(lua: &Lua, math: &Table) -> mlua::Result<()> {
    type Unary = fn(f64) -> f64;
    let unary: [(&str, Unary); 11] = [
        ("sin", libm::sin),
        ("cos", libm::cos),
        ("tan", libm::tan),
        ("asin", libm::asin),
        ("acos", libm::acos),
        ("atan", libm::atan),
        ("sinh", libm::sinh),
        ("cosh", libm::cosh),
        ("tanh", libm::tanh),
        ("exp", libm::exp),
        ("log10", libm::log10),
    ];
    for (name, f) in unary {
        math.raw_set(name, hooks::function(lua, move |_, x: f64| Ok(f(x)))?)?;
    }
    let atan2 = hooks::function(lua, |_, (y, x): (f64, f64)| Ok(libm::atan2(y, x)))?;
    math.raw_set("atan2", atan2)?;
    // Luau's `log` on libm; bases 2 and 10 use their own functions.
    let log = hooks::function(lua, |_, (x, base): (f64, Option<f64>)| {
        Ok(match base {
            None => libm::log(x),
            Some(2.0) => libm::log2(x),
            Some(10.0) => libm::log10(x),
            Some(base) => libm::log(x) / libm::log(base),
        })
    })?;
    math.raw_set("log", log)?;
    Ok(())
}

/// Starts `entity`'s component `id` for its script, running `added` if the script hasn't come to
/// it before. Returns whether the entity still has the component, and the scripts aren't a mod's
/// that `added` ran past its deadline.
fn start(
    shared: &Shared,
    path: &str,
    added: Option<&Function>,
    failed: &mut bool,
    entity: Entity,
    id: ComponentId,
) -> bool {
    if shared.world.borrow_mut().start(entity, id)
        && let Some(added) = added
    {
        calling(shared);
        let ran = added.call::<()>(handle(entity.to_bits()));
        failing(shared, path, failed, Some(entity), ran);
        return !shared.off() && shared.world.borrow().has(entity, id);
    }
    true
}

/// Readies a call into a script: a game's call gets its own budget.
pub(super) fn calling(shared: &Shared) {
    if shared.held.is_none() {
        shared.refill();
    }
    #[cfg(feature = "dev")]
    shared.hooked.call();
}

/// Warns `script.error` for a call into the script at `path` that failed for `entity`, once until
/// the script reloads (`failed`). Work for none, such as a mod's walk of the tick's events, fails
/// for no entity.
fn failing(
    shared: &Shared,
    path: &str,
    failed: &mut bool,
    entity: Option<Entity>,
    ran: mlua::Result<()>,
) {
    let Err(error) = ran else {
        return;
    };
    if mem::replace(failed, true) {
        return;
    }
    let world = shared.world.borrow();
    let entity = entity
        .and_then(|entity| world.id(entity))
        .map(|id| id.to_string());
    // The engine's own error code, such as for a despawned entity reached, as the script got it.
    let text = error.to_string();
    let cause = super::code_in(&text);
    let then = match shared.off() {
        true => "the mod is off for the rest of the run",
        false => "it runs on, for this entity and others, as it does",
    };
    warn!(
        code = codes::SCRIPT_ERROR.as_str(),
        script = path,
        entity,
        cause,
        "{error}; {then}"
    );
}

/// A `removed` hook's `last`: the component's fields as they were (`then`'s, of `slots`) by their
/// handles in `table`, and `position`, where its entity was in the world.
///
/// It leaves out a field the type no longer has (`now`) by that name and kind, because a reload
/// dropped or changed it. It leaves out `position` where it's `None`: for a mod without
/// `read:Transform`.
///
/// It pays first from the call's budget, by what `then` and `now` hold, so every peer pays alike:
/// each value and the table, and its strings' bytes, as the engine's values cost
/// ([`hooks::made_values`]); and each field, and its name, which it reads a handle by. Where the
/// type changed since, it pays too for finding each field among `now`'s, sorted by name: the
/// comparisons, and the names' bytes they may compare ([`hooks::names_sorted`],
/// [`hooks::names_searched`]).
fn last(
    lua: &Lua,
    table: &Table,
    now: Option<&Declared>,
    then: &Declared,
    slots: &[Slot],
    position: Option<DVec3>,
) -> mlua::Result<Table> {
    let text = (slots.iter())
        .map(|slot| match slot {
            Slot::Text(text) => text.len() as u64,
            _ => 0,
        })
        .sum::<u64>();
    let names = (then.fields.iter())
        .map(|(name, _)| name.len() as u64)
        .sum::<u64>();
    let fields = then.fields.len() as u64;
    let values = slots.len() as u64 + 2;
    super::charge(
        lua,
        hooks::made_values(values, text).saturating_add(hooks::made_fields(fields, names)),
    )?;
    let now = now.map_or(&[][..], |now| &now.fields[..]);
    // Alike but for a reload, which changed the type since.
    let sorted = match ptr::eq(now, &*then.fields) || *now == *then.fields {
        true => None,
        false => {
            let held = now.len() as u64;
            let sought = (held + fields).saturating_mul(hooks::log2_up(held).max(1));
            super::charge(lua, hooks::made_fields(sought, 0))?;
            // A name sorted or sought compares at most its own bytes with each name it meets.
            let held_names = now.iter().map(|(name, _)| name.len() as u64).sum::<u64>();
            let compared = hooks::names_sorted(held, held_names);
            super::charge(
                lua,
                compared.saturating_add(hooks::names_searched(held, names)),
            )?;
            let mut sorted: Vec<&(Ident, Kind)> = now.iter().collect();
            let less = |a: &&(Ident, Kind), b: &&(Ident, Kind)| a.0 < b.0;
            hooks::merge_sorted(&mut sorted, &mut Vec::new(), less);
            Some(sorted)
        }
    };
    let last = lua.create_table_with_capacity(0, slots.len() + 1)?;
    for ((name, kind), slot) in then.fields.iter().zip(slots) {
        let kept = sorted.as_ref().is_none_or(|sorted| {
            let at = sorted.binary_search_by(|(field, _)| field.cmp(name));
            at.is_ok_and(|at| sorted[at].1 == *kind)
        });
        let key = table.raw_get::<Lua_>(&**name)?;
        let (true, Lua_::LightUserData(key)) = (kept, key) else {
            continue;
        };
        let value = match slot {
            Slot::Text(text) => Lua_::String(lua.create_string(text)?),
            &Slot::Bool(b) => Lua_::Boolean(b),
            &Slot::Number(x) => Lua_::Number(x),
            &Slot::Vector(v) => Lua_::Vector(vector3_of(v)),
            &Slot::Entity(entity) => entity.map_or(Lua_::Nil, |entity| {
                Lua_::LightUserData(handle(entity.to_bits()))
            }),
        };
        last.raw_set(key, value)?;
    }
    if let Some(position) = position {
        last.raw_set("position", Lua_::Vector(vector3_of(position.as_vec3())))?;
    }
    Ok(last)
}

/// Freezes what a script's or module's chunk keeps once it has run; see [`Scripts`].
///
/// It freezes every table reachable from `kept`, those included: a script's globals and its
/// component's table, or a module's globals and what its chunk returned. Tables are reached
/// through keys, values, metatables and function upvalues.
///
/// `path` is the chunk's. `held` says where a closure of each of the chunk's functions keeps state,
/// as [`Compiled`] has it. For a module's function, the module that `shared` ran at that path says.
/// It ran the text the function is of, because a reload or restore that changes a module's text
/// first forgets the module and those that require it ([`Host::forget`]).
///
/// Fails with:
///
/// - `script.state` if they reach a coroutine, a buffer, a `string.gmatch` iterator, or a Lua
///   function that assigns a local it holds, or makes a function that does. Such a local outlives
///   the call that made it.
/// - `script.vm` if they reach a Lua function of a chunk that is neither `path`'s nor a module's
///   that `shared` ran. That is the engine's bug, because no chunk can reach another script's
///   functions while it loads. Each chunk has its own globals, the VM's globals are frozen, and
///   `gg` returns only Rust functions and fresh tables.
pub(super) fn settle<const N: usize>(
    lua: &Lua,
    shared: &Shared,
    path: &str,
    held: &[Option<Assigned>],
    kept: [Lua_; N],
) -> Result<()> {
    let state = |kept: &str| {
        Error::new(
            codes::SCRIPT_STATE,
            format!(
                "{path}: its chunk keeps a {kept}, whose state no snapshot, reload or peer joining \
                 keeps: keep it in a component's fields"
            ),
        )
        .with_about(About::default().path(path))
    };
    // Of Luau's libraries' closures, only `string.gmatch`'s iterator changes what it holds: the
    // place it has matched to. Every one of them is of the same C function. `coroutine.wrap`'s
    // holds a coroutine. The sandbox's globals reach the libraries through `__index`, a table.
    let iterator = (|| {
        let string: Table = lua.globals().get("string")?;
        let gmatch: Function = string.raw_get("gmatch")?;
        hooks::code(lua, &gmatch.call::<Function>(("", ""))?)
    })();
    let iterator = iterator.map_err(|error| bad(path, &error))?;
    let mut seen = HashSet::new();
    let mut left = Vec::from(kept);
    while let Some(value) = left.pop() {
        match value {
            Lua_::Table(table) => {
                if !seen.insert(table.to_pointer()) {
                    continue;
                }
                left.extend(table.metatable().map(Lua_::Table));
                let pairs = table.for_each::<Lua_, Lua_>(|key, value| {
                    left.extend([key, value]);
                    Ok(())
                });
                pairs.map_err(|error| bad(path, &error))?;
                table.set_readonly(true);
            }
            Lua_::Function(function) => {
                if !seen.insert(function.to_pointer()) {
                    continue;
                }
                let code = hooks::code(lua, &function).map_err(|error| bad(path, &error))?;
                if code == iterator {
                    return Err(state("`string.gmatch` iterator"));
                }
                if let Code::Lua { chunk, at } = code {
                    let assigned = match chunk == path {
                        true => held.get(at).cloned().flatten(),
                        false => {
                            let modules = shared.modules.borrow();
                            let module = modules.iter().find(|module| module.path == chunk);
                            let Some(module) = module else {
                                let what = format!(
                                    "{path}: its chunk keeps a function of {chunk}, a chunk the \
                                     engine didn't run in this VM"
                                );
                                return Err(Error::new(codes::SCRIPT_VM, what));
                            };
                            module.held.get(at).cloned().flatten()
                        }
                    };
                    if let Some(Assigned { line, local }) = assigned {
                        return Err(Error::new(
                            codes::SCRIPT_STATE,
                            format!(
                                "{chunk}:{line}: a function assigns `{local}`, a local held by a \
                                 function that {path}'s chunk keeps, whose value no snapshot, \
                                 reload or peer joining keeps: keep it in a component's fields"
                            ),
                        ));
                    }
                }
                let upvalues = hooks::upvalues(lua, &function);
                left.extend(upvalues.map_err(|error| bad(path, &error))?);
            }
            Lua_::Thread(_) => return Err(state("coroutine")),
            Lua_::Buffer(_) => return Err(state("buffer")),
            _ => {}
        }
    }
    Ok(())
}

/// Runs `f` with `world` lent to the functions Luau calls, in place of `shared`'s world.
///
/// `world` is taken back after, even when a panic unwinds. Each lend is a pass: a tick's scripts,
/// a chunk, or a stage of a mod's load. `gg.find` and `gg.each` charge as if their caches lasted
/// one pass, and a mod's `gg.find_path` refreshes the navmesh once a pass: each starts the pass
/// afresh, so every peer runs and pays alike.
pub(super) fn lent<R>(shared: &Shared, world: &mut World, f: impl FnOnce() -> R) -> R {
    struct Back<'a> {
        world: &'a mut World,
        shared: &'a Shared,
    }
    impl Drop for Back<'_> {
        fn drop(&mut self) {
            mem::swap(self.world, &mut self.shared.world.borrow_mut());
        }
    }
    mem::swap(world, &mut shared.world.borrow_mut());
    let _back = Back { world, shared };
    // A pass: what calls charge as if it lasted only the pass starts afresh.
    shared.navigated.set(false);
    shared.capped.set(false);
    shared.terrain_makers.borrow_mut().clear();
    shared.index.borrow_mut().pass();
    SHARED.set(shared, f)
}

/// The `script.bad` error for the script at `path` failing with the error Luau gives.
pub(super) fn bad(path: &str, error: &mlua::Error) -> Error {
    Error::new(codes::SCRIPT_BAD, format!("{path}: {error}"))
        .with_about(About::default().path(path))
}

/// The `script.bad` error for the script at `path` declaring no component.
fn no_component(path: &str) -> Error {
    Error::new(
        codes::SCRIPT_BAD,
        format!(
            "{path} declares no component, which a script does with `gg.declare`; a module, which \
             declares none, loads as a script requires it, or from a folder of scripts"
        ),
    )
    .with_about(About::default().path(path))
}

/// The `script.bad` error for the script at `path` not returning the component it declared.
fn returns(path: &str, component: &str) -> Error {
    Error::new(
        codes::SCRIPT_BAD,
        format!("{path} returns other than `{component}`, as `gg.declare` returns it, as it ends"),
    )
    .with_about(About::default().path(path).component(component))
}

/// The doc of the component type the script at `path` declares. A mod's doc (`held`) names the
/// mod.
///
/// gg-api's `luau::definitions` tells a game's script's type by how this doc starts.
pub(super) fn doc(held: Option<&Held>, path: &str) -> String {
    match held {
        Some(held) => format!("Declared by mod `{}`'s `{path}`.", held.name),
        None => format!("Declared by `{path}`."),
    }
}

/// Declares `component` (type `id`, from the script at `path`) again with `fields`; see
/// [`Scripts`].
///
/// Logs fields added and dropped, at `info` for a `reload` and at `debug` for another world's
/// migration, which follows a reload that told them. Warns `script.field_reset` of kinds changed.
///
/// Fails like [`World::redeclare`] does, changing nothing.
fn redeclare(
    world: &mut World,
    held: Option<&Held>,
    path: &str,
    id: ComponentId,
    component: &str,
    fields: Vec<(Ident, Kind, Value)>,
    reload: bool,
) -> Result<()> {
    let known = world.declared(id).expect("a type a script declared");
    let kind = |name: &Ident| {
        let mut known = known.fields.iter();
        known.find_map(|(field, kind)| (field == name).then_some(*kind))
    };
    let added = fields.iter().filter(|(name, ..)| kind(name).is_none());
    let added = list(added.map(|(name, ..)| name));
    let dropped = (known.fields.iter()).filter(|(name, _)| !fields.iter().any(|(f, ..)| f == name));
    let dropped = list(dropped.map(|(name, _)| name));
    let reset: Vec<&Ident> = (fields.iter())
        .filter(|(name, of, _)| kind(name).is_some_and(|kind| kind != *of))
        .map(|(name, ..)| name)
        .collect();
    let reset = (!reset.is_empty()).then(|| list(reset));
    world.redeclare(id, &doc(held, path), fields)?;
    if reload {
        info!(
            script = path,
            component,
            added,
            dropped,
            "Each `{component}` holds its fields as the script declares them now"
        );
    } else {
        debug!(
            script = path,
            component,
            added,
            dropped,
            "Each `{component}` holds its fields as the script declares them now"
        );
    }
    if let Some(reset) = reset {
        warn!(
            code = codes::SCRIPT_FIELD_RESET.as_str(),
            script = path,
            component,
            "`{component}`'s {reset} hold another kind now: each `{component}` has them at their \
             defaults"
        );
    }
    Ok(())
}
