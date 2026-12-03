//! The data stage: mods' data scripts declaring prototypes, in load order, in one VM ([`stage`]);
//! and `gg.data`, `gg.item_kind` and `gg.item_name`, which read what it froze.

use std::collections::BTreeMap;

use gg_core::math::Vec3;
use gg_core::{Error, Result};
use mlua::chunk::ChunkMode;
use mlua::{Lua, LuaString, Table, Value as Lua_};

use super::compile::compiled;
use super::host::{bad, environment, lent};
use super::{BUDGET, Held, Host, Loading, shared};
use crate::World;
use crate::data::{Data, DataValue, Prototype};
use crate::grant::Grant;

/// The most memory the data stage's VM holds, as a mod's does.
const MEMORY: usize = 64 << 20;

/// The deepest a prototype's tables nest. Deeper is `data.bad`, as a table holding itself is.
const DEPTH: usize = 16;

/// A mod's part in the data stage: its name and its data scripts (path in its folder, text).
pub(super) struct Staged<'m> {
    pub(super) name: &'m str,
    pub(super) files: &'m [(String, String)],
}

/// Runs the data stage: each mod's data scripts, in `mods`' order, in one VM. Returns the data they
/// left, frozen.
///
/// - Each chunk sees the global `data`: `data.raw[kind][name]` is a prototype, and
///   `data.extend(list)` adds each prototype of `list` by its `type` and `name`. A later mod reads
///   and changes what earlier ones left.
/// - Chunks are held like a mod's: the sandbox, a budget of a million interrupts each, 64 MiB.
///   They change no world: `gg`'s calls that would fail with `script.loading`, and those that need
///   a capability fail with `mod.ungranted`.
/// - After each mod, what `data.raw` holds is read and checked, so a failure names the mod that
///   made it.
///
/// Fails with the index of the mod that failed and why:
///
/// - `data.bad`: a chunk failed, declared a component, or left a value that isn't data, or a
///   prototype of the engine's kinds that doesn't read ([`check`]).
/// - The chunk's own refusal, such as `script.pow` or `script.loading`.
pub(super) fn stage(mods: &[Staged<'_>]) -> std::result::Result<Data, (usize, Error)> {
    let _zone = gg_core::zone!();
    let held = Held::new("data".to_owned(), Grant::default());
    let mut host = Host::new(Some((held, MEMORY))).map_err(|error| (0, error))?;
    let lua = host.lua.clone();
    let made = || -> mlua::Result<Table> {
        let (data, raw) = (lua.create_table()?, lua.create_table()?);
        data.raw_set("raw", &raw)?;
        let extend = lua.create_function(move |lua, list| extend(lua, &raw, list))?;
        data.raw_set("extend", extend)?;
        // `data.raw` stays the table `extend` fills.
        data.set_readonly(true);
        Ok(data)
    };
    let data = made().map_err(|error| (0, bad("the data stage", &error)))?;
    let mut world = World::default();
    let mut kinds = BTreeMap::new();
    for (index, staged) in mods.iter().enumerate() {
        let failed = |error: Error| (index, error);
        for (path, text) in staged.files {
            let path = format!("{}/{path}", staged.name);
            run(&mut host, &mut world, &data, &path, text).map_err(failed)?;
        }
        let raw: Table = data
            .raw_get("raw")
            .map_err(|error| failed(bad("data", &error)))?;
        kinds = read(staged.name, &raw).map_err(failed)?;
        check(staged.name, &kinds).map_err(failed)?;
    }
    Ok(Data::freeze(kinds))
}

/// Runs the data script `text` at `path`, with `data` in its globals.
fn run(host: &mut Host, world: &mut World, data: &Table, path: &str, text: &str) -> Result<()> {
    let bytecode = compiled(path, text)?;
    let env = environment(&host.lua).map_err(|error| bad(path, &error))?;
    env.raw_set("data", data.clone())
        .map_err(|error| bad(path, &error))?;
    *host.shared.loading.borrow_mut() = Some(Loading::new(path, None));
    let (lua, shared) = (&host.lua, &host.shared);
    let ran = lent(shared, world, || {
        let chunk = lua.load(&bytecode[..]).set_name(format!("={path}"));
        let chunk = chunk.set_mode(ChunkMode::Binary).set_environment(env);
        shared.budget.set(BUDGET);
        chunk.into_function()?.call::<()>(())
    });
    let loading = host.shared.loading.borrow_mut().take();
    let loading = loading.expect("the data script's loading is kept until it's run");
    if let Err(error) = ran {
        let refused = loading.refused;
        return Err(refused.unwrap_or_else(|| data_bad(format!("{path}: {error}"))));
    }
    if let Some(declared) = loading.declared {
        let what = format!(
            "{path} declares `{}`, but a data script declares prototypes, not components",
            declared.component
        );
        return Err(data_bad(what));
    }
    Ok(())
}

/// `data.extend(prototypes)`: puts each prototype of the list in `data.raw`, by its `type` and
/// `name`, replacing one of the same.
fn extend(lua: &Lua, raw: &Table, list: Table) -> mlua::Result<()> {
    for (at, prototype) in list.sequence_values::<Lua_>().enumerate() {
        let Lua_::Table(prototype) = prototype? else {
            let message = format!("`data.extend`'s item {} isn't a prototype's table", at + 1);
            return Err(mlua::Error::external(data_bad(message)));
        };
        let field = |key: &str| match prototype.raw_get::<Lua_>(key) {
            Ok(Lua_::String(text)) => Ok(text),
            _ => {
                let message = format!(
                    "`data.extend`'s item {} has no `{key}`, a string, which every prototype has",
                    at + 1
                );
                Err(mlua::Error::external(data_bad(message)))
            }
        };
        let (kind, name) = (field("type")?, field("name")?);
        let kinds = match raw.raw_get::<Lua_>(&kind)? {
            Lua_::Table(kinds) => kinds,
            _ => {
                let kinds = lua.create_table()?;
                raw.raw_set(&kind, &kinds)?;
                kinds
            }
        };
        kinds.raw_set(name, prototype)?;
    }
    Ok(())
}

/// The `data.bad` error saying `what`.
fn data_bad(what: String) -> Error {
    Error::new("data.bad", what)
}

/// Reads `raw`, `data.raw` after mod `name`'s scripts, as kinds of prototypes.
///
/// Fails with `data.bad`, naming the mod and the key, where a key isn't a string, a value isn't a
/// bool, a finite number, a string, a vector or a table of them, a table is both list and keyed,
/// tables nest past [`DEPTH`], or a prototype's `type` or `name` isn't where it is.
fn read(name: &str, raw: &Table) -> Result<BTreeMap<String, BTreeMap<String, Prototype>>> {
    let bad = |what: String| data_bad(format!("mod `{name}`: {what}"));
    let mut kinds = BTreeMap::new();
    for pair in raw.pairs::<Lua_, Lua_>() {
        let (kind, prototypes) = pair.map_err(|error| bad(error.to_string()))?;
        let kind =
            key_of(&kind).ok_or_else(|| bad("`data.raw` has a key that isn't a string".into()))?;
        let Lua_::Table(prototypes) = prototypes else {
            return Err(bad(format!(
                "`data.raw.{kind}` isn't a table of prototypes"
            )));
        };
        let mut named = BTreeMap::new();
        for pair in prototypes.pairs::<Lua_, Lua_>() {
            let (key, prototype) = pair.map_err(|error| bad(error.to_string()))?;
            let at = format!("data.raw.{kind}");
            let key =
                key_of(&key).ok_or_else(|| bad(format!("`{at}` has a key that isn't a string")))?;
            let at = format!("{at}[\"{key}\"]");
            let Lua_::Table(prototype) = prototype else {
                return Err(bad(format!("`{at}` isn't a prototype's table")));
            };
            let DataValue::Table(mut values) =
                value_of(&Lua_::Table(prototype), &at, 0).map_err(bad)?
            else {
                return Err(bad(format!("`{at}` is a list, not a prototype's table")));
            };
            for (field, wanted) in [("type", &kind), ("name", &key)] {
                match values.remove(field) {
                    None => {}
                    Some(DataValue::Text(text)) if text == *wanted => {}
                    Some(_) => {
                        return Err(bad(format!(
                            "`{at}.{field}` isn't `{wanted}`, where it's kept"
                        )));
                    }
                }
            }
            named.insert(key, values);
        }
        kinds.insert(kind, named);
    }
    Ok(kinds)
}

/// The text of `key`, if it's a UTF-8 string.
fn key_of(key: &Lua_) -> Option<String> {
    match key {
        Lua_::String(text) => text.to_str().ok().map(|text| text.to_owned()),
        _ => None,
    }
}

/// `value` as data, at `at`, `depth` tables in. Returns what's wrong otherwise.
fn value_of(value: &Lua_, at: &str, depth: usize) -> std::result::Result<DataValue, String> {
    Ok(match value {
        Lua_::Boolean(b) => DataValue::Bool(*b),
        Lua_::Integer(n) => DataValue::Number(*n as f64),
        Lua_::Number(x) if x.is_finite() => DataValue::Number(*x),
        Lua_::Number(_) => return Err(format!("`{at}` isn't a finite number")),
        Lua_::Vector(v) => DataValue::Vector(Vec3::new(v.x(), v.y(), v.z())),
        Lua_::String(text) => match text.to_str() {
            Ok(text) => DataValue::Text(text.to_owned()),
            Err(_) => return Err(format!("`{at}` isn't UTF-8")),
        },
        Lua_::Table(table) => {
            if depth >= DEPTH {
                return Err(format!(
                    "`{at}` nests tables more than {DEPTH} deep, or holds itself"
                ));
            }
            let len = table.raw_len();
            let mut keyed = BTreeMap::new();
            let mut listed = Vec::with_capacity(len);
            let mut count = 0;
            for pair in table.pairs::<Lua_, Lua_>() {
                let (key, value) = pair.map_err(|error| format!("`{at}`: {error}"))?;
                count += 1;
                match &key {
                    Lua_::String(_) => {
                        let key = key_of(&key)
                            .ok_or_else(|| format!("`{at}` has a key that isn't UTF-8"))?;
                        let inner = format!("{at}.{key}");
                        keyed.insert(key, value_of(&value, &inner, depth + 1)?);
                    }
                    Lua_::Integer(_) | Lua_::Number(_) => {}
                    other => {
                        return Err(format!("`{at}` has a key that's a {}", other.type_name()));
                    }
                }
            }
            if keyed.is_empty() {
                if count != len {
                    return Err(format!(
                        "`{at}` has number keys other than 1 to its length, as a list's are"
                    ));
                }
                for index in 1..=len {
                    let value: Lua_ = table.raw_get(index).map_err(|error| error.to_string())?;
                    listed.push(value_of(&value, &format!("{at}[{index}]"), depth + 1)?);
                }
                DataValue::List(listed)
            } else if count != keyed.len() {
                return Err(format!("`{at}` has both string and number keys"));
            } else {
                DataValue::Table(keyed)
            }
        }
        other => {
            return Err(format!(
                "`{at}` is a {}, where data is a bool, a number, a string, a vector or a table",
                other.type_name()
            ));
        }
    })
}

/// Checks the prototypes of the kinds the engine reads, as docs/LUAU.md says,
/// after mod `name`.
///
/// Fails with `data.bad`, naming the mod, the prototype and its key.
fn check(name: &str, kinds: &BTreeMap<String, BTreeMap<String, Prototype>>) -> Result<()> {
    let bad = |what: String| Err(data_bad(format!("mod `{name}`: {what}")));
    let empty = BTreeMap::new();
    let items = kinds.get("item").unwrap_or(&empty);
    let recipes = kinds.get("recipe").unwrap_or(&empty);
    for (item, values) in items {
        if let Some(color) = values.get("color")
            && color.vector().is_none()
        {
            return bad(format!("item `{item}`'s `color` isn't a vector"));
        }
    }
    for (recipe, values) in recipes {
        match values.get("time").and_then(DataValue::number) {
            Some(time) if time > 0.0 => {}
            _ => return bad(format!("recipe `{recipe}`'s `time` isn't seconds above 0")),
        }
        for side in ["inputs", "outputs"] {
            let Some(listed) = values.get(side) else {
                continue;
            };
            let Some(listed) = listed.table() else {
                return bad(format!(
                    "recipe `{recipe}`'s `{side}` isn't a table of items' counts"
                ));
            };
            if listed.len() > crate::MACHINE_SLOTS {
                return bad(format!(
                    "recipe `{recipe}`'s `{side}` names more than {} items",
                    crate::MACHINE_SLOTS
                ));
            }
            for (item, count) in listed {
                if !items.contains_key(item) {
                    return bad(format!(
                        "recipe `{recipe}`'s `{side}` names `{item}`, which isn't an item"
                    ));
                }
                if !count.number().is_some_and(|count| {
                    count >= 1.0 && count.fract() == 0.0 && count <= f64::from(u16::MAX)
                }) {
                    return bad(format!(
                        "recipe `{recipe}`'s `{side}.{item}` isn't a whole count from 1 to {}",
                        u16::MAX
                    ));
                }
            }
        }
    }
    for (machine, values) in kinds.get("machine").unwrap_or(&empty) {
        if let Some(power) = values.get("power")
            && !power.number().is_some_and(|power| {
                power >= 0.0 && power.fract() == 0.0 && power <= f64::from(u32::MAX)
            })
        {
            return bad(format!(
                "machine `{machine}`'s `power` isn't a whole number from 0"
            ));
        }
        if let Some(speed) = values.get("speed")
            && !speed.number().is_some_and(|speed| speed > 0.0)
        {
            return bad(format!("machine `{machine}`'s `speed` isn't above 0"));
        }
        if let Some(listed) = values.get("recipes") {
            let Some(listed) = listed.list() else {
                return bad(format!(
                    "machine `{machine}`'s `recipes` isn't a list of recipes' names"
                ));
            };
            for recipe in listed {
                if !recipe
                    .text()
                    .is_some_and(|recipe| recipes.contains_key(recipe))
                {
                    return bad(format!(
                        "machine `{machine}`'s `recipes` names {recipe:?}, which isn't a recipe"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Installs `gg.data`, `gg.item_kind` and `gg.item_name` in `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("data", lua.create_function(data)?)?;
    gg.raw_set("item_kind", lua.create_function(item_kind)?)?;
    gg.raw_set("item_name", lua.create_function(item_name)?)?;
    Ok(())
}

/// `gg.data(kind, name)`: prototype `name` of `kind` as a new read-only table, or nil. Without a
/// name, every prototype of `kind`, by name.
///
/// It needs no capability: data is every mod's to read. It may be called in a chunk, which keeps
/// what it returns.
fn data(lua: &Lua, (kind, name): (LuaString, Option<LuaString>)) -> mlua::Result<Lua_> {
    shared(|shared| {
        let data = shared.data.borrow().borrow().clone();
        let kind = kind.to_str()?;
        let Some(name) = name else {
            let prototypes = data.of(&kind);
            let table = lua.create_table()?;
            for (name, prototype) in prototypes {
                table.raw_set(name, table_of(lua, prototype)?)?;
            }
            table.set_readonly(true);
            return Ok(Lua_::Table(table));
        };
        let Some(prototype) = data.get(&kind, &name.to_str()?) else {
            return Ok(Lua_::Nil);
        };
        Ok(Lua_::Table(table_of(lua, prototype)?))
    })
}

/// `values` as a new read-only Luau table.
fn table_of(lua: &Lua, values: &BTreeMap<String, DataValue>) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    for (key, value) in values {
        table.raw_set(key.as_str(), lua_of(lua, value)?)?;
    }
    table.set_readonly(true);
    Ok(table)
}

/// `value` as a Luau value.
fn lua_of(lua: &Lua, value: &DataValue) -> mlua::Result<Lua_> {
    Ok(match value {
        DataValue::Bool(b) => Lua_::Boolean(*b),
        DataValue::Number(x) => Lua_::Number(*x),
        DataValue::Text(text) => Lua_::String(lua.create_string(text)?),
        DataValue::Vector(v) => Lua_::Vector(mlua::Vector::new(v.x, v.y, v.z, 0.0)),
        DataValue::List(list) => {
            let table = lua.create_table_with_capacity(list.len(), 0)?;
            for value in list {
                table.raw_push(lua_of(lua, value)?)?;
            }
            table.set_readonly(true);
            Lua_::Table(table)
        }
        DataValue::Table(values) => Lua_::Table(table_of(lua, values)?),
    })
}

/// `gg.item_kind(name)`: the kind number of item `name` on a belt, or nil.
fn item_kind(_: &Lua, name: LuaString) -> mlua::Result<Option<u32>> {
    shared(|shared| Ok(shared.data.borrow().borrow().item_kind(&name.to_str()?)))
}

/// `gg.item_name(kind)`: the name of the item of kind number `kind`, or nil.
fn item_name(lua: &Lua, kind: f64) -> mlua::Result<Option<LuaString>> {
    shared(|shared| {
        let data = shared.data.borrow();
        let data = data.borrow();
        let name = (kind >= 0.0 && kind.fract() == 0.0 && kind <= f64::from(u32::MAX))
            .then(|| data.item_name(kind as u32))
            .flatten();
        name.map(|name| lua.create_string(name)).transpose()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the data stage over mods named `a`, `b`… holding one data script each.
    fn staged(scripts: &[&str]) -> std::result::Result<Data, (usize, Error)> {
        let names = ["a", "b", "c", "d"];
        let files: Vec<Vec<(String, String)>> = scripts
            .iter()
            .map(|text| vec![("data.luau".to_owned(), (*text).to_owned())])
            .collect();
        let mods: Vec<Staged<'_>> = (files.iter().zip(names))
            .map(|(files, name)| Staged { name, files })
            .collect();
        stage(&mods)
    }

    /// Data that doesn't read fails with `data.bad`, naming the mod that left it and the key.
    #[test]
    fn bad_data_names_its_mod_and_key() {
        let item = "data.extend({{type = \"item\", name = \"ore\"}})";
        let cases = [
            (
                "data.extend({{type = \"recipe\", name = \"r\", time = 0}})",
                "recipe `r`'s `time`",
            ),
            (
                "data.extend({{type = \"recipe\", name = \"r\", time = 1, inputs = {gold = 1}}})",
                "recipe `r`'s `inputs` names `gold`",
            ),
            (
                "data.extend({{type = \"recipe\", name = \"r\", time = 1, outputs = {ore = 0.5}}})",
                "recipe `r`'s `outputs.ore`",
            ),
            (
                "data.extend({{type = \"machine\", name = \"m\", power = -1}})",
                "machine `m`'s `power`",
            ),
            (
                "data.extend({{type = \"machine\", name = \"m\", recipes = {\"none\"}}})",
                "machine `m`'s `recipes`",
            ),
            (
                "data.extend({{type = \"recipe\", name = \"r\", time = 1,\n\
                    inputs = {a = 1, b = 1, c = 1, d = 1, e = 1}}})",
                "names more than 4 items",
            ),
            ("data.raw.item.ore.color = 3", "item `ore`'s `color`"),
            ("data.raw.item.ore.f = function() end", "].f` is a function"),
            ("data.extend({{type = \"item\"}})", "has no `name`"),
            ("error(\"no\")", "no"),
            ("gg.declare(\"Mine\", {})", "declares `Mine`"),
        ];
        for (script, says) in cases {
            let (at, error) = staged(&[item, script]).expect_err(script);
            let message = error.to_string();
            assert_eq!((at, error.code()), (1, "data.bad"), "{script}: {message}");
            assert!(message.contains(says), "{script}: {message}");
        }
        assert_eq!(staged(&[item]).expect("data").items(), 1);
        let (_, error) = staged(&["local a = 2 ^ 3"]).expect_err("a power");
        assert_eq!(error.code(), "script.pow");
    }

    /// A data script reaches no world: calls that change one fail as a loading chunk's do, and those
    /// needing a capability fail as ungranted.
    #[test]
    fn a_data_script_reaches_no_world() {
        let (_, error) = staged(&["gg.spawn()"]).expect_err("a spawn");
        assert_eq!(error.code(), "script.loading");
        let (_, error) = staged(&["gg.component(\"Transform\")"]).expect_err("a type");
        assert_eq!(error.code(), "mod.ungranted");
    }
}
