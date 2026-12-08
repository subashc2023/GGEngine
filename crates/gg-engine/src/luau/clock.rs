//! `gg.clock` and `gg.set_clock` (docs/LUAU.md): scripts' side of the world's
//! [`Clock`](crate::Clock).
//!
//! A mod needs `read:Clock` to read it and `write:Clock` to set it.

use mlua::{Lua, Table, Value as Lua_, Vector};

use super::entities::{self, argument};
use super::shared;
use crate::WorldClock;
use crate::grant::Capability;

/// Adds `gg.clock` and `gg.set_clock` to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("clock", super::hooks::function(lua, clock)?)?;
    gg.raw_set("set_clock", super::hooks::function(lua, set_clock)?)
}

/// `gg.clock()`: the world's clock as a table, or nil without one.
///
/// It holds `day`, `hour`, `minute`, `hours` (with their fraction), `weekday`, `season`,
/// `day_of_season` and `daylight`, a color vector. It's refused in a chunk.
fn clock(lua: &Lua, (): ()) -> mlua::Result<Lua_> {
    shared(|shared| {
        entities::ticking(shared, "reads the clock")?;
        shared.needs(
            || Capability::Read(Some("Clock".to_owned())),
            || "reading the clock".to_owned(),
        )?;
        let world = shared.world.borrow();
        let Some(clock) = world.clock() else {
            return Ok(Lua_::Nil);
        };
        let table = lua.create_table_with_capacity(0, 8)?;
        table.raw_set("day", clock.day)?;
        table.raw_set("hour", clock.hour())?;
        table.raw_set("minute", clock.minute_of_hour())?;
        table.raw_set("hours", clock.hours())?;
        table.raw_set("weekday", clock.weekday())?;
        table.raw_set("season", clock.season())?;
        table.raw_set("day_of_season", clock.day_of_season())?;
        let light = clock.daylight();
        table.raw_set(
            "daylight",
            Lua_::Vector(Vector::new(light.x, light.y, light.z, light.w)),
        )?;
        Ok(Lua_::Table(table))
    })
}

/// `gg.set_clock(day, hour, minute?)`: sets the world's clock to `hour` and `minute` of `day`
/// ([`Clock::set`](crate::Clock::set)). Returns whether the world has a clock.
///
/// Fails with `script.bad_argument` for a day that isn't a whole number from 1, or an hour or
/// minute that isn't a finite number.
fn set_clock(_: &Lua, (day, hour, minute): (Lua_, Lua_, Lua_)) -> mlua::Result<bool> {
    shared(|shared| {
        entities::ticking(shared, "sets the clock")?;
        let number = |what: &str, value: &Lua_| match *value {
            Lua_::Integer(n) => Ok(n as f64),
            Lua_::Number(x) if x.is_finite() => Ok(x),
            _ => Err(argument(what, "a finite number", value)),
        };
        let whole = number("`gg.set_clock`'s day", &day)?;
        if !(1.0..=f64::from(u32::MAX)).contains(&whole) || whole.fract() != 0.0 {
            return Err(argument(
                "`gg.set_clock`'s day",
                "a whole number from 1",
                &day,
            ));
        }
        let day = whole as u32;
        let hour = number("`gg.set_clock`'s hour", &hour)?;
        let minute = match minute {
            Lua_::Nil => 0.0,
            other => number("`gg.set_clock`'s minute", &other)?,
        };
        shared.needs(
            || Capability::Write(Some("Clock".to_owned())),
            || "setting the clock".to_owned(),
        )?;
        let mut world = shared.world.borrow_mut();
        let Some(clock) = world.clock_mut() else {
            return Ok(false);
        };
        clock.set(day, hour + minute / 60.0);
        Ok(true)
    })
}
