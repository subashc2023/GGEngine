//! `gg.open_level`, `gg.restart_level`, `gg.leave_level`, `gg.roll_credits`, `gg.unlock_level` and
//! `gg.set_unsaved` (docs/LUAU.md): what scripts ask of the front end, once the tick has run.
//!
//! A mod needs `write` of the whole world for each, because each is about every script's level.

use mlua::{Lua, Table, Value as Lua_};

use super::{entities, hooks, room, shared};
use crate::World;
use crate::grant::Capability;

/// Adds them to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("open_level", hooks::function(lua, open_level)?)?;
    gg.raw_set("restart_level", hooks::function(lua, restart_level)?)?;
    gg.raw_set("leave_level", hooks::function(lua, leave_level)?)?;
    gg.raw_set("roll_credits", hooks::function(lua, roll_credits)?)?;
    gg.raw_set("unlock_level", hooks::function(lua, unlock_level)?)?;
    gg.raw_set("set_unsaved", hooks::function(lua, set_unsaved)?)
}

/// `gg.open_level(scene)`: [`World::open_level`].
fn open_level(_: &Lua, scene: Lua_) -> mlua::Result<()> {
    let scene = path("`gg.open_level`'s scene", scene)?;
    let scene = scene.to_str()?;
    asks("opens a level", scene.len(), |world| {
        world.open_level(&scene)
    })
}

/// `gg.restart_level()`: [`World::restart_level`].
fn restart_level(_: &Lua, (): ()) -> mlua::Result<()> {
    asks("restarts the level", 0, World::restart_level)
}

/// `gg.leave_level()`: [`World::leave_level`].
fn leave_level(_: &Lua, (): ()) -> mlua::Result<()> {
    asks("leaves the level", 0, World::leave_level)
}

/// `gg.roll_credits()`: [`World::roll_credits`].
fn roll_credits(_: &Lua, (): ()) -> mlua::Result<()> {
    asks("rolls the credits", 0, World::roll_credits)
}

/// `gg.unlock_level(scene)`: [`World::unlock_level`].
fn unlock_level(_: &Lua, scene: Lua_) -> mlua::Result<()> {
    let scene = path("`gg.unlock_level`'s scene", scene)?;
    let scene = scene.to_str()?;
    asks("unlocks a level", scene.len(), |world| {
        world.unlock_level(&scene)
    })
}

/// `scene`, which is `what`, as the path it must be.
fn path(what: &str, scene: Lua_) -> mlua::Result<mlua::LuaString> {
    match scene {
        Lua_::String(scene) => Ok(scene),
        _ => {
            let expected = "a scene file's path from the asset root";
            Err(entities::argument(what, expected, &scene))
        }
    }
}

/// `gg.set_unsaved(unsaved)`: [`World::set_unsaved`].
fn set_unsaved(_: &Lua, unsaved: Lua_) -> mlua::Result<()> {
    let Lua_::Boolean(unsaved) = unsaved else {
        let what = "`gg.set_unsaved`'s argument";
        return Err(entities::argument(what, "true or false", &unsaved));
    };
    asks("says what's unsaved", 0, |world| world.set_unsaved(unsaved))
}

/// Has the world ask by `ask`, which the world holds `bytes` of until the tick has run. `does` says
/// what a script that calls it does.
fn asks(does: &'static str, bytes: usize, ask: impl FnOnce(&mut World)) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, does)?;
        shared.needs(
            || Capability::Write(None),
            || format!("a script that {does}, which is every script's,"),
        )?;
        let mut world = shared.world.borrow_mut();
        room::adds(shared, &world, |_, _| bytes as u64)?;
        ask(&mut world);
        Ok(())
    })
}
