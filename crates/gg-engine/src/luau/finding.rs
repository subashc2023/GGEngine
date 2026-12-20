//! `gg.each`, `gg.has` and `gg.find` (docs/LUAU.md): which entities have a component, or a name.
//!
//! What they find goes by entity ID, like `gg.contacts` does. So every peer, replay and restored
//! run finds alike, at any tables the entities moved between. A mod needs `read` of the component
//! it asks about, and `read:Name` to find by name.

use std::cmp::Ordering;
use std::sync::Arc;

use gg_core::Error;
use mlua::{Lua, Table, Value as Lua_};

use super::api::text_of;
use super::entities::argument;
use super::fields::{bits, handle};
use super::{Shared, fail, hooks, shared, shown, ungranted};
use crate::codes;
use crate::ecs::ComponentId;
use crate::{Entity, EntityId, Name, World};

/// Adds this module's functions to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("each", super::hooks::function(lua, each)?)?;
    gg.raw_set("has", super::hooks::function(lua, has)?)?;
    gg.raw_set("find", super::hooks::function(lua, find)?)?;
    Ok(())
}

/// What `gg.each` and `gg.find` keep between calls, for the world they last read.
///
/// Only how fast they answer depends on it. Each answers as a scan of the whole world would, so
/// every peer, replay and restored run finds alike. It holds no Luau value.
///
/// What they pay can't hang on it, because a joiner's VM, a restored run and a rollback's rerun
/// keep other lists. So they pay as if it were made afresh at each pass ([`Pass`]). It keeps at
/// least what that would, so the work is never more than they pay.
///
/// A sort's comparisons of names cost the bytes the names share at their start, and a name may be
/// as long as a script likes. So `gg.find` pays for those bytes too, from the names the world
/// holds: a sort by name compares at most ⌈log2 n⌉ times the n names' bytes ([`Named::make`]),
/// and a search the name it seeks once a halving and once more.
#[derive(Default)]
pub(super) struct Index {
    named: Named,
    /// `gg.each`'s lists, each kept until the world's rows change.
    lists: Vec<Listed>,
    /// How many lists `gg.each` has read, to stamp each with its last read. The least lately read
    /// makes room, once `lists` holds [`LISTS`].
    reads: u64,
    pass: Pass,
}

/// The most component types whose lists `gg.each` keeps.
const LISTS: usize = 16;

/// The entities with component `id`, sorted by ID, as world `serial` was at `version`, and when
/// `gg.each` last read them ([`Index`]'s `reads`).
struct Listed {
    serial: u64,
    version: u64,
    id: ComponentId,
    entities: Vec<Entity>,
    read: u64,
}

/// What the pass's calls of `gg.find` and `gg.each` made or checked, as they pay for it: what an
/// index made afresh at the pass's start would hold.
///
/// It holds only what the pass's own calls did, alike on every peer. The world's version changes
/// with the same calls everywhere within a pass, though its count may differ between peers.
#[derive(Default)]
struct Pass {
    /// The world's serial and `Name`'s write count at the pass's last `gg.find` that paid for the
    /// named entities.
    found: Option<(u64, u64)>,
    /// The last [`LISTS`] types `gg.each` listed in the pass, the latest last, each with the
    /// world's serial and version then.
    listed: Vec<(ComponentId, (u64, u64))>,
}

impl Index {
    /// Starts a pass ([`Pass`]).
    pub(super) fn pass(&mut self) {
        self.pass.found = None;
        self.pass.listed.clear();
    }
}

/// The entities with a [`Name`] as a world was, sorted by name and then ID, for `gg.find`.
///
/// Invalidates in O(1) whenever `Name`'s write counter (`World::component_writes`) advances, which
/// tracks spawns, despawns, inserts, removals, structural moves, renames, and rewinds of `Name`
/// while ignoring unrelated entities.
#[derive(Default)]
struct Named {
    /// The world's serial, its `Name` type, and `Name`'s write count when it was made. `None`
    /// until made.
    made: Option<(u64, ComponentId, u64)>,
    /// Each named entity and its ID, sorted by name and then ID.
    sorted: Vec<(Entity, EntityId)>,
    /// The merge sort's room, kept so a sort allocates nothing once it has held as many.
    scratch: Vec<(Entity, EntityId)>,
}

impl Named {
    /// The living entity named `name` with the least ID, if any. `id` is `Name`'s type.
    ///
    /// With `checked`, the pass's last find checked it and `Name`'s write count hasn't advanced
    /// since, so it reads it as it is.
    fn find(
        &mut self,
        world: &World,
        id: ComponentId,
        name: &str,
        checked: bool,
    ) -> Option<Entity> {
        if !checked && !self.current(world, id) {
            self.make(world, id);
        }
        let name_at = |&(entity, _): &(Entity, EntityId)| {
            world.get::<Name>(entity).expect("named").0.as_str()
        };
        let at = self.sorted.partition_point(|entry| name_at(entry) < name);
        let &(entity, _) = self.sorted.get(at).filter(|entry| name_at(entry) == name)?;
        Some(entity)
    }

    /// Whether what it holds matches `world`'s named entities in O(1).
    fn current(&self, world: &World, id: ComponentId) -> bool {
        self.made == Some((world.serial(), id, world.component_writes(id)))
    }

    /// Makes it again from `world`, whose `Name` type is `id`.
    ///
    /// Its sort is a merge sort ([`hooks::merge_sorted`]): each of its ⌈log2 n⌉ levels places each
    /// entity once, by at most one comparison, which compares at most the bytes of the name it
    /// places. So it compares at most ⌈log2 n⌉ times the names' bytes ([`name_bytes`]), whatever
    /// their order.
    fn make(&mut self, world: &World, id: ComponentId) {
        let _zone = gg_core::zone!();
        let tables = world.tables();
        self.sorted.clear();
        for at in world.non_empty_tables_with(id) {
            for &entity in tables[at as usize].entities() {
                let entity_id = world.id(entity).expect("a living entity has an ID");
                self.sorted.push((entity, entity_id));
            }
        }
        let name_at = |&(entity, _): &(Entity, EntityId)| {
            world.get::<Name>(entity).expect("named").0.as_str()
        };
        // IDs are unique, so no two compare equal.
        let less = |a: &(Entity, EntityId), b: &(Entity, EntityId)| {
            name_at(a).cmp(name_at(b)).then(a.1.cmp(&b.1)) == Ordering::Less
        };
        hooks::merge_sorted(&mut self.sorted, &mut self.scratch, less);
        self.made = Some((world.serial(), id, world.component_writes(id)));
    }
}

/// The bytes of every living entity's [`Name`], `id` in `world`: content, alike in every world that
/// holds the same entities, which a sort of them by name pays for ([`Named::make`]).
///
/// It reads each named entity's name once: a caller pays for the named entities first.
fn name_bytes(world: &World, id: ComponentId) -> u64 {
    let tables = world.non_empty_tables_holding(id);
    let names = tables.flat_map(|table| table.column::<Name>(id).unwrap_or_default());
    names.fold(0u64, |bytes, name| {
        bytes.saturating_add(name.0.len() as u64)
    })
}

/// The living entity named `name` with the least ID, found by looking at every named entity: what
/// [`Named::find`] answers.
#[cfg(test)]
fn scan(world: &World, name: &str) -> Option<Entity> {
    let named = world.entities(Some("Name")).expect("registered");
    named
        .filter(|&entity| {
            world
                .get::<Name>(entity)
                .is_some_and(|held| *held.0 == *name)
        })
        .min_by_key(|&entity| world.id(entity))
}

impl Index {
    /// What `gg.each` of component `id` pays, in interrupts, before it lists
    /// ([`hooks::each_listed`]): a sort of the type's entities, unless the pass listed them as they
    /// are, and setting each in its array.
    ///
    /// A list the pass has, the index has too, sorted: the index makes room by the least lately
    /// read, and the pass keeps the latest [`LISTS`] it read. So its length is the type's rows.
    fn listing(&self, world: &World, id: ComponentId) -> u64 {
        let version = world.version();
        let sorted = self.pass.listed.contains(&(id, version));
        let rows = match sorted {
            true => self.lists.iter().find(|listed| listed.id == id),
            false => None,
        };
        let rows = rows.map_or_else(|| world.rows_of(id), |kept| kept.entities.len() as u64);
        // A check of every table, in tests only: a debug build's calls would walk them too.
        #[cfg(test)]
        assert_eq!(
            rows,
            world.rows_of(id),
            "a list the pass has is the type's rows"
        );
        hooks::each_listed(rows, !sorted)
    }

    /// The living entities with component `id`, sorted by ID: kept from the last call while the
    /// world's rows stay. The pass notes it as the latest it listed.
    fn listed(&mut self, world: &World, id: ComponentId) -> &[Entity] {
        let (serial, version) = world.version();
        let noted = &mut self.pass.listed;
        if let Some(at) = noted.iter().position(|&(of, _)| of == id) {
            noted.remove(at);
        } else if noted.len() == LISTS {
            noted.remove(0);
        }
        noted.push((id, (serial, version)));
        self.reads += 1;
        let read = self.reads;
        let kept = self.lists.iter().position(|listed| listed.id == id);
        let at = match kept {
            Some(at) if (self.lists[at].serial, self.lists[at].version) == (serial, version) => {
                self.lists[at].read = read;
                return &self.lists[at].entities;
            }
            Some(at) => at,
            None if self.lists.len() < LISTS => {
                self.lists.push(Listed {
                    serial,
                    version,
                    id,
                    entities: Vec::new(),
                    read,
                });
                self.lists.len() - 1
            }
            None => {
                let least = self
                    .lists
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, kept)| kept.read);
                let (at, _) = least.expect("full");
                self.lists[at].id = id;
                at
            }
        };
        let listed = &mut self.lists[at];
        (listed.serial, listed.version, listed.read) = (serial, version, read);
        listed.entities.clear();
        let tables = world.non_empty_tables_holding(id);
        listed
            .entities
            .extend(tables.flat_map(|table| table.entities()));
        // IDs are unique, so no two compare equal.
        listed
            .entities
            .sort_unstable_by_key(|&entity| world.id(entity));
        &listed.entities
    }
}

/// `gg.each(component)`: an array of the living entities with `component`, by ID. Allocates the
/// array. The sorted list is kept while the world's rows stay, so calls in one tick sort once.
///
/// It pays first for each entity it sets, and for a sort of them unless the pass listed them as
/// they are ([`Index`]).
fn each(lua: &Lua, component: Lua_) -> mlua::Result<Table> {
    shared(|shared| {
        let component = type_arg(shared, "`gg.each`'s component", &component)?;
        reads(shared, &component, "listing the entities with")?;
        let world = shared.world.borrow();
        let Some(id) = world.component_named(&component) else {
            pay_unknown(lua, &world, &component)?;
            let error = world.entities(Some(&component)).err();
            let error = error.expect("no type is named so");
            return Err(unknown(&component, &error));
        };
        let mut index = shared.index.borrow_mut();
        super::charge(lua, index.listing(&world, id))?;
        let found = index.listed(&world, id);
        let array = lua.create_table_with_capacity(found.len(), 0)?;
        for (i, &entity) in (1..).zip(found.iter()) {
            array.raw_set(i, Lua_::LightUserData(handle(entity.to_bits())))?;
        }
        Ok(array)
    })
}

/// `gg.has(entity, component)`: false for a despawned entity, `gg.entity`, nil and a field's
/// handle, like `gg.alive` says of them. Allocates nothing once its VM has been given the name.
fn has(lua: &Lua, (entity, component): (Lua_, Lua_)) -> mlua::Result<bool> {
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
            pay_unknown(lua, &world, &component)?;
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
///
/// It pays first: for a sort of the named entities, unless the pass's last find checked them and
/// no name or row changed since ([`Index`]); else for a search among them. A sort pays for the
/// names' bytes it may compare, and a search for the name's.
fn find(lua: &Lua, name: Lua_) -> mlua::Result<Lua_> {
    shared(|shared| {
        let Lua_::String(name) = name else {
            return Err(argument("`gg.find`'s name", "an entity's name", &name));
        };
        let name = text_of(shared, &name)?;
        reads(shared, "Name", "finding an entity by its")?;
        let world = shared.world.borrow();
        let mut index = shared.index.borrow_mut();
        // `Name` is registered when an entity first has one. Unregistered, no entity has one, and
        // a find pays as it does where none has one, as a world that registered it may be another
        // peer's.
        let id = shared.name_id(&world);
        let stamp = id.map(|id| (world.serial(), world.component_writes(id)));
        let checked = stamp.is_some() && index.pass.found == stamp;
        let rows = match (id, checked) {
            (Some(_), true) => index.named.sorted.len() as u64,
            (Some(id), false) => world.rows_of(id),
            (None, _) => 0,
        };
        #[cfg(test)]
        assert!(
            id.is_none_or(|id| rows == world.rows_of(id)),
            "a checked index holds every named entity"
        );
        super::charge(lua, hooks::name_found(rows, checked, name.len() as u64))?;
        let Some(id) = id else {
            return Ok(Lua_::Nil);
        };
        if !checked {
            let bytes = name_bytes(&world, id);
            super::charge(lua, hooks::names_sorted(rows, bytes))?;
        }
        let found = index.named.find(&world, id, &name, checked);
        index.pass.found = stamp;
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
    let component = shown(component.as_bytes());
    let what = format!("{what} `{component}`");
    let message = ungranted(&format!("read:{component}"), &what);
    Err(fail(codes::MOD_UNGRANTED, message))
}

/// Pays for the error for `component`, a type `world` lacks, before it's made
/// ([`hooks::sought`]): its walk of every type's fields for one of that name, and its list of the
/// types' names, which it pays for whole, as `gg.component`'s does. Then it pays for the bytes it
/// compares, of each field whose name is as long as `component`.
pub(super) fn pay_unknown(lua: &Lua, world: &World, component: &str) -> mlua::Result<()> {
    let (types, bytes, fields) = world.unknown_walk();
    let named = bytes.saturating_add(types.saturating_mul(4));
    super::charge(lua, hooks::sought(fields, named))?;
    let alike = world.fields_as_long(component.len());
    super::charge(
        lua,
        hooks::sought(0, alike.saturating_mul(component.len() as u64)),
    )
}

/// `error`, `reflect.unknown_type`, from asking about `component`.
fn unknown(component: &str, error: &Error) -> mlua::Error {
    let component = shown(component.as_bytes());
    let message = format!("can't find the entities with `{component}`: {error:#}");
    fail(error.code(), message)
}

#[cfg(test)]
mod tests {
    use gg_core::math::DVec3;
    use gg_world::WorldInternal;
    use mlua::LightUserData;

    use super::super::tests::{called, code_of};
    use super::super::{Held, Host};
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
            called(&mut host, &mut world, "return gg.each(\"Enemy\")", ()).expect("listed");
        assert_eq!(each, enemies.map(held));
        let none: usize =
            called(&mut host, &mut world, "return #gg.each(\"Boss\")", ()).expect("listed");
        assert_eq!(none, 0);
        let text = "local a, b = ...\nreturn gg.has(a, \"Enemy\"), gg.has(b, \"Enemy\"), \
                    gg.has(a, \"Boss\"), gg.has(gg.entity, \"Enemy\"), gg.has(nil, \"Enemy\")";
        let has: (bool, bool, bool, bool, bool) =
            called(&mut host, &mut world, text, (held(enemies[0]), held(keep))).expect("asked");
        assert_eq!(has, (true, false, false, false, false));
        let text = "return gg.find(\"Gate\"), gg.find(\"Keep\"), gg.find(\"Moat\")";
        let found: (LightUserData, LightUserData, Option<LightUserData>) =
            called(&mut host, &mut world, text, ()).expect("found");
        assert_eq!(found, (held(gate), held(keep), None));
        world.despawn(enemies[0]).expect("alive");
        let text = "local gone = ...\nreturn #gg.each(\"Enemy\"), gg.has(gone, \"Enemy\")";
        let after: (usize, bool) =
            called(&mut host, &mut world, text, held(enemies[0])).expect("asked");
        assert_eq!(after, (2, false));
    }

    /// `gg.find`'s index answers as a scan of every named entity would, whatever changed since the
    /// last call: entities spawned, despawned, renamed in place or moved between tables, in the
    /// same change tick or a later one. Unnamed entities coming and going leave it as it was.
    #[test]
    fn finding_by_name_answers_as_a_scan_would() {
        let (mut world, enemies, gate, keep) = world();
        let mut named = Named::default();
        let check = |named: &mut Named, world: &World, step: &str| {
            let id = world.component::<Name>().expect("registered");
            for name in ["Gate", "Keep", "Moat", "Tower", ""] {
                let found = named.find(world, id, name, false);
                assert_eq!(found, scan(world, name), "{step}: {name:?}");
            }
        };
        let tick = |world: &mut World, named: &mut Named, step: &str| {
            world.advance();
            check(named, world, step);
        };
        check(&mut named, &world, "made");
        tick(&mut world, &mut named, "a tick on");
        let made = named.made;
        world.spawn(Enemy { health: 2.0 });
        check(&mut named, &world, "an unnamed spawn");
        assert_eq!(named.made, made, "kept");
        world.get_mut::<Name>(keep).expect("named").0 = "Tower".to_owned();
        check(&mut named, &world, "renamed in the tick");
        tick(&mut world, &mut named, "renamed before");
        world.spawn((Enemy { health: 3.0 }, Name("Moat".to_owned())));
        check(&mut named, &world, "a named spawn");
        world.despawn(gate).expect("alive");
        check(&mut named, &world, "a named despawn");
        tick(&mut world, &mut named, "despawned before");
        let unnamed = (enemies.into_iter())
            .find(|&enemy| world.contains(enemy) && world.get::<Name>(enemy).is_none());
        let unnamed = unnamed.expect("an enemy without a name");
        world
            .insert(unnamed, Name("Gate".to_owned()))
            .expect("alive");
        check(&mut named, &world, "named by a move");
        world.insert(keep, Boss).expect("alive");
        tick(&mut world, &mut named, "moved between tables");
        let copy = world.clone();
        check(&mut named, &copy, "another world");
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
            let ran = called::<()>(&mut host, &mut world, text, held(enemies[0]));
            assert_eq!(code_of(&ran), Some(expected), "{text}");
        }
        let grant = Grant::parse(["read:Enemy"]).expect("capabilities");
        let held_mod = Held::new("finder".to_owned(), grant);
        let mut modded = Host::new(Some((held_mod, 1 << 24))).expect("Luau starts");
        let count: usize =
            called(&mut modded, &mut world, "return #gg.each(\"Enemy\")", ()).expect("granted");
        assert_eq!(count, 3);
        for text in [
            "gg.each(\"Boss\")",
            "gg.has(..., \"Boss\")",
            "gg.find(\"Gate\")",
        ] {
            let ran = called::<()>(&mut modded, &mut world, text, held(enemies[0]));
            assert_eq!(code_of(&ran), Some("mod.ungranted"), "{text}");
        }
        let mut bare = World::default();
        let found: Option<LightUserData> =
            called(&mut host, &mut bare, "return gg.find(\"Gate\")", ()).expect("found");
        assert_eq!(found, None);
    }

    /// A script's write of a name makes the pass's next `gg.find` look again, so it finds the name
    /// written, and the writes look `Name`'s type up once a world, not once each.
    ///
    /// Where each write looked it up by its Rust type, a thousand writes looked it up a thousand
    /// times.
    #[test]
    fn a_name_written_is_found_and_writes_look_its_type_up_once() {
        use super::super::NAMES_LOOKED;

        let (mut world, _, _, keep) = world();
        let mut host = Host::new(None).expect("Luau starts");
        let text = "local keep = ...\nlocal N, E = gg.component(\"Name\"), gg.component(\"Enemy\")\n\
                    local before = gg.find(\"Keep\")\n\
                    for i = 1, 1000 do keep[N[\"0\"]] = \"Tower\" .. i end\n\
                    for _, enemy in gg.each(\"Enemy\") do\n\
                    \x20   for i = 1, 100 do enemy[E.health] = i end\n\
                    end\n\
                    return before, gg.find(\"Tower1000\"), gg.find(\"Keep\")";
        NAMES_LOOKED.set(0);
        let found: (LightUserData, LightUserData, Option<LightUserData>) =
            called(&mut host, &mut world, text, held(keep)).expect("found");
        assert_eq!(found, (held(keep), held(keep), None));
        assert_eq!(NAMES_LOOKED.get(), 1);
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
        called::<()>(&mut host, &mut world, text, held(enemies[0])).expect("queued");
        let queue = world.resource::<crate::audio::Queue>().expect("queued");
        let queued: Vec<(&str, Place)> = queue.named().collect();
        let at = Place::At(DVec3::new(1.0, 2.0, 3.0));
        let places = [Place::On(enemies[0]), at, Place::Nowhere, Place::Nowhere];
        let names = ["bell", "bell", "chime", "chime"];
        assert_eq!(queued, names.into_iter().zip(places).collect::<Vec<_>>());
        assert_eq!(host.shared.kept(), ["bell", "chime"]);
        for text in ["gg.play_sound(1)", "gg.play_sound(\"bell\", 1)"] {
            let ran = called::<()>(&mut host, &mut world, text, ());
            assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
        }
    }

    /// Spawning unnamed entities while calling `gg.find` in a mod loop among thousands of named
    /// entities keeps the name index and budget intact, moving a named entity between tables stays
    /// valid, and renaming a `Name` invalidates immediately on the next `gg.find`.
    #[test]
    fn unnamed_spawns_keep_find_index_and_budget_while_renames_and_moves_stay_valid() {
        let mut world = World::default();
        world
            .register_all::<(Enemy, Boss, Name)>()
            .expect("described");
        for i in 0..4_000 {
            world.spawn(Name(format!("Unit{i:04}")));
        }
        let target = world.spawn(Name("Target".to_owned()));

        let grant = Grant::parse(["read:Name", "write:Name", "write:Enemy", "write:Boss"])
            .expect("capabilities");
        let held_mod = Held::new("finder".to_owned(), grant);
        let mut modded = Host::new(Some((held_mod, 1 << 26))).expect("Luau starts");

        // Loop spawning 200 unnamed enemies while calling `gg.find("Target")`: previously each
        // spawn changed `world.version()`, forcing a full 4,001-entity sort charge per turn and
        // exhausting the mod's budget in a handful of turns.
        let loop_text = "local hits = 0\n\
                         for i = 1, 200 do\n\
                             gg.spawn({ Enemy = { health = i } })\n\
                             if gg.find(\"Target\") ~= nil then hits += 1 end\n\
                         end\n\
                         return hits";
        let hits: u32 = called(&mut modded, &mut world, loop_text, ()).expect("fits budget");
        assert_eq!(hits, 200);
        let made_before = modded.shared.index.borrow().named.made;
        assert!(made_before.is_some());

        // Another unnamed spawn keeps `Named::made` unchanged.
        world.spawn(Enemy { health: 99.0 });
        let found: Option<LightUserData> =
            called(&mut modded, &mut world, "return gg.find(\"Target\")", ()).expect("found");
        assert_eq!(found, Some(held(target)));
        assert_eq!(modded.shared.index.borrow().named.made, made_before);

        // Moving `target` between tables by adding an unrelated component (`Boss`) stays valid.
        world.insert(target, Boss).expect("alive");
        let found: Option<LightUserData> =
            called(&mut modded, &mut world, "return gg.find(\"Target\")", ()).expect("found");
        assert_eq!(found, Some(held(target)));

        // Renaming `Name` inside the same pass invalidates immediately on the very next `gg.find`.
        let rename_text = "local e = ...\n\
                           local N = gg.component(\"Name\")\n\
                           local a = gg.find(\"Target\")\n\
                           e[N[\"0\"]] = \"Renamed\"\n\
                           local b = gg.find(\"Target\")\n\
                           local c = gg.find(\"Renamed\")\n\
                           return a, b, c";
        let (a, b, c): (
            Option<LightUserData>,
            Option<LightUserData>,
            Option<LightUserData>,
        ) = called(&mut modded, &mut world, rename_text, held(target)).expect("renamed");
        assert_eq!((a, b, c), (Some(held(target)), None, Some(held(target))));
    }
}
