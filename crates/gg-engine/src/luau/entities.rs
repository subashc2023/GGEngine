//! `gg.spawn`, `gg.despawn`, `gg.add`, `gg.remove`, `gg.teleport` and `gg.alive` (docs/LUAU.md; see
//! also [`Scripts`](super::Scripts)). Changes apply at once, like Rust code's calls do.
//!
//! A script's tick runs over a list of entities made as its pass starts, not over a query holding
//! the world. So changes made as scripts run are safe. An entity that is despawned, or without the
//! component, by its turn is passed over, like [`run_scripts`](crate::run_scripts) does.
//!
//! An entity ticks first at a VM's next run, the next tick, whichever pass comes later, if that
//! VM's scripts spawn it with, or give it, a script's component. The same holds for a component
//! riding on a component so gained. So the entity's start doesn't depend on the order of the
//! scripts' names. Another VM's scripts that run later in the tick tick it as their passes list
//! it: a mod's, after the game's or another mod's. They run in the order the layers run them, the
//! same on every peer.
//!
//! A chunk changes nothing of the world: no entity, field, tween, clip or parameter. The chunk runs
//! again as a lockstep joiner or a run restored from a snapshot loads it (`script.loading`).
//!
//! Each change allocates, so scripts spawn and despawn like Rust code does, not by the thousand per
//! tick. Errors are the engine's, with their codes. They name the component and the entity: by ID
//! while alive, else by handle.
//!
//! A mod's spawns and adds count what they copy into the world before copying it, against the
//! world's [`room`]: an entity, each component's default and the texts given. What they made past
//! that count, such as a prefab's instance or the tables its entities make, is counted once made,
//! and undone past the room. A mod's spawns also share [`SPAWNS`](super::SPAWNS) entities a tick,
//! a prefab's whole tree included (`mod.spawns`). A mod's add or removal counts the table its
//! entity would move to where none holds those types yet, so a removal that makes a table fails in
//! a full world.

use std::cell::Cell;

use gg_core::{Error, Result};
use gg_diag::About;
use mlua::{LightUserData, Lua, Table, Value as Lua_};

use super::fields::{bits, charge_map_refill, handle, named, text_in, value_of, vec3_of};
use super::{Field, Shared, fail, finding, hooks, room, shared, shown, ungranted};
use crate::codes;
use crate::ecs::{ComponentId, ENTITY_BYTES, Measured};
use crate::grant::Capability;
use crate::reflect::{Ident, Reflect, Type, Value, list};
use crate::{Entity, PrefabRoot, Transform, World};

/// Adds this module's functions to `gg`.
pub(super) fn register(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("spawn", super::hooks::function(lua, spawn)?)?;
    gg.raw_set("despawn", super::hooks::function(lua, despawn)?)?;
    gg.raw_set("add", super::hooks::function(lua, add)?)?;
    gg.raw_set("remove", super::hooks::function(lua, remove)?)?;
    gg.raw_set("teleport", super::hooks::function(lua, teleport)?)?;
    gg.raw_set("alive", super::hooks::function(lua, alive)?)?;
    Ok(())
}

/// Whether the VM's scripts gave `entity` component `id` in this run, by the module doc's rule.
///
/// They gave it if they spawned it, added it, or added one riding on a component gained so. It
/// costs at most two set lookups. The set is empty except where scripts change entities.
pub(super) fn fresh(shared: &Shared, entity: Entity, id: ComponentId) -> bool {
    let fresh = shared.fresh.borrow();
    !fresh.is_empty() && (fresh.contains(&(entity, None)) || fresh.contains(&(entity, Some(id))))
}

/// Notes that `entity` was given `rider`, riding on `on`. `rider` is fresh if `on` is.
pub(super) fn rides(shared: &Shared, entity: Entity, on: ComponentId, rider: ComponentId) {
    if fresh(shared, entity, on) {
        shared.fresh.borrow_mut().insert((entity, Some(rider)));
    }
}

/// `gg.spawn(components, options)`.
///
/// With a `prefab`, the components given replace the prefab's, and `Transform` is the identity if
/// not given. A mod needs `write` of some type and of each type it gives. With no components, a
/// `parent` or a `prefab`, it needs `write` of the whole world.
fn spawn(lua: &Lua, (components, options): (Lua_, Lua_)) -> mlua::Result<Lua_> {
    shared(|shared| {
        ticking(shared, "spawns")?;
        let components = table_arg("`gg.spawn`'s components", components)?;
        let options = table_arg("`gg.spawn`'s options", options)?;
        let given = components_in(&shared.world.borrow(), components)?;
        let (mut parent, mut prefab) = (None, None);
        for pair in options.iter().flat_map(Table::pairs::<Lua_, Lua_>) {
            let (key, value) = pair?;
            let key = match &key {
                Lua_::String(key) => key.to_str()?.to_owned(),
                _ => String::new(),
            };
            match (&*key, value) {
                ("parent", Lua_::LightUserData(data)) if bits(data) == 0 => {}
                ("parent", Lua_::LightUserData(data)) => parent = Some(target(data)?),
                ("prefab", Lua_::String(name)) => prefab = Some(name.to_str()?.to_owned()),
                _ => {
                    return Err(fail(
                        codes::SCRIPT_BAD_OPTION,
                        "a spawn's options are `parent`, an entity, and `prefab`, a prefab's ID or \
                         path",
                    ));
                }
            }
        }
        if let Some(held) = &shared.held {
            if !held.grant.writes_any() {
                let what = "spawning an entity";
                return Err(fail(
                    codes::MOD_UNGRANTED,
                    ungranted("write:<a type>", what),
                ));
            }
            let whole = if prefab.is_some() {
                Some("spawning a prefab, whose components it gives,")
            } else if parent.is_some() {
                Some("spawning an entity under another, whose children it changes,")
            } else if given.is_empty() {
                Some("spawning an entity without components")
            } else {
                None
            };
            if let Some(what) = whole {
                shared.needs(|| Capability::Write(None), || what.to_owned())?;
            }
            if let Some((name, _)) = given.iter().find(|(name, _)| !shared.may(name).1) {
                let name = shown(name.as_bytes());
                let what = format!("spawning an entity with `{name}`");
                return Err(fail(
                    codes::MOD_UNGRANTED,
                    ungranted(&format!("write:{name}"), &what),
                ));
            }
        }
        for (name, _) in &given {
            pay_made(lua, &shared.world.borrow(), name)?;
        }
        shared.can_spawn()?;
        let linked = prefab.is_some();
        let counted = room::adds(shared, &shared.world.borrow(), |world, kept| {
            // A prefab's root gets a `Transform` and its `PrefabRoot` too.
            let root = ["Transform", "PrefabRoot"].map(|name| (name, &[][..]));
            let root = root.into_iter().filter(|_| linked);
            let given = given
                .iter()
                .map(|(name, fields)| (name.as_str(), &fields[..]));
            let components = given.chain(root);
            let components =
                components.map(|(name, fields)| given_bytes(world, kept, name, fields));
            components.fold(ENTITY_BYTES, u64::saturating_add)
        })?;
        let mut world = shared.world.borrow_mut();
        let mut row: Vec<(Ident, Value)> = Vec::with_capacity(given.len() + 2);
        for (name, fields) in &given {
            let about = |error: Error| {
                let name = shown(name.as_bytes());
                let message = format!("can't spawn an entity with `{name}`: {error:#}");
                fail(error.code(), message)
            };
            row.push((
                name.clone().into(),
                made(&world, name, fields).map_err(about)?,
            ));
        }
        if let Some(prefab) = prefab {
            let assets = world.assets();
            let Some(found) = assets.prefab(&prefab) else {
                let message = assets.not_found("prefab", &prefab);
                return Err(fail(
                    gg_world::codes::ASSET_NO_PREFAB,
                    format!("can't spawn it: {message}"),
                ));
            };
            if !row.iter().any(|(name, _)| name == "Transform") {
                row.push(("Transform".into(), Transform::IDENTITY.to_value()));
            }
            row.push(("PrefabRoot".into(), PrefabRoot(found).to_value()));
        }
        let tables = world.tables().len();
        let spawned = world.spawn_named(parent, &row).map_err(|error| {
            let under = parent.map_or(String::new(), |parent| {
                format!(" under entity {}", named(&world, parent))
            });
            let message = format!("can't spawn an entity{under}: {error:#}");
            fail(error.code(), message)
        })?;
        // What the spawn made past its count: a prefab's instance, whose entities are found only as
        // it spawns, the room its numbers call for, as a sand grid's size does, unmade fog/navmesh
        // allocations, and the tables its entities made. Past the world's room, the spawn is
        // undone, and the tables stay counted.
        let made = room::added(shared, &world, |world, kept| {
            let tree = world.measure_tree(kept, spawned).saturating_sub(counted);
            tree.saturating_add(world.tables_bytes_from(tables))
                .saturating_add(room::tree_extra_bytes(world, spawned))
        });
        if let Err(error) = made {
            let undone = world.despawn(spawned);
            undone.expect("an entity just spawned despawns");
            return Err(error);
        }
        let count = if linked {
            world.tree_entities(spawned)
        } else {
            1
        };
        if let Err(error) = shared.spawned(count) {
            let undone = world.despawn(spawned);
            undone.expect("an entity just spawned despawns");
            return Err(error);
        }
        if let Err(error) = charge_tree_map_refill(lua, &world, spawned, linked) {
            let undone = world.despawn(spawned);
            undone.expect("an entity just spawned despawns");
            return Err(error);
        }
        shared.fresh.borrow_mut().insert((spawned, None));
        Ok(Lua_::LightUserData(handle(spawned.to_bits())))
    })
}

/// Charges any [`TileMap`](crate::TileMap) refill triggered by `root` (and its descendants when
/// `linked`, for a spawned prefab).
fn charge_tree_map_refill(
    lua: &Lua,
    world: &World,
    root: Entity,
    linked: bool,
) -> mlua::Result<()> {
    if world.component::<crate::TileMap>().is_none()
        || (world.component::<crate::TileGen>().is_none()
            && world.component::<crate::TerrainGen>().is_none())
    {
        return Ok(());
    }
    charge_map_refill(lua, world, root, None)?;
    if !linked {
        return Ok(());
    }
    let Ok(mut children) = world.children(root) else {
        return Ok(());
    };
    let Some(first) = children.next() else {
        return Ok(());
    };
    let mut stack = vec![first];
    stack.extend(children);
    while let Some(entity) = stack.pop() {
        charge_map_refill(lua, world, entity, None)?;
        if let Ok(kids) = world.children(entity) {
            stack.extend(kids);
        }
    }
    Ok(())
}

/// `gg.despawn(entity)`, like [`World::despawn`]. A mod needs `write` of the whole world, because
/// despawning takes every component of each entity.
fn despawn(_: &Lua, entity: Lua_) -> mlua::Result<()> {
    shared(|shared| {
        ticking(shared, "despawns")?;
        let entity = entity_arg("`gg.despawn`'s entity", entity)?;
        shared.needs(
            || Capability::Write(None),
            || {
                "despawning an entity, which takes all of its components and descendants,"
                    .to_owned()
            },
        )?;
        let mut world = shared.world.borrow_mut();
        world.despawn(entity).map_err(|error| {
            let message = format!("can't despawn entity {}: {error:#}", named(&world, entity));
            fail(error.code(), message)
        })
    })
}

/// `gg.add(entity, component, fields)`. Fields not in `fields` take their defaults.
fn add(lua: &Lua, (entity, component, fields): (Lua_, Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        ticking(shared, "gives components")?;
        let entity = entity_arg("`gg.add`'s entity", entity)?;
        let component = name_arg("`gg.add`'s component", &component)?;
        let fields = match fields {
            Lua_::Nil | Lua_::Table(_) => {
                fields_in(&component, table_arg("`gg.add`'s fields", fields)?)?
            }
            value if newtype(&shared.world.borrow(), &component) => bare(value),
            other => return Err(argument("`gg.add`'s fields", "a table or nil", &other)),
        };
        writes(shared, &component, "giving an entity")?;
        pay_made(lua, &shared.world.borrow(), &component)?;
        // The table the entity moves to counts too, where none holds its types yet.
        let table = Cell::new(0);
        let counted = room::adds(shared, &shared.world.borrow(), |world, kept| {
            let id = world.component_named(&component);
            table.set(id.map_or(0, |id| world.table_bytes_gaining(entity, Some(id))));
            given_bytes(world, kept, &component, &fields).saturating_add(table.get())
        })?;
        let counted = counted.saturating_sub(table.get());
        let mut world = shared.world.borrow_mut();
        let about = |world: &World, error: Error| {
            let entity = named(world, entity);
            let component = shown(component.as_bytes());
            let message = format!("can't give entity {entity} a `{component}`: {error:#}");
            fail(error.code(), message)
        };
        let value = made(&world, &component, &fields).map_err(|error| about(&world, error))?;
        let before_extra = if shared.held.is_some() {
            room::tree_extra_bytes(&world, entity)
        } else {
            0
        };
        let added = world.add_named(entity, &component, &value);
        added.map_err(|error| about(&world, error))?;
        let id = world.component_named(&component).expect("added");
        // What the component holds past its count (and any newly-induced fog/navmesh allocation),
        // as for a spawn, undone past the world's room.
        let made = room::added(shared, &world, |world, kept| {
            let row = world.row_bytes(kept, entity, id).saturating_sub(counted);
            let extra = room::tree_extra_bytes(world, entity).saturating_sub(before_extra);
            row.saturating_add(extra)
        });
        if let Err(error) = made {
            let undone = world.remove_named(entity, &component);
            undone.expect("a component just given is taken away");
            return Err(error);
        }
        let added_map = world.component::<crate::TileMap>() == Some(id);
        let added_gen = world.component::<crate::TileGen>() == Some(id)
            || world.component::<crate::TerrainGen>() == Some(id);
        if (added_map || added_gen)
            && let Err(error) =
                charge_map_refill(lua, &world, entity, if added_map { None } else { Some(id) })
        {
            let undone = world.remove_named(entity, &component);
            undone.expect("a component just given is taken away");
            return Err(error);
        }
        shared.fresh.borrow_mut().insert((entity, Some(id)));
        Ok(())
    })
}

/// What a component `component` given `fields` adds to the world's measure, as far as a count
/// before it's made can tell: the type at its default, and each text given as the field would hold
/// it ([`World::given_text_bytes`]). What its numbers call for counts once it's made.
fn given_bytes(
    world: &World,
    kept: &mut Measured,
    component: &str,
    fields: &[(String, Lua_)],
) -> u64 {
    let Some(id) = world.component_named(component) else {
        return 0;
    };
    let at_default = world.component_bytes(kept, id);
    let described = Described::of(world.fields_of(id));
    let texts = fields.iter().filter_map(|(name, value)| {
        let Lua_::String(text) = value else {
            return None;
        };
        let index = described.place(name)?;
        let index = u32::try_from(index).ok()?;
        Some(world.given_text_bytes(kept, id, index, &text.as_bytes()))
    });
    texts.fold(at_default, u64::saturating_add)
}

/// `gg.remove(entity, component)`.
fn remove(lua: &Lua, (entity, component): (Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        ticking(shared, "takes components away")?;
        let entity = entity_arg("`gg.remove`'s entity", entity)?;
        let component = name_arg("`gg.remove`'s component", &component)?;
        writes(shared, &component, "taking away")?;
        // The table the entity moves to counts, where none holds its types yet. A type scripts
        // don't take away counts nothing: the removal fails for it.
        room::adds(shared, &shared.world.borrow(), |world, _| {
            let id = world.unlinked_type(&component).ok();
            id.map_or(0, |id| world.table_bytes_losing(entity, id))
        })?;
        let mut world = shared.world.borrow_mut();
        if world.component_named(&component).is_none() {
            finding::pay_unknown(lua, &world, &component)?;
        }
        // Removing `Transform` from a down-scaled entity or ancestor resets its scale to 1, which
        // can grow a `NavMeshVolume` or `NavMeshVolume2D` subtree's baked columns.
        let tracked = shared.held.is_some().then(|| {
            let id = world.component_named(&component)?;
            if world.component::<Transform>() != Some(id) || !room::tracks_extra(&world, entity, id)
            {
                return None;
            }
            let was = world.get::<Transform>(entity).copied()?;
            Some((was, room::tree_extra_bytes(&world, entity)))
        });
        world.remove_named(entity, &component).map_err(|error| {
            let entity = named(&world, entity);
            let component = shown(component.as_bytes());
            let message = format!("can't take `{component}` away from entity {entity}: {error:#}");
            fail(error.code(), message)
        })?;
        if let Some((was, before_extra)) = tracked.flatten() {
            let more = room::tree_extra_bytes(&world, entity).saturating_sub(before_extra);
            if more > 0
                && let Err(error) = room::added(shared, &world, |_, _| more)
            {
                world
                    .insert(entity, was)
                    .expect("a transform just taken away is put back");
                return Err(error);
            }
        }
        Ok(())
    })
}

/// `gg.teleport(entity, position)`, like [`World::teleport`], its rotation and scale as they were.
///
/// A mod needs `write` of `Transform`. Moving a navmesh volume can make room for a row of cells
/// more, which counts once moved, and is undone past the world's room.
fn teleport(_: &Lua, (entity, position): (Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        ticking(shared, "teleports entities")?;
        let entity = entity_arg("`gg.teleport`'s entity", entity)?;
        let Lua_::Vector(to) = position else {
            return Err(argument("`gg.teleport`'s position", "a vector", &position));
        };
        writes(shared, "Transform", "moving an entity by its")?;
        let mut world = shared.world.borrow_mut();
        let id = world.component::<Transform>();
        let tracked =
            shared.held.is_some() && id.is_some_and(|id| room::tracks_extra(&world, entity, id));
        let before = tracked.then(|| {
            (
                world.get(entity).copied(),
                room::tree_extra_bytes(&world, entity),
            )
        });
        let to = Value::DVec3(vec3_of(to).as_dvec3());
        let moved = world
            .set_field(entity, "Transform", "translation", &to)
            .and_then(|_| world.reset_interpolation(entity));
        moved.map_err(|error| {
            let message = format!("can't teleport entity {}: {error:#}", named(&world, entity));
            fail(error.code(), message)
        })?;
        if let Some((Some(was), before)) = before {
            let more = room::tree_extra_bytes(&world, entity).saturating_sub(before);
            if more > 0
                && let Err(error) = room::added(shared, &world, |_, _| more)
            {
                *world.get_mut::<Transform>(entity).expect("just moved") = was;
                return Err(error);
            }
        }
        Ok(())
    })
}

/// `gg.alive(entity)`: false for `gg.entity`, nil, and a handle to a despawned entity.
///
/// No later entity in a despawned entity's slot equals its handle.
fn alive(_: &Lua, entity: Lua_) -> mlua::Result<bool> {
    shared(|shared| {
        let entity = match entity {
            Lua_::Nil => None,
            Lua_::LightUserData(data) => Entity::from_bits(bits(data)),
            other => return Err(argument("`gg.alive`'s entity", "an entity", &other)),
        };
        Ok(entity.is_some_and(|entity| shared.world.borrow().contains(entity)))
    })
}

/// `script.bad_argument`: argument `what` is `got`, not `expected`.
pub(super) fn argument(what: &str, expected: &str, got: &Lua_) -> mlua::Error {
    let message = format!("{what} is {expected}, not a {}", got.type_name());
    fail(codes::SCRIPT_BAD_ARGUMENT, message)
}

/// The number argument `what` is.
///
/// Fails with `script.bad_argument`, saying it's `expected`, for another kind. A caller checks the
/// number's range itself, because each says why in its own words.
pub(super) fn number_arg(what: &str, expected: &str, value: &Lua_) -> mlua::Result<f64> {
    match *value {
        Lua_::Number(x) => Ok(x),
        Lua_::Integer(n) => Ok(n as f64),
        _ => Err(argument(what, expected, value)),
    }
}

/// The entity that argument `what`, `value`, is, like [`target`] reads it.
///
/// Fails with `script.bad_argument` for a value that isn't light userdata, and like `target` does.
pub(super) fn entity_arg(what: &str, value: Lua_) -> mlua::Result<Entity> {
    match value {
        Lua_::LightUserData(data) => target(data),
        other => Err(argument(what, "an entity", &other)),
    }
}

/// The table argument `what` is, or none for nil.
///
/// Fails with `script.bad_argument` for another kind.
fn table_arg(what: &str, value: Lua_) -> mlua::Result<Option<Table>> {
    match value {
        Lua_::Nil => Ok(None),
        Lua_::Table(table) => Ok(Some(table)),
        other => Err(argument(what, "a table or nil", &other)),
    }
}

/// The name argument `what` is.
///
/// Fails with `script.bad_argument` for a value that isn't a UTF-8 string.
fn name_arg(what: &str, value: &Lua_) -> mlua::Result<String> {
    let name = match value {
        Lua_::String(name) => name.to_str().ok().map(|name| name.to_owned()),
        _ => None,
    };
    name.ok_or_else(|| argument(what, "a component type's name", value))
}

/// Fails with `script.loading` if a chunk is running, and refuses the script loading.
///
/// A call that `does` something is refused while a chunk runs; the module doc says why.
pub(super) fn ticking(shared: &Shared, does: &str) -> mlua::Result<()> {
    let mut loading = shared.loading.borrow_mut();
    let Some(loading) = loading.as_mut() else {
        return Ok(());
    };
    let message = format!(
        "a script {does} in its tick, not as its chunk runs, which runs again as a lockstep joiner \
         or a run restored from a snapshot loads it"
    );
    let error = Error::new(
        codes::SCRIPT_LOADING,
        format!("{}: {message}", loading.shown()),
    );
    loading.refused = Some(error);
    Err(fail(codes::SCRIPT_LOADING, message))
}

/// Fails with `mod.ungranted` unless the scripts may write `component`, for `what`.
fn writes(shared: &Shared, component: &str, what: &str) -> mlua::Result<()> {
    if shared.may(component).1 {
        return Ok(());
    }
    let component = shown(component.as_bytes());
    let what = format!("{what} `{component}`");
    Err(fail(
        codes::MOD_UNGRANTED,
        ungranted(&format!("write:{component}"), &what),
    ))
}

/// The entity `data` is, for a call that changes it.
///
/// Fails with `ecs.no_entity` for `gg.entity` and `reflect.wrong_kind` for a field's handle.
fn target(data: LightUserData) -> mlua::Result<Entity> {
    if bits(data) == 0 {
        let message = "`gg.entity` is no entity, but a field's default of none";
        return Err(fail(gg_world::codes::ECS_NO_ENTITY, message));
    }
    Entity::from_bits(bits(data)).ok_or_else(|| {
        let message = "that's a field's handle, not an entity";
        fail(gg_world::codes::REFLECT_WRONG_KIND, message)
    })
}

/// A spawn's `components`: each type's name and its fields ([`fields_in`], or [`bare`]).
///
/// They are sorted by name, so what a spawn refuses first doesn't depend on Luau's table order.
fn components_in(world: &World, components: Option<Table>) -> mlua::Result<Vec<(String, Fields)>> {
    let mut given = Vec::new();
    for pair in components.iter().flat_map(Table::pairs::<Lua_, Lua_>) {
        let (name, fields) = pair?;
        let Lua_::String(name) = name else {
            let message = format!(
                "a spawn's components are named by their types' names, not by a {}",
                name.type_name()
            );
            return Err(fail(gg_world::codes::REFLECT_UNKNOWN_TYPE, message));
        };
        let name = name.to_str()?.to_owned();
        let fields = match fields {
            Lua_::Table(fields) => fields_in(&name, Some(fields))?,
            value if newtype(world, &name) => bare(value),
            other => {
                let message = format!(
                    "a spawn's `{}` is a table of its fields' values, not a {}",
                    shown(name.as_bytes()),
                    other.type_name()
                );
                return Err(fail(gg_world::codes::REFLECT_WRONG_KIND, message));
            }
        };
        given.push((name, fields));
    }
    given.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(given)
}

/// A script's values for a component's fields, by name.
type Fields = Vec<(String, Lua_)>;

/// Whether component type `component` is a tuple struct of one field. A script may give such a
/// component bare, like the tool API does.
fn newtype(world: &World, component: &str) -> bool {
    let id = world.component_named(component);
    id.is_some_and(|id| matches!(world.fields_of(id), [field] if field.name == "0"))
}

/// A newtype's one field, `0`, given `value` bare.
fn bare(value: Lua_) -> Fields {
    vec![("0".to_owned(), value)]
}

/// `fields`' values for `component`'s fields, sorted by name, like [`components_in`].
fn fields_in(component: &str, fields: Option<Table>) -> mlua::Result<Fields> {
    let mut given = Vec::new();
    for pair in fields.iter().flat_map(Table::pairs::<Lua_, Lua_>) {
        let (name, value) = pair?;
        let Lua_::String(name) = name else {
            let message = format!(
                "`{}`'s fields are named by strings, not by a {}",
                shown(component.as_bytes()),
                name.type_name()
            );
            return Err(fail(gg_world::codes::REFLECT_NO_FIELD, message));
        };
        given.push((name.to_str()?.to_owned(), value));
    }
    given.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(given)
}

/// A `component` at its default ([`World::default_of`]), with `fields` in place of the defaults.
///
/// Each of `fields` is a name and a script value. A type without a default, such as one with a
/// non-option entity field, is made of the fields given and the others' defaults. Bounds are
/// checked as it's built.
///
/// Fails with:
///
/// - `reflect.unknown_type` for no such type, `reflect.read_only` for one the world keeps
///   ([`World::unlinked_type`]);
/// - `reflect.no_field` for a field the type hasn't;
/// - `reflect.wrong_kind` for a field scripts don't reach, or a value of another kind
///   ([`value_of`]);
/// - `reflect.no_default` for a field not given that has no default;
/// - what `default_of` fails with, otherwise.
///
/// It finds each field given by its name once, by a search where the type's fields are sorted by
/// name, as a script's declared type's are, and puts it by its place ([`Described`]). What it costs
/// is paid first ([`pay_made`]).
fn made(world: &World, component: &str, fields: &[(String, Lua_)]) -> Result<Value> {
    let id = world.unlinked_type(component)?;
    let described = world.fields_of(id);
    let found = Described::of(described);
    // Its errors name the type and its fields by their first bytes, as a script may have declared
    // them long, and list the fields as `list` does.
    let shown_type = crate::reflect::shown(component);
    let names = || list(described.iter().map(|field| &field.name));
    let mut given = Vec::with_capacity(fields.len());
    for (name, value) in fields {
        let shown_field = crate::reflect::shown(name);
        let Some(at) = found.place(name) else {
            let about = About::default().component(shown_type).field(shown_field);
            return Err(Error::new(
                gg_world::codes::REFLECT_NO_FIELD,
                format!(
                    "`{shown_type}` has no field `{shown_field}`; its fields are {}",
                    names()
                ),
            )
            .with_about(about));
        };
        let field = &described[at];
        let converted = if field.ty == Type::String {
            let text = text_in(value, "a string").map(Value::String);
            text.map_err(|error| {
                let message = format!("`{shown_type}.{shown_field}`: {error:#}");
                error.with_message(message)
            })?
        } else {
            // An enum whose variants have no fields takes a variant's name, as a field write does.
            let Some(ty) = Field::of_in(&field.ty, world.types()) else {
                let about = About::default().component(shown_type).field(shown_field);
                return Err(Error::new(
                    gg_world::codes::REFLECT_WRONG_KIND,
                    format!(
                        "`{shown_type}.{shown_field}` holds what scripts don't reach, which takes \
                         its default"
                    ),
                )
                .with_about(about));
            };
            value_of(ty, value).map_err(|error| {
                let message = format!("`{shown_type}.{shown_field}`: {error:#}");
                error.with_message(message)
            })?
        };
        given.push((at, converted));
    }
    let mut value = match world.default_of(component) {
        Ok(value) => value,
        // A field has no default. The fields given may give it.
        Err(error)
            if error.code() == gg_world::codes::REFLECT_NO_DEFAULT && !described.is_empty() =>
        {
            let mut own = Vec::with_capacity(described.len());
            let mut given = given
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>();
            for (at, field) in described.iter().enumerate() {
                let value = match given.remove(&at) {
                    Some(value) => value,
                    None => world.types().field_default(field).map_err(|error| {
                        let shown_field = crate::reflect::shown(&field.name);
                        let message = format!(
                            "`{shown_type}.{shown_field}` has no default, so a script gives it: \
                             {error:#}"
                        );
                        let about = About::default().component(shown_type).field(shown_field);
                        Error::new(gg_world::codes::REFLECT_NO_DEFAULT, message).with_about(about)
                    })?,
                };
                own.push((field.name.clone(), value));
            }
            return Ok(Value::Struct(own));
        }
        Err(error) => return Err(error),
    };
    if given.is_empty() {
        return Ok(value);
    }
    let Value::Struct(own) = &mut value else {
        unreachable!("a type of named fields, which the fields given are, has a struct's default");
    };
    for (at, converted) in given {
        // A default holds the type's fields in their order.
        let (name, slot) = own.get_mut(at).expect("a default has each of its fields");
        debug_assert!(
            *name == described[at].name,
            "a default's fields in their order"
        );
        *slot = converted;
    }
    Ok(value)
}

/// A type's fields, found by name: by a search where they're sorted by name, as a script's
/// declared type's are, else by a scan of a Rust type's, which its game wrote.
struct Described<'a> {
    fields: &'a [crate::reflect::Field],
    sorted: bool,
}

impl<'a> Described<'a> {
    /// `fields`, a type's, which it checks are sorted by name.
    fn of(fields: &'a [crate::reflect::Field]) -> Self {
        let sorted = fields.is_sorted_by(|a, b| a.name < b.name);
        Self { fields, sorted }
    }

    /// The place of field `name`, if the type has it.
    fn place(&self, name: &str) -> Option<usize> {
        match self.sorted {
            true => (self.fields)
                .binary_search_by(|field| (*field.name).cmp(name))
                .ok(),
            false => self.fields.iter().position(|field| field.name == name),
        }
    }
}

/// Pays for [`made`] of `component` before it's made ([`hooks::made_values`]): each of the type's
/// fields, whose value its default makes, and their names, which the default copies. So a type of
/// thousands of fields costs what it makes, whatever a script gives. A type the world lacks pays
/// for its error's walk instead ([`finding::pay_unknown`]).
fn pay_made(lua: &Lua, world: &World, component: &str) -> mlua::Result<()> {
    let Some(id) = world.component_named(component) else {
        return finding::pay_unknown(lua, world, component);
    };
    let described = world.fields_of(id);
    let names = (described.iter())
        .map(|field| field.name.len() as u64)
        .sum::<u64>();
    super::charge(lua, hooks::made_values(described.len() as u64, names))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gg_core::math::{DVec3, Quat, Vec3, Vec4};

    use super::super::tests::{Tempo, called, code_of};
    use super::super::{Held, Host, Scripts};
    use super::*;
    use crate::dirs::tests::Scratch;
    use crate::grant::Grant;
    use crate::{Component, Context};

    /// A component scripts give and take, with a field of a kind they don't reach.
    #[derive(Clone, Component)]
    struct Body {
        mass: f32,
        steps: u32,
        at: Vec3,
        of: Option<Entity>,
        label: String,
    }

    /// A component without a default: its entity field has none.
    #[derive(Clone, Component)]
    struct Follow {
        target: Entity,
        gap: f32,
    }

    /// A component holding an enum.
    #[derive(Clone, Component)]
    struct Stride {
        gait: Tempo,
        length: f32,
    }

    /// Spawns a `Kid` under its entity each tick, with a `Body`. It sets the `Body`'s fields, some
    /// at the spawn and one after.
    const HATCH: &str = r#"
local Body = gg.component("Body")
local Hatch = gg.declare("Hatch", { laid = 0 })

function Hatch.tick(entity, dt)
    local laid = entity[Hatch.laid] + 1
    entity[Hatch.laid] = laid
    local kid = gg.spawn({
        Body = { mass = laid, at = vector.create(laid, 0, 0), of = entity },
        Kid = {},
    }, { parent = entity })
    kid[Body.steps] = 100
end

return Hatch
"#;

    /// Removes its entity's `Body` at tick 1, adds one at tick 2, despawns at tick 3.
    const KID: &str = r#"
local Kid = gg.declare("Kid", { age = 0 })

function Kid.tick(entity, dt)
    local age = entity[Kid.age] + 1
    entity[Kid.age] = age
    if age == 1 then
        gg.remove(entity, "Body")
    elseif age == 2 then
        gg.add(entity, "Body", { steps = 7, mass = 2 })
    elseif age == 3 then
        gg.despawn(entity)
    end
end

return Kid
"#;

    /// A context rooted at `dir` with `Body` and `Follow` registered, and a host that has loaded
    /// `scripts`. Each script is a path in `dir` and a text, written there first.
    fn loaded(dir: &Scratch, scripts: &[(&str, &str)]) -> (Context, Scripts) {
        fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
        let mut cx = Context::seeded(1).root(&dir.0);
        cx.world_mut().register::<Body>().expect("described");
        cx.world_mut().register::<Follow>().expect("described");
        cx.world_mut().register::<Stride>().expect("described");
        let mut host = Scripts::new().expect("Luau starts");
        for (name, text) in scripts {
            let path = dir.0.join(name);
            fs::write(&path, text).expect("written");
            host.load(&mut cx, &path).expect("the script loads");
        }
        (cx, host)
    }

    /// `entity`'s handle.
    fn held(entity: Entity) -> LightUserData {
        handle(entity.to_bits())
    }

    /// The entity a handle a script returned is.
    fn entity(data: LightUserData) -> Entity {
        Entity::from_bits(bits(data)).expect("an entity")
    }

    /// Each entity with its ID, in query order.
    fn ids(world: &World) -> Vec<(Entity, String)> {
        let entities = world.entities(None).expect("listed");
        entities
            .map(|entity| (entity, world.id(entity).expect("alive").to_string()))
            .collect()
    }

    /// Spawn, remove, add and despawn take effect at once. The spawn has fields, one set after.
    /// What a script spawns or gives a script's component ticks first at the next tick, whichever
    /// pass comes later.
    #[test]
    fn a_script_spawns_gives_takes_away_and_despawns() {
        let dir = Scratch::new("luau-entities");
        let scripts = [("scripts/hatch.luau", HATCH), ("scripts/kid.luau", KID)];
        let (mut cx, mut host) = loaded(&dir, &scripts);
        let hatch = cx.world_mut().spawn(());
        cx.world_mut().add_default(hatch, "Hatch").expect("added");
        host.run(cx.world_mut());
        let world = cx.world();
        let kids: Vec<Entity> = world.children(hatch).expect("alive").collect();
        let [first] = kids[..] else {
            panic!("one kid, not {kids:?}");
        };
        let body = world.get::<Body>(first).expect("its body");
        let made = (body.mass, body.steps, body.at, body.of);
        assert_eq!(made, (1.0, 100, Vec3::X, Some(hatch)));
        let age = |world: &World, kid| world.get_field(kid, "Kid", "age").expect("a kid");
        assert_eq!(
            age(world, first),
            Value::F64(0.0),
            "it starts at the next tick"
        );
        host.run(cx.world_mut());
        let world = cx.world();
        assert_eq!(age(world, first), Value::F64(1.0));
        assert!(world.get::<Body>(first).is_none(), "taken away");
        host.run(cx.world_mut());
        let body = cx.world().get::<Body>(first).expect("given again");
        assert_eq!((body.mass, body.steps, body.of), (2.0, 7, None));
        host.run(cx.world_mut());
        let world = cx.world();
        assert!(!world.contains(first), "despawned");
        assert_eq!(world.children(hatch).expect("alive").count(), 3);
    }

    /// A component riding on one a script gave is added as its pass comes, but ticks first at the
    /// next tick, like the one it rides on.
    #[test]
    fn a_rider_on_what_a_script_gave_starts_at_the_next_tick() {
        let dir = Scratch::new("luau-entities-rider");
        // On `Kid`, which stays, where `Body` leaves at the kid's first tick and its rider with it.
        let ride = "local Ride = gg.declare(\"Ride\", { rode = 0 }, { on = \"Kid\" })\n\
            function Ride.tick(entity, dt)\n\
                entity[Ride.rode] = entity[Ride.rode] + 1\n\
            end\n\
            return Ride\n";
        let scripts = [
            ("scripts/hatch.luau", HATCH),
            ("scripts/kid.luau", KID),
            ("scripts/ride.luau", ride),
        ];
        let (mut cx, mut host) = loaded(&dir, &scripts);
        let hatch = cx.world_mut().spawn(());
        cx.world_mut().add_default(hatch, "Hatch").expect("added");
        host.run(cx.world_mut());
        let world = cx.world();
        let kid = world.children(hatch).expect("alive").next().expect("a kid");
        let rode = world.get_field(kid, "Ride", "rode").expect("given");
        assert_eq!(rode, Value::F64(0.0));
        host.run(cx.world_mut());
        let rode = cx.world().get_field(kid, "Ride", "rode").expect("kept");
        assert_eq!(rode, Value::F64(1.0));
    }

    /// Script spawns, adds, removes and despawns go alike on a world run again and on a copy.
    ///
    /// The world runs again from a copy, like rollback does. The copy runs beside it, like a
    /// SyncTest does. Both have the same entities, slots, IDs and hash.
    #[test]
    fn what_scripts_spawn_and_despawn_goes_alike_when_ticks_run_again() {
        let dir = Scratch::new("luau-entities-again");
        let scripts = [("scripts/hatch.luau", HATCH), ("scripts/kid.luau", KID)];
        let (mut cx, mut host) = loaded(&dir, &scripts);
        let hatch = cx.world_mut().spawn(());
        cx.world_mut().add_default(hatch, "Hatch").expect("added");
        for _ in 0..2 {
            host.run(cx.world_mut());
        }
        let snapshot = cx.world().clone();
        let mut copy = snapshot.clone();
        let mut ran = Vec::new();
        for _ in 0..5 {
            host.run(cx.world_mut());
            ran.push((cx.world().hash(), ids(cx.world())));
        }
        cx.world_mut().rewind(&snapshot);
        for (tick, ran) in ran.iter().enumerate() {
            host.run(cx.world_mut());
            let again = (cx.world().hash(), ids(cx.world()));
            assert_eq!(&again, ran, "tick {tick} run again");
            host.run(&mut copy);
            let beside = (copy.hash(), ids(&copy));
            assert_eq!(&beside, ran, "tick {tick} on a copy");
        }
        assert!(cx.world().difference(&copy).is_none());
    }

    /// A spawn takes a prefab and a parent.
    ///
    /// The prefab's instance goes under the returned entity, which takes the given `Transform`.
    /// The returned entity is the parent's last child. Despawning the parent despawns all. Then a
    /// field read through a held handle fails with `ecs.no_entity`.
    #[test]
    fn a_spawn_takes_a_prefab_and_a_parent() {
        let dir = Scratch::new("luau-entities-prefab");
        let (mut cx, scripts) = loaded(&dir, &[("scripts/kid.luau", KID)]);
        let pair = "(entities: {\"0000000000000a01\": (Name: (\"Pair\")), \"0000000000000a02\": \
                    (Name: (\"half\"), Parent: (\"0000000000000a01\"))})\n";
        fs::create_dir_all(dir.0.join("prefabs")).expect("a directory");
        let file = dir.0.join("prefabs").join("pair.prefab");
        fs::write(&file, pair).expect("written");
        cx.add_prefab("pair", &file).expect("loaded");
        let parent = cx.world_mut().spawn(());
        let host = &mut *scripts.host.borrow_mut();
        let text = "local parent = ...\n\
            return gg.spawn({ Transform = { translation = vector.create(1, 2, 3) } }, \
                { prefab = \"prefabs/pair.prefab\", parent = parent })";
        let root: LightUserData =
            called(host, cx.world_mut(), text, held(parent)).expect("spawned");
        let root = entity(root);
        let world = cx.world();
        assert_eq!(world.parent(root).expect("alive"), Some(parent));
        let transform = world.get::<Transform>(root).expect("its own");
        assert_eq!(transform.translation, DVec3::new(1.0, 2.0, 3.0));
        let halves: Vec<Entity> = world.children(root).expect("alive").collect();
        assert_eq!(halves.len(), 1, "the prefab's");
        let half = halves[0];
        let text = "local parent, half = ...\n\
            gg.despawn(parent)\n\
            return gg.alive(half), gg.alive(gg.entity)";
        let alive: (bool, bool) =
            called(host, cx.world_mut(), text, (held(parent), held(half))).expect("despawned");
        assert_eq!(alive, (false, false));
        assert!(!cx.world().contains(root) && !cx.world().contains(half));
        let text = "local half = ...\n\
            return half[gg.component(\"Transform\").translation]";
        let read = called::<Lua_>(host, cx.world_mut(), text, held(half));
        assert_eq!(code_of(&read), Some("ecs.no_entity"));
    }

    /// A script spawns each prefab of a folder that `add_prefabs` loaded, by its path from the
    /// asset root. The folder's relative path is from the root too, not the working directory.
    #[test]
    fn a_script_spawns_a_prefab_of_a_folder_added() {
        let dir = Scratch::new("luau-entities-prefab-folder");
        let (mut cx, scripts) = loaded(&dir, &[("scripts/kid.luau", KID)]);
        let shot = "(entities: {\"0000000000000b01\": (Name: (\"Shot\"))})\n";
        fs::create_dir_all(dir.0.join("prefabs/enemies")).expect("a directory");
        fs::write(dir.0.join("prefabs/shot.prefab"), shot).expect("written");
        let foe = "(entities: {\"0000000000000b02\": (Name: (\"Foe\"))})\n";
        fs::write(dir.0.join("prefabs/enemies/foe.PREFAB"), foe).expect("written");
        fs::write(dir.0.join("prefabs/notes.txt"), "not a prefab").expect("written");
        let added = cx.add_prefabs("prefabs").expect("loaded");
        assert_eq!(
            added.len(),
            2,
            "each prefab file, in any case, and no other"
        );
        assert!(cx.add_prefabs("nowhere").expect("none").is_empty());
        let host = &mut *scripts.host.borrow_mut();
        let prefabs = [
            ("prefabs/shot.prefab", "Shot"),
            ("prefabs/enemies/foe.PREFAB", "Foe"),
        ];
        for (prefab, name) in prefabs {
            let text = format!("return gg.spawn({{}}, {{ prefab = \"{prefab}\" }})");
            let root: LightUserData = called(host, cx.world_mut(), &text, ()).expect("spawned");
            let named = cx.world().get::<crate::Name>(entity(root));
            assert_eq!(named.map(|named| named.0.as_str()), Some(name), "{prefab}");
        }
    }

    /// A spawn or an add gives an enum field by its variant's name, as a field write does. A name
    /// the enum hasn't is refused, naming it, and changes nothing.
    #[test]
    fn a_script_gives_an_enum_field_by_its_variant_s_name() {
        let dir = Scratch::new("luau-entities-enum");
        let (mut cx, scripts) = loaded(&dir, &[("scripts/kid.luau", KID)]);
        let bare = cx.world_mut().spawn(());
        let host = &mut *scripts.host.borrow_mut();
        let text = "local bare = ...\n\
            gg.add(bare, \"Stride\", { gait = \"Run\", length = 2 })\n\
            return gg.spawn({ Stride = { gait = \"Run\" } })";
        let spawned: LightUserData = called(host, cx.world_mut(), text, held(bare)).expect("made");
        for (made, length) in [(bare, 2.0), (entity(spawned), 0.0)] {
            let stride = cx.world().get::<Stride>(made).expect("a stride");
            assert_eq!((stride.gait, stride.length), (Tempo::Run, length));
        }
        let before = ids(cx.world());
        let text = "gg.spawn({ Stride = { gait = \"Gallop\" } })";
        let ran = called::<()>(host, cx.world_mut(), text, ());
        let message = ran.as_ref().err().map(ToString::to_string);
        assert!(message.is_some_and(|message| message.contains("Gallop")));
        assert_eq!(code_of(&ran), Some("reflect.no_variant"));
        assert_eq!(ids(cx.world()), before, "the refused spawn changes nothing");
    }

    /// A `f64` translation reads as the nearest `f32` vector, and a vector sets it as is. 1,000 km
    /// out, that is to the nearest 6 cm (docs/LUAU.md).
    #[test]
    fn a_script_reads_and_sets_a_far_translation_as_a_vector() {
        let dir = Scratch::new("luau-entities-far");
        let (mut cx, scripts) = loaded(&dir, &[("scripts/kid.luau", KID)]);
        let far = Transform {
            translation: DVec3::new(1.0e6 + 0.3, -0.5, 2.0),
            ..Transform::IDENTITY
        };
        let entity = cx.world_mut().spawn(far);
        let host = &mut *scripts.host.borrow_mut();
        let text = "local entity = ...\n\
            local translation = gg.component(\"Transform\").translation\n\
            local at = entity[translation]\n\
            entity[translation] = at + vector.create(0, 1, 0)\n\
            return at.x, at.y";
        let read: (f64, f64) = called(host, cx.world_mut(), text, held(entity)).expect("ran");
        assert_eq!(read, (1_000_000.312_5, -0.5));
        let set = cx.world().get::<Transform>(entity).expect("its own");
        assert_eq!(set.translation, DVec3::new(1_000_000.312_5, 0.5, 2.0));
    }

    /// A refused entity change fails with the engine's error and code, naming the entity and
    /// component, and changes nothing.
    #[test]
    fn what_a_script_s_changes_refuse_fails_with_a_code() {
        let dir = Scratch::new("luau-entities-refused");
        let (mut cx, scripts) = loaded(&dir, &[("scripts/kid.luau", KID)]);
        let world = cx.world_mut();
        let body = Body {
            mass: 1.0,
            steps: 0,
            at: Vec3::ZERO,
            of: None,
            label: String::new(),
        };
        let bodied = world.spawn(body);
        let bare = world.spawn(());
        let gone = world.spawn(());
        world.despawn(gone).expect("alive");
        let host = &mut *scripts.host.borrow_mut();
        let refusals = [
            ("gg.add(bare, \"Nope\")", "reflect.unknown_type"),
            ("gg.add(bare, \"Body\", { nope = 1 })", "reflect.no_field"),
            ("gg.add(bare, \"Body\", { [1] = 1 })", "reflect.no_field"),
            (
                "gg.add(bare, \"Body\", { label = 1 })",
                "reflect.wrong_kind",
            ),
            (
                "gg.add(bare, \"Body\", { mass = true })",
                "reflect.wrong_kind",
            ),
            (
                "gg.add(bare, \"Body\", { steps = -1 })",
                "reflect.out_of_range",
            ),
            ("gg.add(bodied, \"Body\")", "reflect.has_component"),
            ("gg.add(bare, \"Parent\")", "reflect.read_only"),
            ("gg.add(bare, \"PrefabRoot\")", "reflect.read_only"),
            ("gg.add(gone, \"Body\")", "ecs.no_entity"),
            ("gg.remove(bare, \"Body\")", "reflect.missing_component"),
            ("gg.remove(gone, \"Body\")", "ecs.no_entity"),
            ("gg.remove(bare, \"Nope\")", "reflect.unknown_type"),
            ("gg.despawn(gone)", "ecs.no_entity"),
            ("gg.despawn(gg.entity)", "ecs.no_entity"),
            (
                "gg.spawn({ Body = { steps = 1.5 } })",
                "reflect.out_of_range",
            ),
            (
                "gg.spawn({ Transform = { rotation = vector.create(0, 0, 0, 0) } })",
                "reflect.not_normalized",
            ),
            ("gg.spawn({ Nope = {} })", "reflect.unknown_type"),
            ("gg.spawn({ Body = 1 })", "reflect.wrong_kind"),
            ("gg.spawn({ PrefabRoot = {} })", "reflect.read_only"),
            ("gg.spawn(nil, { parent = gone })", "ecs.no_entity"),
            ("gg.spawn(nil, { prefab = \"nope\" })", "asset.no_prefab"),
            ("gg.spawn(nil, { colour = 1 })", "script.bad_option"),
            ("gg.add(bare, \"ModelRoot\")", "reflect.read_only"),
            ("gg.remove(bare, \"ModelRoot\")", "reflect.read_only"),
            ("gg.spawn({ ModelRoot = {} })", "reflect.read_only"),
            (
                "gg.add(bare, \"Follow\", { gap = 1 })",
                "reflect.no_default",
            ),
            ("gg.spawn({ Follow = {} })", "reflect.no_default"),
            ("gg.despawn(nil)", "script.bad_argument"),
            ("gg.despawn(1)", "script.bad_argument"),
            ("gg.spawn({}, 5)", "script.bad_argument"),
            ("gg.spawn(\"Body\")", "script.bad_argument"),
            ("gg.add(bare, 5)", "script.bad_argument"),
            ("gg.add(bare, \"Body\", 5)", "script.bad_argument"),
            ("gg.remove(nil, \"Body\")", "script.bad_argument"),
            ("gg.alive(5)", "script.bad_argument"),
        ];
        let before = ids(cx.world());
        for (text, expected) in refusals {
            let text = format!("local bodied, bare, gone = ...\n{text}");
            let args = (held(bodied), held(bare), held(gone));
            let ran = called::<()>(host, cx.world_mut(), &text, args);
            assert!(ran.is_err(), "{text} is refused");
            assert_eq!(code_of(&ran), Some(expected), "{text}");
            assert_eq!(ids(cx.world()), before, "{text} changes nothing");
        }
        let text = "local bodied = ...\ngg.add(bodied, \"Body\")";
        let error = called::<()>(host, cx.world_mut(), text, held(bodied)).expect_err("refused");
        let id = cx.world().id(bodied).expect("alive");
        let message = error.to_string();
        assert!(
            message.contains(&format!("entity {id}")) && message.contains("`Body`"),
            "{message}"
        );
        let text = "local gone = ...\ngg.despawn(gone)";
        let error = called::<()>(host, cx.world_mut(), text, held(gone)).expect_err("refused");
        assert!(error.to_string().contains(&gone.to_string()), "{error}");
    }

    /// A tuple struct's fields go by `0`, `1`, and so on, wherever a named struct's do.
    ///
    /// A struct of one field takes its value bare. The test makes it by a spawn or an add, and
    /// reads, sets and tweens it.
    #[test]
    fn a_script_makes_and_reaches_a_tuple_struct_s_field_by_its_index_or_bare() {
        use crate::{Name, Tint, step_animation};

        let dir = Scratch::new("luau-entities-tuple");
        let (mut cx, scripts) = loaded(&dir, &[("scripts/kid.luau", KID)]);
        cx.world_mut().register::<Name>().expect("described");
        cx.world_mut().register::<Tint>().expect("described");
        let host = &mut *scripts.host.borrow_mut();
        let text = r#"
            local Tint = gg.component("Tint")
            local a = gg.spawn({ Name = "Lift", Tint = vector.create(1, 0, 0, 1) })
            local b = gg.spawn({
                Name = { ["0"] = "Door" },
                Tint = { ["0"] = vector.create(0, 1, 0, 1) },
            })
            local c = gg.spawn()
            gg.add(c, "Tint", vector.create(0, 0, 1, 1))
            gg.add(c, "Name", "Hatch")
            local d = gg.spawn({ Name = {}, Tint = {} })
            local read = b[Tint["0"]]
            b[Tint["0"]] = vector.create(0.5, 0.5, 0.5, 1)
            gg.tween(a, Tint["0"], vector.create(0, 0, 0, 1), 1)
            return a, b, c, d, read.y"#;
        let made: (
            LightUserData,
            LightUserData,
            LightUserData,
            LightUserData,
            f32,
        ) = called(host, cx.world_mut(), text, ()).expect("made");
        let [a, b, c, d] = [made.0, made.1, made.2, made.3].map(entity);
        let world = cx.world();
        let named = |entity| world.get::<Name>(entity).map(|name| name.0.clone());
        assert_eq!(named(a).as_deref(), Some("Lift"));
        assert_eq!(named(b).as_deref(), Some("Door"));
        assert_eq!(named(c).as_deref(), Some("Hatch"));
        assert_eq!(named(d).as_deref(), Some(""), "its default");
        let tint = |entity| world.get::<Tint>(entity).expect("tinted").0;
        assert_eq!(tint(a), Vec4::new(1.0, 0.0, 0.0, 1.0));
        assert_eq!(tint(b), Vec4::new(0.5, 0.5, 0.5, 1.0), "set by the script");
        assert_eq!(tint(c), Vec4::new(0.0, 0.0, 1.0, 1.0));
        assert_eq!(tint(d), Vec4::ONE, "its default");
        assert_eq!(made.4, 1.0, "read as the vector it holds");
        // A string field has a handle, which reads it.
        let text = r#"local lift = ... return lift[gg.component("Name")["0"]]"#;
        let read = called::<String>(host, cx.world_mut(), text, made.0).expect("read");
        assert_eq!(read, "Lift");
        for _ in 0..64 {
            step_animation(cx.world_mut());
        }
        let tweened = cx.world().get::<Tint>(a).expect("tinted").0;
        assert_eq!(
            tweened,
            Vec4::new(0.0, 0.0, 0.0, 1.0),
            "tweened by its handle"
        );
    }

    /// A field a type lacks is refused, naming the fields the type has. So is a value of another
    /// kind for a tuple struct's field.
    #[test]
    fn what_a_script_gives_a_tuple_struct_wrongly_is_refused_naming_its_fields() {
        use crate::{Name, Tint};

        let dir = Scratch::new("luau-entities-tuple-refused");
        let (mut cx, scripts) = loaded(&dir, &[("scripts/kid.luau", KID)]);
        cx.world_mut().register::<Name>().expect("described");
        cx.world_mut().register::<Tint>().expect("described");
        let host = &mut *scripts.host.borrow_mut();
        let refusals = [
            ("gg.spawn({ Tint = { nope = 1 } })", "reflect.no_field"),
            (
                r#"gg.spawn({ Tint = { ["1"] = vector.create(1, 1, 1, 1) } })"#,
                "reflect.no_field",
            ),
            ("gg.spawn({ Tint = 5 })", "reflect.wrong_kind"),
            (
                r#"gg.spawn({ Tint = { ["0"] = 5 } })"#,
                "reflect.wrong_kind",
            ),
            ("gg.spawn({ Name = 5 })", "reflect.wrong_kind"),
            (
                r#"gg.spawn({ Name = { ["0"] = true } })"#,
                "reflect.wrong_kind",
            ),
            (r#"gg.spawn({ Body = "mass" })"#, "reflect.wrong_kind"),
            (r#"gg.add(gg.spawn(), "Tint", 5)"#, "reflect.wrong_kind"),
            (r#"gg.add(gg.spawn(), "Body", 5)"#, "script.bad_argument"),
        ];
        for (text, expected) in refusals {
            let ran = called::<()>(host, cx.world_mut(), text, ());
            assert_eq!(code_of(&ran), Some(expected), "{text}");
        }
        let text = "gg.spawn({ Tint = { nope = 1 } })";
        let error = called::<()>(host, cx.world_mut(), text, ()).expect_err("refused");
        let message = error.to_string();
        assert!(
            message.contains("`Tint` has no field `nope`; its fields are `0`"),
            "{message}"
        );
    }

    /// A type without a default is made of the fields given and the others' defaults. Here the
    /// type has a non-option entity field.
    #[test]
    fn a_component_without_a_default_is_made_of_the_fields_given() {
        let dir = Scratch::new("luau-entities-no-default");
        let (mut cx, scripts) = loaded(&dir, &[("scripts/kid.luau", KID)]);
        let world = cx.world_mut();
        let [leader, follower] = [world.spawn(()), world.spawn(())];
        let host = &mut *scripts.host.borrow_mut();
        let text = "local leader, follower = ...\n\
            gg.add(follower, \"Follow\", { target = leader, gap = 2 })\n\
            return gg.spawn({ Follow = { target = follower } })";
        let args = (held(leader), held(follower));
        let spawned: LightUserData = called(host, cx.world_mut(), text, args).expect("given");
        let world = cx.world();
        let follow = world.get::<Follow>(follower).expect("given");
        assert_eq!((follow.target, follow.gap), (leader, 2.0));
        let follow = world
            .get::<Follow>(entity(spawned))
            .expect("spawned with it");
        assert_eq!((follow.target, follow.gap), (follower, 0.0));
    }

    /// A chunk that changes an entity is refused with `script.loading`, because the chunk runs
    /// again on a lockstep joiner or restored run.
    #[test]
    fn a_script_s_chunk_spawns_nothing() {
        let dir = Scratch::new("luau-entities-chunk");
        let (mut cx, mut host) = loaded(&dir, &[]);
        let text = "gg.spawn()\nreturn gg.declare(\"Early\", {})";
        let path = dir.0.join("scripts").join("early.luau");
        fs::write(&path, text).expect("written");
        let refused = host.load(&mut cx, &path).expect_err("refused");
        assert_eq!(refused.code(), "script.loading", "{refused}");
        assert_eq!(cx.world().entities(None).expect("listed").count(), 0);
    }

    /// A mod spawns and despawns as far as its grant lets it.
    ///
    /// - An entity with components it may write needs `write` of some type.
    /// - An entity without components, under a parent, or of a prefab needs `write` of the whole
    ///   world.
    /// - A despawn needs `write` of the whole world.
    #[test]
    fn a_mod_s_scripts_change_entities_as_its_grant_lets_them() {
        let mut world = World::default();
        world.register::<Body>().expect("described");
        let modded = |grant: &[&str]| {
            let grant = Grant::parse(grant).expect("capabilities");
            let kept = Held::new("modded".to_owned(), grant);
            Host::new(Some((kept, 1 << 24))).expect("Luau starts")
        };
        let mut reader = modded(&["read"]);
        for text in ["gg.spawn()", "gg.spawn({ Body = {} })"] {
            let ran = called::<()>(&mut reader, &mut world, text, ());
            assert_eq!(code_of(&ran), Some("mod.ungranted"), "{text}, read alone");
        }
        assert_eq!(world.entities(None).expect("listed").count(), 0);
        let mut whole = modded(&["write"]);
        let text = "local parent = gg.spawn()\nreturn gg.spawn(nil, { parent = parent })";
        called::<LightUserData>(&mut whole, &mut world, text, ()).expect("granted");
        let mut host = modded(&["read", "write:Body"]);
        let text = "return gg.spawn({ Body = {} })";
        let spawned: LightUserData = called(&mut host, &mut world, text, ()).expect("granted");
        let spawned = entity(spawned);
        assert!(world.get::<Body>(spawned).is_some());
        let text = "local spawned = ...\ngg.remove(spawned, \"Body\")\ngg.add(spawned, \"Body\")";
        called::<()>(&mut host, &mut world, text, held(spawned)).expect("granted");
        let refusals = [
            "gg.spawn()",
            "gg.spawn({}, { parent = spawned })",
            "gg.spawn({ Body = {} }, { parent = spawned })",
            "gg.spawn({ Transform = {} })",
            "gg.spawn(nil, { prefab = \"any\" })",
            "gg.despawn(spawned)",
            "gg.add(spawned, \"Transform\")",
        ];
        for text in refusals {
            let text = format!("local spawned = ...\n{text}");
            let ran = called::<()>(&mut host, &mut world, &text, held(spawned));
            assert_eq!(code_of(&ran), Some("mod.ungranted"), "{text}");
        }
    }

    /// A chunk writes nothing. Fields, tweens, clips, parameters, sounds, UIs' sets and input,
    /// actions and random draws are refused too with `script.loading`, for the same reason as
    /// entities.
    #[test]
    fn a_script_s_chunk_writes_no_field_tween_clip_or_parameter() {
        let dir = Scratch::new("luau-entities-chunk-writes");
        let (mut cx, mut host) = loaded(&dir, &[]);
        let writes = [
            "gg.tween(gg.entity, gg.entity, 1, 1)",
            "gg.play(gg.entity, \"Walk\")",
            "gg.set_param(gg.entity, \"speed\", 1)",
            "gg.entity[gg.entity] = 1",
            "gg.despawn(gg.entity)",
            "gg.add(gg.entity, \"Body\")",
            "gg.remove(gg.entity, \"Body\")",
            "gg.play_sound(\"bell\")",
            "gg.ui.set(\"hud\", \"gold\", 3)",
            "local _ = gg.ui.pressed(\"menu\", \"play\")",
            "local _ = gg.action.held(\"Jump\")",
            "local _ = math.random()",
        ];
        for (i, write) in writes.iter().enumerate() {
            let text = format!("{write}\nreturn gg.declare(\"Early{i}\", {{}})");
            let path = dir.0.join("scripts").join(format!("early{i}.luau"));
            fs::write(&path, text).expect("written");
            let refused = host.load(&mut cx, &path).expect_err("refused");
            assert_eq!(refused.code(), "script.loading", "{write}: {refused}");
        }
        // A chunk that only reads, which a chunk may do, still loads.
        let text = "local Body = gg.component(\"Body\")\n\
                    local _ = gg.quat.from_axis_angle(vector.create(0, 1, 0), 1)\n\
                    return gg.declare(\"Late\", {})";
        let path = dir.0.join("scripts").join("late.luau");
        fs::write(&path, text).expect("written");
        host.load(&mut cx, &path).expect("loads");
    }

    /// `gg.play` and `gg.set_param` errors keep their engine codes. A tick's `script.error` names
    /// that code as its `cause`.
    #[test]
    fn play_and_set_param_keep_the_codes_of_the_engine_s_errors() {
        let dir = Scratch::new("luau-entities-play-codes");
        let (mut cx, scripts) = loaded(&dir, &[]);
        let bare = cx.world_mut().spawn(());
        let gone = cx.world_mut().spawn(());
        cx.world_mut().despawn(gone).expect("despawned");
        let host = &mut *scripts.host.borrow_mut();
        let play = "gg.play(..., \"Walk\", 0.5)";
        let param = "gg.set_param(..., \"speed\", 1)";
        let refusals = [
            (play, bare, "animation.no_clip"),
            (play, gone, "animation.no_clip"),
            (param, bare, "reflect.missing_component"),
            (param, gone, "ecs.no_entity"),
        ];
        for (text, entity, expected) in refusals {
            let ran = called::<()>(host, cx.world_mut(), text, held(entity));
            assert_eq!(code_of(&ran), Some(expected), "{text}");
        }
    }

    /// A mod's field read or write its grant doesn't allow fails with `mod.ungranted` at run time,
    /// like the other refusals, not as text only.
    #[test]
    fn a_field_read_or_written_ungranted_fails_with_its_code() {
        let mut world = World::default();
        world.register::<Body>().expect("described");
        let body = world.spawn(Body {
            mass: 1.0,
            steps: 0,
            at: Vec3::ZERO,
            of: None,
            label: String::new(),
        });
        let modded = |grant: &[&str]| {
            let grant = Grant::parse(grant).expect("capabilities");
            let kept = Held::new("modded".to_owned(), grant);
            Host::new(Some((kept, 1 << 24))).expect("Luau starts")
        };
        let text = "local body = ...\nlocal Body = gg.component(\"Body\")\n";
        let mut reader = modded(&["read:Body"]);
        let write = format!("{text}body[Body.steps] = 3");
        let ran = called::<()>(&mut reader, &mut world, &write, held(body));
        assert_eq!(code_of(&ran), Some("mod.ungranted"), "written, read alone");
        let mut writer = modded(&["write:Body"]);
        let read = format!("{text}return body[Body.steps]");
        let ran = called::<Lua_>(&mut writer, &mut world, &read, held(body));
        assert_eq!(code_of(&ran), Some("mod.ungranted"), "read, written alone");
        let tween = format!("{text}gg.tween(body, Body.mass, 2, 1)");
        let ran = called::<()>(&mut reader, &mut world, &tween, held(body));
        assert_eq!(code_of(&ran), Some("mod.ungranted"), "tweened, read alone");
        let ran = called::<Lua_>(
            &mut modded(&["read:Transform"]),
            &mut world,
            text,
            held(body),
        );
        assert_eq!(
            code_of(&ran),
            Some("mod.ungranted"),
            "a type it has no grant on"
        );
    }

    /// `gg.quat.from_axis_angle` takes an axis of any length as a direction and refuses a
    /// non-direction with `script.bad_argument`.
    #[test]
    fn an_axis_angle_rotation_normalizes_its_axis_and_refuses_one_that_is_none() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let text = "return gg.quat.from_axis_angle(vector.create(0, 5, 0), math.pi)";
        let q: mlua::Vector = called(&mut host, &mut world, text, ()).expect("a rotation");
        let q = Quat::from_xyzw(q.x(), q.y(), q.z(), q.w());
        assert!(q.is_normalized(), "{q}");
        assert!(q.angle_between(Quat::from_rotation_y(std::f32::consts::PI)) < 1e-5);
        let text = "return gg.quat.from_axis_angle(vector.create(3e30, 0, 3e30), 1)";
        let q: mlua::Vector = called(&mut host, &mut world, text, ()).expect("a rotation");
        assert!(Quat::from_xyzw(q.x(), q.y(), q.z(), q.w()).is_normalized());
        for text in [
            "gg.quat.from_axis_angle(vector.create(0, 0, 0), 1)",
            "gg.quat.from_axis_angle(vector.create(1e-9, 0, 0), 1)",
            "gg.quat.from_axis_angle(vector.create(0/0, 1, 0), 1)",
            "gg.quat.from_axis_angle(vector.create(1, math.huge, 0), 1)",
            "gg.quat.from_axis_angle(vector.create(0, 1, 0), 0/0)",
        ] {
            let ran = called::<()>(&mut host, &mut world, text, ());
            assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
        }
    }
}
