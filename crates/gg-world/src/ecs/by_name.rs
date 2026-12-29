//! The world as tools reach it, without its components' Rust types.
//!
//! Component types are reached by name, fields by path, and values as reflection's [`Value`]s. The
//! inspector is built on these, the world's IDs and its hierarchy. The tool API will be too.

use std::any::TypeId;
use std::slice;
#[cfg(feature = "dev")]
use std::sync::Arc;

use gg_core::math::{self, Quat};
use gg_core::{Error, Result};
use gg_diag::About;

use super::declared::{self, Declared, Kind};
use super::id::Named;
use super::query_cache::{DenseCursor, TableBits};
use super::table::{AnyColumn, ComponentId, Table};
use super::{
    Bundle, Component, Entity, Location, NonEmptyComponentTables, Parent, World, bump_write,
};
use crate::codes;
use crate::reflect::{self, Ident, Reflect, Shape, Step, Type, Types, Value};
use crate::{ModelNode, ModelRoot, PrefabRoot};

/// A path to a bool or number that a tool can read each tick without allocating.
#[cfg(feature = "dev")]
#[doc(hidden)]
pub struct ScalarField {
    owner: FieldOwner,
    component: ComponentId,
    steps: Vec<Step>,
}

// A tick can register an unrelated component when it spawns its first entity of that kind.
// Only a change to the component we resolved should invalidate its field indices.
#[cfg(feature = "dev")]
enum FieldOwner {
    Rust(TypeId),
    Script(Arc<Declared>),
}

#[cfg(feature = "dev")]
impl ScalarField {
    /// Resolves a path once, as [`World::get_field`] does.
    pub fn resolve(world: &World, component: &str, path: &str) -> Result<Self> {
        let id = world
            .component_named(component)
            .ok_or_else(|| world.unknown(component, usize::MAX))?;
        let to = reflect::resolve_listing_every(world.types(), &world.components.ty(id), path)?;
        // Crossing a variant reads its fields into an owned Value, which can allocate.
        if !matches!(to.ty, Type::Bool | Type::Int { .. } | Type::F32 | Type::F64)
            || to
                .steps
                .iter()
                .any(|step| matches!(step, Step::Variant(..)))
        {
            return Err(Error::new(
                codes::REFLECT_WRONG_KIND,
                format!("`{component}.{path}` must reach a bool or number outside an enum variant"),
            ));
        }
        let owner = match world.components.declared(id) {
            Some(declared) => FieldOwner::Script(Arc::clone(declared)),
            None => FieldOwner::Rust(world.types().rust_type(world.components.type_index(id)).0),
        };
        Ok(Self {
            owner,
            component: id,
            steps: to.steps,
        })
    }

    /// Reads the current row, even after a table move. A type change invalidates the path.
    pub fn read(&self, world: &World, entity: Entity) -> Result<Value> {
        let same = match &self.owner {
            FieldOwner::Rust(id) => world.components.get(*id) == Some(self.component),
            FieldOwner::Script(held) => {
                world.components.name_of(self.component).is_some()
                    && world
                        .components
                        .declared(self.component)
                        .is_some_and(|now| Arc::ptr_eq(held, now))
            }
        };
        if !same {
            return Err(Error::new(
                codes::REFLECT_BAD_PATH,
                "the component type changed since the path was resolved",
            ));
        }
        let (table, row) = world.row_of(entity, self.component)?;
        let table = &world.tables[table];
        let column = table.column_at(table.position(self.component).expect(HAS));
        read_column(column, row, &self.steps, false, false)
    }
}

impl World {
    /// Registers component type `T` with reflection, if it hasn't registered.
    ///
    /// A type also registers when an entity first has one. Call this to list a type before then.
    ///
    /// Fails with:
    ///
    /// - `ecs.registered_late` once the world has loaded mods (`Mods`).
    /// - `reflect.name_taken`: another type has its name.
    /// - `reflect.unnamed`: it isn't described as a struct or enum.
    /// - `reflect.bad_default`: a field's default is outside its bounds, or opaque.
    /// - `ecs.bad_exclusive`: it names an exclusive field that isn't its own `bool`
    ///   ([`Component::exclusive`]).
    pub fn register<T: Component>(&mut self) -> Result<()> {
        self.components.register::<T>().map(drop)
    }

    /// Registers each component type of `B`, in order, like [`register`](Self::register).
    ///
    /// `B` is a type or a tuple of up to 8: `world.register_all::<(Player, Score)>()`.
    ///
    /// Fails like `register` at the first type it refuses. The types before it stay registered.
    pub fn register_all<B: Bundle>(&mut self) -> Result<()> {
        B::register(self)
    }

    /// The descriptions of the component types, and of the types of their fields.
    pub fn types(&self) -> &Types {
        self.components.types()
    }

    /// The component types' names, in the order they registered.
    pub fn component_types(&self) -> impl ExactSizeIterator<Item = &str> {
        self.components.names()
    }

    /// The default of component type `component`.
    ///
    /// It is [`Types::default_value`], with what's opaque from [`Component::base`], so it works as
    /// an [`Operation::Add`](crate::ecs::Operation::Add) value. It's the same each call, unless a
    /// script redeclares the type.
    ///
    /// Fails with:
    ///
    /// - `reflect.unknown_type` if no component type is named `component`;
    /// - `default_value`'s errors, such as `reflect.no_default` for an entity;
    /// - an add's errors, such as `reflect.opaque` for a type opaque as a whole without a `base`,
    ///   like [`MeshDraw`](gg_renderer::MeshDraw).
    ///
    /// Every error names the component and the failing path.
    pub fn default_of(&self, component: &str) -> Result<Value> {
        let id = self.named(component)?;
        let about = |error: Error| {
            let (at, what) = reflect::located(&error);
            let message = format!("can't make a default `{at}`: {what}");
            error.with_message(message)
        };
        let ty = self.components.ty(id);
        let value = self.types().default_value(&ty, &reflect::Meta::default());
        let value = value.map_err(|error| about(reflect::within(error, component)))?;
        self.build(id, component, &value).map_err(about)?;
        Ok(value)
    }

    /// The living entities in query order, table by table; with `with`, only those with that
    /// component.
    ///
    /// Skipping skips whole tables, so a page costs a step per table plus one per entity.
    ///
    /// Fails with `reflect.unknown_type` if no component type is named `with`.
    pub fn entities(&self, with: Option<&str>) -> Result<Entities<'_>> {
        let with = with.map(|name| self.named(name)).transpose()?;
        Ok(self.listing(with, None))
    }

    /// The living entities without a [`Parent`], ordered and skipped like
    /// [`entities`](Self::entities).
    pub fn roots(&self) -> Entities<'_> {
        self.listing(None, Some(self.parent_type()))
    }

    /// `entity`'s place among the [`roots`](Self::roots), found in a step per table; `None` if it
    /// isn't alive or is a child.
    pub fn root_index(&self, entity: Entity) -> Option<usize> {
        let at = self.location(entity)?;
        let parent = Some(self.parent_type());
        let table = at.table as usize;
        if !has(&self.tables[table], None, parent) {
            return None;
        }
        let mut before = 0usize;
        let mut cursor = DenseCursor::default();
        while let Some(idx) = cursor.next_one(&self.non_empty) {
            if idx >= table {
                break;
            }
            let t = &self.tables[idx];
            if has(t, None, parent) {
                before += t.entities().len();
            }
        }
        Some(before + at.row as usize)
    }

    /// The names of `entity`'s components' types, in the order they registered.
    ///
    /// Fails with `ecs.no_entity` if it isn't alive.
    pub fn components_of(&self, entity: Entity) -> Result<impl ExactSizeIterator<Item = &str>> {
        let at = self.locate(entity)?;
        let ids = self.tables[at.table as usize].components().iter();
        Ok(ids.map(|&id| self.components.name(id)))
    }

    /// The value at `path` in `entity`'s `component`, such as `translation.x`, `rect[1]`,
    /// `rotation.z`, `maybe.level`, or `projection.Perspective.fov`.
    ///
    /// An empty path is the whole component. A path is a field name (or active enum variant name),
    /// then:
    ///
    /// - `.name` for a struct's field, or through an `Option` when it is `Some`;
    /// - `.Variant.name` (or `.Variant.0` for a tuple variant) for an active enum variant's field;
    /// - `.x` to `.w` for a vector's component;
    /// - `.x`, `.y` or `.z` for a quaternion's angle about that axis in radians, as
    ///   [`angles_of`](math::angles_of) gives it;
    /// - `[i]` for an array's or list's element.
    ///
    /// What's opaque reads as [`Value::Opaque`].
    ///
    /// Fails with:
    ///
    /// - `ecs.no_entity` if `entity` isn't alive;
    /// - `reflect.unknown_type` if no component type is named `component`;
    /// - `reflect.missing_component` if `entity` lacks it;
    /// - `reflect.bad_path` for an unreadable path;
    /// - `reflect.no_field` for a path to no field (including `None` options and inactive enum
    ///   variants).
    ///
    /// Every error names the entity (by ID while alive), the component and the path.
    pub fn get_field(&self, entity: Entity, component: &str, path: &str) -> Result<Value> {
        let name = self.name_of(entity);
        let about = |error: Error| about(error, "get", name, component, path);
        let (id, at) = self.find(entity, component).map_err(about)?;
        let column = self.column(at, id, component).map_err(about)?;
        let types = self.components.types();
        let to = reflect::resolve(types, &self.components.ty(id), path).map_err(about)?;
        let column = self.tables[at.table as usize].column_at(column);
        let row = at.row as usize;
        let opaque = to.ty.is_opaque(types);
        let value =
            read_column(column, row, &to.steps, to.ty == Type::Opaque, opaque).map_err(about)?;
        Ok(if opaque { Value::Opaque } else { value })
    }

    /// Sets the field at `path` in `entity`'s `component` and returns the old value.
    ///
    /// The old value sets the field back, unless code stored one the checks below refuse, such as
    /// a number outside its bounds. A set of an angle can change how the rotation's others read, so
    /// only the old rotation sets that back. Paths are as in [`get_field`](Self::get_field).
    ///
    /// All of `value` is checked before anything changes, so a refusal changes nothing. The checks
    /// cover its kinds, its fields' bounds (a non-finite number is outside them), and unit length
    /// for a rotation. What's opaque is set only to [`Value::Opaque`], which keeps it as is.
    ///
    /// [`Parent`], [`ModelNode`] and [`PrefabRoot`] aren't set by name, because the world keeps
    /// them. [`World::set_parent`] changes a `Parent`, and the tool API's operations change an
    /// instance's link. A [`ModelRoot`] given another model gets that model's nodes in place of its
    /// own.
    ///
    /// Fails like `get_field`, and with:
    ///
    /// - `reflect.read_only` for `Parent`, `ModelNode` and `PrefabRoot` at any path, whether or
    ///   not the entity has one;
    /// - `reflect.out_of_range` for a number outside its field's bounds or its type's;
    /// - [`Reflect::with_value`]'s errors for a value that doesn't fit.
    ///
    /// Every error names the entity (by ID while alive), the component and the path down to the
    /// part refused.
    pub fn set_field(
        &mut self,
        entity: Entity,
        component: &str,
        path: &str,
        value: &Value,
    ) -> Result<Value> {
        self.write_field_inner(entity, component, path, value, false, true)
    }

    /// [`set_field`](Self::set_field), but sets a [`PrefabRoot`] too if `relinks`, like refits do.
    #[cfg(feature = "dev")]
    pub(super) fn write_field(
        &mut self,
        entity: Entity,
        component: &str,
        path: &str,
        value: &Value,
        relinks: bool,
    ) -> Result<Value> {
        self.write_field_inner(entity, component, path, value, relinks, true)
    }

    /// [`set_field`](Self::set_field), with controls for prefab relinking and [`ModelNode`]
    /// refitting.
    ///
    /// Sets a [`PrefabRoot`] when `relinks` is true, like operations and refits do. Skips
    /// despawning and respawning [`ModelNode`] children when `fit_models` is false so operations
    /// can vacate and restore them explicitly.
    pub(super) fn write_field_inner(
        &mut self,
        entity: Entity,
        component: &str,
        path: &str,
        value: &Value,
        relinks: bool,
        fit_models: bool,
    ) -> Result<Value> {
        // Named before the closure, because the closure would still borrow the world at
        // `row_mut`.
        let name = self.name_of(entity);
        let about = |error: Error| about(error, "set", name, component, path);
        let (id, at) = self.find(entity, component).map_err(about)?;
        if !(relinks && Some(id) == self.components.get(TypeId::of::<PrefabRoot>())) {
            self.settable(id).map_err(about)?;
        }
        let column = self.column(at, id, component).map_err(about)?;
        let types = self.components.types();
        let to = reflect::resolve(types, &self.components.ty(id), path).map_err(about)?;
        let row = at.row as usize;
        if to.ty.is_opaque(types) {
            let column = self.tables[at.table as usize].column_at(column);
            read_column(column, row, &to.steps, to.ty == Type::Opaque, true).map_err(about)?;
            return match value {
                Value::Opaque => Ok(Value::Opaque),
                other => Err(about(reflect::not_opaque(other))),
            };
        }
        reflect::check(types, &to.ty, &to.meta, value).map_err(about)?;
        {
            let col = self.tables[at.table as usize].column_at(column);
            validate_write(col, row, &to.steps, value).map_err(about)?;
        }
        let tick = self.change_tick.now();
        let column = self.tables[at.table as usize].row_mut(column, row, tick);
        let old = if to.steps.is_empty() {
            let old = column.value(row);
            column.set_value(row, value).map_err(about)?;
            old
        } else if let Some(root) = column.row_mut(row) {
            write_reflect(root, &to.steps, value).map_err(about)?.0
        } else if let Some((&Step::Part(first), rest)) = to.steps.split_first() {
            let field = column.part_mut(row, first).expect(FIELD);
            write_reflect(field, rest, value).map_err(about)?.0
        } else {
            unreachable!("only Rust components have non-Part leading steps");
        };
        self.note_component_write(id);
        // A root given another model gets that model's nodes in place of its own.
        if fit_models && Some(id) == self.components.get(TypeId::of::<ModelRoot>()) && old != *value
        {
            self.fit_nodes(entity, None);
        }
        Ok(old)
    }

    /// Fails with `reflect.read_only` for [`Parent`], [`ModelNode`], [`PrefabRoot`] and a type
    /// the engine keeps ([`Component::read_only`]); see [`set_field`](Self::set_field).
    fn settable(&self, id: ComponentId) -> Result<()> {
        if Some(id) == self.components.get(TypeId::of::<Parent>()) {
            return Err(Error::new(
                codes::REFLECT_READ_ONLY,
                "the world keeps it, so that the hierarchy stays whole; `World::set_parent` \
                 changes it",
            ));
        }
        if Some(id) == self.components.get(TypeId::of::<ModelNode>()) {
            return Err(Error::new(
                codes::REFLECT_READ_ONLY,
                "the world keeps it, as it spawns a model's nodes under the model's root",
            ));
        }
        if Some(id) == self.components.get(TypeId::of::<PrefabRoot>()) {
            return Err(Error::new(
                codes::REFLECT_READ_ONLY,
                "the world keeps it, as it spawns the prefab's entities under the instance's root; \
                 the tool API's operations change it",
            ));
        }
        if let Some(kept) = self.components.read_only(id) {
            return Err(Error::new(codes::REFLECT_READ_ONLY, kept.set));
        }
        Ok(())
    }

    /// The id of component type `name`.
    ///
    /// Fails with `reflect.unknown_type` if there's none. The error names `name`, which a script
    /// may give, by its first bytes, and lists types as [`reflect::list`] does, because scripts
    /// may declare many, and long ones.
    pub(super) fn named(&self, name: &str) -> Result<ComponentId> {
        let id = self.components.named(name);
        id.ok_or_else(|| self.unknown(name, reflect::LIST_SHOWN))
    }

    /// What the error of `named` walks, for a name no component type has: the
    /// component types, their names' bytes, and their fields, which it seeks a field of the name
    /// among. A script pays for the walk before it's made.
    #[doc(hidden)]
    pub fn unknown_walk(&self) -> (u64, u64, u64) {
        (self.components.shapes()).fold((0, 0, 0), |(types, bytes, held), (name, fields)| {
            (
                types + 1,
                bytes + name.len() as u64,
                held + fields.len() as u64,
            )
        })
    }

    /// How many of the component types' fields have names `len` bytes long, each of which the
    /// error of `named` compares with a name that long.
    #[doc(hidden)]
    pub fn fields_as_long(&self, len: usize) -> u64 {
        let fields = self.components.shapes().flat_map(|(_, fields)| fields);
        fields.filter(|field| field.name.len() == len).count() as u64
    }

    /// The `reflect.unknown_type` error of [`named`](Self::named) for `name`, listing the names
    /// that fit in `room` bytes ([`reflect::listed`]).
    fn unknown(&self, name: &str, room: usize) -> Error {
        let names = reflect::listed(self.component_types(), room);
        let types = self.types();
        // A field's name given for its component's name, such as `translation` for `Transform`.
        // Each type's fields are found by its place, without hashing its name.
        let holding =
            |(_, fields): &(&str, &[reflect::Field])| fields.iter().any(|field| field.name == name);
        let shown = reflect::shown(name);
        let shapes = self.components.shapes().filter(holding);
        let mut holders = shapes.map(|(component, _)| component).peekable();
        let what = match (types.find(name), holders.peek()) {
            (Some(_), _) => format!("`{shown}` is a type of fields, not a component"),
            (None, None) => format!("there's no component type `{shown}`"),
            (None, Some(_)) => format!(
                "there's no component type `{shown}`, but there's a field: {}",
                reflect::listed(holders.map(|component| Dotted(component, shown)), room)
            ),
        };
        let message = format!("{what}; the component types are {names}");
        Error::new(codes::REFLECT_UNKNOWN_TYPE, message)
            .with_about(About::default().component(name))
    }

    /// The type of the field at `path` of component type `component`, as
    /// [`get_field`](Self::get_field) and [`set_field`](Self::set_field) find it. For the tool API.
    ///
    /// Fails like them on the type and the path: with `reflect.unknown_type`, `reflect.bad_path`
    /// or `reflect.no_field`. Each error lists every name there is, where theirs list those that
    /// fit in `reflect::LIST_SHOWN` bytes, because an agent picks from them.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn field_type(&self, component: &str, path: &str) -> Result<Type> {
        let id = self.components.named(component);
        let id = id.ok_or_else(|| self.unknown(component, usize::MAX))?;
        let types = self.components.types();
        let to = reflect::resolve_listing_every(types, &self.components.ty(id), path)?;
        Ok(to.ty)
    }

    /// The value at `path` in the component an `add` without a value would make.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn default_field(&self, component: &str, path: &str) -> Result<Value> {
        let value = self.default_of(component)?;
        let ty = self.components.ty(self.named(component)?);
        let to = reflect::resolve(self.types(), &ty, path)?;
        read_value(value, &to.steps)
    }

    /// [`get_field`](Self::get_field), whose errors on the type and the path list every name
    /// there is, as [`field_type`](Self::field_type)'s do. For the tool API.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn get_field_listing_every(
        &self,
        entity: Entity,
        component: &str,
        path: &str,
    ) -> Result<Value> {
        self.get_field(entity, component, path).map_err(|error| {
            if !matches!(
                error.code(),
                codes::REFLECT_UNKNOWN_TYPE | codes::REFLECT_NO_FIELD
            ) {
                return error;
            }
            // The same check again, which lists every name where it fails. A `reflect.no_field`
            // past a list's end passes it, and keeps its own error.
            match self.field_type(component, path) {
                Ok(_) => error,
                Err(every) => about(every, "get", self.name_of(entity), component, path),
            }
        })
    }

    /// Gives `entity` a `component` at its [default](Self::default_of).
    ///
    /// This is how an entity gets a script to run: it gets the component type the script declares,
    /// by the name `Scripts::load` returns.
    ///
    /// Fails with:
    ///
    /// - `ecs.no_entity` if it isn't alive;
    /// - `reflect.has_component` if it has one already;
    /// - `default_of`'s errors, such as `reflect.unknown_type`.
    pub fn add_default(&mut self, entity: Entity, component: &str) -> Result<()> {
        let value = self.default_of(component)?;
        let id = self.named(component)?;
        let at = self.locate(entity)?;
        if self.tables[at.table as usize].has(id) {
            return Err(Error::new(
                codes::REFLECT_HAS_COMPONENT,
                format!(
                    "entity {} has a `{component}` already",
                    self.name_of(entity)
                ),
            ));
        }
        let column = self.build(id, component, &value)?;
        self.give(entity, at, id, column);
        Ok(())
    }

    /// Declares a script's component type; see `Components::declare`.
    #[doc(hidden)]
    pub fn declare(
        &mut self,
        name: &str,
        doc: &str,
        fields: Vec<(Ident, Kind, Value)>,
    ) -> Result<ComponentId> {
        self.components.declare(name, doc, fields)
    }

    /// Redeclares script type `id` (`Components::redeclare`) and migrates each of its components
    /// to the new fields (`declared::migrate`).
    ///
    /// Fails like `redeclare`, changing nothing.
    #[doc(hidden)]
    pub fn redeclare(
        &mut self,
        id: ComponentId,
        doc: &str,
        fields: Vec<(Ident, Kind, Value)>,
    ) -> Result<()> {
        let declared = self.components.redeclare(id, doc, fields)?;
        let tick = self.change_tick.now();
        let count = self.by_component.get(id.0 as usize).map_or(0, Vec::len);
        for i in 0..count {
            let table_idx = self.by_component[id.0 as usize][i] as usize;
            let table = &mut self.tables[table_idx];
            let at = table.position(id).expect("by_component matches table");
            declared::migrate(table.column_at_mut(at, tick), &declared);
            self.sync_table_room(table_idx);
        }
        self.note_component_write(id);
        Ok(())
    }

    /// See `Components::revision`.
    #[doc(hidden)]
    pub fn types_revision(&self) -> u64 {
        self.components.revision()
    }

    /// The ID of the component type named `name`, a Rust type's or a declared one's.
    #[doc(hidden)]
    pub fn component_named(&self, name: &str) -> Option<ComponentId> {
        self.components.named(name)
    }

    /// The names and kinds of declared type `id`'s fields; `None` if it's a Rust type.
    #[doc(hidden)]
    pub fn declared(&self, id: ComponentId) -> Option<&Declared> {
        self.components.declared(id).map(|declared| &**declared)
    }

    /// How many living entities have component `id`: the rows of the tables holding it.
    ///
    /// It's content, alike in every world that holds the same entities, as a script's charge must
    /// be: unlike the tables, which a world may keep empty.
    #[doc(hidden)]
    pub fn rows_of(&self, id: ComponentId) -> u64 {
        self.rows_per_component
            .get(id.0 as usize)
            .copied()
            .unwrap_or(0)
    }

    /// The fields of component type `id`; none if it isn't a struct. A tuple struct's fields are
    /// named `0`, `1`, and so on.
    #[doc(hidden)]
    pub fn fields_of(&self, id: ComponentId) -> &[reflect::Field] {
        let Type::Named(index) = self.components.ty(id) else {
            return &[];
        };
        match &self.types().info(index).shape {
            Shape::Struct { fields, .. } => fields,
            _ => &[],
        }
    }

    /// The doc of component type `id`. A declared type's doc names its script.
    #[doc(hidden)]
    pub fn doc_of(&self, id: ComponentId) -> &str {
        match self.components.ty(id) {
            Type::Named(index) => &self.types().info(index).doc,
            _ => "",
        }
    }

    /// Field `index` of `entity`'s component `id`, a struct. Doesn't allocate, because scripts
    /// read fields every tick.
    ///
    /// Fails with `ecs.no_entity` if `entity` isn't alive, and `reflect.missing_component` if it
    /// lacks the component.
    #[doc(hidden)]
    pub fn field_at(&self, entity: Entity, id: ComponentId, index: u32) -> Result<&dyn Reflect> {
        let (table, row) = self.row_of(entity, id)?;
        let table = &self.tables[table];
        let column = table.column_at(table.position(id).expect(HAS));
        Ok(column.part(row, index).expect(FIELD))
    }

    /// Field `index` of `entity`'s component `id`, a struct, to be set to `value`.
    ///
    /// `value` is checked like [`set_field`](Self::set_field). Doesn't allocate unless it's
    /// refused, because scripts set fields every tick. To avoid allocating a `Value`, `value` is
    /// `None` for an entity or none (no bounds apply), set as an `Option<Entity>`. For an option's
    /// field, a value of the inner type stands for `Some` of it, checked as the option's would be.
    ///
    /// Fails like [`field_at`](Self::field_at), and with:
    ///
    /// - `reflect.read_only` for `Parent`, `ModelNode` and `PrefabRoot`;
    /// - `reflect.out_of_range` for a number outside its field's bounds (non-finite is outside).
    #[doc(hidden)]
    pub fn field_to_set(
        &mut self,
        entity: Entity,
        id: ComponentId,
        index: u32,
        value: Option<&Value>,
    ) -> Result<&mut dyn Reflect> {
        self.settable(id)?;
        let (table, row) = self.row_of(entity, id)?;
        if let Some(value) = value {
            let field = &self.fields_of(id)[index as usize];
            let ty = match (&field.ty, value) {
                (Type::Option(inner), value) if !matches!(value, Value::Option(_)) => &**inner,
                (ty, _) => ty,
            };
            reflect::check(self.components.types(), ty, &field.meta, value)?;
        }
        let tick = self.change_tick.now();
        let table = &mut self.tables[table];
        let column = table.row_mut(table.position(id).expect(HAS), row, tick);
        bump_write(&mut self.component_writes, id);
        Ok(column.part_mut(row, index).expect(FIELD))
    }

    fn row_of(&self, entity: Entity, id: ComponentId) -> Result<(usize, usize)> {
        let at = self.location(entity).ok_or_else(|| {
            Error::new(
                codes::ECS_NO_ENTITY,
                "the entity isn't in the world: it was despawned, or is another world's",
            )
        })?;
        if !self.tables[at.table as usize].has(id) {
            // A script may have declared the type's name long: it shows by its first bytes.
            let name = reflect::shown(self.components.name(id));
            return Err(Error::new(
                codes::REFLECT_MISSING_COMPONENT,
                format!("the entity has no `{name}`"),
            ));
        }
        Ok((at.table as usize, at.row as usize))
    }

    /// Whether `entity` is alive and has a component of type `id`.
    #[doc(hidden)]
    pub fn has(&self, entity: Entity, id: ComponentId) -> bool {
        self.location(entity)
            .is_some_and(|at| self.tables[at.table as usize].has(id))
    }

    /// Fills `list` (the world's [kept list](World::take_list)) with the entities with component
    /// `id`, in query order. Doesn't allocate once the list has grown.
    #[doc(hidden)]
    pub fn list_with(&self, id: ComponentId, list: &mut Vec<Entity>) {
        list.clear();
        list.extend(self.non_empty_tables_holding(id).flat_map(Table::entities));
    }

    fn find(&self, entity: Entity, component: &str) -> Result<(ComponentId, Location)> {
        let at = self.location(entity).ok_or_else(|| {
            Error::new(
                codes::ECS_NO_ENTITY,
                "the entity isn't in the world: it was despawned, or is another world's",
            )
        })?;
        Ok((self.named(component)?, at))
    }

    pub(super) fn column(&self, at: Location, id: ComponentId, component: &str) -> Result<usize> {
        let table = &self.tables[at.table as usize];
        let Some(column) = table.position(id) else {
            let names = table
                .components()
                .iter()
                .map(|&id| self.components.name(id));
            // Scripts may declare types as long as they make them: their names show by their first
            // bytes.
            return Err(Error::new(
                codes::REFLECT_MISSING_COMPONENT,
                format!(
                    "the entity has no `{}`; it has {}",
                    reflect::shown(component),
                    reflect::list(names)
                ),
            ));
        };
        Ok(column)
    }

    fn parent_type(&self) -> ComponentId {
        let id = self.component::<Parent>();
        id.expect("every world has registered `Parent`")
    }

    fn listing(&self, with: Option<ComponentId>, without: Option<ComponentId>) -> Entities<'_> {
        match with {
            Some(id) => {
                let len = match without {
                    None => self.rows_of(id) as usize,
                    Some(without) => (self.non_empty_tables_holding(id))
                        .filter(|table| !table.has(without))
                        .map(|table| table.entities().len())
                        .sum(),
                };
                Entities {
                    tables: EntityTables::Indexed {
                        tables: &self.tables,
                        indices: self.non_empty_tables_with(id),
                    },
                    without,
                    rows: slice::Iter::default(),
                    len,
                }
            }
            None => {
                let len = match without {
                    None => self.by_id.len(),
                    Some(without) => self
                        .by_id
                        .len()
                        .saturating_sub(self.rows_of(without) as usize),
                };
                Entities {
                    tables: EntityTables::NonEmpty {
                        tables: &self.tables,
                        non_empty: &self.non_empty,
                        cursor: DenseCursor::default(),
                    },
                    without,
                    rows: slice::Iter::default(),
                    len,
                }
            }
        }
    }
}

/// `error` from `doing` (getting, setting) the field at `path` of `entity`'s `component`.
///
/// The message names them and the whole path down to where the error happened, and so does what
/// the error is about: the entity while it has an ID, the component and the field.
pub(super) fn about(
    error: Error,
    doing: &str,
    entity: Named,
    component: &str,
    path: &str,
) -> Error {
    let (inner, what) = reflect::located(&error);
    let field = reflect::join(path, &inner);
    let at = reflect::join(component, &field);
    let message = format!("can't {doing} `{at}` of entity {entity}: {what}");
    let mut about = entity.about().component(component);
    if !field.is_empty() {
        about = about.field(field);
    }
    crate::about_too(error.with_message(message), about)
}

/// A component type's name and a field's, `Type.field`, as [`reflect::list`] shows them: made
/// without formatting, so a list counts those it doesn't show for nothing.
struct Dotted<'a>(&'a str, &'a str);

impl std::fmt::Display for Dotted<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.0, self.1)
    }
}

const FIELD: &str = "a resolved path's first step is a field of the component";

const HAS: &str = "the table has the component";

/// Reads the value at resolved `steps` in `row` of `column`.
///
/// When `opaque_field` is true (`to.ty == Type::Opaque`), a trailing `Step::Part` isn't called
/// through `part()` because opaque struct fields return `None`. When `skip_leaf_value` is true,
/// the leaf isn't serialized to a [`Value`] (used to validate reachability without allocating).
fn read_column(
    column: &dyn AnyColumn,
    row: usize,
    steps: &[Step],
    opaque_field: bool,
    skip_leaf_value: bool,
) -> Result<Value> {
    let Some((first, rest)) = steps.split_first() else {
        return Ok(if skip_leaf_value {
            Value::Opaque
        } else {
            column.value(row)
        });
    };
    let Step::Part(index) = *first else {
        return read_value(column.value(row), steps);
    };
    if rest.is_empty() && opaque_field {
        return Ok(Value::Opaque);
    }
    let field = column.part(row, index).expect(FIELD);
    read_reflect(field, rest, opaque_field, skip_leaf_value)
}

fn read_reflect(
    mut cur: &dyn Reflect,
    steps: &[Step],
    opaque_field: bool,
    skip_leaf_value: bool,
) -> Result<Value> {
    let mut rest = steps;
    while let Some((step, tail)) = rest.split_first() {
        match step {
            Step::Part(index) => {
                if tail.is_empty() && opaque_field {
                    return Ok(Value::Opaque);
                }
                cur = cur
                    .part(*index)
                    .ok_or_else(|| reflect::past_end(cur, *index))?;
            }
            Step::Option => {
                cur = cur.option_value().ok_or_else(reflect::none_option)?;
            }
            Step::Variant(..) => {
                return read_value(cur.to_value(), rest);
            }
            Step::Euler(axis) => {
                debug_assert!(tail.is_empty());
                return read_euler_value(cur.to_value(), *axis);
            }
        }
        rest = tail;
    }
    Ok(if skip_leaf_value {
        Value::Opaque
    } else {
        cur.to_value()
    })
}

fn read_value(mut cur: Value, steps: &[Step]) -> Result<Value> {
    for step in steps {
        cur = match (cur, step) {
            (Value::Struct(fields), &Step::Part(index)) => {
                let len = fields.len();
                fields
                    .into_iter()
                    .nth(index as usize)
                    .map(|(_, value)| value)
                    .ok_or_else(|| reflect::past_end_len(len, index))?
            }
            (Value::List(items), &Step::Part(index)) => {
                let len = items.len();
                items
                    .into_iter()
                    .nth(index as usize)
                    .ok_or_else(|| reflect::past_end_len(len, index))?
            }
            (Value::Vec2(v), &Step::Part(index)) => match index {
                0 => Value::F32(v.x),
                1 => Value::F32(v.y),
                _ => return Err(reflect::past_end_len(2, index)),
            },
            (Value::Vec3(v), &Step::Part(index)) => match index {
                0 => Value::F32(v.x),
                1 => Value::F32(v.y),
                2 => Value::F32(v.z),
                _ => return Err(reflect::past_end_len(3, index)),
            },
            (Value::Vec4(v), &Step::Part(index)) => match index {
                0 => Value::F32(v.x),
                1 => Value::F32(v.y),
                2 => Value::F32(v.z),
                3 => Value::F32(v.w),
                _ => return Err(reflect::past_end_len(4, index)),
            },
            (Value::DVec3(v), &Step::Part(index)) => match index {
                0 => Value::F64(v.x),
                1 => Value::F64(v.y),
                2 => Value::F64(v.z),
                _ => return Err(reflect::past_end_len(3, index)),
            },
            (Value::Option(Some(inner)), Step::Option) => *inner,
            (Value::Option(None), Step::Option) => return Err(reflect::none_option()),
            (Value::Variant(active, fields), Step::Variant(expected, index)) => {
                if active != expected.as_str() {
                    return Err(reflect::wrong_variant(&active, expected));
                }
                fields
                    .into_iter()
                    .nth(*index as usize)
                    .map(|(_, value)| value)
                    .ok_or_else(|| reflect::missing_variant_part(expected, *index))?
            }
            (value, &Step::Euler(axis)) => read_euler_value(value, axis)?,
            (_, Step::Part(index)) => return Err(reflect::past_end_len(0, *index)),
            (_, Step::Option) => return Err(reflect::none_option()),
            (_, Step::Variant(expected, _)) => return Err(reflect::no_active_variant(expected)),
        };
    }
    Ok(cur)
}

fn check_unit_quat(q: Quat) -> Result<()> {
    if !q.is_finite() || !q.is_normalized() {
        return Err(Error::new(
            codes::REFLECT_NOT_NORMALIZED,
            format!(
                "a rotation is a unit quaternion, but {q} is {} long",
                q.length()
            ),
        ));
    }
    Ok(())
}

fn read_euler_value(value: Value, axis: u8) -> Result<Value> {
    let Value::Quat(q) = value else {
        return Err(reflect::wrong_kind("Quat", &value));
    };
    check_unit_quat(q)?;
    Ok(Value::F32(math::angles_of(q)[usize::from(axis)]))
}

/// Validates reachability and Euler invariants before `row_mut` bumps the change tick.
fn validate_write(column: &dyn AnyColumn, row: usize, steps: &[Step], value: &Value) -> Result<()> {
    if steps.is_empty() {
        return Ok(());
    }
    if let Some((&Step::Euler(axis), parent_steps)) = steps.split_last() {
        let current = read_column(column, row, parent_steps, false, false)?;
        let Value::Quat(q) = current else {
            return Err(reflect::wrong_kind("Quat", &current));
        };
        replace_euler(q, axis, value)?;
        return Ok(());
    }
    read_column(column, row, steps, false, true).map(drop)
}

/// Replaces `q`'s angle about `axis` (in radians) and returns `(old_angle, normalized_quat)`.
fn replace_euler(q: Quat, axis: u8, value: &Value) -> Result<(f32, Quat)> {
    let angle = match *value {
        Value::F32(angle) => angle,
        ref other => return Err(reflect::wrong_kind("F32", other)),
    };
    if !angle.is_finite() {
        return Err(Error::new(
            codes::REFLECT_OUT_OF_RANGE,
            format!("{angle} isn't a finite angle"),
        ));
    }
    check_unit_quat(q)?;
    let axis = usize::from(axis);
    Ok((math::angles_of(q)[axis], math::with_angle(q, axis, angle)))
}

/// Writes `value` at `steps` in place, running [`Reflect::validate`] on unwind and restoring the
/// prior value on refusal. Returns `(old_leaf_value, old_quat_if_euler)`.
fn write_reflect(
    cur: &mut dyn Reflect,
    steps: &[Step],
    value: &Value,
) -> Result<(Value, Option<Quat>)> {
    let Some((first, rest)) = steps.split_first() else {
        let old = cur.to_value();
        cur.set_value(value)?;
        return Ok((old, None));
    };
    match first {
        Step::Euler(axis) => {
            debug_assert!(rest.is_empty());
            let Value::Quat(q) = cur.to_value() else {
                return Err(reflect::wrong_kind("Quat", &cur.to_value()));
            };
            let (old, updated) = replace_euler(q, *axis, value)?;
            cur.set_value(&Value::Quat(updated))?;
            Ok((Value::F32(old), Some(q)))
        }
        Step::Part(index) => {
            if cur.part(*index).is_none() {
                return Err(reflect::past_end(cur, *index));
            }
            let part = cur.part_mut(*index).expect("checked part");
            let (old, old_quat) = write_reflect(part, rest, value)?;
            if let Err(err) = cur.validate() {
                let part = cur.part_mut(*index).expect("part existed");
                restore_reflect(part, rest, &old, old_quat);
                return Err(err);
            }
            Ok((old, old_quat))
        }
        Step::Option => {
            if cur.option_value().is_none() {
                return Err(reflect::none_option());
            }
            let inner = cur.set_some()?;
            let (old, old_quat) = write_reflect(inner, rest, value)?;
            if let Err(err) = cur.validate() {
                let inner = cur.set_some().expect("option was Some");
                restore_reflect(inner, rest, &old, old_quat);
                return Err(err);
            }
            Ok((old, old_quat))
        }
        Step::Variant(expected, index) => {
            let active = cur
                .variant_name()
                .ok_or_else(|| reflect::no_active_variant(expected))?;
            if active != expected.as_str() {
                return Err(reflect::wrong_variant(active, expected));
            }
            let part = cur
                .variant_part_mut(*index)
                .ok_or_else(|| reflect::missing_variant_part(expected, *index))?;
            let (old, old_quat) = write_reflect(part, rest, value)?;
            if let Err(err) = cur.validate() {
                let part = cur.variant_part_mut(*index).expect("variant part existed");
                restore_reflect(part, rest, &old, old_quat);
                return Err(err);
            }
            Ok((old, old_quat))
        }
    }
}

fn restore_reflect(cur: &mut dyn Reflect, steps: &[Step], old: &Value, old_quat: Option<Quat>) {
    let Some((first, rest)) = steps.split_first() else {
        cur.set_value(old)
            .expect("restoring value just read from field");
        return;
    };
    match first {
        Step::Euler(_) => {
            if let Some(q) = old_quat {
                cur.set_value(&Value::Quat(q))
                    .expect("restoring quaternion just read from field");
            }
        }
        Step::Part(index) => {
            if let Some(part) = cur.part_mut(*index) {
                restore_reflect(part, rest, old, old_quat);
            }
        }
        Step::Option => {
            if let Ok(inner) = cur.set_some() {
                restore_reflect(inner, rest, old, old_quat);
            }
        }
        Step::Variant(_, index) => {
            if let Some(part) = cur.variant_part_mut(*index) {
                restore_reflect(part, rest, old, old_quat);
            }
        }
    }
}

fn has(table: &Table, with: Option<ComponentId>, without: Option<ComponentId>) -> bool {
    with.is_none_or(|id| table.has(id)) && without.is_none_or(|id| !table.has(id))
}

enum EntityTables<'w> {
    NonEmpty {
        tables: &'w [Table],
        non_empty: &'w TableBits,
        cursor: DenseCursor,
    },
    Indexed {
        tables: &'w [Table],
        indices: NonEmptyComponentTables<'w>,
    },
}

/// The entities [`World::entities`] and [`World::roots`] list, table by table.
pub struct Entities<'w> {
    tables: EntityTables<'w>,
    without: Option<ComponentId>,
    rows: slice::Iter<'w, Entity>,
    len: usize,
}

impl Entities<'_> {
    /// Moves to the next listed table, and returns whether there was one.
    fn next_table(&mut self) -> bool {
        let without = self.without;
        let found = match &mut self.tables {
            EntityTables::NonEmpty {
                tables,
                non_empty,
                cursor,
            } => loop {
                let Some(idx) = cursor.next_one(non_empty) else {
                    break None;
                };
                let table = &tables[idx];
                if without.is_none_or(|w| !table.has(w)) {
                    break Some(table);
                }
            },
            EntityTables::Indexed { tables, indices } => indices
                .map(|idx| &tables[idx as usize])
                .find(|table| without.is_none_or(|w| !table.has(w))),
        };
        match found {
            Some(table) => {
                self.rows = table.entities().iter();
                true
            }
            None => false,
        }
    }
}

impl Iterator for Entities<'_> {
    type Item = Entity;

    fn next(&mut self) -> Option<Entity> {
        loop {
            if let Some(&entity) = self.rows.next() {
                self.len -= 1;
                return Some(entity);
            }
            if !self.next_table() {
                return None;
            }
        }
    }

    /// Skips whole tables, a step per table.
    fn nth(&mut self, mut n: usize) -> Option<Entity> {
        loop {
            let left = self.rows.len();
            if n < left {
                self.len -= n + 1;
                return self.rows.nth(n).copied();
            }
            n -= left;
            self.len -= left;
            self.rows = slice::Iter::default();
            if !self.next_table() {
                return None;
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len, Some(self.len))
    }
}

impl ExactSizeIterator for Entities<'_> {}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, EulerRot, Quat, Vec2, Vec4};
    use gg_renderer::{Mipmaps, Textures};

    use super::*;
    use crate::reflect::fixtures::{
        Everything, Form, Handle, Inner, everything, same, same_snapshots, snapshot,
    };
    use crate::reflect::tests::WithOpaque;
    use crate::{Reflect, Transform};
    use gg_renderer::{MeshDraw, Sampler, Sprite};

    fn named(name: &str, value: Value) -> (reflect::Ident, Value) {
        (name.to_owned().into(), value)
    }

    fn inner(level: i64, name: &str) -> Value {
        Value::Struct(vec![
            named("level", Value::Int(level)),
            named("name", Value::String(name.to_owned())),
        ])
    }

    #[test]
    fn fields_are_set_by_path_and_set_back_by_what_they_were() {
        let mut world = World::default();
        let entity = world.spawn((Transform::IDENTITY, everything()));
        let x = world.get_field(entity, "Transform", "translation.x");
        assert_eq!(x.expect("a field"), Value::F64(0.0));
        let old = world.set_field(entity, "Transform", "translation.x", &Value::F64(2.5));
        assert_eq!(old.expect("set"), Value::F64(0.0));
        let transform = world.get::<Transform>(entity).expect("a transform");
        assert_eq!(transform.translation, DVec3::new(2.5, 0.0, 0.0));

        let before = snapshot(&world);
        for (path, value) in [
            ("on", Value::Bool(false)),
            ("count", Value::UInt(100)),
            ("byte", Value::UInt(255)),
            ("weight", Value::F64(f64::from_bits(1))),
            ("angle", Value::F32(-0.0)),
            ("tint", Value::Vec4(Vec4::new(1.0, 0.0, 0.5, 0.25))),
            ("offset.y", Value::F32(9.0)),
            ("turn", Value::Quat(Quat::from_rotation_y(2.0))),
            (
                "target",
                Value::Option(Some(Box::new(Value::Entity(entity)))),
            ),
            ("inner.level", Value::Int(1)),
            ("inner.name", Value::String("second".to_owned())),
            ("list[1]", Value::UInt(10)),
            ("rect[1]", Value::Vec2(Vec2::new(-0.0, 7.0))),
            ("rect[0].x", Value::F32(0.5)),
            ("pair.1", Value::Int(i64::MIN)),
            ("unit", Value::Struct(Vec::new())),
            ("handle", Value::Opaque),
        ] {
            let old = world
                .set_field(entity, "Everything", path, &value)
                .unwrap_or_else(|error| panic!("{error}"));
            let now = world
                .get_field(entity, "Everything", path)
                .expect("a field");
            assert!(same(&now, &value), "{path}: {now:?}");
            let set_back = world
                .set_field(entity, "Everything", path, &old)
                .expect("set back");
            assert!(same(&set_back, &value), "{path}");
        }
        assert!(same_snapshots(&snapshot(&world), &before));
        assert_eq!(
            world.get::<Everything>(entity).expect("everything").handle,
            Handle(7)
        );
        // A signed value sets an unsigned field it fits, which reads as unsigned.
        let old = world.set_field(entity, "Everything", "byte", &Value::Int(255));
        assert_eq!(old.expect("set"), Value::UInt(7));
        let byte = world.get_field(entity, "Everything", "byte");
        assert_eq!(byte.expect("a field"), Value::UInt(255));
        world
            .set_field(entity, "Everything", "byte", &Value::UInt(7))
            .expect("set back");
        // A component read whole sets back whole.
        let whole = world
            .get_field(entity, "Everything", "")
            .expect("everything");
        let old = world
            .set_field(entity, "Everything", "", &whole)
            .expect("set");
        assert!(same(&old, &whole));
        assert_eq!(world.get::<Everything>(entity), Some(&everything()));
    }

    /// A sprite's texture reads as its handle, set whole or on its own. None is the white texture.
    #[test]
    fn a_sprite_reads_and_sets_its_texture() {
        let texture = Textures::default().add("first", [1, 1], &[0; 4], Mipmaps::None);
        let texture = texture.expect("a texture");
        let mut world = World::default();
        let sprite = Sprite {
            texture: Some(texture),
            ..Sprite::default()
        };
        let entity = world.spawn(sprite);
        let Value::Struct(mut fields) = world.get_field(entity, "Sprite", "").expect("a sprite")
        else {
            panic!("a sprite is a struct");
        };
        let shown = Value::Option(Some(Box::new(Value::Texture(texture))));
        assert_eq!(fields[1], named("texture", shown.clone()));
        fields[0].1 = Value::Vec4(Vec4::new(0.5, 0.5, 0.5, 1.0));
        world
            .set_field(entity, "Sprite", "", &Value::Struct(fields))
            .expect("set");
        let set = world.get::<Sprite>(entity).expect("a sprite");
        assert_eq!(
            (set.texture, set.color),
            (Some(texture), Vec4::new(0.5, 0.5, 0.5, 1.0))
        );
        let white = world.set_field(entity, "Sprite", "texture", &Value::Option(None));
        assert_eq!(white.expect("set"), shown);
        let set = world.get::<Sprite>(entity).expect("a sprite");
        assert_eq!(set.texture, None);
        world
            .set_field(entity, "Sprite", "texture", &shown)
            .expect("set");
        let sampler = Value::Variant("NearestRepeat".into(), Vec::new());
        world
            .set_field(entity, "Sprite", "sampler", &sampler)
            .expect("set");
        let set = world.get::<Sprite>(entity).expect("a sprite");
        assert_eq!(
            (set.texture, set.sampler),
            (Some(texture), Sampler::NearestRepeat)
        );
    }

    #[test]
    fn options_lists_and_enums_are_set_whole() {
        let mut world = World::default();
        let entity = world.spawn(everything());
        let mut set = |path, value| {
            world
                .set_field(entity, "Everything", path, &value)
                .unwrap_or_else(|error| panic!("{error}"));
        };
        set("maybe", Value::Option(Some(Box::new(inner(1, "made")))));
        set("list", Value::List((1..=4).map(Value::UInt).collect()));
        let size = named("size", Value::Vec2(Vec2::ONE));
        set(
            "form",
            Value::Variant("Box".into(), vec![size, named("turn", Value::F32(1.0))]),
        );
        let all = world.get::<Everything>(entity).expect("everything");
        let made = Inner {
            level: 1,
            name: "made".to_owned(),
        };
        assert_eq!(all.maybe, Some(made));
        assert_eq!(all.list, [1, 2, 3, 4]);
        let form = Form::Box {
            size: Vec2::ONE,
            turn: 1.0,
        };
        assert_eq!(all.form, form);
        let mut set = |path, value| {
            world
                .set_field(entity, "Everything", path, &value)
                .unwrap_or_else(|error| panic!("{error}"));
        };
        set("maybe", Value::Option(None));
        set("list", Value::List(vec![Value::UInt(9)]));
        set(
            "form",
            Value::Variant("Circle".into(), vec![named("0", Value::F32(2.0))]),
        );
        let all = world.get::<Everything>(entity).expect("everything");
        assert_eq!(
            (&all.maybe, &all.list[..], &all.form),
            (&None, &[9][..], &Form::Circle(2.0))
        );
        // A variant with something opaque is kept, but not made.
        world
            .get_mut::<Everything>(entity)
            .expect("everything")
            .form = Form::Held(Handle(5));
        let held = Value::Variant("Held".into(), vec![named("0", Value::Opaque)]);
        world
            .set_field(entity, "Everything", "form", &held)
            .expect("kept");
        let all = world.get::<Everything>(entity).expect("everything");
        assert_eq!(all.form, Form::Held(Handle(5)));
    }

    #[test]
    fn a_value_refused_changes_nothing_and_says_where() {
        let mut world = World::default();
        let entity = world.spawn((Transform::IDENTITY, everything()));
        let sprite = world.spawn(Sprite::default());
        let dead = world.spawn(());
        world.despawn(dead).expect("alive");
        let quat = Value::Quat(Quat::from_xyzw(0.0, 0.0, 0.0, 2.0));
        let point = Value::Variant("Point".into(), Vec::new());
        let held = Value::Variant("Held".into(), vec![named("0", Value::Opaque)]);
        let circle = Value::Variant("Circle".into(), vec![named("0", Value::F32(-1.0))]);
        let level_only = Value::Struct(vec![named("level", Value::Int(0))]);
        let Value::Struct(mut extra) = inner(0, "x") else {
            unreachable!()
        };
        extra.push(named("extra", Value::Bool(true)));
        let mut twice = extra.clone();
        twice[2] = named("level", Value::Int(0));
        let too_far = inner(5, "x");
        let elements = Value::List(vec![Value::UInt(1), Value::UInt(11)]);
        let mut cases = vec![
            (
                entity,
                "Everything",
                "on",
                Value::UInt(1),
                "reflect.wrong_kind",
                "Everything.on",
            ),
            (
                entity,
                "Everything",
                "offset",
                Value::Opaque,
                "reflect.wrong_kind",
                "Everything.offset",
            ),
            (
                entity,
                "Everything",
                "count",
                Value::UInt(101),
                "reflect.out_of_range",
                "Everything.count",
            ),
            (
                entity,
                "Everything",
                "angle",
                Value::F32(f32::NAN),
                "reflect.out_of_range",
                "Everything.angle",
            ),
            (
                entity,
                "Everything",
                "byte",
                Value::UInt(300),
                "reflect.out_of_range",
                "Everything.byte",
            ),
            (
                entity,
                "Everything",
                "byte",
                Value::Int(-1),
                "reflect.out_of_range",
                "Everything.byte",
            ),
            (
                entity,
                "Everything",
                "turn",
                quat,
                "reflect.not_normalized",
                "Everything.turn",
            ),
            (
                sprite,
                "Sprite",
                "texture",
                Value::UInt(1),
                "reflect.wrong_kind",
                "Sprite.texture",
            ),
            (
                entity,
                "Everything",
                "form",
                held,
                "reflect.opaque",
                "Everything.form.0",
            ),
            (
                entity,
                "Everything",
                "form",
                circle,
                "reflect.out_of_range",
                "Everything.form.0",
            ),
            (
                entity,
                "Everything",
                "handle",
                Value::UInt(1),
                "reflect.opaque",
                "Everything.handle",
            ),
            (
                entity,
                "Everything",
                "inner",
                level_only,
                "reflect.missing_field",
                "Everything.inner",
            ),
            (
                entity,
                "Everything",
                "inner",
                Value::Struct(extra),
                "reflect.no_field",
                "Everything.inner",
            ),
            (
                entity,
                "Everything",
                "inner",
                Value::Struct(twice),
                "reflect.duplicate_field",
                "Everything.inner",
            ),
            (
                entity,
                "Everything",
                "inner",
                too_far,
                "reflect.out_of_range",
                "Everything.inner.level",
            ),
            (
                entity,
                "Everything",
                "list",
                elements,
                "reflect.out_of_range",
                "Everything.list[1]",
            ),
            (
                entity,
                "Everything",
                "list[9]",
                Value::UInt(1),
                "reflect.no_field",
                "Everything.list[9]",
            ),
            (
                entity,
                "Everything",
                "rect",
                Value::List(vec![Value::Vec2(Vec2::ZERO)]),
                "reflect.wrong_length",
                "Everything.rect",
            ),
            (
                entity,
                "Everything",
                "form",
                Value::Variant("Square".into(), Vec::new()),
                "reflect.no_variant",
                "Everything.form",
            ),
            (
                entity,
                "Everything",
                "spin",
                Value::F32(0.0),
                "reflect.no_field",
                "Everything.spin",
            ),
            (
                entity,
                "Everything",
                "rect[",
                Value::F32(0.0),
                "reflect.bad_path",
                "Everything.rect[",
            ),
            (
                entity,
                "Nothing",
                "",
                point.clone(),
                "reflect.unknown_type",
                "Nothing",
            ),
            (
                entity,
                "Inner",
                "",
                inner(0, "x"),
                "reflect.unknown_type",
                "Inner",
            ),
            (
                entity,
                "Sprite",
                "",
                point.clone(),
                "reflect.missing_component",
                "Sprite",
            ),
            (dead, "Everything", "", point, "ecs.no_entity", "Everything"),
        ];
        // A whole component is refused at the part that's wrong.
        let Value::Struct(mut whole) = world
            .get_field(entity, "Everything", "")
            .expect("everything")
        else {
            unreachable!()
        };
        whole[1].1 = Value::UInt(200);
        cases.push((
            entity,
            "Everything",
            "",
            Value::Struct(whole),
            "reflect.out_of_range",
            "Everything.count",
        ));
        let before = snapshot(&world);
        for (at, component, path, value, code, location) in cases {
            let error = world
                .set_field(at, component, path, &value)
                .expect_err(path);
            let message = error.to_string();
            assert_eq!(error.code(), code, "{message}");
            // Named by its ID while it's alive, and by its handle once it isn't.
            let named = world
                .id(at)
                .map_or_else(|| at.to_string(), |id| id.to_string());
            let says = format!("can't set `{location}` of entity {named}: ");
            assert!(message.starts_with(&says), "{message}");
            assert!(same_snapshots(&snapshot(&world), &before), "{message}");
        }
        let all = world.get::<Everything>(entity).expect("everything");
        assert_eq!(all, &everything());
        // A read names the entity, component and path the same way.
        let error = world
            .get_field(entity, "Everything", "list[2]")
            .expect_err("past the end");
        assert_eq!(error.code(), "reflect.no_field");
        let message = error.to_string();
        let id = world.id(entity).expect("alive");
        let says = format!("can't get `Everything.list[2]` of entity {id}: ");
        assert!(
            message.starts_with(&says) && message.ends_with("it has 2"),
            "{message}"
        );
        let error = world
            .entities(Some("Inner"))
            .err()
            .expect("a type of fields");
        assert_eq!(error.code(), "reflect.unknown_type");
        assert!(
            error
                .to_string()
                .contains("`Transform`, `Everything` and `Sprite`"),
            "{error}"
        );
    }

    /// Writes a struct like a game's macro might, taking its derive from where it's called.
    macro_rules! written {
        ($(#[$meta:meta])* $name:ident) => {
            $(#[$meta])*
            struct $name {
                #[reflect(min = 0.0)]
                speed: f32,
                #[reflect(opaque)]
                handle: Handle,
            }
        };
    }

    /// A tuple struct the same way.
    macro_rules! written_tuple {
        ($(#[$meta:meta])* $name:ident) => {
            $(#[$meta])*
            struct $name(#[reflect(min = 0.0)] f32, #[reflect(opaque)] Handle);
        };
    }

    written!(
        #[derive(Clone, crate::Component)]
        Written
    );
    written_tuple!(
        #[derive(Clone, crate::Component)]
        WrittenTuple
    );

    #[test]
    fn types_a_macro_writes_are_reached_by_path() {
        let mut world = World::default();
        let written = Written {
            speed: 1.0,
            handle: Handle(2),
        };
        let entity = world.spawn((written, WrittenTuple(3.0, Handle(4))));
        for (component, path) in [("Written", "speed"), ("WrittenTuple", "0")] {
            let old = world.set_field(entity, component, path, &Value::F32(5.0));
            assert!(matches!(old, Ok(Value::F32(_))), "{old:?}");
            let error = world
                .set_field(entity, component, path, &Value::F32(-1.0))
                .expect_err("below its min");
            assert_eq!(error.code(), "reflect.out_of_range");
        }
        for (component, path) in [("Written", "handle"), ("WrittenTuple", "1")] {
            let kept = world.set_field(entity, component, path, &Value::Opaque);
            assert_eq!(kept.expect("kept"), Value::Opaque);
        }
        let written = world.get::<Written>(entity).expect("written");
        assert_eq!((written.speed, &written.handle), (5.0, &Handle(2)));
        let tuple = world.get::<WrittenTuple>(entity).expect("written");
        assert_eq!((tuple.0, &tuple.1), (5.0, &Handle(4)));
    }

    /// Lists of what holds something opaque, and of what's opaque.
    #[derive(Clone, crate::Component)]
    struct Held {
        items: Vec<WithOpaque>,
        meshes: Vec<MeshDraw>,
    }

    #[test]
    fn an_opaque_part_is_reached_as_any_other_and_kept_in_its_place() {
        let mut world = World::default();
        let items = (1..=3).map(|n| WithOpaque { handle: Handle(n) }).collect();
        let meshes = Vec::new();
        let entity = world.spawn(Held { items, meshes });
        // Past a list's end there's no field, opaque or not.
        for path in ["items[3].handle", "meshes[0]"] {
            let error = world.get_field(entity, "Held", path).expect_err(path);
            assert_eq!(error.code(), "reflect.no_field", "{error}");
            let error = world
                .set_field(entity, "Held", path, &Value::Opaque)
                .expect_err(path);
            assert_eq!(error.code(), "reflect.no_field", "{error}");
        }
        let read = world.get_field(entity, "Held", "items[2].handle");
        assert_eq!(read.expect("a field"), Value::Opaque);
        // What's opaque is kept by index, so a list cut short keeps its first elements' opaque
        // parts.
        let Value::List(mut items) = world.get_field(entity, "Held", "items").expect("a list")
        else {
            panic!("a list");
        };
        items.pop();
        world
            .set_field(entity, "Held", "items", &Value::List(items))
            .expect("set");
        let held = world.get::<Held>(entity).expect("held");
        let handles: Vec<u32> = held.items.iter().map(|item| item.handle.0).collect();
        assert_eq!(handles, [1, 2]);
    }

    mod first {
        #[derive(Clone, crate::Component)]
        pub(super) struct Health(pub(super) u32);
    }

    mod second {
        #[derive(Clone, crate::Component)]
        pub(super) struct Health(pub(super) f32);

        /// Renamed, so that it doesn't take another's name.
        #[derive(Clone, crate::Component)]
        #[reflect(name = "Armor")]
        pub(super) struct Health2(pub(super) f32);

        /// Named as the world's own component.
        #[derive(Clone, crate::Component)]
        pub(super) struct Parent;
    }

    #[test]
    fn a_type_without_a_name_of_its_own_is_refused() {
        let mut world = World::default();
        world.register::<first::Health>().expect("registered");
        let error = world
            .register::<second::Health>()
            .expect_err("a name taken");
        assert_eq!(error.code(), "reflect.name_taken");
        let message = error.to_string();
        assert!(
            message.contains("by_name::tests::first::Health")
                && message.contains("by_name::tests::second::Health"),
            "{message}"
        );
        world.register::<second::Health2>().expect("renamed");
        // Nor does a type take the name of the world's own type, which the world has from the
        // start.
        let error = world
            .register::<second::Parent>()
            .expect_err("the world's own name");
        assert_eq!(error.code(), "reflect.name_taken");
        // Nor does a type take another's description and name, at any registration order.
        for _ in 0..2 {
            let error = world
                .register::<Posing<Transform>>()
                .expect_err("another's description");
            assert_eq!(error.code(), "reflect.name_taken");
            let message = error.to_string();
            // Posing's own name holds Transform's path, but only the owner's ends at a backtick.
            assert!(
                message.contains("by_name::tests::Posing")
                    && message.contains("transform::Transform`"),
                "{message}"
            );
            world.register::<Transform>().expect("registered");
        }
        // Nor does a type describe itself as something other than a struct or an enum. Reflection
        // names only structs and enums.
        let error = world
            .register::<Posing<u32>>()
            .expect_err("a description without a name");
        assert_eq!(error.code(), "reflect.unnamed", "{error}");
        let names: Vec<&str> = world.component_types().collect();
        assert_eq!(names, ["Parent", "Health", "Armor", "Transform"]);
    }

    /// Describes itself as what it holds, like a type that passes everything to its field might.
    #[derive(Clone)]
    struct Posing<T>(T);

    impl<T: Reflect> Reflect for Posing<T> {
        fn describe(types: &mut Types) -> Result<reflect::Type> {
            T::describe(types)
        }

        fn to_value(&self) -> Value {
            self.0.to_value()
        }

        fn from_value(value: &Value) -> Result<Self> {
            T::from_value(value).map(Self)
        }

        fn with_value(&self, value: &Value) -> Result<Self> {
            self.0.with_value(value).map(Self)
        }

        fn set_value(&mut self, value: &Value) -> Result<()> {
            self.0.set_value(value)
        }

        fn part(&self, index: u32) -> Option<&dyn Reflect> {
            self.0.part(index)
        }

        fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
            self.0.part_mut(index)
        }

        fn digest(&self, to: &mut reflect::Digest<'_>) {
            self.0.digest(to);
        }

        fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity)) {
            self.0.entities_mut(each);
        }

        fn variant_name(&self) -> Option<&'static str> {
            self.0.variant_name()
        }

        fn option_value(&self) -> Option<&dyn Reflect> {
            self.0.option_value()
        }

        fn text_measure(&self) -> Option<fn(&[u8]) -> u64> {
            self.0.text_measure()
        }

        fn placeholder() -> Result<Self> {
            T::placeholder().map(Self)
        }

        fn clone_reflected(&self) -> Result<Self> {
            self.0.clone_reflected().map(Self)
        }

        fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
            let other = reflect::downcast_ref::<Self>(source)?;
            self.0.copy_from_reflected(&other.0)
        }

        fn set_str(&mut self, text: &str) -> Result<usize> {
            self.0.set_str(text)
        }

        fn set_none(&mut self) -> Result<()> {
            self.0.set_none()
        }

        fn set_some(&mut self) -> Result<&mut dyn Reflect> {
            self.0.set_some()
        }

        fn set_variant(&mut self, index: usize) -> Result<()> {
            self.0.set_variant(index)
        }

        fn variant_part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
            self.0.variant_part_mut(index)
        }

        fn as_list_mut(&mut self) -> Option<reflect::ListTarget<'_>> {
            self.0.as_list_mut()
        }

        fn validate(&self) -> Result<()> {
            self.0.validate()
        }
    }

    impl<T: Reflect + Clone> Component for Posing<T> {}
    impl<T: Reflect + Clone> crate::ecs::Writable for Posing<T> {}

    /// Tools read a child's parent by name, but only the world sets it, even if the entity has
    /// none.
    #[test]
    fn a_parent_is_read_by_name_but_not_set() {
        let mut world = World::default();
        let [parent, child, root] = [0.0, 1.0, 2.0].map(|x| {
            let at = Transform {
                translation: DVec3::splat(x),
                ..Transform::IDENTITY
            };
            world.spawn(at)
        });
        // Refused from the start, before any entity has a parent.
        let early = world.set_field(root, "Parent", "0", &Value::Entity(parent));
        let early = early.expect_err("the world's to set");
        assert_eq!(early.code(), "reflect.read_only", "{early}");
        world.set_parent(child, Some(parent)).expect("no cycle");
        let read = world.get_field(child, "Parent", "0");
        assert_eq!(read.ok(), Some(Value::Entity(parent)));
        assert!(world.component_types().any(|name| name == "Parent"));
        let before = snapshot(&world);
        let whole = Value::Struct(vec![named("0", Value::Entity(root))]);
        for (entity, path, value) in [
            (child, "", &whole),
            (child, "0", &Value::Entity(root)),
            (root, "", &whole),
            (root, "0", &Value::Entity(child)),
        ] {
            let error = world.set_field(entity, "Parent", path, value);
            let error = error.expect_err("the world's to set");
            assert_eq!(error.code(), "reflect.read_only", "{error}");
            assert!(error.to_string().contains("World::set_parent"), "{error}");
        }
        assert!(same_snapshots(&snapshot(&world), &before));
    }

    #[test]
    #[should_panic(expected = "[reflect.name_taken] ")]
    fn spawning_a_type_named_as_another_panics() {
        let mut world = World::default();
        world.spawn(first::Health(1));
        world.spawn(second::Health(1.0));
    }

    #[derive(Clone, crate::Component)]
    struct A;

    #[derive(Clone, crate::Component)]
    struct B(u8);

    #[test]
    fn entities_are_listed_and_skipped_a_table_at_a_time() {
        let mut world = World::default();
        // Tables in this order: of A, of A and B, of none, of B and Transform (emptied), and of B.
        for _ in 0..3 {
            world.spawn(A);
        }
        for i in 0..2 {
            world.spawn((A, B(i)));
        }
        world.spawn(());
        let gone = world.spawn((B(0), Transform::IDENTITY));
        for i in 0..4 {
            world.spawn(B(i));
        }
        world.despawn(gone).expect("alive");
        for with in [None, Some("A"), Some("B"), Some("Transform")] {
            let expected: Vec<Entity> = match with {
                None => world.query::<Entity>().collect(),
                Some("A") => world.query::<(Entity, &A)>().map(|(e, _)| e).collect(),
                Some("B") => world.query::<(Entity, &B)>().map(|(e, _)| e).collect(),
                _ => Vec::new(),
            };
            let listed = || world.entities(with).expect("a component type");
            assert_eq!(listed().len(), expected.len(), "{with:?}");
            assert_eq!(listed().collect::<Vec<_>>(), expected, "{with:?}");
            for first in 0..=expected.len() {
                let mut entities = listed();
                assert_eq!(
                    entities.nth(first),
                    expected.get(first).copied(),
                    "{with:?}"
                );
                let left = expected.len().saturating_sub(first + 1);
                assert_eq!(entities.len(), left, "{with:?} {first}");
                for second in 0..=left {
                    let mut entities = listed();
                    entities.nth(first);
                    let at = first + 1 + second;
                    assert_eq!(
                        entities.nth(second),
                        expected.get(at).copied(),
                        "{with:?} {at}"
                    );
                }
            }
        }
        let error = world.entities(Some("Nothing")).err().expect("no such type");
        assert_eq!(error.code(), "reflect.unknown_type");
        assert!(
            error.to_string().contains("`A`, `B` and `Transform`"),
            "{error}"
        );
    }

    /// Panics unless `world`'s roots are its parentless living entities in query order.
    ///
    /// Each root must be at its place when skipped to, and `gone` and the children must not be
    /// among them.
    fn check_roots(world: &World, gone: &[Entity]) {
        let living: Vec<Entity> = world.query::<Entity>().collect();
        let expected: Vec<Entity> = living
            .iter()
            .copied()
            .filter(|&entity| world.get::<Parent>(entity).is_none())
            .collect();
        assert_eq!(world.roots().len(), expected.len());
        assert_eq!(world.roots().collect::<Vec<_>>(), expected);
        for first in 0..=expected.len() {
            let mut roots = world.roots();
            assert_eq!(roots.nth(first), expected.get(first).copied(), "{first}");
            assert_eq!(roots.len(), expected.len().saturating_sub(first + 1));
        }
        for entity in living {
            let at = expected.iter().position(|&root| root == entity);
            assert_eq!(world.root_index(entity), at, "{entity}");
        }
        for &gone in gone {
            assert_eq!(world.root_index(gone), None, "{gone}");
        }
    }

    #[test]
    fn roots_are_listed_and_placed_a_table_at_a_time() {
        let mut world = World::default();
        check_roots(&world, &[]);
        // Tables of A, of A's children (between tables of roots), of A and B, and of B.
        let a: Vec<Entity> = (0..4).map(|_| world.spawn(A)).collect();
        world.set_parent(a[1], Some(a[0])).expect("no cycle");
        let both: Vec<Entity> = (0..3).map(|i| world.spawn((A, B(i)))).collect();
        let b: Vec<Entity> = (0..2).map(|i| world.spawn(B(i))).collect();
        world.set_parent(b[1], Some(both[2])).expect("no cycle");
        check_roots(&world, &[]);
        assert_eq!(world.parent(b[1]).expect("alive"), Some(both[2]));
        // A root despawned from the middle of its table. The table's last row takes its place.
        world.despawn(both[0]).expect("alive");
        check_roots(&world, &[both[0]]);
        // A root moved to another table's end, and a child made a root again.
        world.insert(a[2], B(9)).expect("alive");
        world.set_parent(a[1], None).expect("a root");
        check_roots(&world, &[both[0]]);
        world.remove::<B>(a[2]).expect("alive");
        check_roots(&world, &[both[0]]);
        // A parent despawned takes its child with it.
        world.despawn(both[2]).expect("alive");
        check_roots(&world, &[both[0], both[2], b[1]]);
        assert_eq!(world.parent(a[0]).expect("alive"), None);
        let error = world.parent(b[1]).expect_err("despawned");
        assert_eq!(error.code(), "ecs.no_entity");
    }

    #[derive(Clone, Debug, PartialEq, crate::Component)]
    struct NestedOption {
        deep: Option<Option<Inner>>,
        opaque: Option<WithOpaque>,
    }

    #[derive(Clone, Debug, PartialEq, crate::Component)]
    enum TopMode {
        Idle,
        Moving { speed: f32, dir: Vec2 },
        Scaled(f32),
    }

    #[test]
    fn option_inner_paths_read_write_and_refuse_none_without_initializing() {
        let mut world = World::default();
        let entity = world.spawn(Everything {
            maybe: Some(Inner {
                level: 0,
                name: "sub".to_owned(),
            }),
            ..everything()
        });
        assert_eq!(
            world
                .get_field(entity, "Everything", "maybe.level")
                .expect("Some"),
            Value::Int(0)
        );
        let old = world
            .set_field(entity, "Everything", "maybe.level", &Value::Int(1))
            .expect("set Some inner");
        assert_eq!(old, Value::Int(0));
        assert_eq!(
            world.get::<Everything>(entity).expect("alive").maybe,
            Some(Inner {
                level: 1,
                name: "sub".to_owned(),
            })
        );
        // Bounds on inner fields inside Option are enforced.
        let oob = world
            .set_field(entity, "Everything", "maybe.level", &Value::Int(7))
            .expect_err("out of range");
        assert_eq!(oob.code(), "reflect.out_of_range", "{oob}");

        // When `maybe` is `None`, inner paths fail with `reflect.no_field` and never auto-init.
        world
            .set_field(entity, "Everything", "maybe", &Value::Option(None))
            .expect("set None");
        let err = world
            .get_field(entity, "Everything", "maybe.level")
            .expect_err("None");
        assert_eq!(err.code(), "reflect.no_field", "{err}");
        let err = world
            .set_field(entity, "Everything", "maybe.level", &Value::Int(1))
            .expect_err("None");
        assert_eq!(err.code(), "reflect.no_field", "{err}");
        assert_eq!(world.get::<Everything>(entity).expect("alive").maybe, None);

        // Nested Option<Option<Inner>> and opaque fields inside Option.
        let nested = world.spawn(NestedOption {
            deep: Some(Some(Inner {
                level: -1,
                name: "hi".to_owned(),
            })),
            opaque: Some(WithOpaque { handle: Handle(9) }),
        });
        assert_eq!(
            world
                .get_field(nested, "NestedOption", "deep.level")
                .expect("nested Some"),
            Value::Int(-1)
        );
        let old = world
            .set_field(nested, "NestedOption", "deep.level", &Value::Int(1))
            .expect("set nested Some");
        assert_eq!(old, Value::Int(-1));
        assert_eq!(
            world
                .get_field(nested, "NestedOption", "opaque.handle")
                .expect("opaque in Some"),
            Value::Opaque
        );
        world.get_mut::<NestedOption>(nested).expect("alive").deep = Some(None);
        let err = world
            .set_field(nested, "NestedOption", "deep.level", &Value::UInt(1))
            .expect_err("inner None");
        assert_eq!(err.code(), "reflect.no_field", "{err}");
        assert_eq!(
            world.get::<NestedOption>(nested).expect("alive").deep,
            Some(None)
        );
        world.get_mut::<NestedOption>(nested).expect("alive").opaque = None;
        let err = world
            .get_field(nested, "NestedOption", "opaque.handle")
            .expect_err("opaque in None");
        assert_eq!(err.code(), "reflect.no_field", "{err}");
    }

    #[test]
    fn enum_variant_paths_read_write_validate_and_refuse_inactive_variants() {
        let mut world = World::default();
        let entity = world.spawn(Everything {
            form: Form::Box {
                size: Vec2::new(1.0, 2.0),
                turn: 0.5,
            },
            ..everything()
        });
        assert_eq!(
            world
                .get_field(entity, "Everything", "form.Box.size.x")
                .expect("active struct variant"),
            Value::F32(1.0)
        );
        let old = world
            .set_field(entity, "Everything", "form.Box.size.x", &Value::F32(9.0))
            .expect("set Box.size.x");
        assert_eq!(old, Value::F32(1.0));
        assert_eq!(
            world.get::<Everything>(entity).expect("alive").form,
            Form::Box {
                size: Vec2::new(9.0, 2.0),
                turn: 0.5,
            }
        );

        // Inactive variant fails with `reflect.no_field` and leaves the value untouched.
        let err = world
            .get_field(entity, "Everything", "form.Circle.0")
            .expect_err("inactive variant");
        assert_eq!(err.code(), "reflect.no_field", "{err}");
        let err = world
            .set_field(entity, "Everything", "form.Circle.0", &Value::F32(4.0))
            .expect_err("inactive variant");
        assert_eq!(err.code(), "reflect.no_field", "{err}");
        let err = world
            .get_field(entity, "Everything", "form.Held.0")
            .expect_err("inactive opaque variant");
        assert_eq!(err.code(), "reflect.no_field", "{err}");

        // Switch to tuple variant and edit its element.
        world.get_mut::<Everything>(entity).expect("alive").form = Form::Circle(2.5);
        assert_eq!(
            world
                .get_field(entity, "Everything", "form.Circle.0")
                .expect("active tuple variant"),
            Value::F32(2.5)
        );
        let old = world
            .set_field(entity, "Everything", "form.Circle.0", &Value::F32(6.0))
            .expect("set Circle.0");
        assert_eq!(old, Value::F32(2.5));
        assert_eq!(
            world.get::<Everything>(entity).expect("alive").form,
            Form::Circle(6.0)
        );

        // Active opaque variant field reads as Opaque and refuses non-Opaque values.
        world.get_mut::<Everything>(entity).expect("alive").form = Form::Held(Handle(42));
        assert_eq!(
            world
                .get_field(entity, "Everything", "form.Held.0")
                .expect("active opaque variant"),
            Value::Opaque
        );
        let err = world
            .set_field(entity, "Everything", "form.Held.0", &Value::UInt(1))
            .expect_err("opaque");
        assert_eq!(err.code(), "reflect.opaque", "{err}");

        // `Projection` validates on unwind and rolls back an invalid inner edit.
        #[derive(Clone, Debug, PartialEq, crate::Component)]
        struct CamHolder {
            projection: gg_renderer::Projection,
        }
        let cam = world.spawn(CamHolder {
            projection: gg_renderer::Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
        });
        let old = world
            .set_field(
                cam,
                "CamHolder",
                "projection.Perspective.near",
                &Value::F32(0.5),
            )
            .expect("valid near");
        assert_eq!(old, Value::F32(0.1));
        let before = world.get::<CamHolder>(cam).expect("alive").projection;
        let err = world
            .set_field(
                cam,
                "CamHolder",
                "projection.Perspective.near",
                &Value::F32(0.0),
            )
            .expect_err("near must be positive");
        assert_eq!(err.code(), codes::CAMERA_BAD_PROJECTION.as_str(), "{err}");
        assert_eq!(
            world.get::<CamHolder>(cam).expect("alive").projection,
            before
        );

        // Top-level enum component get/set works too.
        let mode = world.spawn(TopMode::Moving {
            speed: 3.0,
            dir: Vec2::new(1.0, 0.0),
        });
        assert_eq!(
            world
                .get_field(mode, "TopMode", "Moving.dir.x")
                .expect("top-level enum read"),
            Value::F32(1.0)
        );
        let old = world
            .set_field(mode, "TopMode", "Moving.speed", &Value::F32(8.0))
            .expect("top-level enum write");
        assert_eq!(old, Value::F32(3.0));
        assert_eq!(
            *world.get::<TopMode>(mode).expect("alive"),
            TopMode::Moving {
                speed: 8.0,
                dir: Vec2::new(1.0, 0.0),
            }
        );
        let err = world
            .set_field(mode, "TopMode", "Scaled.0", &Value::F32(2.0))
            .expect_err("wrong top-level variant");
        assert_eq!(err.code(), "reflect.no_field", "{err}");
    }

    #[test]
    fn quat_euler_paths_read_write_normalize_and_reject_invalid_values() {
        let mut world = World::default();
        let start = Quat::from_euler(EulerRot::ZYX, 0.4, -0.25, 0.15).normalize();
        let entity = world.spawn(Transform {
            rotation: start,
            ..Transform::IDENTITY
        });

        let Value::F32(rx) = world
            .get_field(entity, "Transform", "rotation.x")
            .expect("x")
        else {
            panic!("f32");
        };
        let Value::F32(ry) = world
            .get_field(entity, "Transform", "rotation.y")
            .expect("y")
        else {
            panic!("f32");
        };
        let Value::F32(rz) = world
            .get_field(entity, "Transform", "rotation.z")
            .expect("z")
        else {
            panic!("f32");
        };
        assert!((rx - 0.15).abs() < 1e-5, "{rx}");
        assert!((ry - -0.25).abs() < 1e-5, "{ry}");
        assert!((rz - 0.4).abs() < 1e-5, "{rz}");

        // Edit only Y and confirm X and Z stay intact and the quaternion stays normalized.
        let Value::F32(old_y) = world
            .set_field(entity, "Transform", "rotation.y", &Value::F32(0.6))
            .expect("set y")
        else {
            panic!("f32");
        };
        assert!((old_y - -0.25).abs() < 1e-5, "{old_y}");
        let updated = world.get::<Transform>(entity).expect("alive").rotation;
        assert!(updated.is_normalized());
        let (nz, ny, nx) = updated.to_euler(EulerRot::ZYX);
        assert!((nx - 0.15).abs() < 1e-5, "{nx}");
        assert!((ny - 0.6).abs() < 1e-5, "{ny}");
        assert!((nz - 0.4).abs() < 1e-5, "{nz}");

        // Non-finite angle is rejected without changing the rotation.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let err = world
                .set_field(entity, "Transform", "rotation.z", &Value::F32(bad))
                .expect_err("non-finite angle");
            assert_eq!(err.code(), "reflect.out_of_range", "{err}");
            assert_eq!(
                world.get::<Transform>(entity).expect("alive").rotation,
                updated
            );
        }

        // Non-unit or non-finite stored Quat is rejected with `reflect.not_normalized` on both
        // reads and writes (never panics inside `Quat::to_euler` in debug builds).
        for bad_q in [
            Quat::from_xyzw(0.0, 0.0, 0.0, 0.0),
            Quat::from_xyzw(2.0, 0.0, 0.0, 0.0),
            Quat::NAN,
            Quat::from_xyzw(f32::NAN, 0.0, 0.0, 1.0),
        ] {
            world.get_mut::<Transform>(entity).expect("alive").rotation = bad_q;
            for axis in ["rotation.x", "rotation.y", "rotation.z"] {
                let err = world
                    .get_field(entity, "Transform", axis)
                    .expect_err("bad stored quat read");
                assert_eq!(err.code(), "reflect.not_normalized", "{axis}: {err}");
            }
            let err = world
                .set_field(entity, "Transform", "rotation.x", &Value::F32(0.1))
                .expect_err("bad stored quat write");
            assert_eq!(err.code(), "reflect.not_normalized", "{err}");
        }
    }

    /// An angle reads as it was set, any yaw too, and one set again turns nothing. So a drag of a
    /// yaw past a quarter turn goes on.
    #[test]
    fn an_angle_reads_as_set_and_set_again_turns_nothing() {
        use std::f32::consts::{FRAC_PI_2, TAU};
        let mut world = World::default();
        let entity = world.spawn(Transform::IDENTITY);
        let apart = |a: f32, b: f32| {
            let off = (a - b).rem_euclid(TAU);
            off.min(TAU - off)
        };
        let read = |world: &World| {
            ["rotation.x", "rotation.y", "rotation.z"].map(|path| {
                let angle = world.get_field(entity, "Transform", path);
                let Value::F32(angle) = angle.expect("an angle") else {
                    panic!("f32");
                };
                angle
            })
        };
        let rotation = |world: &World| world.get::<Transform>(entity).expect("alive").rotation;
        for [x, z] in [
            [0.0, 0.0],
            [0.4, -0.3],
            [-1.5, 1.4],
            [FRAC_PI_2, 0.0],
            [-FRAC_PI_2, 0.2],
            [0.0, FRAC_PI_2],
        ] {
            // Past a half turn both ways. None is at a quarter turn, where X and Z are one angle.
            let yaws = (-7..=40).chain((-40..40).rev());
            for (first, yaw) in yaws.map(|step| step as f32 * 0.1).enumerate() {
                if first == 0 {
                    let start = Quat::from_euler(EulerRot::ZYX, z, 0.0, x).normalize();
                    world.get_mut::<Transform>(entity).expect("alive").rotation = start;
                }
                let mut turned = None;
                for _ in 0..3 {
                    let set = Value::F32(yaw);
                    let set = world.set_field(entity, "Transform", "rotation.y", &set);
                    set.expect("set");
                    let now = rotation(&world);
                    let was = turned.replace(now).unwrap_or(now);
                    assert!(now.angle_between(was) < 1e-3, "{yaw} again at {x}, {z}");
                    for (read, set) in read(&world).into_iter().zip([x, yaw, z]) {
                        assert!(
                            apart(read, set) < 1e-3,
                            "{read} of {set} at {x}, {yaw}, {z}"
                        );
                    }
                }
            }
        }
        // Rotations made otherwise read as angles that make them.
        for turn in 0..500 {
            let [a, b, c] = [1.0, 2.3, 3.7].map(|by: f32| (turn as f32 * by).rem_euclid(TAU));
            let q = Quat::from_euler(EulerRot::XYZ, a, b, c).normalize();
            world.get_mut::<Transform>(entity).expect("alive").rotation = q;
            let [x, y, z] = read(&world);
            let made = Quat::from_euler(EulerRot::ZYX, z, y, x);
            assert!(q.angle_between(made) < 2e-3, "{q} as {x}, {y}, {z}");
        }
    }

    #[test]
    fn top_level_enum_and_option_writes_traverse_in_place_preserving_opaque_siblings() {
        /// Opaque value whose `Reflect::from_value` / `with_value` refuses `Value::Opaque`.
        #[derive(Clone, Debug, PartialEq)]
        struct StrictOpaque(u32);

        impl Reflect for StrictOpaque {
            fn describe(_: &mut Types) -> Result<reflect::Type> {
                Ok(reflect::Type::Opaque)
            }

            fn to_value(&self) -> Value {
                Value::Opaque
            }

            fn from_value(_: &Value) -> Result<Self> {
                Err(Error::new(
                    codes::REFLECT_OPAQUE,
                    "cannot rebuild opaque value",
                ))
            }

            fn with_value(&self, value: &Value) -> Result<Self> {
                Self::from_value(value)
            }

            fn set_value(&mut self, value: &Value) -> Result<()> {
                match value {
                    Value::Opaque => Ok(()),
                    other => Err(reflect::not_opaque(other)),
                }
            }

            fn part(&self, _: u32) -> Option<&dyn Reflect> {
                None
            }

            fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
                None
            }

            fn digest(&self, to: &mut reflect::Digest<'_>) {
                to.word(self.0 as u64);
            }

            fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

            fn placeholder() -> Result<Self> {
                Ok(Self(0))
            }

            fn clone_reflected(&self) -> Result<Self> {
                Ok(self.clone())
            }

            fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
                *self = reflect::downcast_ref::<Self>(source)?.clone();
                Ok(())
            }
        }

        #[derive(Clone, Debug, PartialEq, crate::Reflect)]
        struct OpaqueSiblingStruct {
            score: u32,
            secret: StrictOpaque,
        }

        #[derive(Clone, Debug, PartialEq, crate::Component)]
        enum TopOpaqueEnum {
            Active {
                count: u32,
                secret: StrictOpaque,
                nested: Option<OpaqueSiblingStruct>,
            },
            Idle,
        }

        let mut world = World::default();
        let entity = world.spawn(TopOpaqueEnum::Active {
            count: 1,
            secret: StrictOpaque(77),
            nested: Some(OpaqueSiblingStruct {
                score: 10,
                secret: StrictOpaque(99),
            }),
        });

        // Writing a scalar field in a top-level enum variant with an opaque sibling succeeds in
        // place without round-tripping through `set_value` on the whole component.
        let old = world
            .set_field(entity, "TopOpaqueEnum", "Active.count", &Value::UInt(5))
            .expect("write scalar with opaque sibling");
        assert_eq!(old, Value::UInt(1));

        // Writing through an Option nested inside the top-level enum preserves its opaque sibling.
        let old_score = world
            .set_field(
                entity,
                "TopOpaqueEnum",
                "Active.nested.score",
                &Value::UInt(42),
            )
            .expect("write option-nested scalar with opaque sibling");
        assert_eq!(old_score, Value::UInt(10));

        assert_eq!(
            *world.get::<TopOpaqueEnum>(entity).expect("alive"),
            TopOpaqueEnum::Active {
                count: 5,
                secret: StrictOpaque(77),
                nested: Some(OpaqueSiblingStruct {
                    score: 42,
                    secret: StrictOpaque(99),
                }),
            }
        );

        // Top-level validated enum component runs `validate()` on unwind and rolls back on refusal.
        // `gg_renderer::Projection` is already a `Reflect` enum with `validate()`; wrap it via a
        // direct Component impl so `to.steps` starts with `Step::Variant`.
        #[derive(Clone, Debug, PartialEq)]
        struct TopProjection(gg_renderer::Projection);

        impl Reflect for TopProjection {
            fn describe(types: &mut Types) -> Result<reflect::Type> {
                types.add::<Self>(
                    std::borrow::Cow::Borrowed("TopProjection"),
                    std::borrow::Cow::Borrowed(""),
                    |types| {
                        let reflect::Type::Named(index) = gg_renderer::Projection::describe(types)?
                        else {
                            unreachable!("Projection is named");
                        };
                        Ok(types.info(index).shape.clone())
                    },
                )
            }

            fn to_value(&self) -> Value {
                self.0.to_value()
            }

            fn from_value(value: &Value) -> Result<Self> {
                gg_renderer::Projection::from_value(value).map(Self)
            }

            fn with_value(&self, value: &Value) -> Result<Self> {
                self.0.with_value(value).map(Self)
            }

            fn set_value(&mut self, value: &Value) -> Result<()> {
                self.0.set_value(value)
            }

            fn part(&self, index: u32) -> Option<&dyn Reflect> {
                self.0.part(index)
            }

            fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
                self.0.part_mut(index)
            }

            fn digest(&self, to: &mut reflect::Digest<'_>) {
                self.0.digest(to);
            }

            fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity)) {
                self.0.entities_mut(each);
            }

            fn variant_name(&self) -> Option<&'static str> {
                self.0.variant_name()
            }

            fn variant_part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
                self.0.variant_part_mut(index)
            }

            fn placeholder() -> Result<Self> {
                gg_renderer::Projection::placeholder().map(Self)
            }

            fn clone_reflected(&self) -> Result<Self> {
                self.0.clone_reflected().map(Self)
            }

            fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
                let other = reflect::downcast_ref::<Self>(source)?;
                self.0.copy_from_reflected(&other.0)
            }

            fn validate(&self) -> Result<()> {
                self.0.validate()
            }
        }
        impl Component for TopProjection {}
        impl crate::ecs::Writable for TopProjection {}

        let proj = world.spawn(TopProjection(gg_renderer::Projection::Perspective {
            fov: 1.0,
            near: 0.25,
        }));
        let err = world
            .set_field(proj, "TopProjection", "Perspective.near", &Value::F32(0.0))
            .expect_err("top-level enum validate rejects non-positive near");
        assert_eq!(err.code(), codes::CAMERA_BAD_PROJECTION.as_str(), "{err}");
        assert_eq!(
            *world.get::<TopProjection>(proj).expect("alive"),
            TopProjection(gg_renderer::Projection::Perspective {
                fov: 1.0,
                near: 0.25,
            })
        );
    }
}
