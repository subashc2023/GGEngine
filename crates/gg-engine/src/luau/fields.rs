//! Components' fields as scripts reach them: handles, their reads and writes, and values.

use std::any::Any;
use std::collections::BTreeMap;
use std::ptr;
use std::sync::Arc;

use gg_core::math::{Quat, Vec2, Vec3, Vec4};
use gg_core::{Error, Result};
use gg_diag::Code;
use mlua::{LightUserData, Lua, LuaString, Table, Value as Lua_, Vector};

#[cfg(doc)]
use super::Scripts;
use super::host::doc;
use super::{
    Declaring, Field, FieldRef, Loading, Shared, denied, entities, fail, room, shared, shown,
    ungranted,
};
use crate::codes;
use crate::ecs::{ComponentId, Kind, declaring_bytes, text_bytes};
use crate::reflect::{Ident, Reflect, Type, Types, Value};
use crate::{Entity, Generator, SandCells, World};

/// Light userdata of `bits`: an entity's, a field's handle's, or `gg.entity`'s, which is 0.
pub(super) fn handle(bits: u64) -> LightUserData {
    LightUserData(ptr::without_provenance_mut(bits as usize))
}

/// The bits light userdata holds.
pub(super) fn bits(data: LightUserData) -> u64 {
    data.0.addr() as u64
}

/// The entity `data` is.
///
/// Fails with `reflect.wrong_kind` for a field's handle.
pub(super) fn entity_of(data: LightUserData) -> mlua::Result<Entity> {
    Entity::from_bits(bits(data)).ok_or_else(|| {
        let message = "that's a field's handle, not an entity, whose fields it reaches";
        fail(gg_world::codes::REFLECT_WRONG_KIND, message)
    })
}

/// Registry table caching shared handle-table metatables for `gg.component` (`hooks == false`).
const HANDLE_METAS: &str = "gg_handle_metas";

/// Registry table caching shared handle-table metatables for `gg.declare` (`hooks == true`).
const HANDLE_METAS_HOOKS: &str = "gg_handle_metas_hooks";

/// Initializes the VM's handle-table metatable registry caches once at [`Host::new`](super::Host).
pub(super) fn init_metas(lua: &Lua) -> mlua::Result<()> {
    lua.set_named_registry_value(HANDLE_METAS, lua.create_table()?)?;
    lua.set_named_registry_value(HANDLE_METAS_HOOKS, lua.create_table()?)?;
    Ok(())
}

/// Removes any cached handle-table metatables for component type `name` from both registry caches.
fn invalidate_metas(lua: &Lua, name: &str) -> mlua::Result<()> {
    let key = lua.create_string(name)?;
    for registry_key in [HANDLE_METAS, HANDLE_METAS_HOOKS] {
        let metas: Table = lua.named_registry_value(registry_key)?;
        metas.raw_remove(key.clone())?;
    }
    Ok(())
}

/// The field of `fields` (indexed by handle bits) that `key` is the handle of.
///
/// Fails with `script.bad_argument` for a key that isn't a handle, such as `entity.speed` in place
/// of `entity[Spin.speed]`.
pub(super) fn field_of<'f>(
    fields: &'f BTreeMap<u32, FieldRef>,
    key: &Lua_,
) -> mlua::Result<&'f FieldRef> {
    let found = match key {
        &Lua_::LightUserData(data) if bits(data) >> 32 == 0 => {
            let bits = bits(data) as u32;
            fields.get(&bits)
        }
        _ => None,
    };
    found.ok_or_else(|| {
        let key = match key {
            // A key could be as long as the VM's memory, so its first bytes name it: an entity's
            // read pays nothing for its key ([`super::hooks`]'s `CALLS`).
            Lua_::String(name) => format!("`{}`, a string", shown(&name.as_bytes())),
            Lua_::LightUserData(_) => "an entity".to_owned(),
            other => format!("a {}", other.type_name()),
        };
        fail(
            codes::SCRIPT_BAD_ARGUMENT,
            format!(
                "an entity's fields are reached by handles, such as \
                 `entity[gg.component(\"Shard\").angle]`, not by {key}"
            ),
        )
    })
}

/// The handles a VM made of a type's fields, by the field's name and then its kind: the type's
/// entry in [`Shared`]'s `handled`.
///
/// It's ordered by name, so a lookup compares a name about log n times, however alike the names.
/// Each name is the copy its handle in `fields` keeps.
pub(super) type Handled = BTreeMap<Arc<str>, Vec<(Field, u32)>>;

#[cfg(test)]
thread_local! {
    /// The handles and types tables of handles looked up, for tests of what they cost: one a
    /// field, and one a table for its type.
    pub(super) static LOOKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts a lookup of a handle or a type for a table of handles, in tests: `LOOKED`.
fn looked() {
    #[cfg(test)]
    LOOKED.with(|looked| looked.set(looked.get() + 1));
}

/// The handle of field `name`, field `index` of component type `id` (named `component`), holding
/// `ty`.
///
/// `may` is whether scripts may read and write the field. Finds the handle among the type's,
/// `handled`, or makes it into `fields`, kept in the order of handle bits.
///
/// The bits are the low 32, never 0, because no entity's are (see [`Entity::to_bits`]). They come
/// from the field itself ([`hashed`]), not from its place among the handles the VM made before.
/// That place would depend on what the VM ran. Luau orders a table keyed by handles by their
/// hashes. So such a table would iterate differently in each of these:
///
/// - a lockstep host's VM, which may have loaded and reloaded scripts,
/// - its joiner's,
/// - a run restored from a snapshot,
/// - a replay.
///
/// Two fields whose hashes collide, about one pair in 2^32, take the next free bits in the order
/// the VM made them. Only that order depends on what the VM ran.
///
/// `component` is the copy of the type's name that its [`Named`] holds, which [`Shared`]'s
/// `handled` keys the type by: every handle of the type in `fields` keeps that copy, and a handle
/// it makes keeps it too.
///
/// Returns the handle, and the bytes it made outside the VM besides `fields`' growth: 0 for a
/// handle found, and for one made, its entry in `handled` and any new copy of its name.
pub(super) fn handle_of(
    (fields, handled): (&mut BTreeMap<u32, FieldRef>, &mut Handled),
    component: &Arc<str>,
    id: ComponentId,
    (index, name, ty): (u32, &str, Field),
    (reads, writes): (bool, bool),
) -> (LightUserData, usize) {
    looked();
    let kinds = handled.get(name);
    if let Some(&(_, bits)) = kinds.and_then(|kinds| kinds.iter().find(|(kind, _)| *kind == ty)) {
        return (handle(u64::from(bits)), 0);
    }
    let mut bits = hashed(component, name, ty);
    while bits == 0 || fields.contains_key(&bits) {
        bits = bits.wrapping_add(1);
    }
    let mut made = 0;
    let name = match handled.get_key_value(name) {
        Some((kept, _)) => Arc::clone(kept),
        None => {
            // A new name's copy, with its counts, and its entry in the type's map.
            made +=
                name.len() + 2 * size_of::<usize>() + size_of::<(Arc<str>, Vec<(Field, u32)>)>();
            Arc::from(name)
        }
    };
    let field = FieldRef {
        component: Arc::clone(component),
        id: Some(id),
        index,
        name: Arc::clone(&name),
        ty,
        reads,
        writes,
    };
    fields.insert(bits, field);
    let kinds = handled.entry(name).or_default();
    let room = kinds.capacity();
    kinds.push((ty, bits));
    made += (kinds.capacity() - room) * size_of::<(Field, u32)>();
    (handle(u64::from(bits)), made)
}

/// The names a component type's tables of handles name in their errors: one list a type, which
/// its tables in a VM share ([`names`]).
///
/// A table keeps no copy of a name, though a script may have declared its type's long and many. The
/// VM keeps each list it made as long as it lives, so its memory limit holds less by its bytes
/// ([`Shared::keeps`](super::Shared::keeps)).
pub(super) struct Named {
    /// The type's name. Its handles keep this copy too ([`handle_of`]).
    component: Arc<str>,
    /// Its fields scripts reach, in the type's order.
    reached: Vec<Ident>,
    /// Its fields of kinds scripts don't reach, such as lists.
    unreached: Vec<Ident>,
    /// The bytes an error naming its fields pays for ([`super::hooks::naming`]): the type's name,
    /// a key's first bytes, and the list of the fields scripts reach.
    listed: u64,
}

impl Named {
    /// Whether it lists `fields`, each a name and whether scripts reach it, in their order.
    fn lists<'f>(&self, fields: impl Iterator<Item = (&'f Ident, bool)>) -> bool {
        let (mut reached, mut unreached) = (self.reached.iter(), self.unreached.iter());
        for (field, reaches) in fields {
            let listed = match reaches {
                true => reached.next(),
                false => unreached.next(),
            };
            if listed != Some(field) {
                return false;
            }
        }
        reached.next().is_none() && unreached.next().is_none()
    }
}

/// The list of names of type `name`, whose fields are `fields`, that its tables of handles in this
/// VM share: the one `shared` keeps if it lists them, or a new one kept in its place.
///
/// Replacing an existing list invalidates cached handle-table metatables for `name` so later
/// tables rebuild their `__index` error metadata for the updated fields.
fn names<'f>(
    lua: &Lua,
    shared: &Shared,
    name: &str,
    fields: impl Iterator<Item = (&'f Ident, bool)> + Clone,
) -> mlua::Result<Arc<Named>> {
    let existing = {
        let kept = shared.named.borrow();
        if let Some(was) = kept.get(name) {
            if was.lists(fields.clone()) {
                return Ok(Arc::clone(was));
            }
            Some(Arc::clone(&was.component))
        } else {
            None
        }
    };
    if existing.is_some() {
        invalidate_metas(lua, name)?;
    }
    let (mut reached, mut unreached) = (Vec::new(), Vec::new());
    for (field, reaches) in fields {
        match reaches {
            true => reached.push(field.clone()),
            false => unreached.push(field.clone()),
        }
    }
    reached.shrink_to_fit();
    unreached.shrink_to_fit();
    let owned = |names: &[Ident]| {
        let bytes = names.iter().map(|name| match name {
            Ident::Owned(name) => name.len(),
            Ident::Borrowed(_) => 0,
        });
        bytes.sum::<usize>() + size_of_val(names)
    };
    let mut bytes = size_of::<Named>() + 2 * size_of::<usize>() + owned(&reached);
    bytes += owned(&unreached);
    let component = match existing {
        Some(component) => component,
        None => {
            // The name's copy, and its entry in the map.
            bytes += name.len() + size_of::<(Arc<str>, Arc<Named>)>();
            Arc::from(name)
        }
    };
    let listed = reached
        .iter()
        .map(|field| field.len() as u64 + 4)
        .sum::<u64>();
    let named = Arc::new(Named {
        listed: component.len() as u64 + crate::reflect::NAME_SHOWN as u64 + listed,
        component,
        reached,
        unreached,
    });
    shared
        .named
        .borrow_mut()
        .insert(Arc::clone(&named.component), Arc::clone(&named));
    shared.keeps(lua, bytes);
    Ok(named)
}

/// 32-bit FNV-1a of the component's and field's names, and of `ty`. Each name is ended by a 0,
/// because no name holds one.
fn hashed(component: &str, name: &str, ty: Field) -> u32 {
    let held = match ty {
        Field::Bool => 0,
        Field::F32 => 1,
        Field::F64 => 2,
        Field::Int { signed: false } => 3,
        Field::Int { signed: true } => 4,
        Field::Vec2 => 5,
        Field::Vec3 => 6,
        Field::Vec4 => 7,
        Field::Quat => 8,
        Field::Entity => 9,
        Field::MaybeEntity => 10,
        Field::MaybeVec3 => 11,
        Field::DVec3 => 12,
        Field::String => 13,
        Field::Enum => 14,
        Field::MaybeF32 => 15,
    };
    let names = component.bytes().chain([0]).chain(name.bytes()).chain([0]);
    names.chain([held]).fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// `gg.component(name)`. A mod's scripts need [`Shared::may`] to allow it. Otherwise the script
/// loading is refused with `mod.ungranted`.
///
/// Its errors name `name` by its first bytes. Naming no type, it lists the world's as
/// [`crate::reflect::list`] does, and pays first for all their names, because a mod's scripts may
/// have declared many, and long ones.
pub(super) fn component(lua: &Lua, name: LuaString) -> mlua::Result<Table> {
    shared(|shared| {
        let world = shared.world.borrow();
        let name = name.to_str()?;
        if shared.may(&name) == (false, false) {
            let shown = shown(name.as_bytes());
            let what = format!("`gg.component(\"{shown}\")`");
            let message = ungranted(&format!("read:{shown}` or `write:{shown}"), &what);
            if let Some(loading) = shared.loading.borrow_mut().as_mut() {
                let error = Error::new(
                    codes::MOD_UNGRANTED,
                    format!("{}: {message}", loading.shown()),
                );
                loading.refused = Some(error);
            }
            return Err(fail(codes::MOD_UNGRANTED, message));
        }
        let Some(id) = world.component_named(&name) else {
            let deferred = shared.loading.borrow().as_ref().and_then(|loading| {
                let batch = shared.batch.borrow();
                batch
                    .as_ref()
                    .filter(|batch| batch.will_declare.contains(&*name))?;
                Some(loading.modules.last().unwrap_or(&loading.path).clone())
            });
            if let Some(script_path) = deferred {
                drop(world);
                let table = lua.create_table()?;
                let pending = name.to_owned();
                let meta = lua.create_table()?;
                let unready = move |_: &Lua, (_, key): (Table, Lua_)| -> mlua::Result<Lua_> {
                    let key_shown = match &key {
                        Lua_::String(key) => shown(&key.as_bytes()).into_owned(),
                        other => other.type_name().to_owned(),
                    };
                    let message = format!(
                        "`{}` hasn't declared its fields yet, as this chunk and its own name each \
                         other: read `{}.{key_shown}` inside a hook",
                        shown(pending.as_bytes()),
                        shown(pending.as_bytes()),
                    );
                    Err(fail(codes::SCRIPT_BAD, message))
                };
                meta.raw_set("__index", super::hooks::function(lua, unready)?)?;
                meta.set_readonly(true);
                table.set_metatable(Some(meta))?;
                shared
                    .batch
                    .borrow_mut()
                    .as_mut()
                    .expect("checked")
                    .components
                    .push((script_path, name.to_owned(), table.clone()));
                return Ok(table);
            }
            return Err(unknown_type(lua, &world, &name)?);
        };
        let fields = (world.fields_of(id).iter()).map(|field| (&field.name, field.ty.clone()));
        let table = handles(lua, shared, &name, id, fields, Some(world.types()))?;
        table.set_readonly(true);
        Ok(table)
    })
}

pub(super) fn unknown_type(lua: &Lua, world: &World, name: &str) -> mlua::Result<mlua::Error> {
    let listed = (world.component_types())
        .map(|name| name.len() as u64 + 4)
        .sum::<u64>();
    super::charge(lua, super::hooks::naming(listed))?;
    let names = crate::reflect::list(world.component_types());
    Ok(fail(
        gg_world::codes::REFLECT_UNKNOWN_TYPE,
        format!(
            "there's no component type `{}`; the component types are {names}. A Rust type \
             registers before a script that names it loads (`World::register`)",
            shown(name.as_bytes())
        ),
    ))
}

/// A table of the handles of `fields` (name and type) of component type `id`, named `name`.
///
/// Reading a key it lacks fails with `reflect.no_field`, naming the type's fields. So a misspelt
/// `Player.nitro` fails where it's read, not where its nil reaches an entity. A field of a kind
/// scripts don't reach, such as a list, has no handle and fails the same way, saying so. The error
/// names a string key, the type and its fields by their first bytes, listing the fields as
/// [`crate::reflect::list`] does. The read pays first for all their names, which a declared type's
/// script may have made many and long.
///
/// `types` is the world's, for a Rust type's table: scripts reach its enums whose variants have no
/// fields, by name. It's `None` for a script's own component's table, whose hooks not yet assigned
/// read as nil.
///
/// It pays for each handle it makes, and the names it reads, before it makes any
/// ([`hooks::handled`](super::hooks::handled)). The table for its error keeps the type's list of
/// names, which the type's tables share ([`Named`]). Each handle it makes keeps its field's name as
/// long as the VM lives, so the VM's memory limit holds less by it
/// ([`Shared::keeps`](super::Shared::keeps)). The type's handles share one copy of its name, the
/// key of its handles in [`Shared`]'s `handled`.
fn handles<'f>(
    lua: &Lua,
    shared: &Shared,
    name: &str,
    id: ComponentId,
    fields: impl Iterator<Item = (&'f Ident, Type)> + Clone,
    types: Option<&Types>,
) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    fill_handles(lua, shared, &table, name, id, fields, types)?;
    Ok(table)
}

pub(super) fn fill_handles<'f>(
    lua: &Lua,
    shared: &Shared,
    table: &Table,
    name: &str,
    id: ComponentId,
    fields: impl Iterator<Item = (&'f Ident, Type)> + Clone,
    types: Option<&Types>,
) -> mlua::Result<()> {
    let (count, bytes) = (fields.clone()).fold((0, name.len() as u64), |(count, bytes), field| {
        (count + 1, bytes + field.0.len() as u64)
    });
    super::charge(lua, super::hooks::handled(count, bytes))?;
    let hooks = types.is_none();
    let reached_as = |ty: &Type| match types {
        Some(types) => Field::of_in(ty, types),
        None => Field::of(ty),
    };
    let reaches = fields
        .clone()
        .map(|(field, ty)| (field, reached_as(&ty).is_some()));
    let named = names(lua, shared, name, reaches)?;
    let may = shared.may(name);
    let mut refs = shared.fields.borrow_mut();
    let mut by_type = shared.handled.borrow_mut();
    looked();
    let (before_len, types) = (refs.len(), by_type.len());
    // Keyed by the copy of the name the type's list keeps, so the type keeps one.
    let handled = by_type.entry(Arc::clone(&named.component)).or_default();
    let (mut kept, mut set) = (0, Ok(()));
    for (index, (field, ty)) in fields.enumerate() {
        let Some(ty) = reached_as(&ty) else {
            continue;
        };
        let index = u32::try_from(index).expect("fewer than 2^32 fields");
        let found = (&mut *refs, &mut *handled);
        let (handle, made) = handle_of(found, &named.component, id, (index, &**field, ty), may);
        kept += made;
        set = table.raw_set(&**field, handle);
        if set.is_err() {
            break;
        }
    }
    kept += (refs.len() - before_len) * (size_of::<(u32, FieldRef)>() + 16);
    kept += (by_type.len() - types) * size_of::<(Arc<str>, Handled)>();
    drop((refs, by_type));
    // The handles made stay, even where the table failed for want of memory, and a later table
    // finds them, so they count now.
    shared.keeps(lua, kept);
    set?;
    let registry_key = if hooks {
        HANDLE_METAS_HOOKS
    } else {
        HANDLE_METAS
    };
    let metas: Table = lua.named_registry_value(registry_key)?;
    let meta = match metas.raw_get::<Option<Table>>(&*named.component)? {
        Some(meta) => meta,
        None => {
            let component_key = Arc::clone(&named.component);
            let no_field = move |lua: &Lua, (_, key): (Table, Lua_)| -> mlua::Result<Lua_> {
                let component = crate::reflect::shown(&named.component);
                let Lua_::String(key) = &key else {
                    super::charge(lua, super::hooks::naming(component.len() as u64))?;
                    let message = format!(
                        "`{component}`'s handles are by field name, a string, not a {}",
                        key.type_name()
                    );
                    return Err(fail(gg_world::codes::REFLECT_NO_FIELD, message));
                };
                let key = key.as_bytes();
                if hooks && super::HOOKS.iter().any(|hook| hook.as_bytes() == &*key) {
                    return Ok(Lua_::Nil);
                }
                super::charge(lua, super::hooks::naming(named.listed))?;
                // A key could be as long as the VM's memory, so its first bytes name it, as a
                // field's read names it.
                let fields = crate::reflect::list(&named.reached);
                let unreachable = (named.unreached.iter()).any(|name| name.as_bytes() == &*key);
                let key = shown(&key);
                let message = if unreachable {
                    format!(
                        "`{component}.{key}` is of a kind scripts don't reach, such as a list, a \
                         struct or an enum with fields, so it has no handle; the fields scripts \
                         reach are {fields}"
                    )
                } else {
                    format!("`{component}` has no field `{key}`; its fields are {fields}")
                };
                Err(fail(gg_world::codes::REFLECT_NO_FIELD, message))
            };
            let meta = lua.create_table()?;
            meta.raw_set("__index", super::hooks::function(lua, no_field)?)?;
            meta.set_readonly(true);
            metas.raw_set(&*component_key, meta.clone())?;
            meta
        }
    };
    table.set_metatable(Some(meta))?;
    Ok(())
}

/// `gg.declare(name, fields, options)`: declares the script loading's component type and returns
/// its table of handles. See [`Scripts`].
///
/// The tick goes in the table of handles. A script loading again declares the type it did, with
/// its fields changed or not. The type takes the fields once the load succeeds. A mod's types are
/// its own, and the mod must be able to read a type they ride on.
pub(super) fn declare(
    lua: &Lua,
    (name, fields, options): (LuaString, Table, Option<Table>),
) -> mlua::Result<Table> {
    shared(|shared| {
        let name = name.to_str()?.to_owned();
        let mut loading = shared.loading.borrow_mut();
        let Some(loading) = loading.as_mut() else {
            return Err(mlua::Error::runtime(
                "a script declares its component as it loads",
            ));
        };
        // Its errors name the script's names, and its path, by their first bytes.
        let named = shown(name.as_bytes()).into_owned();
        let refuse = |loading: &mut Loading, code: Code, what: String| {
            let error = Error::new(code, format!("{}: {what}", loading.shown()));
            let message = error.to_string();
            loading.refused = Some(error);
            Err(mlua::Error::runtime(message))
        };
        if let Some(module) = loading.modules.last().cloned() {
            loading.declares = true;
            let what = format!(
                "{module} declares `{named}`, but it's a module, which declares no component: a \
                 script declares one"
            );
            return refuse(loading, codes::SCRIPT_BAD, what);
        }
        if let Some(declaring) = &loading.declared {
            let declared = shown(declaring.component.as_bytes());
            let what = format!("it declares `{named}`, but `{declared}` already: a script is one");
            return refuse(loading, codes::SCRIPT_BAD, what);
        }
        if let Some(before) = loading.before.as_ref().filter(|before| **before != name) {
            let before = shown(before.as_bytes());
            let what = format!(
                "it declares `{named}`, where it declared `{before}`, which a reload doesn't \
                 rename: a run started afresh does"
            );
            return refuse(loading, codes::SCRIPT_RENAMED, what);
        }
        let mut declared: Vec<(Ident, Kind, Value)> = Vec::new();
        for pair in fields.pairs::<Lua_, Lua_>() {
            let (field, default) = pair?;
            let Lua_::String(field) = field else {
                let what = format!("`{named}` has a field named by a {}", field.type_name());
                return refuse(loading, codes::SCRIPT_BAD, what);
            };
            let field = field.to_str()?.to_owned();
            if super::HOOKS.contains(&&*field) {
                let what = format!("`{named}.{field}` is the script's hook, not a field");
                return refuse(loading, codes::SCRIPT_BAD, what);
            }
            let (kind, default) = match default {
                Lua_::Boolean(b) => (Kind::Bool, Value::Bool(b)),
                Lua_::Integer(n) => (Kind::Number, Value::F64(n as f64)),
                Lua_::Number(x) => (Kind::Number, Value::F64(x)),
                Lua_::Vector(v) => (Kind::Vector, Value::Vec3(Vec3::new(v.x(), v.y(), v.z()))),
                Lua_::LightUserData(data) if bits(data) == 0 => (Kind::Entity, Value::Option(None)),
                Lua_::String(text) => (Kind::Text, Value::String(text.to_str()?.to_owned())),
                other => {
                    let what = format!(
                        "`{named}.{}` defaults to a {}, where a field's default is a number, a \
                         bool, a vector, a string or `gg.entity`",
                        shown(field.as_bytes()),
                        other.type_name()
                    );
                    return refuse(loading, codes::SCRIPT_BAD, what);
                }
            };
            declared.push((field.into(), kind, default));
        }
        // Sorted by name, because a table's pairs don't come in the order its text gives.
        declared.sort_by(|a, b| a.0.cmp(&b.0));
        let mut on = None;
        for pair in options.iter().flat_map(Table::pairs::<Lua_, Lua_>) {
            match pair? {
                (Lua_::String(key), Lua_::String(ridden)) if key.as_bytes() == b"on" => {
                    on = Some(ridden.to_str()?.to_owned());
                }
                _ => {
                    let what = format!(
                        "`{named}`'s options are `on`, the name of the component type it rides on"
                    );
                    return refuse(loading, codes::SCRIPT_BAD, what);
                }
            }
        }
        if let Some(ridden) = &on {
            let shown_ridden = shown(ridden.as_bytes());
            if *ridden == name {
                let what = format!("`{named}` rides on `{shown_ridden}`, which isn't another type");
                return refuse(loading, codes::SCRIPT_BAD, what);
            }
            if shared.world.borrow().component_named(ridden).is_none() {
                let deferred = (shared.batch.borrow().as_ref())
                    .is_some_and(|batch| batch.will_declare.contains(ridden));
                if deferred {
                    shared
                        .batch
                        .borrow_mut()
                        .as_mut()
                        .expect("checked")
                        .riders
                        .push((loading.path.clone(), name.clone(), ridden.clone()));
                } else {
                    let what =
                        format!("`{named}` rides on `{shown_ridden}`, which isn't another type");
                    return refuse(loading, codes::SCRIPT_BAD, what);
                }
            }
            if !shared.may(ridden).0 {
                let what = format!("`{named}` riding on `{shown_ridden}`");
                return refuse(
                    loading,
                    codes::MOD_UNGRANTED,
                    ungranted(&format!("read:{shown_ridden}"), &what),
                );
            }
        }
        let own_doc = doc(shared.held.as_ref(), &loading.path);
        let mut world = shared.world.borrow_mut();
        // A mod's fields and defaults go into the world's types, which its room holds. A reload
        // counts what it adds to those its type held.
        let held = world
            .component_named(&name)
            .map_or(0, |id| world.type_bytes(id));
        let more = declaring_bytes(&name, &declared).saturating_sub(held);
        if let Err(what) = room::declares(shared, &world, more) {
            return refuse(loading, codes::SCRIPT_WORLD_FULL, what);
        }
        let (id, changed) = match world.component_named(&name) {
            // Another script's type. A mod's script would take it as its own.
            Some(id) if shared.held.is_some() && world.doc_of(id) != own_doc => {
                let what = format!("`{named}` is another script's component type");
                return refuse(loading, gg_world::codes::REFLECT_NAME_TAKEN, what);
            }
            None => match world.declare(&name, &own_doc, declared.clone()) {
                Ok(id) => (id, false),
                Err(error) => {
                    let message = format!("{}: {error:#}", loading.shown());
                    let message = error.with_message(message);
                    let text = message.to_string();
                    loading.refused = Some(message);
                    return Err(mlua::Error::runtime(text));
                }
            },
            Some(id) => match world.declared(id) {
                Some(known) => (id, !known.declares(&declared)),
                None => {
                    let what = format!("`{named}` is a Rust component type's name");
                    return refuse(loading, gg_world::codes::REFLECT_NAME_TAKEN, what);
                }
            },
        };
        drop(world);
        if let Some(held) = &shared.held
            && !held.own.borrow().contains(&name)
        {
            held.own.borrow_mut().insert(name.clone());
        }
        let own = declared.iter().map(|(field, kind, _)| (field, kind.ty()));
        let table = handles(lua, shared, &name, id, own, None)?;
        loading.declared = Some(Declaring {
            id,
            component: name,
            table: table.clone(),
            fields: declared,
            changed,
            on,
        });
        Ok(table)
    })
}

/// `entity[key]`.
pub(super) fn read(lua: &Lua, (entity, key): (LightUserData, Lua_)) -> mlua::Result<Lua_> {
    shared(|shared| {
        let entity = entity_of(entity)?;
        let fields = shared.fields.borrow();
        let field = field_of(&fields, &key)?;
        if !field.reads {
            let what = format!("reading `{}`", shown_field(field));
            let component = crate::reflect::shown(&field.component);
            return Err(denied(&format!("read:{component}"), &what));
        }
        let world = shared.world.borrow();
        let reached = world.field_at(entity, missing(field)?, field.index);
        let reached = reached.map_err(|error| reaching(&world, entity, field, &error))?;
        // Text that isn't a string, such as sand's cells, would be written out whole for each
        // read, at any size. Scripts read a grid's cells one at a time (`gg.sand`).
        let any: &dyn Any = reached;
        if field.ty == Field::String && !any.is::<String>() {
            let message = match any.is::<SandCells>() {
                true => {
                    "it holds a sand grid's cells, which scripts write as text but read one at a \
                     time, with `gg.sand`"
                }
                false => "it holds text that isn't a string, which scripts write but don't read",
            };
            let error = Error::new(gg_world::codes::REFLECT_WRONG_KIND, message);
            return Err(reaching(&world, entity, field, &error));
        }
        to_lua(lua, reached, field.ty)
    })
}

/// Charges the refill work `entity` triggers on the next tick when it carries `TileMap` and a
/// `TileGen` or `TerrainGen` needing fill: reading the tiles it holds, and making them again. When
/// `only` is `Some(id)`, only that generator component is checked.
pub(super) fn charge_map_refill(
    lua: &Lua,
    world: &World,
    entity: Entity,
    only: Option<ComponentId>,
) -> mlua::Result<()> {
    let Some(map) = world.get::<crate::TileMap>(entity) else {
        return Ok(());
    };
    let check_tile = only.is_none() || only == world.component::<crate::TileGen>();
    let check_terrain = only.is_none() || only == world.component::<crate::TerrainGen>();
    let Some(found) = Generator::of(world, entity) else {
        return Ok(());
    };
    let cost = match found {
        Generator::Side(generator) if check_tile && found.needs_fill(map) => {
            super::hooks::tile_gen_fill(generator.fill_tiles())
        }
        Generator::Terrain(generator) if check_terrain => {
            super::charge(lua, super::hooks::digested(generator.digested()))?;
            if !found.needs_fill(map) {
                return Ok(());
            }
            let (entries, site_pairs) = generator.maker_work();
            super::hooks::terrain_gen_fill(generator.fill_tiles())
                .saturating_add(super::hooks::terrain_maker(entries, site_pairs))
        }
        _ => return Ok(()),
    };
    let held = (map.tiles.iter()).fold(0u64, |bytes, row| bytes + 8 + row.len() as u64);
    super::charge(lua, cost.saturating_add(super::hooks::tiles_read(held)))
}

/// `entity[key] = value`.
pub(super) fn write(
    lua: &Lua,
    (entity, key, value): (LightUserData, Lua_, Lua_),
) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "writes fields")?;
        let entity = entity_of(entity)?;
        let fields = shared.fields.borrow();
        let field = field_of(&fields, &key)?;
        if !field.writes {
            let what = format!("writing `{}`", shown_field(field));
            let component = crate::reflect::shown(&field.component);
            return Err(denied(&format!("write:{component}"), &what));
        }
        let id = missing(field)?;
        // A mod's text counts what the field would hold past what it holds, before the copy, as
        // the field's type reads it: sand's cells by the grid the text makes.
        if let (Field::String, Lua_::String(text)) = (field.ty, &value) {
            room::adds(shared, &shared.world.borrow(), |world, _| {
                let Ok(held) = world.field_at(entity, id, field.index) else {
                    return 0;
                };
                let now = world.field_bytes(entity, id, field.index);
                text_bytes(held, &text.as_bytes()).saturating_sub(now)
            })?;
        }
        // A mod's write may call for room the engine makes (such as a sand grid's size, a navmesh
        // volume's columns, or a transform scaling a navmesh volume): counted once set, and set
        // back where the world hasn't the room. Any write to a `TileGen` or `TerrainGen` on an
        // entity with a `TileMap` also snapshots its prior value so a refill cost past budget
        // reverts the write.
        let numeric = matches!(
            field.ty,
            Field::Bool | Field::F32 | Field::F64 | Field::Int { .. }
        );
        let (refills, makes, extra, before_made, before_extra, was) = {
            let world = shared.world.borrow();
            let refills = world.get::<crate::TileMap>(entity).is_some()
                && (world.component::<crate::TileGen>() == Some(id)
                    || world.component::<crate::TerrainGen>() == Some(id));
            let mod_tracked = shared.held.is_some();
            let makes = mod_tracked && numeric && world.makes(id);
            let extra = mod_tracked && room::tracks_extra(&world, entity, id);
            let was = if refills || makes || extra {
                world
                    .field_at(entity, id, field.index)
                    .map(Reflect::to_value)
                    .ok()
            } else {
                None
            };
            let before_made = if makes {
                world.made_bytes(entity, id)
            } else {
                0
            };
            let before_extra = if extra {
                room::tree_extra_bytes(&world, entity)
            } else {
                0
            };
            (refills, makes, extra, before_made, before_extra, was)
        };
        let mut world = shared.world.borrow_mut();
        let set = set(&mut world, (entity, id, field.index), field.ty, &value);
        set.map_err(|error| reaching(&world, entity, field, &error))?;
        let revert = |world: &mut World| {
            if let Some(was) = &was {
                let reached = world.field_to_set(entity, id, field.index, None);
                let undone = reached.and_then(|reached| reached.set_value(was));
                undone.expect("a field takes back the value it held");
            }
        };
        if makes || extra {
            let more_made = if makes {
                world.made_bytes(entity, id).saturating_sub(before_made)
            } else {
                0
            };
            let more_extra = if extra {
                room::tree_extra_bytes(&world, entity).saturating_sub(before_extra)
            } else {
                0
            };
            let more = more_made.saturating_add(more_extra);
            let counted = match more > 0 {
                true => room::added(shared, &world, |_, _| more),
                false => Ok(()),
            };
            if let Err(error) = counted {
                revert(&mut world);
                return Err(error);
            }
        }
        if refills && let Err(error) = charge_map_refill(lua, &world, entity, Some(id)) {
            revert(&mut world);
            return Err(error);
        }
        Ok(())
    })
}

/// `tostring(entity)`: the entity as the world prints it.
pub(super) fn describe(_: &Lua, data: LightUserData) -> mlua::Result<String> {
    Ok(match Entity::from_bits(bits(data)) {
        Some(entity) => format!("entity {entity}"),
        None if bits(data) == 0 => "gg.entity".to_owned(),
        None => "a field's handle".to_owned(),
    })
}

/// The id of `field`'s component type in the world scripts run in.
///
/// Fails with `reflect.unknown_type` if the world has no such type with the field as it was.
pub(super) fn missing(field: &FieldRef) -> mlua::Result<ComponentId> {
    field.id.ok_or_else(|| {
        let message = format!(
            "this world has no component type `{}` with field `{}` as it was",
            crate::reflect::shown(&field.component),
            crate::reflect::shown(&field.name)
        );
        fail(gg_world::codes::REFLECT_UNKNOWN_TYPE, message)
    })
}

/// The error that `field` of `entity` can't be reached. It keeps `error`'s code, such as
/// `ecs.no_entity` for a despawned entity.
pub(super) fn reaching(
    world: &World,
    entity: Entity,
    field: &FieldRef,
    error: &Error,
) -> mlua::Error {
    let (field, entity) = (shown_field(field), named(world, entity));
    let message = format!("can't reach `{field}` of entity {entity}: {error:#}");
    fail(error.code(), message)
}

/// `field` as errors name it, `Component.field`, each name by its first bytes, because a script
/// may have declared them long.
pub(super) fn shown_field(field: &FieldRef) -> String {
    let component = crate::reflect::shown(&field.component);
    format!("{component}.{}", crate::reflect::shown(&field.name))
}

/// How diagnostics name `entity`: by its ID while alive, else by its handle.
pub(super) fn named(world: &World, entity: Entity) -> String {
    world
        .id(entity)
        .map_or(entity.to_string(), |id| id.to_string())
}

/// `field`, which holds `ty`, as a script reads it.
///
/// Allocates nothing on the Rust side. A string or an enum's variant makes a Luau string, which
/// Luau interns, so a string read again is the one it made while that one lives. A string's bytes
/// are paid for before it's made ([`hooks::making`](super::hooks::making)), because a script may
/// have set it long.
fn to_lua(lua: &Lua, field: &dyn Reflect, ty: Field) -> mlua::Result<Lua_> {
    let any: &dyn Any = field;
    match ty {
        Field::MaybeEntity => {
            let held = any.downcast_ref::<Option<Entity>>();
            let held = held.expect("an option of an entity");
            return Ok(held.map_or(Lua_::Nil, |entity| {
                Lua_::LightUserData(handle(entity.to_bits()))
            }));
        }
        Field::MaybeVec3 => {
            let held = any.downcast_ref::<Option<Vec3>>();
            let held = held.expect("an option of a vector");
            return Ok(held.map_or(Lua_::Nil, |v| Lua_::Vector(vector3_of(v))));
        }
        Field::MaybeF32 => {
            let held = any.downcast_ref::<Option<f32>>();
            let held = held.expect("an option of a number");
            return Ok(held.map_or(Lua_::Nil, |x| Lua_::Number(x.into())));
        }
        Field::String => {
            let held = any.downcast_ref::<String>().expect("a string");
            super::charge(lua, super::hooks::making(held.len() as u64))?;
            return lua.create_string(held).map(Lua_::String);
        }
        // A variant without fields reads with an empty list, which allocates nothing.
        Field::Enum => {
            let Value::Variant(name, _) = field.to_value() else {
                unreachable!("an enum's value is a variant");
            };
            return lua.create_string(&*name).map(Lua_::String);
        }
        _ => {}
    }
    Ok(match field.to_value() {
        Value::Bool(b) => Lua_::Boolean(b),
        Value::Int(n) => Lua_::Number(n as f64),
        Value::UInt(n) => Lua_::Number(n as f64),
        Value::F32(x) => Lua_::Number(x.into()),
        Value::F64(x) => Lua_::Number(x),
        Value::Vec2(v) => Lua_::Vector(Vector::new(v.x, v.y, 0.0, 0.0)),
        Value::Vec3(v) => Lua_::Vector(Vector::new(v.x, v.y, v.z, 0.0)),
        Value::Vec4(v) => Lua_::Vector(Vector::new(v.x, v.y, v.z, v.w)),
        Value::DVec3(v) => Lua_::Vector(vector3_of(v.as_vec3())),
        Value::Quat(q) => Lua_::Vector(vector_of(q)),
        Value::Entity(entity) => Lua_::LightUserData(handle(entity.to_bits())),
        _ => unreachable!("scripts reach only fields of the types `Field` names"),
    })
}

/// Sets field `index` of `entity`'s component `id`, which holds `ty`, to a script's `value`.
/// Refusals are [`World::field_to_set`]'s. Allocates only to fail.
pub(super) fn set(
    world: &mut World,
    (entity, id, index): (Entity, ComponentId, u32),
    ty: Field,
    value: &Lua_,
) -> Result<()> {
    match ty {
        Field::MaybeEntity => {
            let held = match value {
                Lua_::Nil => None,
                _ if is_no_entity(value) => None,
                _ => Some(entity_in(value)?),
            };
            let any: &mut dyn Any = world.field_to_set(entity, id, index, None)?;
            *any.downcast_mut::<Option<Entity>>()
                .expect("an option of an entity") = held;
            Ok(())
        }
        Field::MaybeVec3 => {
            let held = match value {
                Lua_::Nil => None,
                _ => Some(vec3_of(vector_in(value)?)),
            };
            let checked = held.map(Value::Vec3);
            let any: &mut dyn Any = world.field_to_set(entity, id, index, checked.as_ref())?;
            *any.downcast_mut::<Option<Vec3>>()
                .expect("an option of a vector") = held;
            Ok(())
        }
        Field::MaybeF32 => {
            let checked = match value {
                Lua_::Nil => None,
                _ => Some(value_of(Field::F32, value)?),
            };
            let any: &mut dyn Any = world.field_to_set(entity, id, index, checked.as_ref())?;
            *any.downcast_mut::<Option<f32>>()
                .expect("an option of a number") = match checked {
                Some(Value::F32(x)) => Some(x),
                _ => None,
            };
            Ok(())
        }
        _ => {
            let value = value_of(ty, value)?;
            let field = world.field_to_set(entity, id, index, Some(&value))?;
            field.set_value(&value)
        }
    }
}

/// A script's `value` as reflection's value for a field holding `ty`. Nil is an option's none.
///
/// The field's bounds aren't checked here. Setting the field or building its component checks
/// them.
///
/// Fails with:
///
/// - `reflect.wrong_kind` for a value of another kind;
/// - `reflect.out_of_range` for an integer field given a non-integer or, if unsigned, a negative.
pub(super) fn value_of(ty: Field, value: &Lua_) -> Result<Value> {
    let number = || match *value {
        Lua_::Number(x) => Ok(x),
        Lua_::Integer(n) => Ok(n as f64),
        _ => Err(wrong("a number", value)),
    };
    let vector = || vector_in(value);
    Ok(match ty {
        Field::MaybeEntity if value.is_nil() || is_no_entity(value) => Value::Option(None),
        Field::MaybeVec3 | Field::MaybeF32 if value.is_nil() => Value::Option(None),
        Field::MaybeEntity => Value::Option(Some(Box::new(Value::Entity(entity_in(value)?)))),
        Field::MaybeVec3 => Value::Option(Some(Box::new(Value::Vec3(vec3_of(vector()?))))),
        Field::MaybeF32 => Value::Option(Some(Box::new(Value::F32(number()? as f32)))),
        Field::Bool => match *value {
            Lua_::Boolean(b) => Value::Bool(b),
            _ => return Err(wrong("a bool", value)),
        },
        Field::F32 => Value::F32(number()? as f32),
        Field::F64 => Value::F64(number()?),
        Field::Int { signed } => {
            let n = number()?;
            if n.fract() != 0.0 || !n.is_finite() {
                return Err(Error::new(
                    gg_world::codes::REFLECT_OUT_OF_RANGE,
                    format!("{n} isn't an integer, which the field holds"),
                ));
            }
            if signed {
                Value::Int(n as i64)
            } else if n >= 0.0 {
                Value::UInt(n as u64)
            } else {
                return Err(Error::new(
                    gg_world::codes::REFLECT_OUT_OF_RANGE,
                    format!("{n} is negative, where the field holds no sign"),
                ));
            }
        }
        Field::Vec2 => Value::Vec2(vector().map(|v| Vec2::new(v.x(), v.y()))?),
        Field::Vec3 => Value::Vec3(vector().map(|v| Vec3::new(v.x(), v.y(), v.z()))?),
        Field::Vec4 => Value::Vec4(vector().map(|v| Vec4::new(v.x(), v.y(), v.z(), v.w()))?),
        Field::DVec3 => Value::DVec3(vec3_of(vector()?).as_dvec3()),
        Field::Quat => Value::Quat(quat_of(vector()?)),
        Field::Entity => Value::Entity(entity_in(value)?),
        Field::String => Value::String(text_in(value, "a string")?),
        Field::Enum => Value::Variant(
            Ident::Owned(text_in(value, "a variant's name, a string")?),
            Vec::new(),
        ),
    })
}

/// The text of `value`, a string, for a field that holds `expected`.
///
/// Fails with `reflect.wrong_kind` for another kind, or a string that isn't UTF-8.
pub(super) fn text_in(value: &Lua_, expected: &str) -> Result<String> {
    let Lua_::String(text) = value else {
        return Err(wrong(expected, value));
    };
    match text.to_str() {
        Ok(text) => Ok(text.to_owned()),
        Err(_) => Err(Error::new(
            gg_world::codes::REFLECT_WRONG_KIND,
            format!("expected {expected}, got a string that isn't UTF-8"),
        )),
    }
}

/// `reflect.wrong_kind`: `value` isn't `expected`.
fn wrong(expected: &str, value: &Lua_) -> Error {
    Error::new(
        gg_world::codes::REFLECT_WRONG_KIND,
        format!("expected {expected}, got a {}", value.type_name()),
    )
}

/// The vector `value` is.
fn vector_in(value: &Lua_) -> Result<Vector> {
    match *value {
        Lua_::Vector(v) => Ok(v),
        _ => Err(wrong("a vector", value)),
    }
}

/// Whether `value` is `gg.entity`, the entity-valued none (`bits == 0`).
fn is_no_entity(value: &Lua_) -> bool {
    matches!(*value, Lua_::LightUserData(data) if bits(data) == 0)
}

/// The entity `value` is.
fn entity_in(value: &Lua_) -> Result<Entity> {
    match *value {
        Lua_::LightUserData(data) => {
            Entity::from_bits(bits(data)).ok_or_else(|| wrong("an entity", value))
        }
        _ => Err(wrong("an entity", value)),
    }
}

/// `v`'s X, Y and Z.
pub(super) fn vec3_of(v: Vector) -> Vec3 {
    Vec3::new(v.x(), v.y(), v.z())
}

/// Events and saves have no declared vector width. Keep the old form when W is positive zero.
pub(super) fn vector_value(v: Vector) -> Value {
    if v.w().to_bits() == 0 {
        Value::Vec3(vec3_of(v))
    } else {
        Value::Vec4(Vec4::new(v.x(), v.y(), v.z(), v.w()))
    }
}

/// `v` as a script's vector, W 0.
pub(super) fn vector3_of(v: Vec3) -> Vector {
    Vector::new(v.x, v.y, v.z, 0.0)
}

/// `q` as a script's vector `(x, y, z, w)`.
pub(super) fn vector_of(q: Quat) -> Vector {
    Vector::new(q.x, q.y, q.z, q.w)
}

pub(super) fn quat_of(v: Vector) -> Quat {
    Quat::from_xyzw(v.x(), v.y(), v.z(), v.w())
}
