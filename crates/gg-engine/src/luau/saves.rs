//! `gg.save`, `gg.load` and `gg.quit` (docs/LUAU.md): what scripts keep past a scene and a run,
//! and the run's end.
//!
//! Saves are simulation state, kept in the world as the saved resource [`Saves`]. So `gg.load`
//! reads alike in a replay, on each lockstep peer and in a tick run again, and a scene change keeps
//! them. Writing them to the player's disk is output, like a sound: [`Asks`](crate::asks::Asks)
//! queues it, and the run writes the file once the tick has run. The file comes back into the world
//! as the next run starts. A recording holds what it held, so a replay starts from the same saves.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;

#[cfg(test)]
use gg_core::math::Vec3;
use gg_core::{Error, Result};
use mlua::{Lua, Table, Value as Lua_};
use tracing::warn;

use super::entities::{self, argument};
use super::events::lua_of;
use super::{Shared, fail, hooks, room, shared};
use crate::World;
use crate::codes;
use crate::ecs::{FIELD_BYTES, Saved, VALUE_BYTES};
use crate::grant::Capability;
use crate::recording::text::{self, Text};
use crate::reflect::{Ident, Value};

/// The file in the app's per-user data folder that holds the scripts' saves
/// ([`Context::save_state`](crate::Context::save_state)).
pub(crate) const FILE: &str = "scripts.saves";

/// The most levels of tables in a save: the table given, and up to 7 inside it.
const DEPTH: usize = 8;

/// The longest name of a save, in bytes.
const NAME: usize = 64;

/// The most values a save holds, tables included, and all saves together after a mod's save. A
/// table held in two places counts twice, as its copies do.
const MOST_VALUES: usize = 1_000_000;

/// The most bytes of strings a save holds, its keys and name included, and all saves together after
/// a mod's save. A string held in two places counts twice.
const MOST_TEXT: usize = 64 << 20;

/// What the scripts saved with `gg.save`, by name, each a table's value.
///
/// It's a saved resource, so snapshots, rollback and lockstep joiners keep it, and a scene change
/// leaves it. The hash doesn't read it, like the world's other resources. What scripts do with it
/// shows in the hash.
///
/// It keeps what each save holds, so a mod's `gg.save` holds them together to [`MOST_VALUES`] and
/// [`MOST_TEXT`]. A game's own scripts save as much as they like under several names, as they add
/// to the world. [`load`](Saved::load) counts them again.
#[derive(Clone, Debug, Default)]
pub(crate) struct Saves {
    saved: BTreeMap<String, Kept>,
    /// What all of `saved` holds.
    size: Size,
    /// Only `keep` changes the saves. A client needn't serialize them again each predicted tick.
    digest: std::sync::OnceLock<u64>,
}

impl PartialEq for Saves {
    fn eq(&self, other: &Self) -> bool {
        self.saved == other.saved && self.size == other.size
    }
}

/// A save: its value, and what it holds.
#[derive(Clone, Debug, PartialEq)]
struct Kept {
    value: Value,
    size: Size,
}

/// What a save holds: its values, tables included, and the bytes of its strings, its keys' and
/// name's included.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Size {
    values: usize,
    text: usize,
}

impl Size {
    /// What it measures in the world ([`World::measure`]): [`VALUE_BYTES`] and [`FIELD_BYTES`] a
    /// value, as reflection holds a struct's field, and the strings' bytes.
    fn bytes(self) -> u64 {
        let values = self.values as u64 * (VALUE_BYTES + FIELD_BYTES);
        values.saturating_add(self.text as u64)
    }
}

impl Saves {
    /// Whether nothing is saved.
    pub(crate) fn is_empty(&self) -> bool {
        self.saved.is_empty()
    }

    /// Saves of `value` as save `name` alone, for tests.
    #[cfg(test)]
    pub(crate) fn of(name: &str, value: Value) -> Self {
        let mut saves = Self::default();
        let size = size_of(name, &value);
        saves.keep(name.to_owned(), value, size);
        saves
    }

    /// What the saves measure in the world, as [`Size::bytes`] says.
    pub(super) fn bytes(&self) -> u64 {
        self.size.bytes()
    }

    /// Keeps `value`, which holds `size`, as save `name`, in place of what it held.
    fn keep(&mut self, name: String, value: Value, size: Size) {
        self.digest.take();
        if let Some(Kept { size: old, .. }) = self.saved.insert(name, Kept { value, size }) {
            self.size.values -= old.values;
            self.size.text -= old.text;
        }
        self.size.values = self.size.values.saturating_add(size.values);
        self.size.text = self.size.text.saturating_add(size.text);
    }
}

impl Saved for Saves {
    const NAME: &'static str = "saves";

    fn prediction_digest(&self, world: &World) -> Option<u64> {
        if let Some(&digest) = self.digest.get() {
            return Some(digest);
        }
        let digest = gg_world::ecs::text_digest(&self.save(world).ok()?);
        Some(*self.digest.get_or_init(|| digest))
    }

    /// Writes a list of `(name, value)`, in the order of the names. No save holds an entity, so
    /// the text names none.
    fn save(&self, world: &World) -> Result<String> {
        let saves = self.saved.iter().map(|(name, kept)| {
            Value::Struct(vec![
                (Ident::Borrowed("name"), Value::String(name.clone())),
                (Ident::Borrowed("value"), kept.value.clone()),
            ])
        });
        let mut out = String::new();
        text::write(&mut out, &Value::List(saves.collect()), world);
        Ok(out)
    }

    /// Reads and validates each save against `gg.save`'s key, value, depth, count and size rules.
    ///
    /// Fails with `snapshot.bad` for text [`save`](Self::save) couldn't have written.
    fn load(line: &str, world: &World) -> Result<Self> {
        let bad = |what: &str| {
            let message = if line.len() <= 128 {
                format!("`{line}` isn't the scripts' saves: {what}")
            } else {
                format!("the scripts' saves aren't valid: {what}")
            };
            Error::new(gg_world::codes::SNAPSHOT_BAD, message)
        };
        let value = Text::parse(line, 1)
            .map_err(|error| bad(&format!("{error:#}")))?
            .value(world);
        let Value::List(saves) = value else {
            return Err(bad("it isn't a list"));
        };
        let mut saved = Self::default();
        for save in saves {
            let Value::Struct(fields) = save else {
                return Err(bad("a save isn't a name and a value"));
            };
            if fields.len() != 2 {
                return Err(bad("a save isn't a name and a value"));
            }
            let field = |name: &str| fields.iter().find(|(field, _)| field == name);
            let (Some((_, Value::String(name))), Some((_, value))) =
                (field("name"), field("value"))
            else {
                return Err(bad("a save isn't a name and a value"));
            };
            if saved.saved.contains_key(name) {
                return Err(bad(&format!("save `{name}` is listed twice")));
            }
            let size = validate_save(name, value).map_err(|why| bad(&why))?;
            saved.keep(name.clone(), value.clone(), size);
        }
        Ok(saved)
    }

    fn load_sent(line: &str, world: &World) -> Result<Self> {
        let mut saved = Self::load(line, world)?;
        // A server already sent the saves in the same order as `save` above.
        saved.digest = gg_world::ecs::text_digest(line).into();
        Ok(saved)
    }
}

/// Validates a loaded save against `gg.save`'s key, value, depth, finite-number and size limits.
fn validate_save(name: &str, value: &Value) -> std::result::Result<Size, String> {
    if name.is_empty() || name.len() > NAME {
        return Err(format!("save name `{name}` must be 1 to {NAME} bytes"));
    }
    if !matches!(value, Value::List(_) | Value::Struct(_)) {
        return Err(format!("save `{name}` isn't a table"));
    }
    let mut size = Size {
        values: 0,
        text: name.len(),
    };
    validate_value(name, value, 0, &mut size)?;
    Ok(size)
}

/// Walks `value` at `depth` tables in, validating types, finiteness, keys, depth and bounds.
fn validate_value(
    name: &str,
    value: &Value,
    depth: usize,
    size: &mut Size,
) -> std::result::Result<(), String> {
    size.values = size.values.saturating_add(1);
    if size.values > MOST_VALUES {
        return Err(format!(
            "save `{name}` holds more than {MOST_VALUES} values"
        ));
    }
    match value {
        Value::Bool(_) => Ok(()),
        &Value::F64(x) => {
            if !x.is_finite() {
                return Err(format!("save `{name}` holds a number that isn't finite"));
            }
            Ok(())
        }
        Value::Vec3(v) if v.is_finite() => Ok(()),
        Value::Vec4(v) if v.is_finite() => Ok(()),
        Value::Vec3(_) | Value::Vec4(_) => {
            Err(format!("save `{name}` holds a vector that isn't finite"))
        }
        Value::String(text) => {
            size.text = size.text.saturating_add(text.len());
            if size.text > MOST_TEXT {
                return Err(format!(
                    "save `{name}` holds more than {MOST_TEXT} bytes of strings"
                ));
            }
            Ok(())
        }
        Value::List(items) => {
            if depth >= DEPTH {
                return Err(format!("save `{name}` nests tables more than {DEPTH} deep"));
            }
            for item in items {
                validate_value(name, item, depth + 1, size)?;
            }
            Ok(())
        }
        Value::Struct(fields) => {
            if depth >= DEPTH {
                return Err(format!("save `{name}` nests tables more than {DEPTH} deep"));
            }
            let mut seen = BTreeSet::new();
            for (key, item) in fields {
                if !seen.insert(&**key) {
                    return Err(format!("save `{name}` holds key `{key}` twice"));
                }
                size.text = size.text.saturating_add(key.len());
                if size.text > MOST_TEXT {
                    return Err(format!(
                        "save `{name}` holds more than {MOST_TEXT} bytes of strings"
                    ));
                }
                validate_value(name, item, depth + 1, size)?;
            }
            Ok(())
        }
        _ => Err(format!(
            "save `{name}` holds a value kind that saves don't take"
        )),
    }
}

/// What `value`, save `name`'s, holds.
#[cfg(test)]
fn size_of(name: &str, value: &Value) -> Size {
    let mut size = Size {
        values: 0,
        text: name.len(),
    };
    let mut left = vec![value];
    while let Some(value) = left.pop() {
        size.values += 1;
        match value {
            Value::String(text) => size.text += text.len(),
            Value::Option(Some(held)) => left.push(held),
            Value::List(values) => left.extend(values),
            Value::Struct(fields) | Value::Variant(_, fields) => {
                for (key, value) in fields {
                    size.text += key.len();
                    left.push(value);
                }
            }
            _ => {}
        }
    }
    size
}

/// Adds `gg.save`, `gg.load` and `gg.quit` to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("save", super::hooks::function(lua, save)?)?;
    gg.raw_set("load", super::hooks::function(lua, load)?)?;
    gg.raw_set("quit", super::hooks::function(lua, quit)?)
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
/// The table is walked once and counted at each place that holds a table ([`Reader`]). The walk
/// pays the call's budget as it goes, so a save refused pays for what it walked. Each save alone is
/// held to [`MOST_VALUES`] and [`MOST_TEXT`]. A mod's is then held to them with all the others
/// ([`fits`]), and its copy is counted against the world's room ([`room::adds`]). Only then is it
/// copied.
///
/// A mod needs `write` of the whole world, because the game's own scripts read the saves.
fn save(lua: &Lua, (name, table): (Lua_, Lua_)) -> mlua::Result<()> {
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
        let mut reader = Reader::new(lua, shared, &name);
        let root = reader.table(&table, 0)?;
        let size = reader.size;
        let mut world = shared.world.borrow_mut();
        let saves = world.resource::<Saves>();
        let held = saves.map_or(Size::default(), |saves| saves.size);
        let old = saves.and_then(|saves| saves.saved.get(&name));
        let old = old.map_or(Size::default(), |kept| kept.size);
        if shared.held.is_some() {
            fits(&name, held, old, size)?;
        }
        let more = size.bytes().saturating_sub(old.bytes());
        room::adds(shared, &world, |_, _| more)?;
        let value = reader.copy(root);
        if world.resource::<Saves>().is_none() {
            world.insert_resource(Saves::default());
        }
        let saves = world.resource_mut::<Saves>().expect("inserted");
        saves.keep(name, value, size);
        world.asks().save = true;
        Ok(())
    })
}

/// Fails with `script.bad_argument` where a mod's save `name`, holding `size` in place of `old`,
/// would take what all saves hold, `held`, past [`MOST_VALUES`] or [`MOST_TEXT`]. A save holding no
/// more than `old` of either passes, so a mod replaces a save though a game's pass the most.
fn fits(name: &str, held: Size, old: Size, size: Size) -> mlua::Result<()> {
    let values = held.values - old.values + size.values;
    let text = held.text - old.text + size.text;
    let past = if values > MOST_VALUES && size.values > old.values {
        format!(
            "{values} values, past the most all saves hold together after a mod's, {MOST_VALUES}"
        )
    } else if text > MOST_TEXT && size.text > old.text {
        format!(
            "{text} bytes of strings, past the most all saves hold together after a mod's, \
             {MOST_TEXT}, keys and names included"
        )
    } else {
        return Ok(());
    };
    let message = format!("saving `{name}` would take the saves to {past}");
    Err(fail(codes::SCRIPT_BAD_ARGUMENT, message))
}

/// `gg.load(name)`: a new table of save `name`, as the last `gg.save` of it left it, or nil.
///
/// A mod needs `read` of the whole world, because the game's own scripts save. It pays first for
/// what it makes, by what the save holds, as `gg.data` pays for its values
/// ([`hooks::made_values`]). A game's call has room for the largest save. A mod's, whose budget is
/// smaller, loads none of more than about 30,000 values.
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
        let Some(kept) = saved else {
            return Ok(Lua_::Nil);
        };
        let Size { values, text } = kept.size;
        super::charge(lua, super::hooks::made_values(values as u64, text as u64))?;
        lua_of(lua, &kept.value)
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
        shared.world.borrow_mut().asks().quit = true;
        Ok(())
    })
}

/// Reads a save's table: walks each of its tables once, counting a table's copy at each place that
/// holds it, then copies the save from what the walk made.
///
/// A save is a struct of a table's string keys' values, sorted by name, or a list of an array's
/// (keys 1 to n). Its values are booleans, numbers, vectors, strings and tables.
///
/// - A table's walk costs its capacity, which its values don't show. So walking it once for each
///   place that holds it could hang the call, and copying it for each could take the process's
///   memory: tables 8 deep, each holding the next 20 times, copy over a billion values.
/// - The walk pays the call's budget as it goes: one of Luau's interrupts for each table walked,
///   its room before its walk passes each slot ([`hooks::roomed`]), each pair of it, and each value
///   of a table held again. So each value costs about one, and a walk refused, by its count or by
///   the budget, has paid for what it walked.
/// - A node holds the tables in it by place, not as copies.
/// - A pointer names one table for a whole read, because every table read is reachable from the
///   save and no Luau runs while reading.
/// - `pairs`' order may differ between peers: it follows tables' addresses for keys that are
///   tables. So the walk reads each of a table's keys, and pays for them, before any value, then
///   its values in their keys' order. What it pays, and where it fails, is then alike on every
///   peer, and errors name the save, not the place.
struct Reader<'s> {
    lua: &'s Lua,
    /// What holds the call's budget.
    shared: &'s Shared,
    /// The save's name.
    name: &'s str,
    /// What the save's copy holds, its name included, as the walk counted it so far.
    size: Size,
    /// Each table walked, by its pointer, as its place in `nodes`.
    tables: BTreeMap<*const c_void, usize>,
    nodes: Vec<Node>,
}

/// A table walked once, and what a copy of it holds.
struct Node {
    held: Holds,
    size: Size,
    /// Levels of tables in it, itself included: 1 if it holds no table.
    height: usize,
}

/// What a walked table holds.
enum Holds {
    /// Its values for keys 1 to its length.
    List(Vec<Item>),
    /// Its values by string key, sorted by key.
    Keyed(Vec<(String, Item)>),
}

/// A value in a walked table.
enum Item {
    /// A value that isn't a table.
    Value(Value),
    /// A table, by its place in [`Reader::nodes`].
    Table(usize),
}

impl<'s> Reader<'s> {
    fn new(lua: &'s Lua, shared: &'s Shared, name: &'s str) -> Self {
        Self {
            lua,
            shared,
            name,
            size: Size {
                values: 0,
                text: name.len(),
            },
            tables: BTreeMap::new(),
            nodes: Vec::new(),
        }
    }

    /// The node of `table`, `depth` tables in, counted as a copy.
    ///
    /// A table walked before isn't walked again. Where it nests too deep at this reach, it fails as
    /// a walk from here would.
    ///
    /// Fails with `script.bad_argument` where the save holds what a save can't, nests more than
    /// [`DEPTH`] deep, or holds more than [`MOST_VALUES`] or [`MOST_TEXT`] alone.
    fn table(&mut self, table: &Table, depth: usize) -> mlua::Result<usize> {
        let pointer = table.to_pointer();
        if let Some(&node) = self.tables.get(&pointer) {
            let Node { size, height, .. } = self.nodes[node];
            if depth + height > DEPTH {
                return Err(self.deep());
            }
            self.count(size)?;
            self.spend(size.values)?;
            return Ok(node);
        }
        if depth >= DEPTH {
            return Err(self.deep());
        }
        let before = self.size;
        self.count(Size { values: 1, text: 0 })?;
        self.spend(1)?;
        let room = hooks::roomed(self.lua, table)?;
        self.spend(usize::try_from(room).unwrap_or(usize::MAX))?;
        let length = table.raw_len();
        let (mut count, mut numbered, mut below) = (0, false, 0);
        // Every key is read before any value, and values in their keys' order. So what the walk
        // pays, and where it fails, doesn't follow `pairs`' order, which follows tables' addresses
        // for keys that are tables.
        let (mut keys, mut unreadable, mut odd) = (Vec::new(), false, None::<&str>);
        for pair in table.pairs::<Lua_, Lua_>() {
            // Each pair pays for its value, a number key's too. Values are read again below, paid
            // for here.
            self.spend(1)?;
            let (key, _) = pair?;
            count += 1;
            match key {
                Lua_::String(key) => match key.to_str() {
                    Ok(key) => keys.push(key.to_owned()),
                    Err(_) => unreadable = true,
                },
                Lua_::Integer(_) | Lua_::Number(_) => numbered = true,
                other => {
                    let kind = other.type_name();
                    odd = Some(odd.map_or(kind, |was| was.min(kind)));
                }
            }
        }
        if let Some(kind) = odd {
            return Err(self.bad(&format!("has a key that's a {kind}")));
        }
        if unreadable {
            return Err(self.bad("has a key that isn't UTF-8"));
        }
        let held = if length > 0 && count == length {
            let mut listed = Vec::with_capacity(length.min(MOST_VALUES));
            for index in 1..=length {
                let value: Lua_ = table.raw_get(index)?;
                let item = self.value(&value, depth + 1)?;
                below = below.max(self.height(&item));
                listed.push(item);
            }
            Holds::List(listed)
        } else if numbered {
            return Err(self.bad(
                "has a table with number keys other than an array's, 1 to its length, where a \
                 table is an array or keyed by strings",
            ));
        } else {
            let text = keys.iter().map(String::len).fold(0, usize::saturating_add);
            self.count(Size { values: 0, text })?;
            keys.sort_unstable();
            let mut keyed = Vec::with_capacity(keys.len());
            for key in keys {
                let value: Lua_ = table.raw_get(key.as_str())?;
                let item = self.value(&value, depth + 1)?;
                below = below.max(self.height(&item));
                keyed.push((key, item));
            }
            Holds::Keyed(keyed)
        };
        self.nodes.push(Node {
            held,
            size: Size {
                values: self.size.values - before.values,
                text: self.size.text - before.text,
            },
            height: 1 + below,
        });
        let node = self.nodes.len() - 1;
        self.tables.insert(pointer, node);
        Ok(node)
    }

    /// `value`, `depth` tables in, counted.
    ///
    /// Fails like [`table`](Self::table).
    fn value(&mut self, value: &Lua_, depth: usize) -> mlua::Result<Item> {
        if let Lua_::Table(table) = value {
            return self.table(table, depth).map(Item::Table);
        }
        self.count(Size { values: 1, text: 0 })?;
        Ok(Item::Value(match value {
            &Lua_::Boolean(b) => Value::Bool(b),
            &Lua_::Integer(n) => Value::F64(n as f64),
            &Lua_::Number(x) => {
                if !x.is_finite() {
                    return Err(self.bad("holds a number that isn't finite"));
                }
                Value::F64(x)
            }
            Lua_::Vector(v) => {
                if ![v.x(), v.y(), v.z(), v.w()].into_iter().all(f32::is_finite) {
                    return Err(self.bad("holds a vector that isn't finite"));
                }
                super::fields::vector_value(*v)
            }
            Lua_::String(text) => {
                self.count(Size {
                    values: 0,
                    text: text.as_bytes().len(),
                })?;
                let Ok(text) = text.to_str() else {
                    return Err(self.bad("holds a string that isn't UTF-8"));
                };
                Value::String(text.to_owned())
            }
            other => {
                let what = format!(
                    "holds a {}, where a save holds booleans, numbers, vectors, strings and tables",
                    other.type_name()
                );
                return Err(self.bad(&what));
            }
        }))
    }

    /// Takes `interrupts` from the running call's budget, for what the walk did.
    ///
    /// Fails as the budget's interrupt fails, past what's left of it, leaving the budget spent.
    fn spend(&self, interrupts: usize) -> mlua::Result<()> {
        self.shared.spend(interrupts, || {
            format!(
                "saving `{}` takes one for each table it walks, each pair of them, and each value \
                 of a table held again",
                self.name
            )
        })
    }

    /// Counts `more` toward the save's copy.
    ///
    /// Fails with `script.bad_argument` past [`MOST_VALUES`] or [`MOST_TEXT`], for a game's save
    /// too: a small table held at many places could copy past the process's memory.
    fn count(&mut self, more: Size) -> mlua::Result<()> {
        self.size.values = self.size.values.saturating_add(more.values);
        self.size.text = self.size.text.saturating_add(more.text);
        if self.size.values > MOST_VALUES {
            return Err(self.bad(&format!(
                "holds more than {MOST_VALUES} values, the most a save holds; a table held in two \
                 places counts twice"
            )));
        }
        if self.size.text > MOST_TEXT {
            return Err(self.bad(&format!(
                "holds more than {MOST_TEXT} bytes of strings, keys and its name included, the \
                 most a save holds; a string held in two places counts twice"
            )));
        }
        Ok(())
    }

    /// Levels of tables in `item`: 0 if it isn't one.
    fn height(&self, item: &Item) -> usize {
        match item {
            Item::Value(_) => 0,
            Item::Table(node) => self.nodes[*node].height,
        }
    }

    /// The `script.bad_argument` error that the save `what`.
    fn bad(&self, what: &str) -> mlua::Error {
        let message = format!("save `{}` {what}", self.name);
        fail(codes::SCRIPT_BAD_ARGUMENT, message)
    }

    /// The `script.bad_argument` error that the save nests past [`DEPTH`].
    fn deep(&self) -> mlua::Error {
        self.bad(&format!(
            "nests tables more than {DEPTH} deep, or holds itself"
        ))
    }

    /// A copy of `node` as a save's value. Its size was counted as it was reached.
    fn copy(&self, node: usize) -> Value {
        let item = |item: &Item| match item {
            Item::Value(value) => value.clone(),
            Item::Table(node) => self.copy(*node),
        };
        match &self.nodes[node].held {
            Holds::List(items) => Value::List(items.iter().map(item).collect()),
            Holds::Keyed(items) => Value::Struct(
                (items.iter())
                    .map(|(key, value)| (Ident::Owned(key.clone()), item(value)))
                    .collect(),
            ),
        }
    }
}

/// The saves that `bytes` hold, what an earlier run wrote as [`FILE`]. Fails with why, if they
/// don't read.
pub(crate) fn read(bytes: &[u8], world: &World) -> Result<Saves, String> {
    let line = str::from_utf8(bytes).map_err(|_| "it isn't UTF-8".to_owned())?;
    Saves::load(line.trim_end(), world).map_err(|error| format!("{error:#}"))
}

/// Warns `script.bad_saves` that [`FILE`] can't be read, and `why`. The scripts start with its
/// `backup`, if there is one, or else without saves.
pub(crate) fn unread(why: &str, backup: bool) {
    let instead = match backup {
        true => "their backup",
        false => "none",
    };
    warn!(
        code = codes::SCRIPT_BAD_SAVES.as_str(),
        file = FILE,
        "can't read the scripts' saves: {why}; the scripts start with {instead}"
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::super::tests::{called, called_within, code_of};
    use super::super::{GAME_BUDGET, Held, Host};
    use super::*;
    use crate::grant::Grant;

    /// Runs `gg.save(name, list)` in `host`, `list` a Luau expression.
    fn saving(host: &mut Host, world: &mut World, name: &str, list: &str) -> mlua::Result<()> {
        called(host, world, &format!("gg.save(\"{name}\", {list})"), ())
    }

    /// A save counts a table at each place that holds it, walking it once. So tables 7 deep, each
    /// holding the next 20 times, fail fast as past a million values, where copying them would
    /// make over a billion. The refusal names the save and leaves the saves as they were.
    #[test]
    fn a_save_counts_a_table_at_each_place_that_holds_it() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        saving(&mut host, &mut world, "kept", "{ 1 }").expect("saved");
        let before = line(&world);
        // 16^5, past a million values, then 20^7.
        for (levels, wide) in [(5, 16), (7, 20)] {
            let text = format!(
                "local t = {{ 1 }}\nfor _ = 1, {levels} do t = table.create({wide}, t) end\n\
                 gg.save(\"wide\", t)"
            );
            let start = Instant::now();
            let ran = called::<()>(&mut host, &mut world, &text, ());
            let took = start.elapsed();
            assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
            let message = ran.expect_err("refused").to_string();
            assert!(message.contains("save `wide`"), "{message}");
            assert!(message.contains("1000000 values"), "{message}");
            assert!(took < Duration::from_secs(1), "{text}: {took:?}");
            assert_eq!(line(&world), before, "{text}");
        }
    }

    /// A mod's save leaves all saves together at most a million values and 64 MiB of strings, names
    /// included. One past either is refused unless it holds no more than the save it replaces. So
    /// saves past the limits still load, and a mod saves them again as large.
    #[test]
    fn a_mod_s_saves_hold_all_to_a_million_values_and_64_mib_of_strings() {
        // Memory for the 40 MiB strings its calls are given.
        let held = Held::new("saver".to_owned(), Grant::all());
        let mut host = Host::new(Some((held, 1 << 28))).expect("Luau starts");
        let mut world = World::default();
        // 600,001 values, the table's included.
        saving(&mut host, &mut world, "a", "table.create(600000, 1)").expect("within");
        let refused = saving(&mut host, &mut world, "b", "table.create(399999, 1)");
        assert_eq!(code_of(&refused), Some("script.bad_argument"));
        saving(&mut host, &mut world, "b", "table.create(399998, 1)").expect("a million");
        saving(&mut host, &mut world, "a", "table.create(600000, 2)").expect("no more");
        let refused = saving(&mut host, &mut world, "c", "{}");
        assert_eq!(code_of(&refused), Some("script.bad_argument"), "past them");
        saving(&mut host, &mut world, "a", "{}").expect("less");
        saving(&mut host, &mut world, "b", "{}").expect("less");
        // Strings: 40 MiB, then 25 MiB more, past 64 MiB with the names. Rust makes them, as a
        // script's `string.rep` of 40 MiB runs past its budget.
        let strings = |host: &mut Host, world: &mut World, name: &str, megabytes: usize| {
            let text = format!("gg.save(\"{name}\", {{ ... }})");
            called::<()>(host, world, &text, "x".repeat(megabytes << 20))
        };
        strings(&mut host, &mut world, "s", 40).expect("within");
        let refused = strings(&mut host, &mut world, "t", 25);
        assert_eq!(code_of(&refused), Some("script.bad_argument"));
        strings(&mut host, &mut world, "t", 23).expect("within");

        // Saves past the limits, as a game's: two of 600,000 numbers each.
        let numbers = Value::List(vec![Value::F64(1.0); 600_000]);
        let save = |name: &str| {
            Value::Struct(vec![
                (Ident::Borrowed("name"), Value::String(name.to_owned())),
                (Ident::Borrowed("value"), numbers.clone()),
            ])
        };
        let mut old = String::new();
        text::write(&mut old, &Value::List(vec![save("a"), save("b")]), &world);
        let mut world = World::default();
        put(&mut world, &old).expect("saves past the limits load");
        saving(&mut host, &mut world, "a", "table.create(600000, 3)").expect("as large");
        let refused = saving(&mut host, &mut world, "c", "{}");
        assert_eq!(code_of(&refused), Some("script.bad_argument"));
        saving(&mut host, &mut world, "a", "{ 4 }").expect("smaller");
    }

    /// A game's own saves share no pool, with mods' or with each other: two names hold 600,000
    /// values each, and then, beside a mod's save that filled the pool, a third saves. Each save
    /// alone holds at most a million values.
    ///
    /// Where all saves shared one pool, the second failed, and so did any beside the mod's.
    #[test]
    fn a_game_s_saves_share_no_pool() {
        let mut game = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        for name in ["a", "b"] {
            saving(&mut game, &mut world, name, "table.create(600000, 1)").expect("saved");
        }
        let alone = "gg.save(\"c\", table.create(1000000, 1))";
        let alone = called_within::<()>(&mut game, &mut world, alone, (), GAME_BUDGET);
        let message = alone.expect_err("past a save's most").to_string();
        assert!(
            message.contains("1000000 values, the most a save holds"),
            "{message}"
        );

        let mut world = World::default();
        let held = Held::new("saver".to_owned(), Grant::all());
        let mut modded = Host::new(Some((held, 1 << 26))).expect("Luau starts");
        // Two, as one of a million values runs past a mod's budget.
        for name in ["m", "n"] {
            saving(&mut modded, &mut world, name, "table.create(499999, 1)").expect("within");
        }
        let full = saving(&mut modded, &mut world, "o", "{}");
        assert_eq!(code_of(&full), Some("script.bad_argument"), "full");
        saving(&mut game, &mut world, "a", "{ 1 }").expect("beside a mod's");
        let loaded = called::<usize>(&mut game, &mut world, "return #gg.load(\"a\")", ());
        assert_eq!(loaded.expect("loaded"), 1);
    }

    /// A table held in two places saves as two copies of it do, so the walk once changes no save's
    /// text. Tables nest 8 deep at most however they're shared, and a table holding itself nests
    /// past that.
    #[test]
    fn a_table_held_twice_saves_as_two_copies_do() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        world.register_saved::<Saves>().expect("registered");
        let lines = |host: &mut Host, world: &mut World, shared: &str, copied: &str| {
            saving(host, world, "x", shared).expect(shared);
            let shared = line(world);
            saving(host, world, "x", copied).expect(copied);
            (shared, line(world))
        };
        let (shared, copied) = lines(
            &mut host,
            &mut world,
            "(function() local s = { 1, \"two\", { z = true } } return { a = s, b = s } end)()",
            "{ a = { 1, \"two\", { z = true } }, b = { 1, \"two\", { z = true } } }",
        );
        assert_eq!(shared, copied);
        // As a save has always been: an array's list, keys sorted, numbers as `f64`s.
        let list = Value::List(vec![
            Value::F64(1.0),
            Value::String("two".to_owned()),
            Value::Struct(vec![(Ident::Owned("z".to_owned()), Value::Bool(true))]),
        ]);
        let fields = ["a", "b"].map(|key| (Ident::Owned(key.to_owned()), list.clone()));
        let mut kept = World::default();
        kept.insert_resource(Saves::of("x", Value::Struct(fields.into())));
        assert_eq!(copied, line(&kept));
        let predicted = world.prediction_resources().expect("saved");
        let mixed = "{ v = vector.create(1, 2, 3), n = -0.5, [\"two words\"] = false }";
        saving(&mut host, &mut world, "x", mixed).expect(mixed);
        assert_ne!(world.prediction_resources().expect("saved"), predicted);
        let fields = vec![
            (Ident::Owned("n".to_owned()), Value::F64(-0.5)),
            (Ident::Owned("two words".to_owned()), Value::Bool(false)),
            (
                Ident::Owned("v".to_owned()),
                Value::Vec3(Vec3::new(1.0, 2.0, 3.0)),
            ),
        ];
        kept.insert_resource(Saves::of("x", Value::Struct(fields)));
        assert_eq!(line(&world), line(&kept));
        // `deep(n)` is `n` tables deep. 6 fits 1 table and 2 tables above; 7 fits only 1.
        let deep = "local function deep(n)\n\
                        local d = { 1 }\n\
                        for _ = 2, n do d = { d } end\n\
                        return d\n\
                    end\n";
        let save = |n: u32| format!("{deep}local d = deep({n})\ngg.save(\"x\", {{ d, {{ d }} }})");
        called::<()>(&mut host, &mut world, &save(6), ()).expect("8 deep");
        let ran = called::<()>(&mut host, &mut world, &save(7), ());
        assert_eq!(code_of(&ran), Some("script.bad_argument"), "9 deep");
        let message = ran.expect_err("refused").to_string();
        assert!(
            message.contains("save `x` nests tables more than 8 deep"),
            "{message}"
        );
        let itself = "local t = {}\nt[1] = t\ngg.save(\"x\", t)";
        let ran = called::<()>(&mut host, &mut world, itself, ());
        assert_eq!(code_of(&ran), Some("script.bad_argument"), "itself");
    }

    /// A save's values cost the call one of Luau's interrupts each, before it copies them: a
    /// game's call its own budget, and a mod's calls their tick's.
    #[test]
    fn a_save_s_values_cost_the_call_s_budget() {
        let mut world = World::default();
        // `table.create` pays an interrupt for 2 slots: 200,000 here, and the save 400,000.
        let text = "local t = table.create(400000, 1)\ngg.save(\"x\", t)\nfor _ = 1, 500000 do end";
        let mut game = Host::new(None).expect("Luau starts");
        let held = Held::new("saver".to_owned(), Grant::all());
        let mut modded = Host::new(Some((held, 1 << 26))).expect("Luau starts");
        for host in [&mut game, &mut modded] {
            let ran = called::<()>(host, &mut world, text, ());
            let message = ran.expect_err("past the budget").to_string();
            assert!(message.contains("budget"), "{message}");
            let fits =
                "local t = table.create(400000, 1)\ngg.save(\"x\", t)\nfor _ = 1, 200000 do end";
            called::<()>(host, &mut world, fits, ()).expect("within the budget");
        }
    }

    /// A save reads each of a table's keys before any of its values. So a table holding a key a
    /// save can't hold is refused for what its keys cost, whatever `pairs`' order, which follows
    /// tables' addresses for keys that are tables. Peers whose tables lie elsewhere pay alike.
    #[test]
    fn what_a_save_pays_doesn_t_follow_pairs_order() {
        let held = Held::new("saver".to_owned(), Grant::all());
        let mut host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
        let mut world = World::default();
        // 64 keys holding 1,000 values each, and a key that's a table, new each time.
        let make = "local t = {}\n\
                    for i = 1, 64 do t[\"k\" .. i] = table.create(1000, 1) end\n\
                    t[{}] = true\n\
                    return t";
        let save = "local t = ...\nreturn pcall(gg.save, \"x\", t)";
        let spent: Vec<u32> = (0..8)
            .map(|_| {
                let table: Table = called(&mut host, &mut world, make, ()).expect("made");
                let (saved, _): (bool, Lua_) =
                    called(&mut host, &mut world, save, table).expect("ran");
                assert!(!saved, "a key that's a table");
                super::super::BUDGET - host.shared.budget.get()
            })
            .collect();
        assert!(spent.iter().all(|&paid| paid == spent[0]), "{spent:?}");
        // Far below the 64,000 values, though the error `pcall` catches costs some 2,000.
        assert!(spent[0] < 4000, "no value read: {spent:?}");
    }

    /// A save refused pays the budget for what it walked, number keys included. So a mod's loop of
    /// refused saves fails past its tick's budget soon, where each would walk a million values for
    /// one interrupt.
    #[test]
    fn refused_saves_pay_for_their_walks() {
        let held = Held::new("saver".to_owned(), Grant::all());
        let mut host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
        let mut world = World::default();
        for table in [
            // Past a save's values.
            "table.create(1000001, 1)",
            // Number keys that aren't an array's, which a save refuses once walked.
            "(function() local t = table.create(500000, 1) t[0] = 1 return t end)()",
        ] {
            let text = format!(
                "local t = {table}\n\
                 local refused = 0\n\
                 for _ = 1, 20 do\n\
                     if not pcall(gg.save, \"x\", t) then refused += 1 end\n\
                 end\n\
                 return refused"
            );
            let start = Instant::now();
            let ran = called::<u32>(&mut host, &mut world, &text, ());
            let message = ran.expect_err("past the budget").to_string();
            assert!(message.contains("ran past their budget"), "{message}");
            assert!(start.elapsed() < Duration::from_secs(10), "{table}");
            assert_eq!(line(&world), None, "{table}");
        }
    }

    /// `Saves::load` enforces the same key, value-type, depth, finiteness, string-size and
    /// value-count invariants as `gg.save`, failing with `snapshot.bad`.
    #[test]
    fn saves_load_enforces_key_type_depth_finite_size_and_count_limits() {
        let world = World::default();
        let entry = |name: &str, value: Value| {
            Value::Struct(vec![
                (Ident::Borrowed("name"), Value::String(name.to_owned())),
                (Ident::Borrowed("value"), value),
            ])
        };
        let encode = |entries: Vec<Value>| {
            let mut out = String::new();
            text::write(&mut out, &Value::List(entries), &world);
            out
        };
        let assert_bad = |entries: Vec<Value>, label: &str| {
            let raw = encode(entries);
            let error = Saves::load(&raw, &world).expect_err(label);
            assert_eq!(
                error.code(),
                gg_world::codes::SNAPSHOT_BAD,
                "{label}: {error}"
            );
        };

        // Invalid keys: empty name, name > 64 bytes, duplicate save names, duplicate struct keys,
        // and extra fields on the entry struct.
        assert_bad(vec![entry("", Value::Struct(vec![]))], "empty save name");
        assert_bad(
            vec![entry(&"a".repeat(NAME + 1), Value::Struct(vec![]))],
            "overlong save name",
        );
        assert_bad(
            vec![
                entry("dup", Value::Struct(vec![])),
                entry("dup", Value::Struct(vec![])),
            ],
            "duplicate save name",
        );
        assert_bad(
            vec![entry(
                "x",
                Value::Struct(vec![
                    (Ident::Borrowed("k"), Value::F64(1.0)),
                    (Ident::Borrowed("k"), Value::F64(2.0)),
                ]),
            )],
            "duplicate struct key",
        );
        assert_bad(
            vec![Value::Struct(vec![
                (Ident::Borrowed("name"), Value::String("x".to_owned())),
                (Ident::Borrowed("value"), Value::Struct(vec![])),
                (Ident::Borrowed("extra"), Value::Bool(true)),
            ])],
            "extra outer field",
        );

        // Invalid root / value types and depth > DEPTH.
        assert_bad(vec![entry("x", Value::F64(1.0))], "non-table root");
        assert_bad(
            vec![entry("x", Value::List(vec![Value::Int(1)]))],
            "disallowed value kind Int",
        );
        assert_bad(
            vec![entry("x", Value::List(vec![Value::Option(None)]))],
            "disallowed value kind Option",
        );
        let mut nested = Value::List(vec![Value::F64(1.0)]);
        for _ in 1..DEPTH {
            nested = Value::List(vec![nested]);
        }
        assert!(
            Saves::load(&encode(vec![entry("ok", nested.clone())]), &world).is_ok(),
            "depth {DEPTH} loads"
        );
        let too_deep = Value::List(vec![nested]);
        assert_bad(vec![entry("deep", too_deep)], "depth past DEPTH");

        // Non-finite numbers and vectors.
        for bad_num in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_bad(
                vec![entry("x", Value::List(vec![Value::F64(bad_num)]))],
                "non-finite f64",
            );
        }
        for bad_vec in [
            Vec3::new(f32::NAN, 0.0, 0.0),
            Vec3::new(0.0, f32::INFINITY, 0.0),
            Vec3::new(0.0, 0.0, f32::NEG_INFINITY),
        ] {
            assert_bad(
                vec![entry("x", Value::List(vec![Value::Vec3(bad_vec)]))],
                "non-finite vec3",
            );
        }

        // `gg.save` itself rejects non-finite numbers and vectors consistently.
        let mut host = Host::new(None).expect("Luau starts");
        let mut mut_world = World::default();
        for expr in [
            "{ n = 0/0 }",
            "{ n = math.huge }",
            "{ n = -math.huge }",
            "{ v = vector.create(0/0, 0, 0) }",
            "{ v = vector.create(0, math.huge, 0) }",
            "{ v = vector.create(0, 0, 0, math.huge) }",
        ] {
            let ran = saving(&mut host, &mut mut_world, "nf", expr);
            assert_eq!(code_of(&ran), Some("script.bad_argument"), "{expr}");
        }

        // Oversized string payload (> MOST_TEXT including name).
        assert_bad(
            vec![entry(
                "s",
                Value::List(vec![Value::String("x".repeat(MOST_TEXT))]),
            )],
            "string bytes past MOST_TEXT",
        );

        // Value count past MOST_VALUES (list itself + MOST_VALUES items = MOST_VALUES + 1).
        assert_bad(
            vec![entry(
                "c",
                Value::List(vec![Value::Bool(true); MOST_VALUES]),
            )],
            "value count past MOST_VALUES",
        );
    }
}
