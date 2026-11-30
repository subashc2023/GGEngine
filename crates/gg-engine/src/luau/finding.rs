//! `gg.each`, `gg.has` and `gg.find` (docs/LUAU.md): which entities have a component, or a name.
//!
//! What they find goes by entity ID, like `gg.contacts` does. So every peer, replay and restored
//! run finds alike, at any tables the entities moved between. A mod needs `read` of the component
//! it asks about, and `read:Name` to find by name.

use std::sync::Arc;

use gg_core::Error;
use mlua::{Lua, Table, Value as Lua_};

use super::api::text_of;
use super::entities::argument;
use super::fields::{bits, handle};
use super::{Shared, shared, ungranted};
use crate::{Entity, Name};

/// Adds this module's functions to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("each", lua.create_function(each)?)?;
    gg.raw_set("has", lua.create_function(has)?)?;
    gg.raw_set("find", lua.create_function(find)?)?;
    Ok(())
}

/// `gg.each(component)`: an array of the living entities with `component`, by ID. Allocates the
/// array.
fn each(lua: &Lua, component: Lua_) -> mlua::Result<Table> {
    shared(|shared| {
        let component = type_arg(shared, "`gg.each`'s component", &component)?;
        reads(shared, &component, "listing the entities with")?;
        let world = shared.world.borrow();
        let listed = world.entities(Some(&component));
        let listed = listed.map_err(|error| unknown(&component, &error))?;
        let mut found = shared.found.borrow_mut();
        found.clear();
        found.extend(listed);
        // IDs are unique, so no two compare equal.
        found.sort_unstable_by_key(|&entity| world.id(entity));
        let array = lua.create_table_with_capacity(found.len(), 0)?;
        for (i, &entity) in (1..).zip(found.iter()) {
            array.raw_set(i, Lua_::LightUserData(handle(entity.to_bits())))?;
        }
        Ok(array)
    })
}

/// `gg.has(entity, component)`: false for a despawned entity, `gg.entity`, nil and a field's
/// handle, like `gg.alive` says of them. Allocates nothing once its VM has been given the name.
fn has(_: &Lua, (entity, component): (Lua_, Lua_)) -> mlua::Result<bool> {
    shared(|shared| {
        let entity = match entity {
            Lua_::Nil => None,
            Lua_::LightUserData(data) => Entity::from_bits(bits(data)),
            other => return Err(argument("`gg.has`'s entity", "an entity", &other)),
        };
        let component = type_arg(shared, "`gg.has`'s component", &component)?;
        reads(shared, &component, "asking whether an entity has")?;
        let world = shared.world.borrow();
        let Some(id) = world.component_named(&component) else {
            let error = world.entities(Some(&component)).err();
            let error = error.expect("no type is named so");
            return Err(unknown(&component, &error));
        };
        Ok(entity.is_some_and(|entity| world.has(entity, id)))
    })
}

/// `gg.find(name)`: the living entity whose [`Name`] is `name`, or nil.
///
/// Of several, it gives the one with the least ID. Allocates nothing once its VM has been given
/// the name.
fn find(_: &Lua, name: Lua_) -> mlua::Result<Lua_> {
    shared(|shared| {
        let Lua_::String(name) = name else {
            return Err(argument("`gg.find`'s name", "an entity's name", &name));
        };
        let name = text_of(shared, &name)?;
        reads(shared, "Name", "finding an entity by its")?;
        let world = shared.world.borrow();
        // `Name` is registered when an entity first has one. Unregistered, no entity has one.
        if world.component_named("Name").is_none() {
            return Ok(Lua_::Nil);
        }
        let named = world.entities(Some("Name")).expect("registered");
        let found = named
            .filter(|&entity| {
                world
                    .get::<Name>(entity)
                    .is_some_and(|held| *held.0 == *name)
            })
            .min_by_key(|&entity| world.id(entity));
        Ok(found.map_or(Lua_::Nil, |entity| {
            Lua_::LightUserData(handle(entity.to_bits()))
        }))
    })
}

/// The component type's name that argument `what`, `value`, is.
///
/// Fails with `script.bad_argument` for a value that isn't a string, and like mlua does for one
/// that isn't UTF-8.
fn type_arg(shared: &Shared, what: &str, value: &Lua_) -> mlua::Result<Arc<str>> {
    match value {
        Lua_::String(name) => text_of(shared, name),
        other => Err(argument(what, "a component type's name", other)),
    }
}

/// Fails with `mod.ungranted` unless the scripts may read `component`, for `what`.
fn reads(shared: &Shared, component: &str, what: &str) -> mlua::Result<()> {
    if shared.may(component).0 {
        return Ok(());
    }
    let what = format!("{what} `{component}`");
    let message = ungranted(&format!("read:{component}"), &what);
    Err(mlua::Error::external(Error::new("mod.ungranted", message)))
}

/// `error`, `reflect.unknown_type`, from asking about `component`.
fn unknown(component: &str, error: &Error) -> mlua::Error {
    let message = format!("can't find the entities with `{component}`: {error:#}");
    mlua::Error::external(Error::new(error.code(), message))
}

#[cfg(test)]
mod tests {
    use gg_core::math::DVec3;
    use mlua::{FromLuaMulti, IntoLuaMulti, LightUserData};

    use super::super::host::lent;
    use super::super::{BUDGET, Held, Host};
    use super::*;
    use crate::grant::Grant;
    use crate::{Component, Place, World};

    /// A component that scripts find entities by.
    #[derive(Clone, Component)]
    struct Enemy {
        health: f32,
    }

    /// A component no entity has.
    #[derive(Clone, Component)]
    struct Boss;

    /// Runs `text` in `host`'s VM with `args` and `world` lent, like a tick does.
    fn call<R: FromLuaMulti>(
        host: &mut Host,
        world: &mut World,
        text: &str,
        args: impl IntoLuaMulti,
    ) -> mlua::Result<R> {
        let Host { lua, shared, .. } = host;
        lent(shared, world, || {
            shared.budget.set(BUDGET);
            lua.load(text).call(args)
        })
    }

    /// The code of the engine error `ran` failed with.
    fn code<R>(ran: mlua::Result<R>) -> &'static str {
        let Err(error) = ran else {
            panic!("refused");
        };
        let code = error.downcast_ref::<Error>().map(Error::code);
        code.unwrap_or_else(|| panic!("an engine's error: {error}"))
    }

    fn held(entity: Entity) -> LightUserData {
        handle(entity.to_bits())
    }

    /// A world with `Enemy` and `Boss` registered, and what it holds.
    ///
    /// - Three enemies, by ID. Two are named "Gate", which moves them to another table. A despawned
    ///   entity was named "Gate" too.
    /// - The one of those two with the least ID.
    /// - The keep: named, and no enemy.
    fn world() -> (World, [Entity; 3], Entity, Entity) {
        let mut world = World::default();
        world.register_all::<(Enemy, Boss)>().expect("described");
        let enemy = Enemy { health: 1.0 };
        let gate = || Name("Gate".to_owned());
        let gone = world.spawn((enemy.clone(), gate()));
        world.despawn(gone).expect("alive");
        let mut enemies = [(); 3].map(|()| world.spawn(enemy.clone()));
        world.insert(enemies[1], gate()).expect("alive");
        world.insert(enemies[2], gate()).expect("alive");
        let gated = [enemies[1], enemies[2]];
        let gated = gated.into_iter().min_by_key(|&entity| world.id(entity));
        let keep = world.spawn(Name("Keep".to_owned()));
        enemies.sort_by_key(|&entity| world.id(entity));
        (world, enemies, gated.expect("two"), keep)
    }

    /// `gg.each` lists the entities with a component by ID, at any of their tables. `gg.has` says
    /// whether one has it. `gg.find` gives the one with the least ID of those with a name, or nil.
    #[test]
    fn a_script_finds_entities_by_component_and_by_name() {
        let (mut world, enemies, gate, keep) = world();
        let mut host = Host::new(None).expect("Luau starts");
        let each: Vec<LightUserData> =
            call(&mut host, &mut world, "return gg.each(\"Enemy\")", ()).expect("listed");
        assert_eq!(each, enemies.map(held));
        let none: usize =
            call(&mut host, &mut world, "return #gg.each(\"Boss\")", ()).expect("listed");
        assert_eq!(none, 0);
        let text = "local a, b = ...\nreturn gg.has(a, \"Enemy\"), gg.has(b, \"Enemy\"), \
                    gg.has(a, \"Boss\"), gg.has(gg.entity, \"Enemy\"), gg.has(nil, \"Enemy\")";
        let has: (bool, bool, bool, bool, bool) =
            call(&mut host, &mut world, text, (held(enemies[0]), held(keep))).expect("asked");
        assert_eq!(has, (true, false, false, false, false));
        let text = "return gg.find(\"Gate\"), gg.find(\"Keep\"), gg.find(\"Moat\")";
        let found: (LightUserData, LightUserData, Option<LightUserData>) =
            call(&mut host, &mut world, text, ()).expect("found");
        assert_eq!(found, (held(gate), held(keep), None));
        world.despawn(enemies[0]).expect("alive");
        let text = "local gone = ...\nreturn #gg.each(\"Enemy\"), gg.has(gone, \"Enemy\")";
        let after: (usize, bool) =
            call(&mut host, &mut world, text, held(enemies[0])).expect("asked");
        assert_eq!(after, (2, false));
    }

    /// A type there isn't, or a value that isn't a name, fails with a code. A mod finds only what
    /// its grant lets it read. A world where no entity has a name finds none.
    #[test]
    fn finding_refuses_what_it_can_t_ask_about() {
        let (mut world, enemies, ..) = world();
        let mut host = Host::new(None).expect("Luau starts");
        let refusals = [
            ("gg.each(\"Nope\")", "reflect.unknown_type"),
            ("gg.has(..., \"Nope\")", "reflect.unknown_type"),
            ("gg.each(1)", "script.bad_argument"),
            ("gg.has(1, \"Enemy\")", "script.bad_argument"),
            ("gg.find(gg.entity)", "script.bad_argument"),
        ];
        for (text, expected) in refusals {
            let ran = call::<()>(&mut host, &mut world, text, held(enemies[0]));
            assert_eq!(code(ran), expected, "{text}");
        }
        let grant = Grant::parse(["read:Enemy"]).expect("capabilities");
        let held_mod = Held::new("finder".to_owned(), grant);
        let mut modded = Host::new(Some((held_mod, 1 << 24))).expect("Luau starts");
        let count: usize =
            call(&mut modded, &mut world, "return #gg.each(\"Enemy\")", ()).expect("granted");
        assert_eq!(count, 3);
        for text in [
            "gg.each(\"Boss\")",
            "gg.has(..., \"Boss\")",
            "gg.find(\"Gate\")",
        ] {
            let ran = call::<()>(&mut modded, &mut world, text, held(enemies[0]));
            assert_eq!(code(ran), "mod.ungranted", "{text}");
        }
        let mut bare = World::default();
        let found: Option<LightUserData> =
            call(&mut host, &mut bare, "return gg.find(\"Gate\")", ()).expect("found");
        assert_eq!(found, None);
    }

    /// `gg.play_sound` queues a sound by name from an entity, a point or nowhere. It allocates
    /// nothing for a name its VM has been given. Any other place is refused.
    #[test]
    fn a_script_queues_a_sound_by_name() {
        let (mut world, enemies, ..) = world();
        let mut host = Host::new(None).expect("Luau starts");
        let text = "local e = ...\ngg.play_sound(\"bell\", e)\n\
                    gg.play_sound(\"bell\", vector.create(1, 2, 3))\n\
                    gg.play_sound(\"chime\")\ngg.play_sound(\"chime\", gg.entity)";
        call::<()>(&mut host, &mut world, text, held(enemies[0])).expect("queued");
        let queue = world.resource::<crate::audio::Queue>().expect("queued");
        let queued: Vec<(&str, Place)> = queue.named().collect();
        let at = Place::At(DVec3::new(1.0, 2.0, 3.0));
        let places = [Place::On(enemies[0]), at, Place::Nowhere, Place::Nowhere];
        let names = ["bell", "bell", "chime", "chime"];
        assert_eq!(queued, names.into_iter().zip(places).collect::<Vec<_>>());
        let names = host.shared.names.borrow();
        let kept: Vec<&str> = names.iter().map(|(_, name)| &**name).collect();
        assert_eq!(kept, ["bell", "chime"]);
        drop(names);
        for text in ["gg.play_sound(1)", "gg.play_sound(\"bell\", 1)"] {
            let ran = call::<()>(&mut host, &mut world, text, ());
            assert_eq!(code(ran), "script.bad_argument", "{text}");
        }
    }
}
