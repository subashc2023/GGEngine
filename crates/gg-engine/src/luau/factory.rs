//! Scripts' side of factories and colonies (docs/LUAU.md's Factories and colonies): lines' items,
//! sleeping, jobs, hauls and needs.
//!
//! Networks' sums and jobs' and machines' fields are fields, which handles reach. These calls reach
//! what fields don't: a line's items, sleep, a job's tile, posting and cancelling jobs and hauls,
//! and needs by name. Each needs `read` or `write` of the type it reaches, as a field would, and none
//! allocates unless it spawns or fails. A mod's item, sleep and job count against the world's room
//! before they're made ([`room`]), and a job counts against the tick's spawns.

use mlua::{Lua, LuaString, Table, Value as Lua_};

use super::entities::{argument, entity_arg, ticking};
use super::fields::handle;
use super::{Shared, fail, hooks, room, shared, ungranted};
use crate::codes;
use crate::ecs::{ENTITY_BYTES, Measured};
use crate::{
    Asleep, Belt, Entity, Haul, Job, Needs, Stock, TileWorld, Transform, World, WorldSleep,
};

/// Adds this module's functions to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("belt_front", super::hooks::function(lua, belt_front)?)?;
    gg.raw_set("belt_count", super::hooks::function(lua, belt_count)?)?;
    gg.raw_set("belt_insert", super::hooks::function(lua, belt_insert)?)?;
    gg.raw_set("belt_take", super::hooks::function(lua, belt_take)?)?;
    gg.raw_set("sleep", super::hooks::function(lua, sleep)?)?;
    gg.raw_set("wake", super::hooks::function(lua, wake)?)?;
    gg.raw_set("post_job", super::hooks::function(lua, post_job)?)?;
    gg.raw_set("post_haul", super::hooks::function(lua, post_haul)?)?;
    gg.raw_set("cancel_job", super::hooks::function(lua, cancel_job)?)?;
    gg.raw_set("job_at", super::hooks::function(lua, job_at)?)?;
    gg.raw_set("need", super::hooks::function(lua, need)?)?;
    gg.raw_set("set_need", super::hooks::function(lua, set_need)?)
}

/// Fails with `mod.ungranted` unless the scripts may read `component` (`writes` false) or write it
/// (`writes` true), for `what`. Asking allocates only to fail.
fn may(shared: &Shared, component: &str, writes: bool, what: &str) -> mlua::Result<()> {
    let (reads, writes_it) = shared.may(component);
    if (writes && writes_it) || (!writes && reads) {
        return Ok(());
    }
    let capability = format!("{}:{component}", if writes { "write" } else { "read" });
    Err(fail(codes::MOD_UNGRANTED, ungranted(&capability, what)))
}

/// A whole number from 0 to `most`, argument `what`.
fn whole(what: &str, value: &Lua_, most: f64) -> mlua::Result<f64> {
    let number = match *value {
        Lua_::Integer(n) => n as f64,
        Lua_::Number(x) => x,
        _ => f64::NAN,
    };
    if (0.0..=most).contains(&number) && number.fract() == 0.0 {
        Ok(number)
    } else {
        let expected = format!("a whole number from 0 to {most}");
        Err(argument(what, &expected, value))
    }
}

/// Runs `f` on `line`'s [`Belt`], or returns `none` if it has none.
fn on_belt<R>(world: &mut World, line: Entity, none: R, f: impl FnOnce(&mut Belt) -> R) -> R {
    world.get_mut::<Belt>(line).map_or(none, f)
}

/// `gg.belt_front(line)`: the kind of the item at rest at `line`'s front, or nil. Needs `read:Belt`.
fn belt_front(_: &Lua, line: Lua_) -> mlua::Result<Option<u32>> {
    shared(|shared| {
        let line = entity_arg("`gg.belt_front`'s line", line)?;
        may(shared, "Belt", false, "reading a line's items")?;
        let world = shared.world.borrow();
        Ok(world.get::<Belt>(line).and_then(Belt::front))
    })
}

/// `gg.belt_count(line)`: how many items `line` holds, 0 without a [`Belt`]. Needs `read:Belt`.
fn belt_count(_: &Lua, line: Lua_) -> mlua::Result<usize> {
    shared(|shared| {
        let line = entity_arg("`gg.belt_count`'s line", line)?;
        may(shared, "Belt", false, "reading a line's items")?;
        let world = shared.world.borrow();
        Ok(world.get::<Belt>(line).map_or(0, Belt::len))
    })
}

/// Pays for the items `line`'s [`Belt`] holds, which a call that puts or takes an item walks to its
/// place and shifts behind it ([`hooks::belted`]).
fn pay_items(lua: &Lua, world: &World, line: Entity) -> mlua::Result<()> {
    let items = world.get::<Belt>(line).map_or(0, Belt::len);
    super::charge(lua, super::hooks::belted(items as u64))
}

/// `gg.belt_insert(line, at, kind)`: puts an item of `kind` `at` steps from `line`'s start, as
/// [`Belt::insert`] does. Returns whether it went on. Needs `write:Belt`.
fn belt_insert(lua: &Lua, (line, at, kind): (Lua_, Lua_, Lua_)) -> mlua::Result<bool> {
    shared(|shared| {
        ticking(shared, "puts an item on a line")?;
        let line = entity_arg("`gg.belt_insert`'s line", line)?;
        let at = whole("`gg.belt_insert`'s place", &at, f64::from(u32::MAX))? as u32;
        let kind = whole("`gg.belt_insert`'s kind", &kind, f64::from(u32::MAX))? as u32;
        may(shared, "Belt", true, "putting an item on a line")?;
        let mut world = shared.world.borrow_mut();
        pay_items(lua, &world, line)?;
        // An item measures two words, as the world's measure counts a line's.
        room::adds(shared, &world, |_, _| 16)?;
        Ok(on_belt(&mut world, line, false, |belt| {
            belt.insert(at, kind)
        }))
    })
}

/// `gg.belt_take(line, at, reach)`: takes the item nearest `at` steps from `line`'s start within
/// `reach` steps, as [`Belt::take`] does, and returns its kind, or nil. Needs `write:Belt`.
fn belt_take(lua: &Lua, (line, at, reach): (Lua_, Lua_, Lua_)) -> mlua::Result<Option<u32>> {
    shared(|shared| {
        ticking(shared, "takes an item off a line")?;
        let line = entity_arg("`gg.belt_take`'s line", line)?;
        let at = whole("`gg.belt_take`'s place", &at, f64::from(u32::MAX))? as u32;
        let reach = whole("`gg.belt_take`'s reach", &reach, f64::from(u32::MAX))? as u32;
        may(shared, "Belt", true, "taking an item off a line")?;
        let mut world = shared.world.borrow_mut();
        pay_items(lua, &world, line)?;
        Ok(on_belt(&mut world, line, None, |belt| belt.take(at, reach)))
    })
}

/// `gg.sleep(entity, ticks)`: puts `entity` to sleep ([`Asleep`]) for `ticks` ticks from this one,
/// or until woken for nil. Needs `write:Asleep`.
fn sleep(_: &Lua, (entity, ticks): (Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        ticking(shared, "puts an entity to sleep")?;
        let entity = entity_arg("`gg.sleep`'s entity", entity)?;
        let ticks = match ticks {
            Lua_::Nil => None,
            other => Some(whole("`gg.sleep`'s ticks", &other, f64::from(u32::MAX))? as u64),
        };
        may(shared, "Asleep", true, "putting an entity to sleep")?;
        let mut world = shared.world.borrow_mut();
        room::adds(shared, &world, |world, kept| {
            let asleep = world.component::<Asleep>();
            let table = world.table_bytes_gaining(entity, asleep);
            let component = asleep.map_or(0, |id| world.component_bytes(kept, id));
            component.saturating_add(table)
        })?;
        let until = ticks.map(|ticks| world.now() + ticks.max(1));
        world.sleep(entity, until).map_err(mlua::Error::external)
    })
}

/// `gg.wake(entity)`: wakes `entity`, as [`World::wake`](WorldSleep::wake) does. Returns whether it
/// slept or rested. Needs `write:Asleep`.
fn wake(_: &Lua, entity: Lua_) -> mlua::Result<bool> {
    shared(|shared| {
        ticking(shared, "wakes an entity")?;
        let entity = entity_arg("`gg.wake`'s entity", entity)?;
        may(shared, "Asleep", true, "waking an entity")?;
        let mut world = shared.world.borrow_mut();
        world.wake(entity).map_err(mlua::Error::external)
    })
}

/// Sets `job`'s `options`, a table or nil, which may hold `priority`, `work`, `touch`, `repeat` and
/// `grid`, for call `call`, as `gg.post_job`.
fn job_options(
    lua: &Lua,
    shared: &Shared,
    call: &str,
    options: Lua_,
    job: &mut Job,
) -> mlua::Result<()> {
    let options = match options {
        Lua_::Nil => return Ok(()),
        Lua_::Table(options) => options,
        other => {
            let what = format!("{call}'s options");
            return Err(argument(&what, "a table or nil", &other));
        }
    };
    // The walk passes each slot of the table's room, though it stops at the first option it
    // doesn't know.
    let room = usize::try_from(hooks::roomed(lua, &options)?).unwrap_or(usize::MAX);
    shared.spend(room, || format!("{call} walks its options' room"))?;
    let named = |name: &str| format!("{call}'s {name}");
    for pair in options.pairs::<LuaString, Lua_>() {
        let (key, value) = pair?;
        match (&*key.as_bytes(), value) {
            (b"priority", Lua_::Integer(n)) => {
                job.priority = i32::try_from(n).map_err(|_| {
                    let what = named("priority");
                    argument(&what, "a 32-bit whole number", &Lua_::Integer(n))
                })?;
            }
            (b"priority", value) => {
                let n = whole(&named("priority"), &value, f64::from(i32::MAX))?;
                job.priority = n as i32;
            }
            (b"work", value) => {
                job.work = whole(&named("work"), &value, f64::from(u32::MAX))? as u32;
            }
            (b"touch", Lua_::Boolean(touch)) => job.touch = touch,
            (b"repeat", Lua_::Boolean(again)) => job.repeat = again,
            (b"grid", value) => job.grid = Some(entity_arg(&named("grid"), value)?),
            _ => {
                return Err(fail(
                    codes::SCRIPT_BAD_OPTION,
                    "a job's options are `priority` and `work`, whole numbers, `touch` and \
                     `repeat`, booleans, and `grid`, an entity",
                ));
            }
        }
    }
    Ok(())
}

/// Spawns `components`, a job's, as a script's call does: refused past the world's room or the
/// tick's spawns for a mod, and noted fresh. Returns the entity.
fn spawn_job<B: crate::Bundle>(
    shared: &Shared,
    components: B,
    bytes: impl FnOnce(&World, &mut Measured) -> u64,
) -> mlua::Result<Lua_> {
    shared.can_spawn()?;
    room::adds(shared, &shared.world.borrow(), |world, kept| {
        ENTITY_BYTES.saturating_add(bytes(world, kept))
    })?;
    let spawned = shared.world.borrow_mut().spawn(components);
    shared.spawned(1).expect("checked");
    shared.fresh.borrow_mut().insert((spawned, None));
    Ok(Lua_::LightUserData(handle(spawned.to_bits())))
}

/// The bytes a `T` takes in `kept`'s tables of `world`, 0 for a type not yet registered.
fn bytes_of<T: crate::Component>(world: &World, kept: &mut Measured) -> u64 {
    let id = world.component::<T>();
    id.map_or(0, |id| world.component_bytes(kept, id))
}

/// `gg.post_job(column, row, kind, options)`: spawns a [`Job`] at tile `column`, `row` of `kind`,
/// and returns it. `options` may hold `priority`, `work`, `touch`, `repeat` and `grid`. Needs
/// `write:Job`.
fn post_job(
    lua: &Lua,
    (column, row, kind, options): (Lua_, Lua_, Lua_, Lua_),
) -> mlua::Result<Lua_> {
    shared(|shared| {
        ticking(shared, "posts a job")?;
        let tile = |what: &str, value: &Lua_| match *value {
            Lua_::Integer(n) => Ok(n),
            Lua_::Number(x) if x.fract() == 0.0 && x.abs() < 9.0e15 => Ok(x as i64),
            _ => Err(argument(what, "a whole number", value)),
        };
        let at = [
            tile("`gg.post_job`'s column", &column)?,
            tile("`gg.post_job`'s row", &row)?,
        ];
        let kind = whole("`gg.post_job`'s kind", &kind, 63.0)? as u32;
        let mut job = Job {
            kind,
            at,
            ..Job::default()
        };
        job_options(lua, shared, "`gg.post_job`", options, &mut job)?;
        may(shared, "Job", true, "posting a job")?;
        spawn_job(shared, job, bytes_of::<Job>)
    })
}

/// The tile `end`'s [`Transform`] stands on, in its parent's space, as a footprint's: `what`'s, an
/// argument of `gg.post_haul`. Fails for an entity without a [`Stock`] or a transform.
fn haul_end(world: &World, what: &str, end: Entity) -> mlua::Result<[i64; 2]> {
    let refused = |lacks: &str| {
        let message =
            format!("{what} is an entity with a `Stock` and a `Transform`: it lacks {lacks}");
        fail(codes::SCRIPT_BAD_ARGUMENT, message)
    };
    if world.get::<Stock>(end).is_none() {
        return Err(refused("a `Stock`"));
    }
    let at = world
        .get::<Transform>(end)
        .ok_or_else(|| refused("a `Transform`"))?;
    TileWorld::tile_at(at.translation.truncate()).ok_or_else(|| refused("a tile, being so far"))
}

/// `gg.post_haul(from, into, count, kind, options)`: spawns a [`Job`] of `kind` with a [`Haul`] of
/// up to `count` items from `from`'s [`Stock`] into `into`'s, at the tiles their transforms stand
/// on, and returns it. `options` are [`post_job`]'s. Needs `write:Job`, `write:Haul`,
/// `read:Stock` and `read:Transform`.
fn post_haul(
    lua: &Lua,
    (from, into, count, kind, options): (Lua_, Lua_, Lua_, Lua_, Lua_),
) -> mlua::Result<Lua_> {
    shared(|shared| {
        ticking(shared, "posts a haul")?;
        let from = entity_arg("`gg.post_haul`'s from", from)?;
        let into = entity_arg("`gg.post_haul`'s into", into)?;
        let count = whole("`gg.post_haul`'s count", &count, f64::from(u32::MAX))? as u32;
        let kind = whole("`gg.post_haul`'s kind", &kind, 63.0)? as u32;
        let mut job = Job {
            kind,
            ..Job::default()
        };
        job_options(lua, shared, "`gg.post_haul`", options, &mut job)?;
        may(shared, "Job", true, "posting a haul")?;
        may(shared, "Haul", true, "posting a haul")?;
        may(shared, "Stock", false, "reading a haul's ends")?;
        may(
            shared,
            "Transform",
            false,
            "reading where a haul's ends stand",
        )?;
        let (at, to) = {
            let world = shared.world.borrow();
            let at = haul_end(&world, "`gg.post_haul`'s from", from)?;
            (at, haul_end(&world, "`gg.post_haul`'s into", into)?)
        };
        job.at = at;
        let haul = Haul {
            from: Some(from),
            into: Some(into),
            to,
            count,
        };
        spawn_job(shared, (job, haul), |world, kept| {
            bytes_of::<Job>(world, kept).saturating_add(bytes_of::<Haul>(world, kept))
        })
    })
}

/// `gg.cancel_job(job)`: despawns `job`, an entity with a [`Job`], so its worker lets it go.
/// Returns whether it had one. Needs `write:Job`, and `write` of each other component the entity
/// has; an entity with children is refused.
fn cancel_job(_: &Lua, job: Lua_) -> mlua::Result<bool> {
    shared(|shared| {
        ticking(shared, "cancels a job")?;
        let job = entity_arg("`gg.cancel_job`'s job", job)?;
        may(shared, "Job", true, "cancelling a job")?;
        let mut world = shared.world.borrow_mut();
        if world.get::<Job>(job).is_none() {
            return Ok(false);
        }
        if world
            .children(job)
            .is_ok_and(|mut children| children.next().is_some())
        {
            let message = "`gg.cancel_job` despawns a job's entity, which has children".to_owned();
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        let components = world.components_of(job).map_err(mlua::Error::external)?;
        if let Some(other) = components.into_iter().find(|name| !shared.may(name).1) {
            // Another mod may have declared the type's name long: it shows by its first bytes.
            let capability = format!("write:{}", crate::reflect::shown(other));
            let what = "cancelling a job, whose entity it despawns,";
            return Err(fail(codes::MOD_UNGRANTED, ungranted(&capability, what)));
        }
        world.despawn(job).map_err(mlua::Error::external)?;
        Ok(true)
    })
}

/// `gg.job_at(job)`: the column and row of `job`'s tile, or nil without a [`Job`]. Needs
/// `read:Job`.
fn job_at(_: &Lua, job: Lua_) -> mlua::Result<(Option<i64>, Option<i64>)> {
    shared(|shared| {
        let job = entity_arg("`gg.job_at`'s job", job)?;
        may(shared, "Job", false, "reading a job's tile")?;
        let world = shared.world.borrow();
        let at = world.get::<Job>(job).map(|job| job.at);
        Ok((at.map(|at| at[0]), at.map(|at| at[1])))
    })
}

/// Pays for the needs `entity`'s [`Needs`] holds, which a call looks among for one of `name`'s
/// bytes, comparing up to that many of each ([`hooks::made_fields`]).
fn pay_needs(lua: &Lua, world: &World, entity: Entity, name: &[u8]) -> mlua::Result<()> {
    let needs = world
        .get::<Needs>(entity)
        .map_or(0, |needs| needs.needs.len()) as u64;
    let compared = needs.saturating_mul(name.len() as u64);
    super::charge(lua, super::hooks::made_fields(needs, compared))
}

/// `gg.need(entity, name)`: the level of `entity`'s need `name` at this tick, or nil. Needs
/// `read:Needs`.
fn need(lua: &Lua, (entity, name): (Lua_, LuaString)) -> mlua::Result<Option<u32>> {
    shared(|shared| {
        let entity = entity_arg("`gg.need`'s entity", entity)?;
        may(shared, "Needs", false, "reading needs")?;
        let world = shared.world.borrow();
        let now = world.now();
        let name = name.as_bytes();
        pay_needs(lua, &world, entity, &name)?;
        let needs = world.get::<Needs>(entity);
        let need = needs.and_then(|needs| {
            needs
                .needs
                .iter()
                .find(|need| need.name.as_bytes() == &*name)
        });
        Ok(need.map(|need| need.level_at(now)))
    })
}

/// `gg.set_need(entity, name, level)`: sets `entity`'s need `name` to `level`, at most its `full`,
/// from this tick. Returns whether it has the need. Needs `write:Needs`.
fn set_need(lua: &Lua, (entity, name, level): (Lua_, LuaString, Lua_)) -> mlua::Result<bool> {
    shared(|shared| {
        ticking(shared, "sets a need")?;
        let entity = entity_arg("`gg.set_need`'s entity", entity)?;
        let level = whole("`gg.set_need`'s level", &level, f64::from(u32::MAX))? as u32;
        may(shared, "Needs", true, "setting needs")?;
        let mut world = shared.world.borrow_mut();
        let now = world.now();
        let name = name.as_bytes();
        pay_needs(lua, &world, entity, &name)?;
        let needs = world.get_mut::<Needs>(entity);
        let need = needs.and_then(|needs| {
            needs
                .needs
                .iter_mut()
                .find(|need| need.name.as_bytes() == &*name)
        });
        let Some(need) = need else {
            return Ok(false);
        };
        (need.level, need.since) = (level.min(need.full), Some(now));
        Ok(true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grant::Grant;
    use crate::player_input::WorldInputInternal;
    use crate::{
        Context, GameMod, Job, Machine, Mods, Need, PowerNetwork, Tick, Worker, step_belts,
        step_machines,
    };

    /// A mod of game `Modded` named `name`, granted `capabilities`, with `data` and `script`.
    fn manifest(name: &str, capabilities: &str, data: bool) -> String {
        let data = if data { "data: [\"data.luau\"], " } else { "" };
        format!(
            "(name: \"{name}\", version: \"1.0.0\", game: \"Modded\", \
             capabilities: [{capabilities}], {data}scripts: [\"control.luau\"])"
        )
    }

    /// Ore, plates, a miner and a smelter taking 2 ores a plate.
    const DATA: &str = "data.extend({\n\
        {type = \"item\", name = \"ore\"},\n\
        {type = \"item\", name = \"plate\"},\n\
        {type = \"recipe\", name = \"ore\", time = 0.125, outputs = {ore = 1}},\n\
        {type = \"recipe\", name = \"plate\", time = 0.25, inputs = {ore = 2}, outputs = {plate = 1}},\n\
        {type = \"machine\", name = \"miner\"},\n\
        {type = \"machine\", name = \"smelter\"},\n\
    })\n";

    /// Counts crafts on machines and arrivals on lines, riding on them.
    const HEARING: &str = "local Heard = gg.declare(\"Heard\", { crafts = 0 }, { on = \"Machine\" })\n\
        function Heard.crafted(entity)\n\
            entity[Heard.crafts] += 1\n\
        end\n\
        return Heard\n";

    /// Rides on lines, counting arrivals, and gives the machine a line wakes a component of its own,
    /// whose `crafted` hook would tell it of crafts without `read:Machine`.
    const SPYING: &str = "local Belt = gg.component(\"Belt\")\n\
        local Spy = gg.declare(\"Spy\", { crafts = 0, arrivals = 0, kind = -1 }, { on = \"Belt\" })\n\
        function Spy.arrived(entity, kind)\n\
            entity[Spy.arrivals] += 1\n\
            entity[Spy.kind] = kind\n\
            local machine = entity[Belt.wakes]\n\
            if not gg.has(machine, \"Spy\") then\n\
                gg.add(machine, \"Spy\", {})\n\
            end\n\
        end\n\
        function Spy.crafted(entity)\n\
            entity[Spy.crafts] += 1\n\
        end\n\
        return Spy\n";

    /// One tick of a factory: the tick's start, its machines and lines, then the mods.
    fn tick(cx: &mut Context, mods: &mut Mods, number: u64, data: &crate::Data) {
        let world = cx.world_mut();
        world.take_player_input(&mut Vec::new());
        world.set_now(number);
        step_machines(world, Tick { number }, data);
        step_belts(world);
        mods.run(world);
    }

    /// Hooks hear crafts and arrivals in the tick after, on the entities their components ride.
    ///
    /// A mod granted `read:Belt` alone rides lines and hears arrivals there. Its component given to
    /// a machine never hears that machine's crafts: it may not read machines.
    #[test]
    fn hooks_hear_crafts_and_arrivals_only_of_what_their_mod_reads() {
        let mut cx = Context::seeded(1);
        cx.script.mods.game = "Modded".to_owned();
        let world = cx.world_mut();
        world
            .register_all::<(Machine, Belt, crate::Asleep)>()
            .expect("described");
        let hearing = manifest("hearing", "\"read:Machine\"", true);
        let spying = manifest("spying", "\"read:Belt\"", false);
        let own = [
            GameMod {
                manifest: &hearing,
                files: &[("data.luau", DATA), ("control.luau", HEARING)],
            },
            GameMod {
                manifest: &spying,
                files: &[("control.luau", SPYING)],
            },
        ];
        let mut mods = Mods::load_with(&mut cx, Grant::all(), &own);
        let data = mods.data();
        let world = cx.world_mut();
        let smelter = world.spawn(Machine {
            kind: "smelter".to_owned(),
            recipe: "plate".to_owned(),
            ..Machine::default()
        });
        let line = world.spawn(Belt {
            length: 256,
            wakes: Some(smelter),
            ..Belt::default()
        });
        world.get_mut::<Machine>(smelter).expect("spawned").input = Some(line);
        let miner = world.spawn(Machine {
            kind: "miner".to_owned(),
            recipe: "ore".to_owned(),
            output: Some(line),
            ..Machine::default()
        });
        for number in 0..400 {
            tick(&mut cx, &mut mods, number, &data);
        }
        // The last tick's crafts are heard in the next.
        let world = cx.world_mut();
        world.take_player_input(&mut Vec::new());
        mods.run(world);
        let world = cx.world();
        let field = |entity, component: &str, name: &str| {
            let value = world.get_field(entity, component, name).expect("a field");
            match value {
                crate::reflect::Value::F64(x) => x,
                other => panic!("{other:?}"),
            }
        };
        for machine in [miner, smelter] {
            let made = world.get::<Machine>(machine).expect("a machine").made;
            assert!(made > 10, "{made}");
            assert_eq!(field(machine, "Heard", "crafts"), f64::from(made));
        }
        let (arrivals, kind) = (field(line, "Spy", "arrivals"), field(line, "Spy", "kind"));
        let smelted = world.get::<Machine>(smelter).expect("a machine").made;
        assert!(arrivals >= f64::from(2 * smelted), "{arrivals} arrivals");
        assert_eq!(Some(kind as u32), data.item_kind("ore"));
        assert!(
            world.get_field(smelter, "Spy", "crafts").is_ok(),
            "the spy is on the smelter"
        );
        assert_eq!(field(smelter, "Spy", "crafts"), 0.0);
        // A world numbered before the data took its items: scripts find them by the data's numbers.
        let world = cx.world_mut();
        let item = crate::BeltItem { gap: 0, kind: 1 };
        world.get_mut::<Belt>(line).expect("a line").items = vec![item].into();
        let names = ["plate", "ore"].map(str::to_owned);
        world.spawn(crate::ItemNames(names.to_vec()));
        mods.run(world);
        let front = world.get::<Belt>(line).and_then(Belt::front);
        assert_eq!(front, data.item_kind("ore"));
    }

    /// The calls reach lines, sleep, jobs and needs, and a mod only what it's granted.
    #[test]
    fn scripts_reach_lines_sleep_jobs_and_needs() {
        let mut cx = Context::seeded(1);
        cx.script.mods.game = "Modded".to_owned();
        let world = cx.world_mut();
        let registered = world.register_all::<(Belt, crate::Asleep, Job, Needs, Worker)>();
        registered.expect("described");
        world.register::<PowerNetwork>().expect("described");
        let line = world.spawn(Belt::default());
        let hungry = world.spawn(Needs {
            needs: vec![Need {
                name: "food".to_owned(),
                level: 500,
                ..Need::default()
            }],
        });
        let reaching = "local Belt = gg.component(\"Belt\")\n\
            local Reach = gg.declare(\"Reach\", { step = 0, front = -1, count = 0, took = -1,\n\
                job = gg.entity, column = 0, cancelled = false, food = -1, set = false,\n\
                woke = false, refused = false }, { on = \"Belt\" })\n\
            function Reach.tick(entity, dt)\n\
                local step = entity[Reach.step]\n\
                entity[Reach.step] = step + 1\n\
                if step == 0 then\n\
                    gg.belt_insert(entity, 2048, 1)\n\
                    gg.belt_insert(entity, 0, 0)\n\
                    local job = gg.post_job(3, -4, 2, { priority = 5, work = 10 })\n\
                    entity[Reach.job] = job\n\
                    entity[Reach.column] = gg.job_at(job)\n\
                    gg.sleep(entity, 4)\n\
                elseif step == 1 then\n\
                    entity[Reach.front] = gg.belt_front(entity)\n\
                    entity[Reach.count] = gg.belt_count(entity)\n\
                    entity[Reach.took] = gg.belt_take(entity, 0, 8)\n\
                    entity[Reach.cancelled] = gg.cancel_job(entity[Reach.job])\n\
                    entity[Reach.woke] = gg.wake(entity)\n\
                    local hungry = gg.find(\"Hungry\")\n\
                    entity[Reach.set] = gg.set_need(hungry, \"food\", 900)\n\
                    entity[Reach.food] = gg.need(hungry, \"food\")\n\
                    entity[Reach.refused] = not pcall(gg.set_need, hungry, \"food\", -1)\n\
                end\n\
            end\n\
            return Reach\n";
        let grants = "\"read:Belt\", \"write:Belt\", \"write:Asleep\", \"write:Job\", \
            \"read:Job\", \"read:Needs\", \"write:Needs\", \"read:Name\"";
        let granted = manifest("reaching", grants, false);
        let blind = manifest("blind", "\"read:Belt\"", false);
        let peeking = "local Peek = gg.declare(\"Peek\", { refused = 0 }, { on = \"Belt\" })\n\
            function Peek.tick(entity, dt)\n\
                for _, call in { function() gg.belt_insert(entity, 0, 0) end,\n\
                    function() gg.sleep(entity, 1) end,\n\
                    function() gg.post_job(0, 0, 0) end } do\n\
                    if not pcall(call) then entity[Peek.refused] += 1 end\n\
                end\n\
            end\n\
            return Peek\n";
        let own = [
            GameMod {
                manifest: &granted,
                files: &[("control.luau", reaching)],
            },
            GameMod {
                manifest: &blind,
                files: &[("control.luau", peeking)],
            },
        ];
        let world = cx.world_mut();
        world.register::<crate::Name>().expect("described");
        world
            .insert(hungry, crate::Name("Hungry".to_owned()))
            .expect("alive");
        let mut mods = Mods::load_with(&mut cx, Grant::all(), &own);
        for number in 0..2 {
            let world = cx.world_mut();
            world.take_player_input(&mut Vec::new());
            world.set_now(number + 10);
            mods.run(world);
        }
        let world = cx.world();
        let field = |name: &str| world.get_field(line, "Reach", name).expect("a field");
        use crate::reflect::Value;
        assert_eq!(field("front"), Value::F64(1.0));
        assert_eq!(field("count"), Value::F64(2.0));
        assert_eq!(field("took"), Value::F64(0.0));
        assert_eq!(field("column"), Value::F64(3.0));
        assert_eq!(field("cancelled"), Value::Bool(true));
        assert_eq!(field("woke"), Value::Bool(true));
        assert_eq!(
            (field("set"), field("food")),
            (Value::Bool(true), Value::F64(900.0))
        );
        assert_eq!(field("refused"), Value::Bool(true));
        assert_eq!(world.query::<&Job>().count(), 0, "the job was cancelled");
        let need = &world.get::<Needs>(hungry).expect("needs").needs[0];
        assert_eq!((need.level, need.since), (900, Some(11)));
        let peeked = world.get_field(line, "Peek", "refused").expect("a field");
        assert_eq!(peeked, Value::F64(6.0), "each call refused, both ticks");
    }

    /// `gg.post_haul` posts a haul between the tiles its ends' transforms stand on, and refuses an
    /// end without a stock, a count that isn't whole and an option it doesn't know. A mod needs
    /// its grants.
    #[test]
    fn scripts_post_hauls_between_stocks() {
        use crate::{Haul, Name, Stock, Transform};
        use gg_core::math::DVec3;

        let mut cx = Context::seeded(1);
        cx.script.mods.game = "Modded".to_owned();
        let world = cx.world_mut();
        let registered = world.register_all::<(Job, Haul, Stock, Transform, Name)>();
        registered.expect("described");
        let placed = |x: f64, y: f64| Transform::from_translation(DVec3::new(x, y, 0.0));
        let pile = world.spawn((
            placed(3.5, -4.5),
            Stock {
                kind: 1,
                count: 9,
                reserved: 0,
            },
            Name("Pile".to_owned()),
        ));
        let site = world.spawn((placed(6.5, -2.5), Stock::default(), Name("Site".to_owned())));
        world.spawn((placed(0.5, -0.5), Name("Bare".to_owned())));
        let posting = "local Post = gg.declare(\"Post\", { job = gg.entity, refused = 0 },\n\
                { on = \"Stock\" })\n\
            function Post.tick(entity)\n\
                if entity ~= gg.find(\"Pile\") or gg.alive(entity[Post.job]) then return end\n\
                local site = gg.find(\"Site\")\n\
                local options = { work = 2, touch = true, priority = 2 }\n\
                entity[Post.job] = gg.post_haul(entity, site, 4, 3, options)\n\
                for _, call in { function() gg.post_haul(entity, gg.find(\"Bare\"), 1, 0) end,\n\
                    function() gg.post_haul(entity, site, 1.5, 0) end,\n\
                    function() gg.post_haul(entity, site, 1, 0, { far = true }) end } do\n\
                    if not pcall(call) then entity[Post.refused] += 1 end\n\
                end\n\
            end\n\
            return Post\n";
        let grants = "\"write:Job\", \"write:Haul\", \"read:Stock\", \"read:Transform\", \
            \"read:Name\"";
        let granted = manifest("posting", grants, false);
        let blind = manifest("blind", "\"read:Stock\", \"read:Transform\"", false);
        let peeking = "local Peek = gg.declare(\"Peek\", { refused = false }, { on = \"Stock\" })\n\
            function Peek.tick(entity)\n\
                entity[Peek.refused] = not pcall(gg.post_haul, entity, entity, 1, 0)\n\
            end\n\
            return Peek\n";
        let own = [
            GameMod {
                manifest: &granted,
                files: &[("control.luau", posting)],
            },
            GameMod {
                manifest: &blind,
                files: &[("control.luau", peeking)],
            },
        ];
        let mut mods = Mods::load_with(&mut cx, Grant::all(), &own);
        let world = cx.world_mut();
        world.take_player_input(&mut Vec::new());
        world.set_now(1);
        mods.run(world);
        let world = cx.world();
        use crate::reflect::Value;
        let posted = world.get_field(pile, "Post", "job").expect("a field");
        let Value::Option(Some(posted)) = posted else {
            panic!("a job: {posted:?}");
        };
        let Value::Entity(job) = *posted else {
            panic!("a job: {posted:?}");
        };
        let found = world.get::<Job>(job).expect("a job");
        assert_eq!(
            (
                found.kind,
                found.at,
                found.touch,
                found.work,
                found.priority
            ),
            (3, [3, 4], true, 2, 2)
        );
        let haul = world.get::<Haul>(job).expect("a haul");
        let wanted = Haul {
            from: Some(pile),
            into: Some(site),
            to: [6, 2],
            count: 4,
        };
        assert_eq!(*haul, wanted);
        let refused = world.get_field(pile, "Post", "refused").expect("a field");
        assert_eq!(refused, Value::F64(3.0));
        let peeked = world.get_field(pile, "Peek", "refused").expect("a field");
        assert_eq!(peeked, Value::Bool(true), "refused without `write:Job`");
        assert_eq!(world.query::<&Haul>().count(), 1);
    }
}
