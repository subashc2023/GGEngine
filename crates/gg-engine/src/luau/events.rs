//! `gg.send` and the tables `received` gets (docs/LUAU.md): scripts' side of
//! [`World::send`](crate::World::send).
//!
//! An event's fields go in sorted by name, so its values, their saved text and what scripts make of
//! them don't depend on Luau's table order. A mod needs `write` of the whole world to send one,
//! because the game's own scripts receive it. A mod's event counts what it holds against the
//! world's room before it's made ([`room`]).

use gg_core::math::Vec3;
use mlua::{LightUserData, Lua, LuaString, Table, Value as Lua_};

use super::entities::{self, argument};
use super::fields::{bits, handle, named, vector_of, vector3_of};
use super::{Shared, room, shared, shown};
use crate::Entity;
use crate::ecs::{FIELD_BYTES, SENT_BYTES, VALUE_BYTES};
use crate::grant::Capability;
use crate::reflect::{Ident, Value};

/// Adds `gg.send` to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("send", super::hooks::function(lua, send)?)
}

/// `gg.send(entity, name, event?, options?)`. The option `after` delays it by seconds
/// ([`World::send_after`](crate::World::send_after)).
fn send(_: &Lua, (entity, name, event, options): (Lua_, Lua_, Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "sends an event")?;
        let entity = entities::entity_arg("`gg.send`'s entity", entity)?;
        let Some(name) = name.as_string().and_then(|name| name.to_str().ok()) else {
            return Err(argument("`gg.send`'s name", "a string", &name));
        };
        let name = name.to_owned();
        shared.needs(
            || Capability::Write(None),
            || {
                format!(
                    "sending `{}`, which the game's scripts receive,",
                    shown(name.as_bytes())
                )
            },
        )?;
        if shared.held.is_some() {
            let bytes = bytes(shared, &name, &event)?;
            room::adds(shared, &shared.world.borrow(), |_, _| bytes)?;
        }
        let event = match event {
            Lua_::Nil => Value::Struct(Vec::new()),
            Lua_::Table(table) => fields_of(&name, &table)?,
            other => return Err(argument("`gg.send`'s event", "a table or nil", &other)),
        };
        let after = match options {
            Lua_::Nil => 0.0,
            Lua_::Table(options) => delay(&options)?,
            other => return Err(argument("`gg.send`'s options", "a table or nil", &other)),
        };
        let mut world = shared.world.borrow_mut();
        let sent = world.send_value_after(entity, &name, event, after);
        sent.map_err(|error| {
            let message = format!(
                "can't send `{}` to entity {}: {error:#}",
                shown(name.as_bytes()),
                named(&world, entity)
            );
            mlua::Error::external(gg_core::Error::new(error.code(), message))
        })
    })
}

/// The seconds until an event sent with `options` is received: its `after`, 0 without one.
///
/// Fails with `script.bad_option` for another option, or an `after` that isn't a number of seconds
/// from 0.
fn delay(options: &Table) -> mlua::Result<f64> {
    let bad =
        |message: String| mlua::Error::external(gg_core::Error::new("script.bad_option", message));
    let mut after = 0.0;
    for pair in options.pairs::<Lua_, Lua_>() {
        let (key, value) = pair?;
        let is_after = key
            .as_string()
            .is_some_and(|key| key.as_bytes() == b"after");
        if !is_after {
            let key = match &key {
                Lua_::String(key) => format!("`{}`", shown(&key.as_bytes())),
                other => format!("a {}", other.type_name()),
            };
            return Err(bad(format!(
                "`gg.send` has no option {key}: its option is `after`"
            )));
        }
        let seconds = match value {
            Lua_::Number(x) => x,
            Lua_::Integer(n) => n as f64,
            ref other => {
                let message = format!(
                    "`gg.send`'s `after` is a number of seconds, not a {}",
                    other.type_name()
                );
                return Err(bad(message));
            }
        };
        if seconds.is_nan() || seconds < 0.0 {
            return Err(bad(format!(
                "`gg.send`'s `after` is a number of seconds from 0, not {seconds}"
            )));
        }
        after = seconds;
    }
    Ok(after)
}

/// What event `name` of fields `event` measures once sent, as [`Events`](crate::ecs::Events) keeps
/// it: its name and each field's name and string, each value as reflection holds it.
///
/// Its walk of the fields pays the call's budget, an interrupt a pair, before the world's room
/// counts them. So a send the room refuses has paid for what it walked, and the copy's walk after
/// it costs no more.
fn bytes(shared: &Shared, name: &str, event: &Lua_) -> mlua::Result<u64> {
    let mut fields = 0u64;
    if let Lua_::Table(table) = event {
        for pair in table.pairs::<Lua_, Lua_>() {
            let walked = || {
                let name = shown(name.as_bytes());
                format!("sending `{name}` takes one for each pair of its event")
            };
            shared.spend(1, walked)?;
            let (key, value) = pair?;
            let text = room::text_bytes(&key).saturating_add(room::text_bytes(&value));
            fields = fields.saturating_add((VALUE_BYTES + FIELD_BYTES).saturating_add(text));
        }
    }
    let sent = SENT_BYTES + VALUE_BYTES + name.len() as u64;
    Ok(sent.saturating_add(fields))
}

/// The struct value of `table`, an event's fields, sorted by name.
///
/// Fails with `script.bad_argument` for a key that isn't a string, or a value that isn't a
/// boolean, number, vector, string or entity.
fn fields_of(name: &str, table: &Table) -> mlua::Result<Value> {
    let mut fields = Vec::new();
    for pair in table.pairs::<Lua_, Lua_>() {
        let (key, value) = pair?;
        let Some(key) = key.as_string().and_then(|key| key.to_str().ok()) else {
            let what = format!("a key of `{}`'s fields", shown(name.as_bytes()));
            return Err(argument(&what, "a string", &key));
        };
        let key = key.to_owned();
        let value = match value {
            Lua_::Boolean(b) => Value::Bool(b),
            Lua_::Integer(n) => Value::F64(n as f64),
            Lua_::Number(x) => Value::F64(x),
            Lua_::Vector(v) => Value::Vec3(Vec3::new(v.x(), v.y(), v.z())),
            Lua_::String(text) => Value::String(text.to_str()?.to_owned()),
            Lua_::LightUserData(data) if bits(data) == 0 => Value::Option(None),
            Lua_::LightUserData(data) => Value::Entity(entity_in(data)?),
            other => {
                let what = format!(
                    "`{}`'s field `{}`",
                    shown(name.as_bytes()),
                    shown(key.as_bytes())
                );
                let expected = "a boolean, number, vector, string or entity";
                return Err(argument(&what, expected, &other));
            }
        };
        fields.push((Ident::Owned(key), value));
    }
    fields.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(Value::Struct(fields))
}

/// The entity `data` is, as an event's field.
fn entity_in(data: LightUserData) -> mlua::Result<Entity> {
    Entity::from_bits(bits(data)).ok_or_else(|| {
        let message = "an event's field is an entity, not a field's handle".to_owned();
        mlua::Error::external(gg_core::Error::new("script.bad_argument", message))
    })
}

/// What `received` gets for `event` named `name`, a struct's value: the name, and a table of its
/// fields by name, each as [`lua_of`] makes it.
///
/// It pays first from the call's budget for what it makes: each value and table, and the bytes of
/// the name, the fields' names and strings ([`hooks::made_values`](super::hooks::made_values)).
/// Its sender paid once, but each type that receives it makes it again.
pub(super) fn delivered(lua: &Lua, name: &str, event: &Value) -> mlua::Result<(LuaString, Table)> {
    let (values, bytes) = made_of(event);
    let made = super::hooks::made_values(values, bytes.saturating_add(name.len() as u64));
    super::charge(lua, made)?;
    let Value::Struct(fields) = event else {
        unreachable!("an event is a struct's value");
    };
    Ok((lua.create_string(name)?, fields_table(lua, fields)?))
}

/// The values [`lua_of`] makes of `value`, tables included, and the bytes of their strings, fields'
/// names included.
fn made_of(value: &Value) -> (u64, u64) {
    let fields = |fields: &[(Ident, Value)]| {
        (fields.iter()).fold((1u64, 0u64), |(values, bytes), (name, value)| {
            let (more, text) = made_of(value);
            let bytes = bytes.saturating_add(text).saturating_add(name.len() as u64);
            (values.saturating_add(more), bytes)
        })
    };
    match value {
        Value::String(text) => (1, text.len() as u64),
        Value::Option(Some(held)) => made_of(held),
        Value::List(values) => (values.iter()).fold((1, 0), |(count, bytes), value| {
            let (more, text) = made_of(value);
            (count.saturating_add(more), bytes.saturating_add(text))
        }),
        Value::Struct(own) => fields(own),
        Value::Variant(name, own) if own.is_empty() => (1, name.len() as u64),
        Value::Variant(name, own) => {
            let (values, bytes) = fields(own);
            (
                values.saturating_add(1),
                bytes.saturating_add(name.len() as u64),
            )
        }
        _ => (1, 0),
    }
}

fn fields_table(lua: &Lua, fields: &[(Ident, Value)]) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, fields.len())?;
    for (name, value) in fields {
        table.raw_set(&**name, lua_of(lua, value)?)?;
    }
    Ok(table)
}

/// `value` as a script reads it.
///
/// - Numbers are numbers, vectors and quaternions vectors, and an entity its handle.
/// - A struct is a table of its fields, and a list an array.
/// - An enum's variant is its name, or with fields, a table of them with its name as `variant`.
/// - An option is its value, or nil. So is an asset's handle, or what reflection doesn't read.
pub(super) fn lua_of(lua: &Lua, value: &Value) -> mlua::Result<Lua_> {
    Ok(match value {
        &Value::Bool(b) => Lua_::Boolean(b),
        &Value::Int(n) => Lua_::Number(n as f64),
        &Value::UInt(n) => Lua_::Number(n as f64),
        &Value::F32(x) => Lua_::Number(x.into()),
        &Value::F64(x) => Lua_::Number(x),
        Value::String(text) => Lua_::String(lua.create_string(text)?),
        &Value::Vec2(v) => Lua_::Vector(vector3_of(v.extend(0.0))),
        &Value::Vec3(v) => Lua_::Vector(vector3_of(v)),
        &Value::Vec4(v) => Lua_::Vector(mlua::Vector::new(v.x, v.y, v.z, v.w)),
        &Value::DVec3(v) => Lua_::Vector(vector3_of(v.as_vec3())),
        &Value::Quat(q) => Lua_::Vector(vector_of(q)),
        &Value::Entity(entity) => Lua_::LightUserData(handle(entity.to_bits())),
        Value::Option(Some(held)) => lua_of(lua, held)?,
        Value::Option(None) => Lua_::Nil,
        Value::List(values) => {
            let list = lua.create_table_with_capacity(values.len(), 0)?;
            for value in values {
                list.raw_push(lua_of(lua, value)?)?;
            }
            Lua_::Table(list)
        }
        Value::Struct(fields) => Lua_::Table(fields_table(lua, fields)?),
        Value::Variant(name, fields) if fields.is_empty() => {
            Lua_::String(lua.create_string(&**name)?)
        }
        Value::Variant(name, fields) => {
            let table = fields_table(lua, fields)?;
            table.raw_set("variant", &**name)?;
            Lua_::Table(table)
        }
        _ => Lua_::Nil,
    })
}
