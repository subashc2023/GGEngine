//! `gg.save`, `gg.load` and `gg.quit` (docs/LUAU.md): what scripts keep past a scene and a run,
//! and the run's end.
//!
//! Saves are simulation state, kept in the world as the saved resource [`Saves`]. So `gg.load`
//! reads alike in a replay, on each lockstep peer and in a tick run again, and a scene change keeps
//! them. Writing them to the player's disk is output, like a sound: [`Asked`] queues it, and the
//! run writes the file once the tick has run. The file comes back into the world as the next run
//! starts. A recording holds what it held, so a replay starts from the same saves.

use std::collections::BTreeMap;

use gg_core::math::Vec3;
use gg_core::{Error, Result};
use mlua::{Lua, Table, Value as Lua_};
use tracing::warn;

use super::entities::{self, argument};
use super::events::lua_of;
use super::{shared, shown};
use crate::World;
use crate::ecs::Saved;
use crate::grant::Capability;
use crate::recording::text::{self, Text};
use crate::reflect::{Ident, Value};

/// The file in the app's per-user data folder that holds the scripts' saves
/// ([`Context::save_state`](crate::Context::save_state)).
pub(crate) const FILE: &str = "scripts.saves";

/// The most levels of tables in a save: the table given, and up to 7 inside it.
const DEPTH: u32 = 8;

/// The longest name of a save, in bytes.
const NAME: usize = 64;

/// What the scripts saved with `gg.save`, by name, each a table's value.
///
/// It's a saved resource, so snapshots, rollback and lockstep joiners keep it, and a scene change
/// leaves it. The hash doesn't read it, like the world's other resources. What scripts do with it
/// shows in the hash.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Saves {
    saved: BTreeMap<String, Value>,
}

impl Saves {
    /// Whether nothing is saved.
    pub(crate) fn is_empty(&self) -> bool {
        self.saved.is_empty()
    }

    /// Saves of `value` as save `name` alone, for tests.
    #[cfg(test)]
    pub(crate) fn of(name: &str, value: Value) -> Self {
        Self {
            saved: BTreeMap::from([(name.to_owned(), value)]),
        }
    }
}

impl Saved for Saves {
    const NAME: &'static str = "saves";

    /// Writes a list of `(name, value)`, in the order of the names. No save holds an entity, so
    /// the text names none.
    fn save(&self, world: &World) -> Result<String> {
        let saves = self.saved.iter().map(|(name, value)| {
            Value::Struct(vec![
                (Ident::Borrowed("name"), Value::String(name.clone())),
                (Ident::Borrowed("value"), value.clone()),
            ])
        });
        let mut out = String::new();
        text::write(&mut out, &Value::List(saves.collect()), world);
        Ok(out)
    }

    /// Fails with `snapshot.bad` for text [`save`](Self::save) didn't write.
    fn load(line: &str, world: &World) -> Result<Self> {
        let bad = |what: &str| {
            let message = format!("`{line}` isn't the scripts' saves: {what}");
            Error::new("snapshot.bad", message)
        };
        let value = Text::parse(line, 1)
            .map_err(|error| bad(&format!("{error:#}")))?
            .value(world);
        let Value::List(saves) = value else {
            return Err(bad("it isn't a list"));
        };
        let mut saved = BTreeMap::new();
        for save in saves {
            let Value::Struct(fields) = save else {
                return Err(bad("a save isn't a name and a value"));
            };
            let field = |name: &str| fields.iter().find(|(field, _)| field == name);
            let (Some((_, Value::String(name))), Some((_, value))) =
                (field("name"), field("value"))
            else {
                return Err(bad("a save isn't a name and a value"));
            };
            saved.insert(name.clone(), value.clone());
        }
        Ok(Self { saved })
    }
}

/// What the scripts asked of the run in a tick: to write their saves to disk, and to quit.
///
/// It's a resource, empty between ticks, so no snapshot holds one. No hash, recording or scene
/// reads it, because it never feeds the world.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Asked {
    pub(crate) save: bool,
    pub(crate) quit: bool,
}

/// What `world`'s scripts asked of the run since it was last taken.
fn asked(world: &mut World) -> &mut Asked {
    if world.resource::<Asked>().is_none() {
        world.insert_resource(Asked::default());
    }
    world.resource_mut::<Asked>().expect("inserted")
}

/// Adds `gg.save`, `gg.load` and `gg.quit` to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("save", lua.create_function(save)?)?;
    gg.raw_set("load", lua.create_function(load)?)?;
    gg.raw_set("quit", lua.create_function(quit)?)
}

/// The name `name` gives a save.
///
/// Fails with `script.bad_argument` for a value that isn't a string of 1 to [`NAME`] bytes of
/// UTF-8.
fn name_of(call: &str, name: &Lua_) -> mlua::Result<String> {
    let what = format!("`{call}`'s name");
    let text = name.as_string().and_then(|name| name.to_str().ok());
    match text {
        Some(text) if !text.is_empty() && text.len() <= NAME => Ok(text.to_owned()),
        _ => Err(argument(
            &what,
            &format!("a string of 1 to {NAME} bytes"),
            name,
        )),
    }
}

/// `gg.save(name, table)`: keeps `table`'s value as save `name`, and has the run write the saves
/// once the tick has run.
///
/// A mod needs `write` of the whole world, because the game's own scripts read the saves.
fn save(_: &Lua, (name, table): (Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "saves")?;
        let name = name_of("gg.save", &name)?;
        shared.needs(
            || Capability::Write(None),
            || format!("saving `{name}`, which the game's scripts load,"),
        )?;
        let Lua_::Table(table) = table else {
            return Err(argument("`gg.save`'s save", "a table", &table));
        };
        let value = value_of(&table, &format!("save `{name}`"), DEPTH)?;
        let mut world = shared.world.borrow_mut();
        if world.resource::<Saves>().is_none() {
            world.insert_resource(Saves::default());
        }
        let saves = world.resource_mut::<Saves>().expect("inserted");
        saves.saved.insert(name, value);
        asked(&mut world).save = true;
        Ok(())
    })
}

/// `gg.load(name)`: a new table of save `name`, as the last `gg.save` of it left it, or nil.
///
/// A mod needs `read` of the whole world, because the game's own scripts save.
fn load(lua: &Lua, name: Lua_) -> mlua::Result<Lua_> {
    shared(|shared| {
        entities::ticking(shared, "loads saves")?;
        let name = name_of("gg.load", &name)?;
        shared.needs(
            || Capability::Read(None),
            || format!("loading `{name}`, which the game's scripts save,"),
        )?;
        let world = shared.world.borrow();
        let saved = world
            .resource::<Saves>()
            .and_then(|saves| saves.saved.get(&name));
        saved.map_or(Ok(Lua_::Nil), |value| lua_of(lua, value))
    })
}

/// `gg.quit()`: ends the run once the tick has run, like Rust's `Context::exit`.
///
/// A mod needs `write` of the whole world, because the run ends for every script.
fn quit(_: &Lua, (): ()) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "quits")?;
        shared.needs(
            || Capability::Write(None),
            || "quitting, which ends the run,".to_owned(),
        )?;
        asked(&mut shared.world.borrow_mut()).quit = true;
        Ok(())
    })
}

/// The value of `table`, `what` of a save: a struct of its string keys' values, sorted by name, or
/// a list of an array's.
///
/// Fails with `script.bad_argument` for:
///
/// - a key that isn't a string, unless the table is an array (keys 1 to n);
/// - a value that isn't a boolean, number, vector, string or table;
/// - tables more than `levels` deep.
fn value_of(table: &Table, what: &str, levels: u32) -> mlua::Result<Value> {
    let Some(below) = levels.checked_sub(1) else {
        let message = format!("{what} nests tables more than {DEPTH} deep");
        return Err(mlua::Error::external(Error::new(
            "script.bad_argument",
            message,
        )));
    };
    let length = table.raw_len();
    let mut pairs = Vec::new();
    for pair in table.pairs::<Lua_, Lua_>() {
        pairs.push(pair?);
    }
    let array = length > 0 && pairs.len() == length;
    if array {
        let mut elements = Vec::with_capacity(length);
        for i in 1..=length {
            let element: Lua_ = table.raw_get(i)?;
            elements.push(one(&element, &format!("{what}'s element {i}"), below)?);
        }
        return Ok(Value::List(elements));
    }
    let mut fields = Vec::with_capacity(pairs.len());
    for (key, value) in pairs {
        let Some(key) = key.as_string().and_then(|key| key.to_str().ok()) else {
            let key_of = format!("a key of {what}");
            return Err(argument(&key_of, "a string, or an array's index", &key));
        };
        let key = key.to_owned();
        let value = one(
            &value,
            &format!("{what}'s `{}`", shown(key.as_bytes())),
            below,
        )?;
        fields.push((Ident::Owned(key), value));
    }
    fields.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(Value::Struct(fields))
}

/// The value of `value`, `what` of a save, `levels` deep at most.
fn one(value: &Lua_, what: &str, levels: u32) -> mlua::Result<Value> {
    Ok(match value {
        &Lua_::Boolean(b) => Value::Bool(b),
        &Lua_::Integer(n) => Value::F64(n as f64),
        &Lua_::Number(x) => Value::F64(x),
        Lua_::Vector(v) => Value::Vec3(Vec3::new(v.x(), v.y(), v.z())),
        Lua_::String(text) => Value::String(text.to_str()?.to_owned()),
        Lua_::Table(table) => value_of(table, what, levels)?,
        other => {
            let expected = "a boolean, number, vector, string or table";
            return Err(argument(what, expected, other));
        }
    })
}

/// Puts the saves in `read`, what [`Context::read_state`](crate::Context::read_state) read of [`FILE`], into `world`, as a
/// run starts.
///
/// A file that can't be read or doesn't read as saves warns `script.bad_saves`, and the run starts
/// without saves.
pub(crate) fn read(world: &mut World, read: Result<Option<Vec<u8>>>) {
    let bytes = match read {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return,
        Err(error) => {
            warn!(
                code = "script.bad_saves",
                "{error:#}; the scripts start without their saves"
            );
            return;
        }
    };
    let saves = std::str::from_utf8(&bytes)
        .map_err(|_| Error::new("snapshot.bad", "it isn't UTF-8"))
        .and_then(|line| Saves::load(line.trim_end(), world));
    match saves {
        Ok(saves) => {
            world.insert_resource(saves);
        }
        Err(error) => warn!(
            code = "script.bad_saves",
            file = FILE,
            "The scripts' saves don't read: {error:#}; the scripts start without them"
        ),
    }
}

/// Takes what `world`'s scripts asked of the run since it was last taken.
pub(crate) fn take_asked(world: &mut World) -> Asked {
    (world.resource_mut::<Asked>()).map_or_else(Asked::default, std::mem::take)
}

/// Warns `script.bad_saves` that `error` kept the saves from the disk.
pub(crate) fn unsaved(error: &Error) {
    warn!(
        code = "script.bad_saves",
        "{error:#}; the scripts' saves keep only for this run"
    );
}

/// The world's saves as one line, for their file and a recording. `None` without any.
pub(crate) fn line(world: &World) -> Option<String> {
    let saves = world
        .resource::<Saves>()
        .filter(|saves| !saves.is_empty())?;
    saves.save(world).ok()
}

/// Puts the saves `line` holds, which [`line()`] wrote, into `world`, for a replay.
///
/// Fails with `snapshot.bad` for a line `line` didn't write.
pub(crate) fn put(world: &mut World, line: &str) -> Result<()> {
    let saves = Saves::load(line, world)?;
    world.insert_resource(saves);
    Ok(())
}
