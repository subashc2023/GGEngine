//! Where components live: a table for each set of component types.
//!
//! Each component has a `Vec` as its column. A column is reached through a trait object and
//! downcast once per table, so the world needs no unsafe code. The module also holds the
//! component types a world has seen, described to reflection.

use std::any::{Any, TypeId, type_name};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, OnceLock};
use std::{iter, mem, slice};

use gg_core::{Error, Result};
use gg_diag::About;

use super::declared::{self, Declared, Kind, Slot, is_identifier};
use super::hashed::{self, Hashed};
use super::hasher::{Keyed, Mixed};
use super::query_cache::{TableBits, or_bounds};
use super::{Component, Entity, EntityId, Hooks, ReadOnly, Spawns, World, hash};
use crate::reflect::{self, Ident, Meta, Reflect, Shape, Type, TypeIndex, TypeInfo, Types, Value};
use crate::{codes, jobs};

/// A component type's index among the types a world has seen, in the order first seen.
///
/// It is local to one world.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[doc(hidden)]
pub struct ComponentId(pub(super) u32);

/// An entity's components taken out of their table.
///
/// Each is a one-row column with its id, sorted by id.
pub type Row = Vec<(ComponentId, Box<dyn AnyColumn>)>;

/// The component types a world has seen, with their descriptions and their fields' types'
/// descriptions.
#[derive(Clone, Default)]
pub struct Components {
    /// Shared with the world's copies until one registers or declares a type, so the copies a
    /// `Rewind` keeps hold the types once.
    registry: Arc<Registry>,
    /// Each change gives it a number no other world's types have had.
    revision: u64,
    /// Whether the world has loaded mods. After that, no Rust type registers.
    pub(super) mods_loaded: bool,
}

/// The types of [`Components`].
#[derive(Clone, Default)]
struct Registry {
    /// Looked up, never iterated.
    ids: HashMap<TypeId, ComponentId, Mixed>,
    /// By id.
    infos: Vec<Info>,
    /// By name; looked up, never iterated. Names come from files, so its hasher is keyed.
    by_name: HashMap<Ident, ComponentId, Keyed>,
    types: Types,
    /// The modules' hooks the types brought, each module's once, sorted by name.
    hooks: Vec<&'static Hooks>,
}

#[derive(Clone)]
struct Info {
    name: Ident,
    /// The type's key in the world's hash, made from its name.
    key: u64,
    index: TypeIndex,
    /// [`Component::exclusive`].
    exclusive: Option<&'static str>,
    /// [`Component::cleared`].
    cleared: &'static [&'static str],
    /// [`Component::makes`].
    makes: bool,
    /// [`Component::kept_bytes`].
    kept_bytes: u64,
    /// [`Component::read_only`].
    read_only: Option<ReadOnly>,
    new_column: NewColumn,
}

impl Registry {
    /// Puts `hooks` in their place by name, unless a module's of that name are there already.
    fn add_hooks(&mut self, hooks: &'static Hooks) {
        let place = (self.hooks).binary_search_by(|held| held.name.cmp(hooks.name));
        if let Err(place) = place {
            self.hooks.insert(place, hooks);
        }
    }
}

/// How an empty column is made: a Rust type's `Vec`, with the type's size, or a declared type's
/// slots.
#[derive(Clone)]
enum NewColumn {
    Rust(fn() -> Box<dyn AnyColumn>, usize),
    Declared(Arc<Declared>),
}

impl Components {
    /// Registers `T` and returns its id.
    ///
    /// The id is assigned on the first request, when `T` is described. Fails, leaving the types
    /// as they were:
    ///
    /// - `ecs.registered_late`: the world has loaded mods;
    /// - describing it fails, such as `reflect.name_taken` or `reflect.bad_default`;
    /// - `reflect.unnamed`: it isn't described as a struct or enum;
    /// - `ecs.bad_exclusive`: its [exclusive field](Component::exclusive) isn't a `bool` of its
    ///   own;
    /// - `ecs.bad_cleared`: a [field a delete clears](Component::cleared) isn't an
    ///   `Option<Entity>` of its own.
    pub fn register<T: Component>(&mut self) -> Result<ComponentId> {
        if let Some(&id) = self.registry.ids.get(&TypeId::of::<T>()) {
            return Ok(id);
        }
        // A mod may have declared `T`'s name, or a field type's name. The registration is refused
        // whichever mods are installed, so the game fails at its first run. It doesn't fail later,
        // when a player installs a mod that takes the name.
        if self.mods_loaded {
            return Err(Error::new(
                codes::ECS_REGISTERED_LATE,
                format!(
                    "`{}` registers after the world loaded mods, whose scripts may declare any \
                     name: a game registers its component types (`World::register`) before it \
                     loads mods (`Mods::load`)",
                    type_name::<T>()
                ),
            ));
        }
        // A refused type is forgotten, with the types described for it. So a refused type leaves
        // its name free, like a script's refused type does.
        let registry = Arc::make_mut(&mut self.registry);
        let before = registry.types.iter().len();
        let described = Self::describe::<T>(&mut registry.types);
        let index = described.inspect_err(|_| registry.types.truncate(before))?;
        let id = ComponentId(u32::try_from(registry.infos.len()).expect("fewer than 2^32 types"));
        let name = registry.types.info(index).name.clone();
        registry.infos.push(Info {
            key: hash::type_key(&name),
            name: name.clone(),
            index,
            exclusive: T::exclusive(),
            cleared: T::cleared(),
            makes: T::makes(),
            kept_bytes: T::kept_bytes(),
            read_only: T::read_only(),
            new_column: NewColumn::Rust(|| Box::new(Vec::<T>::new()), size_of::<T>()),
        });
        registry.ids.insert(TypeId::of::<T>(), id);
        registry.by_name.insert(name, id);
        if let Some(hooks) = T::hooks() {
            registry.add_hooks(hooks);
        }
        self.revision = super::next_serial();
        Ok(id)
    }

    /// Adds `hooks` to the types', unless they hold a module's of that name already. Their
    /// revision stays, because the types do.
    pub(super) fn add_hooks(&mut self, hooks: &'static Hooks) {
        if !(self.registry.hooks.iter()).any(|held| held.name == hooks.name) {
            Arc::make_mut(&mut self.registry).add_hooks(hooks);
        }
    }

    /// The modules' hooks the types brought, each module's once, sorted by name.
    pub(super) fn hooks(&self) -> &[&'static Hooks] {
        &self.registry.hooks
    }

    /// Describes `T` in `types` for [`register`](Self::register).
    ///
    /// When refused, it may leave what it described.
    fn describe<T: Component>(types: &mut Types) -> Result<TypeIndex> {
        let index = match T::describe(types)? {
            Type::Named(index) => index,
            other => {
                return Err(Error::new(
                    codes::REFLECT_UNNAMED,
                    format!(
                        "`{}` describes itself as {other:?}, but a component is a struct or an \
                         enum, which reflection names",
                        type_name::<T>()
                    ),
                ));
            }
        };
        let name = &types.info(index).name;
        // Refuses another type's description, because two component types would share a name. A
        // type that passes everything to a field might give its field's description.
        let (owner, rust) = types.rust_type(index);
        if owner != TypeId::of::<T>() {
            return Err(Error::new(
                codes::REFLECT_NAME_TAKEN,
                format!(
                    "`{}` describes itself as `{name}`, which is `{rust}`'s description, but each \
                     component type describes itself, under a name of its own",
                    type_name::<T>()
                ),
            )
            .with_about(About::default().component(&**name)));
        }
        if let Some(field) = T::exclusive() {
            let fields = match &types.info(index).shape {
                Shape::Struct {
                    fields,
                    tuple: false,
                } => &fields[..],
                _ => &[],
            };
            let named = fields.iter().find(|of| of.name == field);
            if named.is_none_or(|of| of.ty != Type::Bool) {
                return Err(Error::new(
                    codes::ECS_BAD_EXCLUSIVE,
                    format!(
                        "`{name}` names `{field}` its exclusive field, but it has no `bool` field \
                         `{field}`: a component's exclusive field is a `bool` of its own, of a \
                         struct with named fields"
                    ),
                ));
            }
        }
        for &field in T::cleared() {
            let fields = match &types.info(index).shape {
                Shape::Struct {
                    fields,
                    tuple: false,
                } => &fields[..],
                _ => &[],
            };
            let entity = Type::Option(Box::new(Type::Entity));
            let named = fields.iter().find(|of| of.name == field);
            if named.is_none_or(|of| of.ty != entity) {
                return Err(Error::new(
                    codes::ECS_BAD_CLEARED,
                    format!(
                        "`{name}` names `{field}` a field a delete clears, but it has no \
                         `Option<Entity>` field `{field}`: a field a delete clears is an \
                         `Option<Entity>` of its own, of a struct with named fields"
                    ),
                ));
            }
        }
        Ok(index)
    }

    /// Declares a script's component type, which no Rust type backs.
    ///
    /// The type is a struct `name` of `fields` in order (name, kind, default), documented by
    /// `doc`. It checks everything before recording anything, so a refused type leaves its name
    /// free.
    ///
    /// Fails:
    ///
    /// - `reflect.name_taken`: a type has `name` already;
    /// - `reflect.bad_name`: a type or field name isn't an identifier, or a field's is repeated;
    /// - `reflect.bad_default`: a kind refuses its default, or a number isn't finite.
    pub fn declare(
        &mut self,
        name: &str,
        doc: &str,
        fields: Vec<(Ident, Kind, Value)>,
    ) -> Result<ComponentId> {
        if let Some(index) = self.registry.types.find(name) {
            let what = match self.registry.by_name.get(name) {
                Some(_) => "a component type",
                None => "a type of fields",
            };
            let (_, rust) = self.registry.types.rust_type(index);
            return Err(Error::new(
                codes::REFLECT_NAME_TAKEN,
                format!("`{name}` names {what} already, {rust}, but each type's name is its own"),
            )
            .with_about(About::default().component(name)));
        }
        let (declared, info) = described(name, doc, fields)?;
        let name = declared.name.clone();
        let registry = Arc::make_mut(&mut self.registry);
        let index = registry.types.declare(info);
        let id = ComponentId(u32::try_from(registry.infos.len()).expect("fewer than 2^32 types"));
        registry.infos.push(Info {
            key: hash::type_key(&name),
            name: name.clone(),
            index,
            exclusive: None,
            cleared: &[],
            makes: false,
            kept_bytes: 0,
            read_only: None,
            new_column: NewColumn::Declared(declared),
        });
        registry.by_name.insert(name, id);
        self.revision = super::next_serial();
        Ok(id)
    }

    /// Redeclares script type `id` with new `fields` and `doc`, keeping its name and id.
    ///
    /// Returns its fields. Each column [migrates](declared::migrate) its rows to them.
    ///
    /// Fails like [`declare`](Self::declare), except on its own name. Also fails with
    /// `reflect.name_taken` if `id` is a Rust type's.
    pub fn redeclare(
        &mut self,
        id: ComponentId,
        doc: &str,
        fields: Vec<(Ident, Kind, Value)>,
    ) -> Result<Arc<Declared>> {
        let info = &self.registry.infos[id.0 as usize];
        if let NewColumn::Rust(..) = info.new_column {
            let (_, rust) = self.registry.types.rust_type(info.index);
            return Err(Error::new(
                codes::REFLECT_NAME_TAKEN,
                format!("`{}` names {rust}, which no script declares", info.name),
            )
            .with_about(About::default().component(&*info.name)));
        }
        let (declared, described) = described(&info.name, doc, fields)?;
        let registry = Arc::make_mut(&mut self.registry);
        let info = &mut registry.infos[id.0 as usize];
        info.new_column = NewColumn::Declared(Arc::clone(&declared));
        registry.types.redeclare(info.index, described);
        self.revision = super::next_serial();
        Ok(declared)
    }

    /// Forgets the types since there were `len`, each [declared](Self::declare) by a script, with
    /// their descriptions. Their names are free then, and types declared later take their ids.
    pub(super) fn forget(&mut self, len: usize) {
        let Some(first) = self.registry.infos.get(len).map(|info| info.index) else {
            return;
        };
        let registry = Arc::make_mut(&mut self.registry);
        let described = registry.types.iter().position(|(index, _)| index == first);
        registry.types.truncate(described.expect("described"));
        for info in registry.infos.drain(len..) {
            registry.by_name.remove(&info.name);
        }
        self.revision = super::next_serial();
    }

    /// Declared type `id`'s field names and kinds, or `None` for a Rust type.
    pub fn declared(&self, id: ComponentId) -> Option<&Arc<Declared>> {
        match &self.registry.infos[id.0 as usize].new_column {
            NewColumn::Declared(declared) => Some(declared),
            NewColumn::Rust(..) => None,
        }
    }

    /// Each type scripts declared, in registration order.
    pub(super) fn declared_types(&self) -> impl Iterator<Item = &Arc<Declared>> {
        self.registry
            .infos
            .iter()
            .filter_map(|info| match &info.new_column {
                NewColumn::Declared(declared) => Some(declared),
                NewColumn::Rust(..) => None,
            })
    }

    /// `T`'s id, from [`register`](Self::register).
    ///
    /// # Panics
    ///
    /// If `T` fails to register, such as when another type has its name.
    pub fn id<T: Component>(&mut self) -> ComponentId {
        self.register::<T>()
            .unwrap_or_else(|error| panic!("{error:?}"))
    }

    /// The id of the type `type_id` names, once it has one.
    pub fn get(&self, type_id: TypeId) -> Option<ComponentId> {
        self.registry.ids.get(&type_id).copied()
    }

    /// The id of the type named `name`, once it has one.
    pub fn named(&self, name: &str) -> Option<ComponentId> {
        self.registry.by_name.get(name).copied()
    }

    /// The type's name in its description.
    pub fn name(&self, id: ComponentId) -> &str {
        &self.registry.infos[id.0 as usize].name
    }

    /// Type `id`'s name, if there's a type of that id: a world rewound to before a type
    /// registered has none, and a type registered later may take its id.
    pub(super) fn name_of(&self, id: ComponentId) -> Option<&str> {
        self.registry
            .infos
            .get(id.0 as usize)
            .map(|info| &*info.name)
    }

    /// The type's key in the world's hash.
    ///
    /// The key comes from the type's name, so it is the same in every world.
    pub(super) fn key(&self, id: ComponentId) -> u64 {
        self.registry.infos[id.0 as usize].key
    }

    /// Every component type's name, in registration order.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.registry.infos.iter().map(|info| &*info.name)
    }

    /// Every component type's name and fields, in registration order: no fields for a type that
    /// isn't a struct. Each is found by its place, not by its name.
    pub(super) fn shapes(&self) -> impl Iterator<Item = (&str, &[reflect::Field])> {
        self.registry.infos.iter().map(|info| {
            let fields = match &self.registry.types.info(info.index).shape {
                Shape::Struct { fields, .. } => &fields[..],
                _ => &[],
            };
            (&*info.name, fields)
        })
    }

    pub(super) fn exclusive(&self, id: ComponentId) -> Option<&'static str> {
        self.registry.infos[id.0 as usize].exclusive
    }

    /// Whether type `id`'s [`Component::made_bytes`] may count more than 0.
    pub(super) fn makes(&self, id: ComponentId) -> bool {
        self.registry.infos[id.0 as usize].makes
    }

    /// The bytes the engine keeps outside the world for each row of type `id`
    /// ([`Component::kept_bytes`]).
    pub(super) fn kept_bytes(&self, id: ComponentId) -> u64 {
        self.registry.infos[id.0 as usize].kept_bytes
    }

    /// Why the engine keeps type `id`'s values, if it does ([`Component::read_only`]).
    pub(super) fn read_only(&self, id: ComponentId) -> Option<ReadOnly> {
        self.registry.infos[id.0 as usize].read_only
    }

    /// Each type with an exclusive field, with the field's name, in registration order.
    pub(super) fn exclusives(&self) -> impl Iterator<Item = (ComponentId, &'static str)> {
        let ids = (0..).map(ComponentId);
        let fields = ids
            .zip(&self.registry.infos)
            .map(|(id, info)| (id, info.exclusive));
        fields.filter_map(|(id, field)| Some((id, field?)))
    }

    /// Each type whose fields a delete clears, with the field names, in registration order.
    pub(super) fn cleared(&self) -> impl Iterator<Item = (ComponentId, &'static [&'static str])> {
        let ids = (0..).map(ComponentId);
        let cleared = ids
            .zip(&self.registry.infos)
            .map(|(id, info)| (id, info.cleared));
        cleared.filter(|(_, fields)| !fields.is_empty())
    }

    /// An empty column of its type.
    pub fn new_column(&self, id: ComponentId) -> Box<dyn AnyColumn> {
        match &self.registry.infos[id.0 as usize].new_column {
            NewColumn::Rust(new, _) => new(),
            NewColumn::Declared(declared) => Box::new(declared::Column::new(declared)),
        }
    }

    /// The bytes a row of its type takes in its column, beside what the row's value holds on the
    /// heap.
    pub(super) fn room(&self, id: ComponentId) -> usize {
        match &self.registry.infos[id.0 as usize].new_column {
            &NewColumn::Rust(_, room) => room,
            NewColumn::Declared(declared) => declared.fields.len() * size_of::<Slot>(),
        }
    }

    /// Its type, as reflection describes it.
    pub fn ty(&self, id: ComponentId) -> Type {
        Type::Named(self.registry.infos[id.0 as usize].index)
    }

    /// Its reflection [`TypeIndex`].
    pub(super) fn type_index(&self, id: ComponentId) -> TypeIndex {
        self.registry.infos[id.0 as usize].index
    }

    /// How many component types have registered or been declared.
    pub(super) fn len(&self) -> usize {
        self.registry.infos.len()
    }

    pub fn types(&self) -> &Types {
        &self.registry.types
    }

    /// Each registration, declaration or redeclaration gives another number, which no other
    /// world's types have had.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether `other` holds the same modules' hooks.
    pub(super) fn same_hooks(&self, other: &Self) -> bool {
        let theirs = other.registry.hooks.iter().map(|hooks| hooks.name);
        (self.registry.hooks.iter())
            .map(|hooks| hooks.name)
            .eq(theirs)
    }

    /// Whether `other` has seen the same types in the same order, so its ids name the same types.
    pub(super) fn same(&self, other: &Self) -> bool {
        let (ours, theirs) = (&self.registry, &other.registry);
        let indices = ours.infos.iter().map(|info| info.index);
        Arc::ptr_eq(ours, theirs)
            || ours.types.same(&theirs.types)
                && indices.eq(theirs.infos.iter().map(|info| info.index))
    }
}

#[cfg(test)]
thread_local! {
    /// The comparisons of fields' names [`described`] made, for tests of what a declaration costs.
    pub(crate) static COMPARED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts a comparison of fields' names, in tests: `COMPARED`.
fn compared() {
    #[cfg(test)]
    COMPARED.with(|compared| compared.set(compared.get() + 1));
}

/// The fields and description of the type [`Components::declare`] declares as `name`.
///
/// Fails like `declare`, except for a name another type has.
fn described(
    name: &str,
    doc: &str,
    fields: Vec<(Ident, Kind, Value)>,
) -> Result<(Arc<Declared>, TypeInfo)> {
    let mut names = iter::once(name).chain(fields.iter().map(|(field, ..)| &**field));
    // A script declares types, and its names show by their first bytes.
    if let Some(bad) = names.find(|name| !is_identifier(name)) {
        return Err(Error::new(
            codes::REFLECT_BAD_NAME,
            format!(
                "`{}` isn't an identifier: a letter or `_`, then letters, digits or `_`",
                reflect::shown(bad)
            ),
        ));
    }
    // The first field that repeats an earlier one's name, found among the names sorted, so a
    // script's thousands of fields cost n·log n comparisons, not n².
    let mut sorted: Vec<(&str, usize)> = (fields.iter().enumerate())
        .map(|(i, (field, ..))| (&**field, i))
        .collect();
    sorted.sort_unstable_by(|a, b| {
        compared();
        a.cmp(b)
    });
    let repeated = sorted.windows(2).filter(|pair| {
        compared();
        pair[0].0 == pair[1].0
    });
    if let Some(i) = repeated.map(|pair| pair[1].1).min() {
        return Err(Error::new(
            codes::REFLECT_BAD_NAME,
            format!(
                "`{}` has two fields named `{}`, but each field's is its own",
                reflect::shown(name),
                reflect::shown(&fields[i].0)
            ),
        ));
    }
    let mut defaults = Vec::with_capacity(fields.len());
    for (field, kind, default) in &fields {
        let refused = |what: &dyn std::fmt::Display| {
            let (name, field) = (reflect::shown(name), reflect::shown(field));
            Error::new(
                codes::REFLECT_BAD_DEFAULT,
                format!("`{name}`'s field `{field}` defaults to a value it refuses: {what}"),
            )
        };
        let slot = kind
            .slot(default)
            .map_err(|error| refused(&reflect::located(&error).1))?;
        // A default must compare equal to itself, because a reload compares defaults.
        let finite = match default {
            Value::F64(x) => x.is_finite(),
            Value::Vec3(v) => v.is_finite(),
            Value::DVec3(v) => v.is_finite(),
            _ => true,
        };
        if !finite {
            return Err(refused(&"a number that isn't finite"));
        }
        defaults.push(slot);
    }
    let name: Ident = Cow::Owned(name.to_owned());
    let declared = Arc::new(Declared {
        name: name.clone(),
        fields: fields
            .iter()
            .map(|(field, kind, _)| (field.clone(), *kind))
            .collect(),
        defaults: defaults.into(),
    });
    let info = TypeInfo {
        name,
        doc: Cow::Owned(doc.to_owned()),
        shape: Shape::Struct {
            fields: (fields.into_iter())
                .map(|(name, kind, default)| reflect::Field {
                    name,
                    ty: kind.ty(),
                    meta: Meta::default(),
                    default: Some(default),
                    aliases: &[],
                })
                .collect(),
            tuple: false,
        },
    };
    Ok((declared, info))
}

/// The entities with one set of component types, a row each.
///
/// Each column holds one type's values. `entities` says which entity each row is. `changed` says
/// when each column's rows last changed, in the world's change ticks. `joined` says when each row
/// joined the table.
///
/// Its fields are private so every change to a column's values goes through the table, which
/// marks what it reaches.
#[doc(hidden)]
pub struct Table {
    /// Sorted.
    components: Box<[ComponentId]>,
    /// `components[i]`'s values in `columns[i]`.
    columns: Box<[Box<dyn AnyColumn>]>,
    /// When `columns[i]`'s rows last changed, in `changed[i]`.
    changed: Box<[Changed]>,
    /// When each row's entity joined, by spawn or move. Tables without columns mark it too.
    joined: Changed,
    entities: Vec<Entity>,
    /// Its part of the world's hash as of the last hash. Unset until a hash finds rows in it, so a
    /// world that never hashes keeps none.
    hashed: OnceLock<Hashed>,
    /// How many rows left it, each the last row taking its place. While it stays, the rows it had
    /// are the entities they were, and the rest joined after them: drawing's copy keeps those
    /// rows ([`Past`](crate::interpolation::Past)). A world copied over it brings the copy's count.
    removals: u64,
    /// The most rows it held since its last [`trim`](Self::trim). Its room's, never content: no
    /// measure or hash reads it.
    peak: usize,
    /// Whether this table's rows are in strictly ascending [`EntityId`] order.
    id_sorted: bool,
    /// The last row's [`EntityId::get`], or `0` when empty.
    last_id: u64,
    /// Last synced [`Self::base_room_bytes`] counted in [`World::table_room_bytes`].
    tracked_base_room: usize,
    /// Last synced [`Self::hashed_room_bytes`] counted in [`World::hashed_room_bytes`].
    tracked_hashed_room: AtomicUsize,
}

/// When a column's rows last changed, in the world's change ticks.
///
/// It keeps each row's own tick, plus the tick at which all rows changed. So a query changing the
/// column needn't visit the rows. A row is new at the tick it joins the table. When a row is taken
/// out, the last row moves into its place with its values.
///
/// Runs' marks and `latest` are atomic only so a query's `Mut` terms can mark rows on the job
/// system's threads ([`RowMarks`]). Everything else writes them through `&mut`.
#[derive(Debug, Default)]
pub struct Changed {
    rows: Vec<u64>,
    /// Each run of [`RUN`] rows' latest own mark, or later: no row's mark in the run is past it.
    /// So a look for rows marked since a tick skips the runs before it, and so does a hash.
    runs: Vec<AtomicU64>,
    all: u64,
    /// The latest tick of any row or of all rows. No row's tick is past it.
    latest: AtomicU64,
}

impl Clone for Changed {
    fn clone(&self) -> Self {
        Self {
            rows: self.rows.clone(),
            runs: (self.runs.iter())
                .map(|run| AtomicU64::new(run.load(Relaxed)))
                .collect(),
            all: self.all,
            latest: AtomicU64::new(self.latest.load(Relaxed)),
        }
    }

    /// Copies into the memory it holds.
    fn clone_from(&mut self, source: &Self) {
        self.rows.clone_from(&source.rows);
        self.runs.truncate(source.runs.len());
        for (to, from) in self.runs.iter_mut().zip(&source.runs) {
            *to.get_mut() = from.load(Relaxed);
        }
        let have = self.runs.len();
        let rest = source.runs[have..].iter();
        self.runs
            .extend(rest.map(|run| AtomicU64::new(run.load(Relaxed))));
        self.all = source.all;
        *self.latest.get_mut() = source.latest.load(Relaxed);
    }
}

/// The three change marks a write of one row replaces.
pub(super) struct WriteMarks {
    row: u64,
    run: u64,
    latest: u64,
}

impl Changed {
    /// Whether a row changed after `tick`, or may have.
    ///
    /// A row that changed and then left keeps its tick here.
    pub fn since(&self, tick: u64) -> bool {
        self.latest.load(Relaxed) > tick
    }

    /// Whether every row changed after `tick`, all at once, as a query that changes the column
    /// marks it.
    pub fn all_since(&self, tick: u64) -> bool {
        self.all > tick
    }

    /// The tick at which row `row` last changed.
    pub fn row(&self, row: usize) -> u64 {
        self.rows[row].max(self.all)
    }

    /// The tick of row `row`'s own last mark, apart from marks of all rows.
    pub(super) fn row_mark(&self, row: usize) -> u64 {
        self.rows[row]
    }

    /// The latest mark of run `run`'s rows ([`RUN`] rows from `run * RUN`), or later.
    pub(crate) fn run(&self, run: usize) -> u64 {
        self.runs[run].load(Relaxed).max(self.all)
    }

    /// The latest own mark of run `run`'s rows, or later, apart from marks of all rows.
    pub(super) fn run_mark(&self, run: usize) -> u64 {
        self.runs[run].load(Relaxed)
    }

    fn mark(&mut self, row: usize, tick: u64) {
        self.rows[row] = tick;
        let run = self.runs[row / RUN].get_mut();
        *run = (*run).max(tick);
        *self.latest.get_mut() = tick;
    }

    /// Its rows' marks, for a query's `Mut` term to mark each row at `tick` as it's written.
    pub(super) fn row_marks(&mut self, tick: u64) -> RowMarks<'_> {
        RowMarks {
            rows: self.rows.iter_mut(),
            row: 0,
            runs: &self.runs,
            latest: &self.latest,
            tick,
        }
    }

    /// Takes row `row`'s mark out, the last row's taking its place.
    fn swap_remove(&mut self, row: usize) {
        self.rows.swap_remove(row);
        if let Some(&moved) = self.rows.get(row) {
            let run = self.runs[row / RUN].get_mut();
            *run = (*run).max(moved);
        }
        self.runs.truncate(self.rows.len().div_ceil(RUN));
    }

    fn mark_all(&mut self, tick: u64) {
        self.all = tick;
        *self.latest.get_mut() = tick;
    }

    /// Gives back the room of its rows' ticks past `rows` rows.
    fn shrink_to(&mut self, rows: usize) {
        self.rows.shrink_to(rows);
        self.runs.shrink_to(rows.div_ceil(RUN));
    }

    /// Reserves room for `additional` more rows without doubling slack.
    fn reserve_exact(&mut self, additional: usize) {
        self.rows.reserve_exact(additional);
        let runs = (self.rows.len().saturating_add(additional)).div_ceil(RUN);
        if runs > self.runs.len() {
            self.runs.reserve_exact(runs - self.runs.len());
        }
    }

    /// The bytes its rows' ticks take.
    pub(super) fn bytes(&self) -> usize {
        (self.rows.capacity() + self.runs.capacity()) * size_of::<u64>()
    }

    fn push(&mut self, tick: u64) {
        if self.rows.len().is_multiple_of(RUN) {
            self.runs.push(AtomicU64::new(tick));
        } else if let Some(run) = self.runs.last_mut() {
            let run = run.get_mut();
            *run = (*run).max(tick);
        }
        self.rows.push(tick);
        *self.latest.get_mut() = tick;
    }

    pub(super) fn push_many(&mut self, count: usize, tick: u64) {
        if count == 0 {
            return;
        }
        let old_len = self.rows.len();
        let new_len = old_len + count;
        if !old_len.is_multiple_of(RUN)
            && let Some(run) = self.runs.last_mut()
        {
            let run = run.get_mut();
            *run = (*run).max(tick);
        }
        self.runs
            .resize_with(new_len.div_ceil(RUN), || AtomicU64::new(tick));
        self.rows.resize(new_len, tick);
        *self.latest.get_mut() = tick;
    }
}

/// Rows a `Changed` run covers.
#[doc(hidden)]
pub const RUN: usize = 64;

/// A column's rows' change marks, handed out a row at a time, each to mark as its row is written.
///
/// It serves a query's `Mut` terms, whose rows split across the job system's threads. Each row's
/// own mark goes to its row alone. Its run's mark and the column's latest are shared, so they're
/// atomics. Every writer of one query stores the query's one tick, and only over a lesser mark. So
/// a load and a store make the max, with no read-modify-write.
pub struct RowMarks<'w> {
    rows: slice::IterMut<'w, u64>,
    /// The table's row of the next of `rows`.
    row: usize,
    runs: &'w [AtomicU64],
    latest: &'w AtomicU64,
    tick: u64,
}

impl<'w> RowMarks<'w> {
    /// The first `mid` rows' marks, and the rest's.
    pub(crate) fn split_at(self, mid: usize) -> (Self, Self) {
        let Self {
            rows,
            row,
            runs,
            latest,
            tick,
        } = self;
        let (first, rest) = rows.into_slice().split_at_mut(mid);
        let part = |rows: &'w mut [u64], row| RowMarks {
            rows: rows.iter_mut(),
            row,
            runs,
            latest,
            tick,
        };
        (part(first, row), part(rest, row + mid))
    }
}

impl<'w> Iterator for RowMarks<'w> {
    type Item = RowMark<'w>;

    #[inline]
    fn next(&mut self) -> Option<RowMark<'w>> {
        let own = self.rows.next()?;
        let run = &self.runs[self.row / RUN];
        self.row += 1;
        Some(RowMark {
            own,
            run,
            latest: self.latest,
            tick: self.tick,
        })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.rows.size_hint()
    }
}

/// One row's change marks, from [`RowMarks`].
pub struct RowMark<'w> {
    own: &'w mut u64,
    run: &'w AtomicU64,
    latest: &'w AtomicU64,
    tick: u64,
}

impl RowMark<'_> {
    /// Marks the row changed at the query's tick.
    ///
    /// A row marked at that tick already has its run and the column marked, so it costs a compare.
    #[inline]
    pub(crate) fn mark(&mut self) {
        if *self.own >= self.tick {
            return;
        }
        *self.own = self.tick;
        for shared in [self.run, self.latest] {
            // Loaded first: once one thread marked it, the others only read its cache line.
            if shared.load(Relaxed) < self.tick {
                shared.store(self.tick, Relaxed);
            }
        }
    }
}

/// The rows below `len` that any of `marks` marked after `tick`, in order.
///
/// It skips each run of [`RUN`] rows that none marked since, so it costs the runs and the rows of
/// marked runs, not every row.
#[doc(hidden)]
pub fn marked_since<'m>(
    marks: &'m [&'m Changed],
    len: usize,
    tick: u64,
) -> impl Iterator<Item = usize> + 'm {
    let runs = (0..len.div_ceil(RUN)).filter(move |&run| marks.iter().any(|m| m.run(run) > tick));
    runs.flat_map(move |run| {
        let rows = run * RUN..len.min((run + 1) * RUN);
        rows.filter(move |&row| marks.iter().any(|m| m.row(row) > tick))
    })
}

impl Table {
    /// An empty table of sorted `signature`, whose types `components` has seen.
    pub(super) fn new(signature: &[ComponentId], components: &Components) -> Self {
        let columns = signature
            .iter()
            .map(|&id| components.new_column(id))
            .collect();
        Self {
            components: signature.into(),
            columns,
            changed: iter::repeat_with(Changed::default)
                .take(signature.len())
                .collect(),
            joined: Changed::default(),
            entities: Vec::new(),
            hashed: OnceLock::new(),
            removals: 0,
            peak: 0,
            id_sorted: true,
            last_id: 0,
            tracked_base_room: 0,
            tracked_hashed_room: AtomicUsize::new(0),
        }
    }

    /// Whether this table's rows are in strictly ascending [`EntityId`](super::EntityId) order.
    pub fn is_id_sorted(&self) -> bool {
        self.id_sorted
    }

    /// Its component types, sorted, in column order.
    pub fn components(&self) -> &[ComponentId] {
        &self.components
    }

    /// Where component `id`'s column is.
    pub fn position(&self, id: ComponentId) -> Option<usize> {
        self.components.binary_search(&id).ok()
    }

    pub fn has(&self, id: ComponentId) -> bool {
        self.position(id).is_some()
    }

    /// Which entity each row is.
    pub fn entities(&self) -> &[Entity] {
        &self.entities
    }

    /// How many rows left it, by any way.
    pub(crate) fn removals(&self) -> u64 {
        self.removals
    }

    /// How many rows it has room for, without growing.
    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.entities.capacity()
    }

    /// Component `id`'s values, of type `T`.
    pub fn column<T: Component>(&self, id: ComponentId) -> Option<&[T]> {
        Some(self.columns[self.position(id)?].vec())
    }

    /// When component `id`'s rows last changed.
    pub fn changed(&self, id: ComponentId) -> Option<&Changed> {
        Some(&self.changed[self.position(id)?])
    }

    pub(super) fn write_marks(&self, id: ComponentId, row: usize) -> Option<WriteMarks> {
        let marks = self.changed(id)?;
        Some(WriteMarks {
            row: marks.row_mark(row),
            run: marks.run_mark(row / RUN),
            latest: marks.latest.load(Relaxed),
        })
    }

    /// Restores a refused field edit's marks. No row moved during the edit.
    pub(super) fn restore_marks(&mut self, id: ComponentId, row: usize, before: WriteMarks) {
        let position = self.position(id).expect("the same component");
        let marks = &mut self.changed[position];
        marks.rows[row] = before.row;
        *marks.runs[row / RUN].get_mut() = before.run;
        *marks.latest.get_mut() = before.latest;
    }

    /// When each row's entity joined: spawned in, or moved in by gaining or losing a component.
    pub fn joined(&self) -> &Changed {
        &self.joined
    }

    /// Whether a row joined or a column's rows changed after `tick`, or may have (see
    /// `Changed::since`).
    ///
    /// A row taken out marks nothing, because the last row moves into its place.
    pub fn changed_since(&self, tick: u64) -> bool {
        self.joined.since(tick) || self.changed.iter().any(|changed| changed.since(tick))
    }

    /// Whether row `row` joined or changed any column after `tick`.
    pub(super) fn row_changed_since(&self, row: usize, tick: u64) -> bool {
        self.joined.row(row) > tick || self.changed.iter().any(|changed| changed.row(row) > tick)
    }

    /// Appends every entity in this table whose row joined or changed any column after `tick`.
    pub(super) fn push_changed_since(&self, tick: u64, out: &mut Vec<Entity>) {
        if !self.changed_since(tick) {
            return;
        }
        let len = self.entities.len();
        for run in 0..len.div_ceil(RUN) {
            if self.joined.run(run) <= tick
                && self.changed.iter().all(|changed| changed.run(run) <= tick)
            {
                continue;
            }
            for row in run * RUN..len.min((run + 1) * RUN) {
                if self.row_changed_since(row, tick) {
                    out.push(self.entities[row]);
                }
            }
        }
    }

    /// Its columns, without their types, in its components' order.
    pub(super) fn columns(&self) -> &[Box<dyn AnyColumn>] {
        &self.columns
    }

    /// Its columns, mutably, in its components' order.
    pub(super) fn columns_mut(&mut self) -> &mut [Box<dyn AnyColumn>] {
        &mut self.columns
    }

    /// The column at `position`, without its type.
    pub(super) fn column_at(&self, position: usize) -> &dyn AnyColumn {
        &*self.columns[position]
    }

    /// The untyped column at `position`, to change row `row`, marked changed at `tick`.
    pub(super) fn row_mut(&mut self, position: usize, row: usize, tick: u64) -> &mut dyn AnyColumn {
        self.changed[position].mark(row, tick);
        &mut *self.columns[position]
    }

    /// The untyped column at `position`, to change any rows, all marked changed at `tick`.
    pub(super) fn column_at_mut(&mut self, position: usize, tick: u64) -> &mut dyn AnyColumn {
        self.changed[position].mark_all(tick);
        &mut *self.columns[position]
    }

    /// Row `row`'s value of component `id`, of type `T`, to change, marked changed at `tick`.
    pub(super) fn get_mut<T: Component>(
        &mut self,
        id: ComponentId,
        row: usize,
        tick: u64,
    ) -> Option<&mut T> {
        let position = self.position(id)?;
        Some(&mut self.row_mut(position, row, tick).vec_mut::<T>()[row])
    }

    /// Its parts, for a query whose terms take the columns apart.
    ///
    /// A column whose type `marks` accepts is marked changed at `tick`: at row `row` only if
    /// given, else at all rows.
    pub(super) fn reach(
        &mut self,
        row: Option<usize>,
        tick: u64,
        marks: impl Fn(ComponentId) -> bool,
    ) -> Reached<'_> {
        for (&id, changed) in self.components.iter().zip(&mut self.changed) {
            if marks(id) {
                match row {
                    Some(row) => changed.mark(row, tick),
                    None => changed.mark_all(tick),
                }
            }
        }
        Reached {
            components: &self.components,
            columns: &mut self.columns,
            changed: &mut self.changed,
            entities: &self.entities,
        }
    }

    /// Pushes `value` onto component `id`'s column for the row [`push_entity`](Self::push_entity)
    /// makes, before or after.
    ///
    /// # Panics
    ///
    /// If the table doesn't have the component.
    pub(super) fn push<T: Component>(&mut self, id: ComponentId, value: T) {
        let position = self.position(id).expect("the table has the component");
        self.columns[position].vec_mut::<T>().push(value);
    }

    /// Moves the value in one-row `from` onto the column at `position`, for the row
    /// [`push_entity`](Self::push_entity) makes, before or after.
    pub(super) fn push_from(&mut self, position: usize, from: &mut dyn AnyColumn) {
        from.move_row(0, &mut *self.columns[position]);
    }

    /// Moves `row` of `from` onto the column at `position`, for the row
    /// [`push_entity`](Self::push_entity) makes, before or after.
    pub(super) fn push_from_row(&mut self, position: usize, from: &mut dyn AnyColumn, row: usize) {
        from.move_row(row, &mut *self.columns[position]);
    }

    /// Reserves room for `additional` more rows across entities, change ticks, and hash state,
    /// without touching the component columns.
    pub(super) fn reserve_meta_exact(&mut self, additional: usize) {
        self.entities.reserve_exact(additional);
        self.joined.reserve_exact(additional);
        for changed in &mut self.changed {
            changed.reserve_exact(additional);
        }
        if let Some(hashed) = self.hashed.get_mut() {
            hashed.reserve_exact(additional);
        }
    }

    /// Reserves room for `additional` more rows across entities, change ticks, hash state, and
    /// every column without doubling slack.
    pub(super) fn reserve_exact(&mut self, additional: usize) {
        self.reserve_meta_exact(additional);
        for column in &mut self.columns {
            column.reserve_exact(additional);
        }
    }

    /// The untyped column at `position`, to push or stream into before [`push_entity`](Self::push_entity).
    pub(super) fn column_raw_mut(&mut self, position: usize) -> &mut dyn AnyColumn {
        &mut *self.columns[position]
    }

    /// Swaps `with` into the column at `position`, for a freshly loaded table.
    pub(super) fn replace_column(&mut self, position: usize, with: &mut Box<dyn AnyColumn>) {
        mem::swap(&mut self.columns[position], with);
    }

    /// Moves every row of `from`, a column of its type, onto the column at `position`, for the rows
    /// [`push_entity`](Self::push_entity) makes, before or after.
    pub(super) fn append(&mut self, position: usize, from: &mut dyn AnyColumn) {
        self.columns[position].append(from);
    }

    /// The bytes it keeps beside its values: its change ticks, its rows' entities and its hash
    /// state.
    pub(super) fn overhead(&self) -> [usize; 3] {
        let ticks = self.changed.iter().map(Changed::bytes).sum::<usize>() + self.joined.bytes();
        let entities = self.entities.capacity() * size_of::<Entity>();
        let hashed = self.hashed.get().map_or(0, Hashed::bytes);
        [ticks, entities, hashed]
    }

    /// Pushes a copy of row `row` of `from`, a column of its type, onto the column at `position`,
    /// for the row [`push_entity`](Self::push_entity) makes, before or after.
    pub(super) fn push_copy(&mut self, position: usize, from: &dyn AnyColumn, row: usize) {
        self.columns[position].push_copy(from, row);
    }

    /// Ends a row of `entity`, whose values are or will be pushed.
    ///
    /// The row is new in every column at `tick`.
    pub(super) fn push_entity(&mut self, entity: Entity, id: EntityId, tick: u64) {
        let raw = id.get();
        if self.entities.is_empty() {
            self.id_sorted = true;
        } else if raw <= self.last_id {
            self.id_sorted = false;
        }
        self.last_id = raw;
        self.entities.push(entity);
        self.peak = self.peak.max(self.entities.len());
        self.joined.push(tick);
        for changed in &mut self.changed {
            changed.push(tick);
        }
        if let Some(hashed) = self.hashed.get_mut() {
            hashed.push();
        }
    }

    /// Appends `entity` to this table's entity list without updating metadata; finalize with
    /// [`finish_bulk_push`](Self::finish_bulk_push).
    pub(super) fn push_entity_raw(&mut self, entity: Entity) {
        self.entities.push(entity);
    }

    /// Updates `id_sorted`, `peak`, change ticks, and hash state after `count` raw entities and
    /// their column values were appended starting at `old_len`.
    pub(super) fn finish_bulk_push(
        &mut self,
        old_len: usize,
        count: usize,
        batch_sorted: bool,
        first_id: u64,
        last_id: u64,
        tick: u64,
    ) {
        if count == 0 {
            return;
        }
        debug_assert_eq!(self.entities.len(), old_len + count);
        if old_len == 0 {
            self.id_sorted = batch_sorted;
        } else {
            self.id_sorted = self.id_sorted && batch_sorted && self.last_id < first_id;
        }
        self.last_id = last_id;
        self.peak = self.peak.max(self.entities.len());
        self.joined.push_many(count, tick);
        for changed in &mut self.changed {
            changed.push_many(count, tick);
        }
        if let Some(hashed) = self.hashed.get_mut() {
            hashed.push_many(count);
        }
    }

    /// Appends `entities` in bulk and updates table metadata at `tick`.
    pub(super) fn push_entities_batch(
        &mut self,
        entities: &[Entity],
        batch_sorted: bool,
        first_id: u64,
        last_id: u64,
        tick: u64,
    ) {
        let old_len = self.entities.len();
        self.entities.extend_from_slice(entities);
        self.finish_bulk_push(
            old_len,
            entities.len(),
            batch_sorted,
            first_id,
            last_id,
            tick,
        );
    }

    /// Updates `id_sorted` and `last_id` after `swap_remove(row)` on `self.entities`.
    fn note_removed(&mut self, row: usize, entity_ids: &[Option<EntityId>]) {
        let new_len = self.entities.len();
        if new_len == 0 {
            self.id_sorted = true;
            self.last_id = 0;
        } else if new_len == 1 {
            self.id_sorted = true;
            self.last_id = entity_ids[self.entities[0].index as usize]
                .expect("a table's rows are alive")
                .get();
        } else {
            if row < new_len - 1 {
                self.id_sorted = false;
            }
            self.last_id = entity_ids[self.entities[new_len - 1].index as usize]
                .expect("a table's rows are alive")
                .get();
        }
    }

    /// Moves row `row`'s value in the column at `position` onto `to`, a column of its type.
    ///
    /// The last row takes its place. The row is leaving, so its other values are taken or moved
    /// too.
    pub(super) fn take_out(&mut self, position: usize, row: usize, to: &mut dyn AnyColumn) {
        self.columns[position].move_row(row, to);
        self.changed[position].swap_remove(row);
    }

    /// Takes row `row`'s value of component `id` out of its column.
    ///
    /// The last row takes its place. The row is leaving, so its other values are taken or moved
    /// too.
    pub(super) fn take<T: Component>(&mut self, id: ComponentId, row: usize) -> Option<T> {
        let position = self.position(id)?;
        self.changed[position].swap_remove(row);
        Some(self.columns[position].vec_mut::<T>().swap_remove(row))
    }

    /// Moves row `row`, of `entity`, onto the end of `into`, new there at `tick`.
    ///
    /// It moves the row's values of the types `into` has. The rest have left already
    /// ([`take`](Self::take), [`take_out`](Self::take_out)). The last row takes its place. Returns
    /// the entity now in row `row`, if one moved. Values of types the row lacked are pushed onto
    /// `into` before or after.
    pub(super) fn move_row(
        &mut self,
        row: usize,
        into: &mut Table,
        entity: Entity,
        id: EntityId,
        tick: u64,
        entity_ids: &[Option<EntityId>],
    ) -> Option<Entity> {
        for ((comp, column), changed) in self
            .components
            .iter()
            .zip(&mut self.columns)
            .zip(&mut self.changed)
        {
            if let Some(position) = into.position(*comp) {
                column.move_row(row, &mut *into.columns[position]);
                changed.swap_remove(row);
            }
        }
        self.entities.swap_remove(row);
        self.note_removed(row, entity_ids);
        self.joined.swap_remove(row);
        self.removals = self.removals.wrapping_add(1);
        if let Some(hashed) = self.hashed.get_mut() {
            hashed.remove(row);
        }
        into.push_entity(entity, id, tick);
        self.entities.get(row).copied()
    }

    /// Takes `row` out of every column and the entities, the last row taking its place. Returns
    /// the entity now in `row`, if one moved.
    pub(super) fn swap_remove(
        &mut self,
        row: usize,
        entity_ids: &[Option<EntityId>],
    ) -> Option<Entity> {
        for (column, changed) in self.columns.iter_mut().zip(&mut self.changed) {
            column.swap_remove(row);
            changed.swap_remove(row);
        }
        self.entities.swap_remove(row);
        self.note_removed(row, entity_ids);
        self.joined.swap_remove(row);
        self.removals = self.removals.wrapping_add(1);
        if let Some(hashed) = self.hashed.get_mut() {
            hashed.remove(row);
        }
        self.entities.get(row).copied()
    }

    /// Like [`swap_remove`](Self::swap_remove), but keeps `row`'s values in one-row columns with
    /// their ids, in id order.
    pub(super) fn take_row(
        &mut self,
        row: usize,
        components: &Components,
        entity_ids: &[Option<EntityId>],
    ) -> (Row, Option<Entity>) {
        let mut taken = Vec::with_capacity(self.columns.len());
        let columns = self.columns.iter_mut().zip(&mut self.changed);
        for (&id, (column, changed)) in self.components.iter().zip(columns) {
            let mut one = components.new_column(id);
            column.move_row(row, &mut *one);
            changed.swap_remove(row);
            taken.push((id, one));
        }
        self.entities.swap_remove(row);
        self.note_removed(row, entity_ids);
        self.joined.swap_remove(row);
        self.removals = self.removals.wrapping_add(1);
        if let Some(hashed) = self.hashed.get_mut() {
            hashed.remove(row);
        }
        (taken, self.entities.get(row).copied())
    }

    /// Marks every row of every column changed, and joined, at `tick`.
    pub(super) fn mark_all(&mut self, tick: u64) {
        self.joined.mark_all(tick);
        for changed in &mut self.changed {
            changed.mark_all(tick);
        }
    }

    /// Brings its part of the world's hash up to date, as [`Hashed::rehash`] says.
    pub(super) fn rehash(&self, world: &World, now: u64, stale: hashed::Stale) -> (u64, u64) {
        if self.entities.is_empty() && self.hashed.get().is_none() {
            return (0, 0);
        }
        let rows = hashed::Rows {
            components: &self.components,
            columns: &self.columns,
            changed: &self.changed,
            joined: &self.joined,
            entities: &self.entities,
        };
        let hashed = self.hashed.get_or_init(|| {
            let hashed = Hashed::with_rows(self.columns.len(), self.entities.len());
            let bytes = hashed.bytes();
            self.tracked_hashed_room.store(bytes, Relaxed);
            world.hashed_room_bytes.fetch_add(bytes as u64, Relaxed);
            hashed
        });
        hashed.rehash(&rows, world, now, stale)
    }

    /// Marks its rows as hashed at `tick`, which marked them all only to refresh what's kept by
    /// ticks. Its terms are its values' already ([`World::rewind`]).
    pub(super) fn hashed_at(&mut self, tick: u64) {
        if let Some(hashed) = self.hashed.get_mut() {
            hashed.hashed_at(tick);
        }
    }

    /// Non-hash room bytes: each column's capacity, its change ticks, and its entity list.
    pub(super) fn base_room_bytes(&self, components: &Components) -> usize {
        let rows = self.entities.capacity();
        let columns = self.components.iter().map(|&id| components.room(id));
        let ticks = self.changed.iter().map(Changed::bytes).sum::<usize>() + self.joined.bytes();
        let entities = rows * size_of::<Entity>();
        rows.saturating_mul(columns.sum::<usize>()) + ticks + entities
    }

    /// Bytes held by this table's lazily initialized hash cache, or `0` if uninitialized.
    pub(super) fn hashed_room_bytes(&self) -> usize {
        self.hashed.get().map_or(0, Hashed::bytes)
    }

    /// Last synced [`Self::base_room_bytes`].
    #[inline]
    pub(super) fn tracked_base_room(&self) -> usize {
        self.tracked_base_room
    }

    /// Updates [`Self::tracked_base_room`].
    #[inline]
    pub(super) fn set_tracked_base_room(&mut self, bytes: usize) {
        self.tracked_base_room = bytes;
    }

    /// Mutable access to [`Self::tracked_hashed_room`] when the table is exclusively borrowed.
    #[inline]
    pub(super) fn tracked_hashed_room_mut(&mut self) -> &mut usize {
        self.tracked_hashed_room.get_mut()
    }

    /// The bytes its rows' room takes, about: each column's room, for as many rows as its entities
    /// have room for, its change ticks', its entities' and its hash's.
    #[cfg(all(test, debug_assertions))]
    pub(super) fn room_bytes(&self, components: &Components) -> usize {
        self.base_room_bytes(components) + self.hashed_room_bytes()
    }

    /// Starts its next count of rows held. Where `gives` and it held no more than a quarter of its
    /// room's rows since its last trim, it gives back the rest of the room for twice that many,
    /// all of it if it held none.
    ///
    /// So given back each trim, room lasts at most two trims past its rows, and a table whose rows
    /// come and go between trims keeps its room. It reads and changes only capacities, which no
    /// measure or hash reads, so peers may trim apart.
    pub(super) fn trim(&mut self, gives: bool) {
        let room = self.entities.capacity();
        if gives && self.peak.saturating_mul(4) <= room && room > 0 {
            let rows = self.peak.saturating_mul(2);
            for column in &mut self.columns {
                column.shrink_to(rows);
            }
            for changed in self.changed.iter_mut().chain([&mut self.joined]) {
                changed.shrink_to(rows);
            }
            self.entities.shrink_to(rows);
            if let Some(hashed) = self.hashed.get_mut() {
                hashed.shrink_to(rows);
            }
        }
        self.peak = self.entities.len();
    }
}

/// A table's parts as a query's terms take them ([`Table::reach`]): each column with its change
/// marks, in its components' order.
pub(super) struct Reached<'t> {
    pub(super) components: &'t [ComponentId],
    pub(super) columns: &'t mut [Box<dyn AnyColumn>],
    pub(super) changed: &'t mut [Changed],
    pub(super) entities: &'t [Entity],
}

impl Clone for Table {
    fn clone(&self) -> Self {
        let hashed = if self.entities.is_empty() {
            OnceLock::new()
        } else {
            self.hashed.clone()
        };
        Self {
            components: self.components.clone(),
            columns: self.columns.iter().map(|column| column.cloned()).collect(),
            changed: self.changed.clone(),
            joined: self.joined.clone(),
            entities: self.entities.clone(),
            hashed,
            removals: self.removals,
            peak: self.entities.len(),
            id_sorted: self.id_sorted,
            last_id: self.last_id,
            tracked_base_room: 0,
            tracked_hashed_room: AtomicUsize::new(0),
        }
    }

    /// Copies `source`, whose ids name the same types, like copies of one world's tables do.
    ///
    /// With the same component types, it copies into the memory it holds.
    fn clone_from(&mut self, source: &Self) {
        if self.components != source.components {
            *self = source.clone();
            return;
        }
        for (from, to) in source.columns.iter().zip(&mut self.columns) {
            from.copy_to(&mut **to);
        }
        let changed = source.changed.iter().zip(&mut self.changed);
        for (from, to) in changed.chain([(&source.joined, &mut self.joined)]) {
            to.clone_from(from);
        }
        self.entities.clone_from(&source.entities);
        match (source.hashed.get(), self.hashed.get_mut()) {
            (Some(from), Some(to)) => to.clone_from(from),
            (Some(from), None) => self.hashed = OnceLock::from(from.clone()),
            (None, _) => self.hashed = OnceLock::new(),
        }
        self.removals = source.removals;
        self.peak = self.peak.max(self.entities.len());
        self.id_sorted = source.id_sorted;
        self.last_id = source.last_id;
    }
}

/// Fewer rows than this copy on the calling thread, where a job would cost more than the copy.
const ROWS_A_JOB: usize = 1_024;

/// Copies `from` into `to`, tables of the same types in the same order, on the job system's threads.
///
/// Like [`Table`]'s `clone_from`, it copies into the memory each table holds, skipping table
/// ranges where neither `a` nor `b` has a set bit.
pub(super) fn copy_tables(
    to: &mut [Table],
    from: &[Table],
    offset: usize,
    a: &TableBits,
    b: &TableBits,
) {
    debug_assert_eq!(to.len(), from.len());
    let Some((first, last)) = or_bounds(a, b, offset, offset + to.len()) else {
        return;
    };
    let rel_first = first - offset;
    let rel_last = last - offset;
    let to = &mut to[rel_first..=rel_last];
    let from = &from[rel_first..=rel_last];
    let offset = first;
    match (to, from) {
        ([], _) => {}
        ([table], [source]) if source.entities.len() < ROWS_A_JOB => table.clone_from(source),
        ([table], [source]) => table.copy_on_jobs(source),
        (to, from) => {
            let half = to.len() / 2;
            let (to_a, to_b) = to.split_at_mut(half);
            let (from_a, from_b) = from.split_at(half);
            jobs::join(
                || copy_tables(to_a, from_a, offset, a, b),
                || copy_tables(to_b, from_b, offset + half, a, b),
            );
        }
    }
}

/// Copies `from` into `to`, columns of the same types in the same order, on the job system's
/// threads.
fn copy_columns(to: &mut [Box<dyn AnyColumn>], from: &[Box<dyn AnyColumn>]) {
    match (to, from) {
        ([], _) => {}
        ([column], [source]) => source.copy_to(&mut **column),
        (to, from) => {
            let half = to.len() / 2;
            let (to_a, to_b) = to.split_at_mut(half);
            let (from_a, from_b) = from.split_at(half);
            jobs::join(|| copy_columns(to_a, from_a), || copy_columns(to_b, from_b));
        }
    }
}

/// The rows of a column of a world's copy that differ from the world's: what a drawn copy copies
/// again ([`World::copy_to_draw`](crate::World::copy_to_draw)).
///
/// The copy was the world as of change tick `since`. Since then:
///
/// - The world marked each row it changed past `since`, and every row past it in a rewind.
/// - The copy's marks were the world's, so none was past `since`. A mark past it is a change of the
///   copy's own, such as the maps drawing makes.
/// - Where rows left, the last row took each one's place. A row whose entity differs holds
///   another entity's values.
pub struct Stale<'a> {
    since: u64,
    /// The column's marks in the world, and in the copy.
    marks: [&'a Changed; 2],
    /// The copy's entities and the world's, if rows left the world's table since.
    moved: Option<(&'a [Entity], &'a [Entity])>,
}

impl Stale<'_> {
    /// Calls `each` on each stale row below `rows`, in order.
    pub(super) fn each(&self, rows: usize, each: impl FnMut(usize)) {
        let [world, copy] = self.marks;
        if world.all_since(self.since) || copy.all_since(self.since) {
            (0..rows).for_each(each);
        } else if let Some((copied, entities)) = self.moved {
            let changed = |row: usize| world.row(row) > self.since || copy.row(row) > self.since;
            let stale = |&row: &usize| copied[row] != entities[row] || changed(row);
            (0..rows).filter(stale).for_each(each);
        } else if world.since(self.since) || copy.since(self.since) {
            marked_since(&self.marks, rows, self.since).for_each(each);
        }
    }
}

/// Which worlds changed slots since the last draw.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SlotChanges {
    Neither,
    One,
    Both,
}

/// Makes `to` a copy of `from`, tables of the same types in the same order, copying only what
/// differs ([`Stale`]), on the job system's threads.
///
/// `to` was a copy of `from` as of change tick `since`. Ranges where neither `a` nor `b` has a
/// set bit are skipped.
pub(super) fn copy_stale_tables(
    to: &mut [Table],
    from: &[Table],
    since: u64,
    slots: SlotChanges,
    offset: usize,
    a: &TableBits,
    b: &TableBits,
) {
    debug_assert_eq!(to.len(), from.len());
    let Some((first, last)) = or_bounds(a, b, offset, offset + to.len()) else {
        return;
    };
    let rel_first = first - offset;
    let rel_last = last - offset;
    let to = &mut to[rel_first..=rel_last];
    let from = &from[rel_first..=rel_last];
    let offset = first;
    match (to, from) {
        ([], _) => {}
        ([table], [source]) => table.copy_stale(source, since, slots),
        (to, from) => {
            let half = to.len() / 2;
            let (to_a, to_b) = to.split_at_mut(half);
            let (from_a, from_b) = from.split_at(half);
            jobs::join(
                || copy_stale_tables(to_a, from_a, since, slots, offset, a, b),
                || copy_stale_tables(to_b, from_b, since, slots, offset + half, a, b),
            );
        }
    }
}

/// Copies into `to` the stale rows of `from`, columns of the same types in the same order, on the
/// job system's threads if `jobs`.
///
/// `marks` are the columns' marks in the world and in the copy, in the columns' order.
fn copy_stale_columns(
    to: &mut [Box<dyn AnyColumn>],
    from: &[Box<dyn AnyColumn>],
    marks: (&[Changed], &[Changed]),
    since: u64,
    moved: Option<(&[Entity], &[Entity])>,
    jobs: bool,
) {
    match (to, from, marks) {
        ([], ..) => {}
        ([column], [source], ([world], [copy])) => {
            let marks = [world, copy];
            source.copy_stale(
                &mut **column,
                &Stale {
                    since,
                    marks,
                    moved,
                },
            );
        }
        (to, from, (world, copy)) if !jobs => {
            let columns = to.iter_mut().zip(from).zip(world.iter().zip(copy));
            for ((column, source), (world, copy)) in columns {
                let marks = [world, copy];
                source.copy_stale(
                    &mut **column,
                    &Stale {
                        since,
                        marks,
                        moved,
                    },
                );
            }
        }
        (to, from, (world, copy)) => {
            let half = to.len() / 2;
            let (to_a, to_b) = to.split_at_mut(half);
            let (from_a, from_b) = from.split_at(half);
            let (world_a, world_b) = world.split_at(half);
            let (copy_a, copy_b) = copy.split_at(half);
            jobs::join(
                || copy_stale_columns(to_a, from_a, (world_a, copy_a), since, moved, true),
                || copy_stale_columns(to_b, from_b, (world_b, copy_b), since, moved, true),
            );
        }
    }
}

impl Table {
    /// Makes the table a copy of `source`, whose components are the same, copying only the rows
    /// that differ ([`Stale`]).
    ///
    /// The table was a copy of `source` as of change tick `since`. Unchanged slots keep their
    /// entities and marks. The kept hash copies whole, like `clone_from`'s.
    fn copy_stale(&mut self, source: &Self, since: u64, slots: SlotChanges) {
        debug_assert_eq!(self.components, source.components);
        // Equal removal counts can hide different swaps when both worlds removed a row.
        let moved = self.removals != source.removals
            || (slots == SlotChanges::Both && self.entities != source.entities);
        let moved = moved.then_some((&self.entities[..], &source.entities[..]));
        let marks = (&source.changed[..], &self.changed[..]);
        let jobs = source.entities.len() >= ROWS_A_JOB;
        copy_stale_columns(
            &mut self.columns,
            &source.columns,
            marks,
            since,
            moved,
            jobs,
        );
        let changed = source.changed.iter().zip(&mut self.changed);
        for (from, to) in changed.chain([(&source.joined, &mut self.joined)]) {
            if slots != SlotChanges::Neither || from.since(since) || to.since(since) {
                to.clone_from(from);
            }
        }
        if slots != SlotChanges::Neither {
            self.entities.clone_from(&source.entities);
        }
        match (source.hashed.get(), self.hashed.get_mut()) {
            (Some(from), Some(to)) => to.clone_from(from),
            (Some(from), None) => self.hashed = OnceLock::from(from.clone()),
            (None, _) => self.hashed = OnceLock::new(),
        }
        self.removals = source.removals;
        self.peak = self.peak.max(self.entities.len());
        self.id_sorted = source.id_sorted;
        self.last_id = source.last_id;
    }

    /// Copies `source`, whose components are the same, as `clone_from` does, its columns on the
    /// job system's threads.
    fn copy_on_jobs(&mut self, source: &Self) {
        debug_assert_eq!(self.components, source.components);
        jobs::join(
            || copy_columns(&mut self.columns, &source.columns),
            || {
                let changed = source.changed.iter().zip(&mut self.changed);
                for (from, to) in changed.chain([(&source.joined, &mut self.joined)]) {
                    to.clone_from(from);
                }
                self.entities.clone_from(&source.entities);
                match (source.hashed.get(), self.hashed.get_mut()) {
                    (Some(from), Some(to)) => to.clone_from(from),
                    (Some(from), None) => self.hashed = OnceLock::from(from.clone()),
                    (None, _) => self.hashed = OnceLock::new(),
                }
            },
        );
        self.removals = source.removals;
        self.peak = self.peak.max(self.entities.len());
        self.id_sorted = source.id_sorted;
        self.last_id = source.last_id;
    }
}

/// A masked block of rows to hash into a table's cached terms.
pub struct HashBlock<'a> {
    pub(super) start: usize,
    pub(super) mask: u64,
    pub(super) rows: &'a [Entity],
    pub(super) key: u64,
    pub(super) world: &'a World,
}

/// Output buffers for one block of hashed terms and their read entity slots.
pub struct TermOut<'a> {
    pub(super) terms: &'a mut [u64; hashed::BLOCK],
    pub(super) held: &'a mut [hash::Held; hashed::BLOCK],
}

/// A table column: one component type's `Vec` without its type.
///
/// It serves changes that move rows of any type.
pub trait AnyColumn: Any + Send + Sync {
    /// How many rows the column currently holds.
    fn len(&self) -> usize;

    /// Whether the column holds no rows.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reserves room for `additional` more rows without doubling slack.
    fn reserve_exact(&mut self, additional: usize);

    /// Appends one initial row (`Component::base()` if any, else `Reflect::placeholder`, or a
    /// declared type's field defaults) and returns its row index.
    fn push_placeholder(&mut self) -> Result<usize>;

    /// Drops the last row.
    fn pop(&mut self);

    /// `row`'s value as `&mut dyn Reflect` (for Rust types; `None` on declared types, whose fields
    /// are reached via [`part_mut`](Self::part_mut)).
    fn row_mut(&mut self, row: usize) -> Option<&mut dyn Reflect>;

    /// Drops `row`'s value, the last row taking its place.
    fn swap_remove(&mut self, row: usize);

    /// Moves `row`'s value onto the end of `to`, a column of the same type, the last row taking
    /// its place.
    fn move_row(&mut self, row: usize, to: &mut dyn AnyColumn);

    /// `row`'s value, as reflection reads it.
    fn value(&self, row: usize) -> Value;

    /// A declared type's fields, and `row`'s values of them.
    ///
    /// # Panics
    ///
    /// - The column isn't a declared type's.
    fn declared_row(&self, row: usize) -> (&Arc<Declared>, &[Slot]) {
        let _ = row;
        unreachable!("only a declared type's column has its fields")
    }

    /// Part `index` of `row`'s value, like [`Reflect::part`].
    ///
    /// Reflection of a row starts here, because a declared type's row is no Rust value.
    fn part(&self, row: usize, index: u32) -> Option<&dyn Reflect>;

    fn part_mut(&mut self, row: usize, index: u32) -> Option<&mut dyn Reflect>;

    /// Sets `row`'s value whole, like [`Reflect::set_value`].
    fn set_value(&mut self, row: usize, value: &Value) -> Result<()>;

    /// Calls `each` on each entity `row`'s value holds, like [`Reflect::entities_mut`].
    fn entities_mut(&mut self, row: usize, each: &mut dyn FnMut(&mut Entity));

    /// Pushes the component that `value` makes.
    ///
    /// It builds the component like a scene does: on the type's [`base`](Component::base), if
    /// any.
    ///
    /// Fails like [`Reflect::with_value`] and [`Reflect::from_value`].
    fn push_value(&mut self, value: &Value) -> Result<()>;

    /// What a snapshot keeps of `row`'s opaque state ([`Component::save_opaque`]).
    fn opaque(&self, row: usize) -> Option<String>;

    /// Pushes the component [`Component::load_opaque`] makes of `text`.
    ///
    /// Fails like `load_opaque`.
    fn push_opaque(&mut self, text: &str) -> Result<()>;

    fn cloned(&self) -> Box<dyn AnyColumn>;

    /// A copy of `row`'s value, in a one-row column.
    fn clone_row(&self, row: usize) -> Box<dyn AnyColumn>;

    /// Swaps `row`'s value with one-row `with`, of the same type (see
    /// [`clone_row`](Self::clone_row)).
    fn swap_row(&mut self, row: usize, with: &mut dyn AnyColumn);

    /// Makes `to`, of the same type, a copy of this column, in the memory it holds.
    fn copy_to(&self, to: &mut dyn AnyColumn);

    /// Makes `to`, of the same type, a copy of this column, in the memory it holds, copying only
    /// the rows `stale` names and the rows past `to`'s.
    fn copy_stale(&self, to: &mut dyn AnyColumn, stale: &Stale<'_>);

    /// Pushes a copy of row `row` of `from`, a column of the same type.
    ///
    /// It allocates only where the value's `Clone` does, or where the column grows.
    fn push_copy(&mut self, from: &dyn AnyColumn, row: usize);

    /// Moves every row of `from`, a column of the same type, onto its end, in order.
    fn append(&mut self, from: &mut dyn AnyColumn);

    /// The bytes it holds: its rows' room, and what its values hold on the heap
    /// ([`Component::heap_bytes`]).
    fn bytes(&self) -> [usize; 2];

    /// What `row`'s value measures from its content, as [`hash::measure`] reads it, with what the
    /// engine makes of it ([`made_row`](Self::made_row)).
    fn measure_row(&self, row: usize, world: &World) -> u64;

    /// What `row`'s value measures from its content alone, as [`hash::measure`] reads it.
    fn content_row(&self, row: usize, world: &World) -> u64;

    /// Gives back its rows' room past `rows` rows, keeping its values.
    fn shrink_to(&mut self, rows: usize);

    /// What the engine makes of `row`'s value beside its fields ([`Component::made_bytes`]).
    fn made_row(&self, row: usize, world: &World) -> u64;

    /// What `row`'s value spawns as the world steps ([`Component::spawns`]). A declared type's
    /// spawns nothing.
    fn spawns(&self, row: usize) -> Spawns {
        let _ = row;
        Spawns::Nothing
    }

    /// The sum of its values' terms of the world's hash.
    ///
    /// Its type's key is `key`. Each value's entity is the entity of `rows` at its row. Entities a
    /// client's view hides, by slot, read as dead where a value names them (`World::hash_seen`).
    fn digest(&self, rows: &[Entity], key: u64, world: &World, hidden: &[bool]) -> u64;

    /// Adds each masked row's hash term into `out.terms` and records read entity slots in
    /// `out.held`.
    ///
    /// For each bit `i` set in `block.mask`, hashes row `block.start + i` like
    /// [`digest`](Self::digest) and returns what the terms read ([`hashed`]'s flags).
    fn add_terms(&self, block: &HashBlock<'_>, out: &mut TermOut<'_>) -> u8;
}

impl<T: Component> AnyColumn for Vec<T> {
    fn len(&self) -> usize {
        Vec::len(self)
    }

    fn reserve_exact(&mut self, additional: usize) {
        Vec::reserve_exact(self, additional);
    }

    fn push_placeholder(&mut self) -> Result<usize> {
        let row = self.len();
        if const { size_of::<T>() <= 32 << 10 } {
            push_small_placeholder(self)?;
        } else {
            push_large_placeholder(self)?;
        }
        Ok(row)
    }

    fn pop(&mut self) {
        Vec::pop(self);
    }

    fn row_mut(&mut self, row: usize) -> Option<&mut dyn Reflect> {
        self.get_mut(row).map(|item| item as &mut dyn Reflect)
    }

    fn swap_remove(&mut self, row: usize) {
        Vec::swap_remove(self, row);
    }

    fn move_row(&mut self, row: usize, to: &mut dyn AnyColumn) {
        let value = Vec::swap_remove(self, row);
        to.vec_mut::<T>().push(value);
    }

    fn value(&self, row: usize) -> Value {
        self[row].to_value()
    }

    fn part(&self, row: usize, index: u32) -> Option<&dyn Reflect> {
        self[row].part(index)
    }

    fn part_mut(&mut self, row: usize, index: u32) -> Option<&mut dyn Reflect> {
        self[row].part_mut(index)
    }

    fn set_value(&mut self, row: usize, value: &Value) -> Result<()> {
        self[row].set_value(value)
    }

    fn entities_mut(&mut self, row: usize, each: &mut dyn FnMut(&mut Entity)) {
        self[row].entities_mut(each);
    }

    fn push_value(&mut self, value: &Value) -> Result<()> {
        let made = match T::base() {
            Some(base) => base.with_value(value)?,
            None => T::from_value(value)?,
        };
        self.push(made);
        Ok(())
    }

    fn opaque(&self, row: usize) -> Option<String> {
        self[row].save_opaque()
    }

    fn push_opaque(&mut self, text: &str) -> Result<()> {
        self.push(T::load_opaque(text)?);
        Ok(())
    }

    fn cloned(&self) -> Box<dyn AnyColumn> {
        Box::new(self.clone())
    }

    fn clone_row(&self, row: usize) -> Box<dyn AnyColumn> {
        Box::new(vec![self[row].clone()])
    }

    fn swap_row(&mut self, row: usize, with: &mut dyn AnyColumn) {
        mem::swap(&mut self[row], &mut with.vec_mut::<T>()[0]);
    }

    fn copy_to(&self, to: &mut dyn AnyColumn) {
        to.vec_mut::<T>().clone_from(self);
    }

    fn copy_stale(&self, to: &mut dyn AnyColumn, stale: &Stale<'_>) {
        let to = to.vec_mut::<T>();
        let kept = to.len().min(self.len());
        to.truncate(kept);
        stale.each(kept, |row| to[row].clone_from(&self[row]));
        to.extend_from_slice(&self[kept..]);
    }

    fn push_copy(&mut self, from: &dyn AnyColumn, row: usize) {
        self.push(from.vec::<T>()[row].clone());
    }

    fn append(&mut self, from: &mut dyn AnyColumn) {
        Vec::append(self, from.vec_mut::<T>());
    }

    fn bytes(&self) -> [usize; 2] {
        let heap = self.iter().map(Component::heap_bytes).sum();
        [self.capacity() * size_of::<T>(), heap]
    }

    fn measure_row(&self, row: usize, world: &World) -> u64 {
        hash::measure(world, &self[row]).saturating_add(self[row].made_bytes(world))
    }

    fn made_row(&self, row: usize, world: &World) -> u64 {
        self[row].made_bytes(world)
    }

    fn spawns(&self, row: usize) -> Spawns {
        self[row].spawns()
    }

    fn content_row(&self, row: usize, world: &World) -> u64 {
        hash::measure(world, &self[row])
    }

    fn shrink_to(&mut self, rows: usize) {
        Vec::shrink_to(self, rows);
    }

    fn digest(&self, rows: &[Entity], key: u64, world: &World, hidden: &[bool]) -> u64 {
        hash::terms(self, rows, key, world, hidden)
    }

    #[inline]
    fn add_terms(&self, block: &HashBlock<'_>, out: &mut TermOut<'_>) -> u8 {
        let mut reads = 0;
        let mut bits = block.mask;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let row = block.start + i;
            let term = hash::term(
                block.rows[row],
                block.key,
                block.world,
                &[],
                &mut reads,
                Some(&mut out.held[i]),
                |to| {
                    self[row].digest(to);
                },
            );
            out.terms[i] = out.terms[i].wrapping_add(term);
        }
        reads
    }
}

impl dyn AnyColumn {
    /// The column as its `Vec`.
    ///
    /// # Panics
    ///
    /// If it holds a type other than `T`. A world's columns never do.
    pub fn vec<T: Component>(&self) -> &Vec<T> {
        let any: &dyn Any = self;
        any.downcast_ref()
            .expect("a component's columns hold its type")
    }

    pub fn vec_mut<T: Component>(&mut self) -> &mut Vec<T> {
        let any: &mut dyn Any = self;
        any.downcast_mut()
            .expect("a component's columns hold its type")
    }
}

#[inline(always)]
fn push_small_placeholder<T: Component>(vec: &mut Vec<T>) -> Result<()> {
    let value = match T::base() {
        Some(base) => base,
        None => T::placeholder()?,
    };
    vec.push(value);
    Ok(())
}

/// Pushes a placeholder for large inline components (`> 32 KiB`, such as `[u64; 65536]`) on a
/// sufficiently sized stack so unoptimized debug builds' by-value temporaries never overflow a
/// 2 MiB test thread's stack.
#[cold]
#[inline(never)]
fn push_large_placeholder<T: Component>(vec: &mut Vec<T>) -> Result<()> {
    let stack = size_of::<T>().saturating_mul(32).max(16 << 20);
    let mut out: Option<Result<()>> = None;
    std::thread::scope(|scope| {
        let built = std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(scope, || push_small_placeholder(vec));
        out = Some(match built {
            Ok(handle) => handle.join().expect("placeholder thread"),
            Err(err) => Err(Error::new(codes::SNAPSHOT_TOO_LARGE, err.to_string())),
        });
    });
    out.expect("joined")
}
