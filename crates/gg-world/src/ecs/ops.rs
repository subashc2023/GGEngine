//! Operations: authoring changes by people and agents, naming entities by ID.
//!
//! Applying an operation gives its inverse. The inverse is another operation, or, for a delete and
//! a remove, what they took out. What they took out is typed, so opaque parts come back too.
//!
//! - A delete's inverse keeps its entities' slots and IDs, so undoing it restores each handle
//!   and every reference.
//! - A create's inverse takes out only the entity it made, and keeps it the same way.
//! - A set's inverse keeps the whole typed component. Rolling back a partly refused edit then
//!   restores exactly what the world held, even what a set of the old value would refuse.
//!
//! Only the [`Log`](super::Log) holds inverses, and it releases what they keep.

mod angle;
mod aside;
#[cfg(feature = "dev")]
mod history;
#[cfg(feature = "dev")]
pub(super) use history::{
    Decoded, Handle, Handles, Restoring, SavedInverse, SavedRows, SavedText, Saving, handle,
};
mod unlinked;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::{fmt, iter, mem};

use gg_core::math::Quat;
use gg_core::{Error, Result};
use gg_diag::About;

use super::authored::{Field, Reach};
use super::measure::{self, ENTITY_BYTES, FIELD_BYTES};
use super::nodes;
#[cfg(feature = "dev")]
use super::nodes::Held;
use super::prefab::Instance;
use super::scene::{Expanding, NO_HINTS, Template};
use super::table::{AnyColumn, ComponentId, Row};
use super::{Entity, EntityId, MAX_HIERARCHY_DEPTH, Parent, World};
use crate::codes;
use crate::reflect::{self, Ident, Reflect, Step, Value};
use crate::{ModelNode, ModelRoot, Prefab, PrefabRoot};
#[doc(hidden)]
pub use angle::Angle;
use aside::{Aside, Change, Stayed};
use unlinked::Unlike;

/// An authoring change to a world by a person or an agent; a [`Log`](super::Log) applies and
/// undoes it.
///
/// It names entities by ID. Its values accept local handles or [`Value::EntityId`].
/// The log keeps live references by ID so another world can apply the same edit.
/// Inverses keep local handles so undo can restore vacated slots.
///
/// Applying one checks everything first, so a refusal changes nothing. Refusals:
///
/// - `ecs.no_entity`: an entity it changes or names by ID isn't alive.
/// - Create, add, remove: `reflect.unknown_type` for an unregistered component type;
///   `reflect.read_only` for [`Parent`] (a create's parent and a reparent give it).
/// - Create: `reflect.duplicate_component` for a component given twice; `ecs.id_taken` for an ID
///   a living entity has.
/// - Add: `reflect.has_component` for one the entity has.
/// - Create and add also fail like `set_field` on a value, and like building the component on
///   its type's [`base`](crate::Component::base). An example is `reflect.opaque` for a type
///   opaque as a whole ([`MeshDraw`](gg_renderer::MeshDraw)).
/// - Duplicate: `ecs.id_taken` for a copy's ID that a living entity has or that a delete keeps
///   for its undo; `ops.bad_copies` for copies' IDs not given one each.
/// - Remove: `reflect.missing_component`.
/// - Set: like `set_field`, except for a `PrefabRoot` (below).
/// - Reparent, in place or not: like [`World::set_parent`].
///
/// An instance of a prefab ([`PrefabRoot`]) is one edit with its root.
///
/// - Creating a root with a `PrefabRoot`, or adding or setting one, spawns the prefab's entities.
///   Undo takes them out.
/// - A remove or a set takes out the entities the instance's prefab gave and the components it gave
///   the root. Undo puts them back as they were.
/// - The scene's own entities under those stay. Each goes under the entity that has its old
///   parent's ID after the change, or else to the nearest above it, warning `ecs.prefab_left`. Undo
///   gives each the parent it had.
///
/// In a development build, a file may change between an edit and its undo. The undo then also takes
/// out what the prefab's file gave its instance since. What it puts back takes what the files of
/// its prefabs and models hold now. An undo goes ahead where a prefab no longer loads, and takes its
/// instance as it was made.
///
/// What code attached to a model's node stays as its root's [`ModelRoot`] changes or goes. It goes
/// under the node of the same ID, or else under the root, warning `ecs.node_left`. Undo gives it
/// the parent it had.
///
/// Further refusals:
///
/// - `ecs.prefab_entity`: the operation would delete, move or unlink an entity an instance's
///   prefab gives, or give, change or remove that entity's `PrefabRoot`. Also a component a
///   prefab gives that a remove would take away.
/// - The prefab's template won't load, as for a scene naming it, such as `scene.prefab_cycle`.
/// - `ecs.id_taken`: a living entity has an ID of the instance's entities. For a duplicate's
///   copy, also an ID a delete keeps.
/// - Duplicate: `ops.bad_copies` for a given ID that an instance's copy gives another of its
///   entities, mixed from its root copy's ID.
/// - Unlink: `ecs.no_prefab` for an entity without a `PrefabRoot`.
/// - Revert: an entity no instance gives, a component its prefab doesn't give it, or as a set of
///   the prefab's value.
/// - Link: `reflect.has_component` for an entity with a `PrefabRoot`; `ecs.prefab_missing` for
///   an entity or component the prefab gives that the subtree lacks under the IDs it mixes;
///   `ecs.prefab_parent` for one under another parent than the prefab's; `ecs.prefab_entity` for
///   one with a `PrefabRoot` the prefab doesn't give it.
///
/// A create, add or set can make a component's [exclusive](crate::Component::exclusive) field
/// true. It then makes the field false on every other entity with the component, and the inverse
/// restores theirs. A duplicate's copies have it false.
#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    /// Spawns an entity with `components`, as the last of `parent`'s children or a root.
    ///
    /// Each component is a type name and a whole value, built like a scene's, with opaque parts
    /// as [`Value::Opaque`]. The entity's ID is `entity`, or drawn if `None`. Applying writes a
    /// drawn ID in.
    Create {
        entity: Option<EntityId>,
        parent: Option<EntityId>,
        components: Vec<(Ident, Value)>,
    },
    /// Spawns a copy of `entity` and each descendant.
    ///
    /// - Components are copied as they are, typed, so opaque parts come too.
    /// - Exclusive fields are false.
    /// - References among the originals point to their copies, like a prefab's do.
    ///
    /// `entity`'s copy is the last of its parent's children or a root. Each descendant's copy is
    /// under its parent's copy, in the originals' order. Copies' IDs are `copies`: `entity`'s
    /// first, parents before children. They are drawn if `copies` is empty, and applying writes
    /// them in. Copies of models' nodes take no ID from `copies`. They are the nodes of their
    /// roots' copies, with IDs mixed from those. Nor do copies of what an instance among the
    /// originals gives, except `entity`'s: where code moved it above that instance's root, the
    /// first ID is the one the instance's copy gives it.
    Duplicate {
        entity: EntityId,
        copies: Vec<EntityId>,
    },
    /// Despawns `entity` and its descendants.
    Delete { entity: EntityId },
    /// Gives `entity` `component`, made from `value` like a scene's. The entity must not have it.
    Add {
        entity: EntityId,
        component: Ident,
        value: Value,
    },
    /// Takes `entity`'s `component` away.
    Remove { entity: EntityId, component: Ident },
    /// Sets the field at `path` of `entity`'s `component` to `value`, like `set_field`.
    Set {
        entity: EntityId,
        component: Ident,
        path: String,
        value: Value,
    },
    /// Makes `entity` the last of `parent`'s children, or a root, like `set_parent`.
    Reparent {
        entity: EntityId,
        parent: Option<EntityId>,
    },
    /// Like `Reparent`, keeping `entity`'s place in the world, as an editor's reparent does.
    ///
    /// The [`Log`](super::Log) sets its [`Transform`](crate::Transform) to that place in the new
    /// parent's space, as the edit's earlier operations left the two. So each world that takes
    /// the edit keeps the place its own entity has. Any shear is lost. Where there's no transform,
    /// the parent stays, or the parent is flattened to no size, it's only a reparent.
    ReparentInPlace {
        entity: EntityId,
        parent: Option<EntityId>,
    },
    /// Unlinks the instance rooted at `entity` from its prefab ([`PrefabRoot`]).
    ///
    /// It removes the root's `PrefabRoot`. The instance's entities keep their IDs and become the
    /// root's own.
    Unlink { entity: EntityId },
    /// Links `entity` to `prefab`, as it was before an unlink.
    ///
    /// It gives `entity` a `PrefabRoot` and spawns nothing. The subtree already holds the prefab's
    /// entities under the IDs the instance mixes. Each has the components the prefab gives it, as
    /// an unlink leaves them and a save as a prefab makes them.
    Link { entity: EntityId, prefab: Prefab },
    /// Sets the field at `path` of `entity`'s `component` to the prefab's value, like `set_field`.
    ///
    /// An empty path sets the whole component. On an entity an instance's prefab gives, the value
    /// comes from the outermost instance whose prefab gives it. On an instance's root that no
    /// instance gives, it comes from the root's own prefab, except for the root's own `Transform`.
    Revert {
        entity: EntityId,
        component: Ident,
        path: String,
    },
}

impl Operation {
    /// Names live references by ID before the operation leaves `world`.
    ///
    /// Returns whether a destination needs to resolve any IDs. A stale handle means no
    /// entity, even if the destination happens to have a living entity in that slot.
    #[doc(hidden)]
    pub fn identify(&mut self, world: &World) -> bool {
        let mut named = false;
        self.references(|value| {
            if let Value::Entity(handle) = *value {
                *value = world
                    .id(handle)
                    .map_or(Value::Entity(Entity::DEAD), Value::EntityId);
            }
            named |= matches!(value, Value::EntityId(_));
        });
        named
    }

    fn references(&mut self, mut visit: impl FnMut(&mut Value)) {
        fn walk(value: &mut Value, visit: &mut impl FnMut(&mut Value)) {
            match value {
                Value::Entity(_) | Value::EntityId(_) => visit(value),
                Value::Option(Some(held)) => walk(held, visit),
                Value::List(items) => items.iter_mut().for_each(|item| walk(item, visit)),
                Value::Struct(fields) | Value::Variant(_, fields) => {
                    fields.iter_mut().for_each(|(_, field)| walk(field, visit));
                }
                _ => {}
            }
        }
        match self {
            Self::Create { components, .. } => {
                for (_, value) in components {
                    walk(value, &mut visit);
                }
            }
            Self::Add { value, .. } | Self::Set { value, .. } => walk(value, &mut visit),
            _ => {}
        }
    }

    /// The entity it changes or creates, for a duplicate the copy.
    ///
    /// `None` for a create or duplicate without IDs, until applied.
    #[doc(hidden)]
    pub fn entity(&self) -> Option<EntityId> {
        match self {
            Self::Create { entity, .. } => *entity,
            Self::Duplicate { copies, .. } => copies.first().copied(),
            Self::Delete { entity }
            | Self::Add { entity, .. }
            | Self::Remove { entity, .. }
            | Self::Set { entity, .. }
            | Self::Reparent { entity, .. }
            | Self::ReparentInPlace { entity, .. }
            | Self::Unlink { entity }
            | Self::Link { entity, .. }
            | Self::Revert { entity, .. } => Some(*entity),
        }
    }

    /// `error` as its refusal, which names it.
    fn refused(&self, error: Error) -> Error {
        // A duplicate is about the entity it copies, not its copies, which aren't yet.
        let subject = match self {
            Self::Duplicate { entity, .. } => Some(*entity),
            _ => self.entity(),
        };
        let message = format!("can't {self}: {error}");
        let about = subject.map_or_else(About::default, |id| About::default().entity(id.get()));
        crate::about_too(error.with_message(message), about)
    }
}

/// The operation in words, as menus and diagnostics name it, without its values: `set
/// `Transform.scale` of 2b7e151628aed2a6`.
impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Create {
                entity: Some(entity),
                ..
            } => write!(f, "create {entity}"),
            Self::Create { entity: None, .. } => f.write_str("create an entity"),
            Self::Duplicate { entity, .. } => write!(f, "duplicate {entity}"),
            Self::Delete { entity } => write!(f, "delete {entity}"),
            Self::Add {
                entity, component, ..
            } => write!(f, "add `{component}` to {entity}"),
            Self::Remove { entity, component } => write!(f, "remove `{component}` from {entity}"),
            Self::Set {
                entity,
                component,
                path,
                ..
            } => write!(f, "set `{}` of {entity}", reflect::join(component, path)),
            Self::Reparent { entity, parent } | Self::ReparentInPlace { entity, parent } => {
                match parent {
                    Some(parent) => write!(f, "make {entity} a child of {parent}"),
                    None => write!(f, "make {entity} a root"),
                }
            }
            Self::Unlink { entity } => write!(f, "unlink {entity}"),
            Self::Link { entity, .. } => write!(f, "link {entity}"),
            Self::Revert {
                entity,
                component,
                path,
            } => write!(f, "revert `{}` of {entity}", reflect::join(component, path)),
        }
    }
}

/// What undoes an applied operation; [`World::undo`] and [`World::roll_back`] apply it.
///
/// It belongs to its world, because its values hold that world's handles and component types. A
/// world restored from a snapshot is another world, which may have reissued them.
///
/// - A delete's inverse, and an undone create's, keeps its entities' slots and IDs until applied
///   or [released](crate::WorldInternal::release).
/// - A set's inverse keeps its component until [settled](Self::settle), applied or released.
pub struct Inverse {
    /// Its world's serial.
    world: u64,
    undo: Undo,
    /// The entities whose exclusive fields were true when it was made or last applied, by
    /// component, in order.
    ///
    /// Where applying it makes another entity's field true, an entity made true since is made false
    /// ([`World::exclude_again`]).
    trues: Vec<(ComponentId, EntityId)>,
    /// What the last [`World::undo`] of it did beyond `undo`, until settled.
    turned: Option<Turned>,
    /// How what it gives back differs from what was taken, because a restart since matched that
    /// to types and assets that had changed.
    changed: Vec<String>,
}

/// What [`World::undo`] did beyond applying an inverse's `undo`.
struct Turned {
    /// Whether it wrapped the reverse in exclusive fields it made false
    /// ([`World::exclude_again`]).
    wrapped: bool,
    /// The inverse's `changed` before.
    changed: Vec<String>,
}

enum Undo {
    Apply(Operation),
    /// Applies `set`, the field's old value, checked like any set.
    ///
    /// - `kept` is the whole old component in a one-row column. A
    ///   [roll back](World::roll_back) restores it unchecked until settled.
    /// - `before` is the same, kept past settling where the old value held opaque parts the set
    ///   may have taken out (an element or variant). An undo refused for making what's opaque
    ///   restores the field from `before` ([`World::set_back_from`]).
    /// - `angle` is the angle the operation set, where that was one of a rotation's. `set` then sets
    ///   the whole rotation ([`World::turn_back`]).
    Set {
        set: Operation,
        kept: Option<Box<dyn AnyColumn>>,
        before: Option<Box<dyn AnyColumn>>,
        angle: Option<Angle>,
    },
    /// Gives `entity` back the component a remove took, in a one-row column of its own.
    Put {
        entity: EntityId,
        component: ComponentId,
        column: Box<dyn AnyColumn>,
    },
    /// Takes out the entities a create or duplicate made (IDs, root's first), keeping their
    /// slots and IDs like a delete.
    ///
    /// It does so only if the root's subtree is only them. The log undid what it gave them
    /// first, so anything else is the game's, and a delete would take that too.
    Uncreate(Vec<EntityId>),
    /// Puts back the entities a delete took, in the delete's order.
    ///
    /// That order is children before parents, each parent's first to last, root last. If
    /// `created`, it puts back instead the entities a create or duplicate made that undoing took
    /// out.
    Restore {
        taken: Vec<Taken>,
        created: bool,
        /// The instances among them ([`World::kept_instances`]); each takes its prefab file's
        /// changes made while it was out.
        #[cfg(feature = "dev")]
        instances: Vec<(EntityId, Arc<Template>)>,
    },
    /// Applies `undo`, then sets the exclusive fields `excluded` to `to`, except on an entity that
    /// `undo` took out.
    ///
    /// `to` is true to undo an operation that made them false for another entity's true, and
    /// false to redo it.
    Exclusive {
        undo: Box<Undo>,
        excluded: Vec<Excluded>,
        to: bool,
    },
    /// Takes out what instance root `entity`'s prefab gave it, and puts back what `put` keeps.
    ///
    /// - It takes out what its prefab gave it: components `given`, entities `spawned` under it, its
    ///   `PrefabRoot`, and what the prefab's file gave it since ([`World::leaving_link`]). It keeps
    ///   their slots and IDs like a delete.
    /// - It puts back what `put` keeps, which an add, set or remove of its `PrefabRoot` took out.
    /// - It gives `stayed`, what no prefab gave under those, the parents they had.
    ///
    /// Undoing it restores its prefab's entities as they were.
    Relink {
        entity: EntityId,
        put: Linked,
        /// The prefab whose instance has `given` and `spawned`, if any.
        to: Option<Prefab>,
        given: Vec<ComponentId>,
        /// The components the root had as its prefab gave it `given`. The prefab may give some of
        /// them too, now or once its file changes.
        own: Vec<ComponentId>,
        spawned: Vec<EntityId>,
        stayed: Vec<Stayed>,
    },
    /// Gives instance root `entity` back the `PrefabRoot` an unlink took (a one-row column).
    ///
    /// It is checked ([`World::can_link_back`]), because the world may have changed. A
    /// [roll back](World::roll_back) skips the check, because it finds the world as the unlink
    /// left it.
    Link {
        entity: EntityId,
        column: Box<dyn AnyColumn>,
        /// How the unlink found the instance's entities otherwise than the prefab gives them, as
        /// code had changed them. Mostly empty.
        unlike: Vec<Unlike>,
    },
    /// Applies `reparent`, which takes its entity back out of the instance rooted at `root`.
    ///
    /// Code had taken the entity out, and the reparent this undoes put it back under the instance,
    /// whose prefab gives it. Every other operation that takes such an entity out is refused. So
    /// is this one where another instance gives the entity since.
    TakeOut {
        reparent: Operation,
        root: EntityId,
    },
    /// Undoes a [`ModelRoot`] change on `entity` while restoring its vacated [`ModelNode`]
    /// subtrees `nodes` with their exact handles and IDs. It gives `stayed`, what code attached to
    /// those, the parents they had.
    Model {
        entity: EntityId,
        inner: Box<Undo>,
        nodes: Vec<Taken>,
        stayed: Vec<Stayed>,
        /// The model `nodes` are of.
        #[cfg(feature = "dev")]
        held: Option<Held>,
    },
    /// Refused (`ops.lost`), for this reason: a restart couldn't keep what it applied.
    #[cfg(feature = "dev")]
    Lost(Arc<str>),
}

impl Undo {
    /// The entities it keeps out of the world until it's applied.
    fn taken(&self) -> Box<dyn Iterator<Item = &Taken> + '_> {
        match self {
            Undo::Restore { taken, .. } => Box::new(taken.iter()),
            Undo::Relink { put, .. } => Box::new(put.taken.iter().chain(&put.nodes)),
            Undo::Model { inner, nodes, .. } => Box::new(inner.taken().chain(nodes)),
            Undo::Exclusive { undo, .. } => undo.taken(),
            Undo::Apply(_)
            | Undo::TakeOut { .. }
            | Undo::Set { .. }
            | Undo::Put { .. }
            | Undo::Uncreate(_)
            | Undo::Link { .. } => Box::new(iter::empty()),
            #[cfg(feature = "dev")]
            Undo::Lost(_) => Box::new(iter::empty()),
        }
    }
}

/// What a prefab change took out of an instance's root; [`Undo::Relink`] puts it back.
///
/// - The root's `PrefabRoot`, if any, as a one-row column.
/// - The components its prefab gave it.
/// - The entities its prefab gave under it, each top one's subtree in a delete's order.
/// - The root's [`ModelNode`] subtrees, if `row` took its `ModelRoot`, and the model they're of.
struct Linked {
    link: Option<Box<dyn AnyColumn>>,
    row: Row,
    taken: Vec<Taken>,
    nodes: Vec<Taken>,
    #[cfg(feature = "dev")]
    held: Option<Held>,
    /// Its instance and those among the entities ([`World::kept_instances`]); each takes its
    /// prefab file's changes made while it was out.
    #[cfg(feature = "dev")]
    instances: Vec<(EntityId, Arc<Template>)>,
}

/// An entity's exclusive field made false when an operation made another entity's true.
#[derive(Clone)]
struct Excluded {
    entity: EntityId,
    component: Ident,
    field: &'static str,
}

impl Excluded {
    /// It as a field a log marks.
    fn field(&self) -> Field {
        Field {
            entity: self.entity,
            component: self.component.clone(),
            path: self.field.to_owned(),
        }
    }
}

/// An entity a delete, or a create undone, took out of the world.
struct Taken {
    /// Its handle, valid again on return: its slot is kept.
    entity: Entity,
    id: EntityId,
    parent: Option<Entity>,
    /// Its components, its `Parent` among them.
    row: Row,
    /// The model it's the root of, which may change its file while it's out.
    #[cfg(feature = "dev")]
    held: Option<Held>,
}

/// The refusal (`ops.entity_out`) of a step that puts back what its edit took under `what`, or on
/// it, while a log keeps that out of the world. The log of the step keeps its edit.
fn entity_out(what: &str) -> Error {
    let message = format!("{what} is out of the world, by an edit that can still put it back");
    Error::new(codes::OPS_ENTITY_OUT, message)
}

/// The models' roots among `taken`, for [`World::refit_models`].
#[cfg(feature = "dev")]
fn held_in(taken: &[Taken]) -> Vec<(Entity, Held)> {
    let held = taken
        .iter()
        .map(|taken| Some((taken.entity, taken.held.clone()?)));
    held.flatten().collect()
}

impl World {
    /// Applies `operation` and returns its inverse.
    ///
    /// A create without an ID gets the one it drew. A refused operation changes nothing
    /// ([`Operation`]).
    pub(crate) fn apply(&mut self, operation: &mut Operation) -> Result<Inverse> {
        let _zone = gg_core::zone!();
        // A prefab's entities may come with exclusive fields true.
        let before = self
            .brings_prefab(operation)
            .then(|| self.exclusive_trues());
        let undo = self.applied(operation)?;
        // The IDs a create or duplicate made are written in, so `exclude`, the Inspector's pick,
        // and the log's and menus' names find them.
        match (&mut *operation, &undo) {
            (Operation::Create { entity, .. }, Undo::Uncreate(made)) => {
                *entity = made.first().copied()
            }
            (Operation::Duplicate { copies, .. }, Undo::Uncreate(made)) => copies.clone_from(made),
            _ => {}
        }
        let mut undo = self.exclude(operation, undo);
        if let Some(before) = before {
            self.exclude_again(&before, &[], &mut undo);
        }
        Ok(Inverse {
            world: self.serial,
            undo,
            trues: self.true_ids(),
            turned: None,
            changed: Vec::new(),
        })
    }

    /// Whether `operation` may spawn a prefab's entities: a link, or a `PrefabRoot` it creates,
    /// adds or sets.
    fn brings_prefab(&self, operation: &Operation) -> bool {
        let linked = self.component::<PrefabRoot>();
        let named = |component: &str| linked.is_some() && self.named(component).ok() == linked;
        match operation {
            Operation::Link { .. } => true,
            Operation::Create { components, .. } => components.iter().any(|(name, _)| named(name)),
            Operation::Add { component, .. } | Operation::Set { component, .. } => named(component),
            _ => false,
        }
    }

    /// Each entity whose exclusive field is true, with its component type.
    fn exclusive_trues(&self) -> HashSet<(ComponentId, Entity)> {
        let mut trues = HashSet::new();
        for (id, field) in self.components.exclusives() {
            let name = self.components.name(id);
            let holding = self.entities(Some(name)).expect("registered");
            for entity in holding {
                if let Ok(Value::Bool(true)) = self.get_field(entity, name, field) {
                    trues.insert((id, entity));
                }
            }
        }
        trues
    }

    /// The exclusive fields that are true, which an undo may make false on other entities than its
    /// own ([`exclude_again`](Self::exclude_again)).
    pub(super) fn true_fields(&self) -> impl Iterator<Item = Field> {
        self.true_ids().into_iter().map(|(id, entity)| Field {
            entity,
            component: self.components.name(id).to_owned().into(),
            path: (self.components.exclusive(id).expect("an exclusive field")).to_owned(),
        })
    }

    /// [`exclusive_trues`](Self::exclusive_trues) by ID, in order.
    fn true_ids(&self) -> Vec<(ComponentId, EntityId)> {
        let trues = self.exclusive_trues().into_iter();
        let mut ids: Vec<_> = trues
            .map(|(id, entity)| (id, self.id(entity).expect("alive")))
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Makes `component`'s exclusive field false on every entity outside `keeping` where an entity
    /// in `keeping` holds it true.
    ///
    /// Does nothing if `component` has no exclusive field. Several true among `keeping` stay true.
    pub(super) fn exclude_others_for(&mut self, component: ComponentId, keeping: &[Entity]) {
        let Some(field) = self.components.exclusive(component) else {
            return;
        };
        if self.tables_with(component).is_empty() {
            return;
        }
        let name = self.components.name(component).to_owned();
        let true_on = |world: &World, entity| {
            world
                .location(entity)
                .is_some_and(|at| world.tables[at.table as usize].has(component))
                && matches!(world.get_field(entity, &name, field), Ok(Value::Bool(true)))
        };
        if !keeping.iter().any(|&entity| true_on(self, entity)) {
            return;
        }
        let keeping: HashSet<Entity> = keeping.iter().copied().collect();
        let holding = self.entities(Some(&name)).expect("registered");
        let others: Vec<Entity> = holding
            .filter(|other| !keeping.contains(other) && true_on(self, *other))
            .collect();
        for other in others {
            let set = self.set_field(other, &name, field, &Value::Bool(false));
            set.expect("a `bool` of a component it has");
        }
    }

    /// Makes an exclusive field false on every other entity where an entity of `loaded` holds it
    /// true.
    ///
    /// `loaded` is what a load just spawned. So a scene or prefab that code loads holding a
    /// primary camera takes the view. Several true among `loaded` stay true.
    pub(super) fn exclude_others(&mut self, loaded: &[Entity]) {
        let exclusives: Vec<ComponentId> = self.components.exclusives().map(|(id, _)| id).collect();
        for component in exclusives {
            self.exclude_others_for(component, loaded);
        }
    }

    /// Makes exclusive fields false again after `undo` made one true, and returns whether it
    /// wrapped `undo`.
    ///
    /// Where what `undo` just did made an exclusive field true on an entity, like a delete undone
    /// or a link does:
    ///
    /// - It makes the field false on each other entity it was true on in `before`, unless `kept`
    ///   holds that entity.
    /// - It wraps `undo` so that its reverse makes them true again.
    ///
    /// An undo keeps true the entities that were true when its operation was applied. So it gives
    /// back several that code made true. An entity made true since, by another author or code, is
    /// made false.
    fn exclude_again(
        &mut self,
        before: &HashSet<(ComponentId, Entity)>,
        kept: &[(ComponentId, EntityId)],
        undo: &mut Undo,
    ) -> bool {
        let after = self.exclusive_trues();
        let made: HashSet<ComponentId> = (after.difference(before)).map(|&(id, _)| id).collect();
        if made.is_empty() {
            return false;
        }
        // In ID order, as peers apply alike.
        let mut others: Vec<(ComponentId, EntityId, Entity)> = (before.intersection(&after))
            .filter(|(id, _)| made.contains(id))
            .map(|&(id, entity)| (id, self.id(entity).expect("alive"), entity))
            .filter(|&(id, entity, _)| kept.binary_search(&(id, entity)).is_err())
            .collect();
        others.sort_unstable_by_key(|&(id, entity, _)| (id, entity));
        let mut excluded = Vec::new();
        for (id, _, entity) in others {
            let name = self.components.name(id).to_owned();
            let field = self.components.exclusive(id).expect("an exclusive field");
            let set = self.set_field(entity, &name, field, &Value::Bool(false));
            set.expect("a `bool` of a component it has");
            excluded.push(Excluded {
                entity: self.id(entity).expect("alive"),
                component: name.into(),
                field,
            });
        }
        if excluded.is_empty() {
            return false;
        }
        let undone = mem::replace(undo, Undo::Uncreate(Vec::new()));
        *undo = Undo::Exclusive {
            undo: Box::new(undone),
            excluded,
            to: true,
        };
        true
    }

    /// The sets that run ahead of a delete `operation` to clear fields naming deleted entities.
    ///
    /// Each set clears to `None` a field [`Component::cleared`](super::Component::cleared) names,
    /// on a surviving entity whose field names a deleted one. Each comes with the ID it named.
    /// They're ordered by entity (query order), component type (registration order), then field.
    /// There are none for other operations, or for a delete of no living entity (refused).
    pub(super) fn clears(&self, operation: &Operation) -> Vec<(Operation, EntityId)> {
        let Operation::Delete { entity } = operation else {
            return Vec::new();
        };
        let Some(root) = self.entity(*entity) else {
            return Vec::new();
        };
        let mut sets = Vec::new();
        let mut gone: Option<HashSet<Entity>> = None;
        for (id, fields) in self.components.cleared() {
            let name = self.components.name(id);
            let Ok(holding) = self.entities(Some(name)) else {
                continue;
            };
            for holder in holding {
                let gone = gone.get_or_insert_with(|| {
                    let subtree = self.subtree(root).into_iter();
                    subtree.map(|(entity, _)| entity).collect()
                });
                if gone.contains(&holder) {
                    continue;
                }
                for &field in fields {
                    let named = self.get_field(holder, name, field);
                    let Ok(Value::Option(Some(named))) = named else {
                        continue;
                    };
                    if let Value::Entity(named) = *named
                        && gone.contains(&named)
                    {
                        let set = Operation::Set {
                            entity: self.id(holder).expect("alive"),
                            component: name.to_owned().into(),
                            path: field.to_owned(),
                            value: Value::Option(None),
                        };
                        sets.push((set, self.id(named).expect("alive, to be deleted")));
                    }
                }
            }
        }
        sets
    }

    /// Applies `inverse`, undoing its operation, and leaves in its place what redoes it.
    ///
    /// A refusal changes neither the world nor `inverse`. Refusals:
    ///
    /// - `ops.other_world`: another world's inverse, such as one from before a restore.
    /// - If the inverse is an operation, the refusals of that operation. But it may put an entity
    ///   back under a model's node, where code had it.
    /// - A link (an unlink's inverse): like a link, such as `ecs.prefab_missing` for a prefab
    ///   entity gone since. One the unlink found gone or moved refuses nothing.
    /// - Taking out what a create made: `ecs.no_entity` for the entity gone since;
    ///   `ecs.has_children` for children since that the create didn't make; `ecs.prefab_entity`
    ///   for an entity that an instance gives since.
    /// - Giving or changing an instance's link: `ecs.prefab_entity` where another gives its root
    ///   since.
    /// - Giving back what a remove or delete took: `ecs.no_entity` for an entity gone since or a
    ///   root's parent gone; `reflect.has_component` for a component the entity has since;
    ///   `ecs.id_taken` for an ID a living entity has since (a scene load, say). It's
    ///   `ops.entity_out` for an entity or a parent that another inverse keeps.
    /// - Resetting another entity's exclusive field: `ecs.no_entity` for the entity gone since;
    ///   `reflect.missing_component` for the component removed since.
    pub(crate) fn undo(&mut self, inverse: &mut Inverse) -> Result<()> {
        let _zone = gg_core::zone!();
        self.check_world(inverse)?;
        let before = self.exclusive_trues();
        self.revert(&mut inverse.undo, false)?;
        let wrapped = self.exclude_again(&before, &inverse.trues, &mut inverse.undo);
        inverse.trues = self.true_ids();
        inverse.turned = Some(Turned {
            wrapped,
            changed: mem::take(&mut inverse.changed),
        });
        Ok(())
    }

    /// Like [`undo`](Self::undo), but puts a set's kept component back whole and unchecked.
    ///
    /// It is for an operation applied just before, or a set undone or redone just before, with only
    /// later ones rolled back since. It restores exactly what was there, even what a set refuses (a
    /// rotation no longer a unit) and what no tool may do (taking away what a prefab gives, where
    /// code had). It is refused only where the world has changed since. A settled set inverse sets
    /// its field back, checked, like `undo`.
    pub(crate) fn roll_back(&mut self, inverse: &mut Inverse) -> Result<()> {
        let _zone = gg_core::zone!();
        self.check_world(inverse)?;
        self.revert(&mut inverse.undo, true)?;
        inverse.trues = self.true_ids();
        Ok(())
    }

    /// Fails with `ops.other_world` if `inverse` isn't this world's.
    fn check_world(&self, inverse: &Inverse) -> Result<()> {
        if inverse.world != self.serial {
            return Err(Error::new(
                codes::OPS_OTHER_WORLD,
                "it's another world's, or from before the world was restored: what undoes an \
                 operation undoes it in the world it was applied to",
            ));
        }
        Ok(())
    }

    /// Applies `undo` and leaves its reverse in place.
    ///
    /// A refusal changes neither the world nor `undo` ([`undo`](Self::undo)). If `exact`, a set's
    /// component goes back whole ([`roll_back`](Self::roll_back)).
    fn revert(&mut self, undo: &mut Undo, exact: bool) -> Result<()> {
        self.revert_inner(undo, exact, true)
    }

    fn revert_inner(&mut self, undo: &mut Undo, exact: bool, fit_models: bool) -> Result<()> {
        if let Undo::Exclusive {
            undo: inner,
            excluded,
            to,
        } = undo
        {
            // Checked first, so a refusal changes nothing. One that `inner` keeps out of the world
            // comes back with it.
            let out: HashSet<EntityId> = inner.taken().map(|taken| taken.id).collect();
            for excluded in excluded.iter().filter(|one| !out.contains(&one.entity)) {
                self.can_reset(excluded, *to)?;
            }
            self.revert_inner(inner, exact, fit_models)?;
            for excluded in &*excluded {
                // `inner` may have taken it out, under an entity that code moved it to. A restart
                // may have changed the component of one that came back.
                if self.can_reset(excluded, *to).is_err() {
                    continue;
                }
                let entity = self.entity(excluded.entity).expect("checked alive");
                let (component, field) = (&excluded.component, excluded.field);
                let set = self.set_field(entity, component, field, &Value::Bool(*to));
                set.expect("checked: a `bool` of a component the entity has");
            }
            *to = !*to;
            return Ok(());
        }
        if let Undo::Model {
            entity,
            inner,
            nodes,
            stayed,
            #[cfg(feature = "dev")]
            held,
        } = undo
        {
            let root = self.living(*entity)?;
            let leaving = self.leaving_nodes(root);
            self.can_restore_replacing(nodes, &leaving.ids)?;
            #[cfg(feature = "dev")]
            let holds = self.held(self.model_of(root));
            // Apply the inner ModelRoot change without despawning/respawning nodes so a refusal
            // leaves the world and `nodes` untouched.
            self.revert_inner(inner, exact, false)?;
            // Vacate current ModelNode subtrees into `nodes` for redo (or for `let_go_taken` when
            // `roll_back` callers immediately `release` the inverse).
            let aside = self.set_aside(root, &leaving, stayed, Change::Model);
            let replaced = self.vacate_model_nodes(root);
            let to_restore = mem::replace(nodes, replaced);
            #[cfg(feature = "dev")]
            let mut models = held_in(&to_restore);
            self.restore(to_restore);
            *stayed = self.place_aside(root, aside, Change::Model);
            #[cfg(feature = "dev")]
            {
                models.extend(mem::replace(held, holds).map(|held| (root, held)));
                self.refit_models(models);
            }
            return Ok(());
        }
        if exact
            && let Undo::Set {
                set,
                kept: Some(kept),
                before,
                angle,
            } = undo
        {
            let Operation::Set { value: put, .. } = &*set else {
                unreachable!("a set's inverse is a set");
            };
            let put = put.clone();
            self.put_back(set, &mut **kept, fit_models)?;
            // The set now sets back what the field held, over `put`. `kept` holds that whole,
            // opaque parts too, like a set keeps it.
            let Operation::Set { value: held, .. } = &*set else {
                unreachable!("a set's inverse is a set");
            };
            *before = drops_opaque(held, &put).then(|| kept.cloned());
            if let (Some(angle), Value::Quat(left)) = (angle, put) {
                *angle = angle.reversed(left);
            }
            return Ok(());
        }
        if let Undo::Relink { .. } = undo {
            return self.relink_back(undo, exact);
        }
        let redo = match &*undo {
            Undo::Exclusive { .. } | Undo::Model { .. } | Undo::Relink { .. } => {
                unreachable!("reverted above")
            }
            #[cfg(feature = "dev")]
            Undo::Lost(why) => return Err(history::lost(why)),
            Undo::Link {
                entity,
                column,
                unlike,
            } => {
                if exact {
                    let id = self.component::<PrefabRoot>();
                    self.can_put(*entity, id.expect("a `PrefabRoot` was taken"))?;
                } else {
                    let &PrefabRoot(prefab) =
                        column.vec::<PrefabRoot>().first().expect("an unlink's");
                    self.can_link_back(*entity, prefab, unlike)?;
                }
                Undo::Apply(Operation::Unlink { entity: *entity })
            }
            Undo::Apply(operation)
            | Undo::TakeOut {
                reparent: operation,
                ..
            } if exact => self.applied_unasked(operation, fit_models)?,
            Undo::Apply(operation) => self.applied_back(operation, None, fit_models)?,
            Undo::TakeOut { reparent, root } => {
                self.applied_back(reparent, Some(*root), fit_models)?
            }
            Undo::Set {
                set,
                angle: Some(angle),
                ..
            } => self.turn_back(set, angle, fit_models)?,
            Undo::Set { set, before, .. } => match self.applied_back(set, None, fit_models) {
                Err(error) if error.code() == codes::REFLECT_OPAQUE => match before {
                    Some(before) => self.set_back_from(set, &**before, fit_models)?,
                    None => return Err(error),
                },
                applied => applied?,
            },
            Undo::Put {
                entity, component, ..
            } => {
                self.can_put(*entity, *component)?;
                let name = self.components.name(*component);
                Undo::Apply(Operation::Remove {
                    entity: *entity,
                    component: name.to_owned().into(),
                })
            }
            Undo::Uncreate(made) => {
                let root = self.can_uncreate(made)?;
                if !exact {
                    self.not_a_made_prefabs(root)?;
                }
                Undo::Restore {
                    // Found before they're taken out.
                    #[cfg(feature = "dev")]
                    instances: self.kept_instances(root),
                    taken: self.vacate_subtree(root),
                    created: true,
                }
            }
            Undo::Restore { taken, created, .. } => {
                self.can_restore(taken)?;
                let root = taken.last().expect("a delete takes its entity");
                if *created {
                    // Filled once they're back, when `made` finds them.
                    Undo::Uncreate(Vec::new())
                } else {
                    Undo::Apply(Operation::Delete { entity: root.id })
                }
            }
        };
        // Checked, so putting back what the inverse kept can't fail.
        match mem::replace(undo, redo) {
            Undo::Exclusive { .. } | Undo::Model { .. } | Undo::Relink { .. } => {
                unreachable!("reverted above")
            }
            #[cfg(feature = "dev")]
            Undo::Lost(_) => unreachable!("refused above"),
            Undo::Apply(_) | Undo::TakeOut { .. } | Undo::Set { .. } | Undo::Uncreate(_) => {}
            Undo::Put {
                entity,
                component,
                column,
            } => {
                let entity = self.entity(entity).expect("checked alive");
                let at = self.location(entity).expect("alive");
                self.give(entity, at, component, column);
                if fit_models {
                    self.fit_root(entity, component);
                }
            }
            Undo::Link { entity, column, .. } => {
                let entity = self.entity(entity).expect("checked alive");
                let at = self.location(entity).expect("alive");
                let id = self
                    .component::<PrefabRoot>()
                    .expect("a `PrefabRoot` was taken");
                self.give(entity, at, id, column);
            }
            Undo::Restore {
                taken,
                created,
                #[cfg(feature = "dev")]
                instances,
            } => {
                let root = taken.last().expect("a delete takes its entity").entity;
                let back: HashSet<EntityId> = match created {
                    true => taken.iter().map(|taken| taken.id).collect(),
                    false => HashSet::new(),
                };
                #[cfg(feature = "dev")]
                let models = held_in(&taken);
                self.restore(taken);
                #[cfg(feature = "dev")]
                {
                    self.refit_models(models);
                    self.refit_kept(&instances);
                }
                if created {
                    *undo = Undo::Uncreate(self.made(root, &back));
                }
            }
        }
        Ok(())
    }

    /// The IDs a create or duplicate made under live `root`, for its undo, once a redo has put
    /// `back` what it made.
    ///
    /// The root's ID comes first, then its subtree's. Models' nodes and instances' entities are
    /// left out, because they go with their roots. So is what the redo found in the world and an
    /// instance took in (`ecs.prefab_took`), because the create didn't make it.
    fn made(&self, root: Entity, back: &HashSet<EntityId>) -> Vec<EntityId> {
        let claims = self.claims_made(&[root]);
        let subtree = self.subtree(root).into_iter();
        let ids = subtree.map(|(entity, _)| (entity, self.id(entity).expect("alive")));
        let made = ids.filter(|&(entity, id)| {
            let own = || self.get::<ModelNode>(entity).is_none() && !claims.has(id);
            entity == root || back.contains(&id) && own()
        });
        made.map(|(_, id)| id).collect()
    }

    /// Puts back the whole component `kept` holds, and swaps `kept` for the current one.
    ///
    /// `set` is a set's inverse, and changed the component. `set` becomes the redo with the old
    /// value. The swap is exact and unchecked. A model's root gets its nodes again, like a set
    /// changing its model gives them.
    ///
    /// Fails, changing nothing, with `ecs.no_entity` for an entity gone since, and like
    /// [`get_field`](Self::get_field) for a component removed or a field gone.
    fn put_back(
        &mut self,
        set: &mut Operation,
        kept: &mut dyn AnyColumn,
        fit_models: bool,
    ) -> Result<()> {
        let Operation::Set {
            entity,
            component,
            path,
            value,
        } = set
        else {
            unreachable!("a set's inverse is a set")
        };
        let handle = self.living(*entity)?;
        let now = self.get_field(handle, component, path)?;
        let at = self.location(handle).expect("alive");
        let id = self.named(component).expect("its field was read");
        let tick = self.change_tick.now();
        let table = &mut self.tables[at.table as usize];
        let column = table.position(id).expect("its field was read");
        (table.row_mut(column, at.row as usize, tick)).swap_row(at.row as usize, kept);
        self.note_component_write(id);
        if fit_models && Some(id) == self.component::<ModelRoot>() && now != *value {
            self.fit_nodes(handle, None);
        }
        *value = now;
        Ok(())
    }

    /// The redo of `set` (a set's inverse) where [`undo`](Self::undo) was refused for making
    /// what's opaque.
    ///
    /// That happens when a set took out a list element or switched an enum variant. The field at
    /// `set`'s path is swapped back from `before`, the pre-set component, opaque parts included.
    /// The rest of the component stays as it is.
    ///
    /// Fails, changing nothing, like [`get_field`](Self::get_field), and where the field's
    /// hints now refuse its value.
    fn set_back_from(
        &mut self,
        set: &Operation,
        before: &dyn AnyColumn,
        fit_models: bool,
    ) -> Result<Undo> {
        let Operation::Set {
            entity,
            component,
            path,
            value,
        } = set
        else {
            unreachable!("a set's inverse is a set")
        };
        let handle = self.living(*entity)?;
        let now = self.get_field(handle, component, path)?;
        let id = self.named(component).expect("its field was read");
        let types = self.components.types();
        let to = reflect::resolve(types, &self.components.ty(id), path)?;
        reflect::check(types, &to.ty, &to.meta, value)?;
        let kept = self.copy_of(handle, component).expect("its field was read");
        self.swap_field(handle, id, &to.steps, &mut *before.cloned())?;
        if fit_models && Some(id) == self.component::<ModelRoot>() && now != *value {
            self.fit_nodes(handle, None);
        }
        let before = drops_opaque(value, &now).then(|| kept.cloned());
        Ok(Undo::Set {
            set: Operation::Set {
                entity: *entity,
                component: component.clone(),
                path: path.clone(),
                value: now,
            },
            kept: Some(kept),
            before,
            angle: None,
        })
    }

    /// Undoes the set of `angle`, one of a rotation's, and returns its redo.
    ///
    /// `set` sets the whole rotation back, which is right only if nothing has turned it since
    /// ([`Angle::back`]). It's refused like `set` is.
    fn turn_back(&mut self, set: &Operation, angle: &Angle, fit_models: bool) -> Result<Undo> {
        let mut set = set.clone();
        let mut left = None;
        if let Operation::Set {
            entity,
            component,
            path,
            value: Value::Quat(before),
        } = &mut set
            && let Some(entity) = self.entity(*entity)
            && let Ok(Value::Quat(now)) = self.get_field(entity, component, path)
        {
            *before = angle.back(now, *before);
            left = Some(*before);
        }
        let mut redo = self.applied_inner(&set, fit_models)?;
        if let Undo::Set { angle: redo, .. } = &mut redo {
            *redo = left.map(|left| angle.reversed(left));
        }
        Ok(redo)
    }

    /// Swaps the field at `steps` of live `entity`'s component `id` with the same field of `held`, a
    /// one-row column of its type. What's opaque goes along, which no set makes.
    ///
    /// Fails, changing nothing, where the component refuses the field or hasn't one there now.
    /// `held` has it.
    pub(super) fn swap_field(
        &mut self,
        entity: Entity,
        id: ComponentId,
        steps: &[Step],
        held: &mut dyn AnyColumn,
    ) -> Result<()> {
        let at = self.location(entity).expect("alive");
        let tick = self.change_tick.now();
        let table = &mut self.tables[at.table as usize];
        let column = table.position(id).expect("its field was read");
        let row = at.row as usize;
        let column = table.row_mut(column, row, tick);
        if steps.is_empty() {
            column.swap_row(row, held);
        } else if let Some(root) = column.row_mut(row) {
            let field = reflect::reach_mut(root, steps)?;
            let held_root = held.row_mut(0).expect("a Rust component");
            let held = reflect::reach_mut(held_root, steps).expect("where its value was read");
            let swapped = field.swap_reflected(held);
            assert!(
                swapped,
                "a field and the same field of a copy are of one type"
            );
            if let Err(err) = root.validate() {
                let field = reflect::reach_mut(root, steps).expect("field existed");
                let held = reflect::reach_mut(held_root, steps).expect("held existed");
                assert!(field.swap_reflected(held), "restoring swapped field");
                return Err(err);
            }
        } else if let Some((&Step::Part(first), rest)) = steps.split_first() {
            let field = column.part_mut(row, first).expect("its field was read");
            let field = reflect::reach_mut(field, rest)?;
            let held = held.part_mut(0, first).expect("a field of its type");
            let held = reflect::reach_mut(held, rest).expect("where its value was read");
            let swapped = field.swap_reflected(held);
            assert!(
                swapped,
                "a field and the same field of a copy are of one type"
            );
        } else {
            unreachable!("only Rust components have non-Part leading steps");
        }
        self.note_component_write(id);
        Ok(())
    }

    /// [`release`](crate::WorldInternal::release)s an inverse of world `world` holding `undo`.
    pub(super) fn release_inverse(&mut self, inverse: Inverse) {
        self.let_go_of(inverse.world, inverse.undo);
    }

    fn let_go_of(&mut self, world: u64, undo: Undo) {
        if world == self.serial {
            self.let_go(undo);
        }
    }

    /// Merges `later` into `inverse`, a set's inverse.
    ///
    /// `later` is the inverse of a later set of the same field joining its gesture. The exclusive
    /// fields `later` made false join those `inverse` names, so undoing the gesture makes them
    /// true. The rest of `later` is let go, because the first set's inverse covers it.
    pub(super) fn join(&mut self, inverse: &mut Inverse, later: Inverse) {
        inverse.join_turn(&later);
        let Inverse {
            world, undo, trues, ..
        } = later;
        // Those true at the first set too: other sets of the gesture may have made them false since,
        // and are undone before this.
        inverse.trues.extend(trues);
        inverse.trues.sort_unstable();
        inverse.trues.dedup();
        let (inner, excluded) = match undo {
            Undo::Exclusive { undo, excluded, .. } => (*undo, Some(excluded)),
            other => (other, None),
        };
        // If the first set in a gesture was a same-model no-op (plain `Undo::Set`), and a later
        // set actually changed the model (`Undo::Model`), promote `inverse` so the original
        // `ModelNode` handles stay preserved on undo.
        if let Undo::Model {
            entity,
            inner: later_inner,
            nodes,
            stayed,
            #[cfg(feature = "dev")]
            held,
        } = inner
        {
            self.let_go_of(world, *later_inner);
            let mut target = &mut inverse.undo;
            while let Undo::Exclusive { undo, .. } = target {
                target = undo;
            }
            if let Undo::Model { stayed: first, .. } = target {
                let first_had: HashSet<EntityId> = first.iter().map(|had| had.entity).collect();
                let later = stayed.into_iter();
                first.extend(later.filter(|had| !first_had.contains(&had.entity)));
                if world == self.serial {
                    self.let_go_taken(nodes);
                }
            } else {
                *target = Undo::Model {
                    entity,
                    inner: Box::new(mem::replace(target, Undo::Uncreate(Vec::new()))),
                    nodes,
                    stayed,
                    #[cfg(feature = "dev")]
                    held,
                };
            }
        } else {
            self.let_go_of(world, inner);
        }
        if let Some(excluded) = excluded {
            match &mut inverse.undo {
                Undo::Exclusive {
                    excluded: before, ..
                } => before.extend(excluded),
                first => {
                    *first = Undo::Exclusive {
                        undo: Box::new(mem::replace(first, Undo::Uncreate(Vec::new()))),
                        excluded,
                        to: true,
                    }
                }
            }
        }
    }

    fn let_go_taken(&mut self, taken: Vec<Taken>) {
        if !taken.is_empty() {
            self.author_releases = self.author_releases.wrapping_add(1);
        }
        for taken in taken {
            self.free_slot(taken.entity.index);
            self.free_id(taken.id);
            self.forget_marks(taken.id);
        }
    }

    fn let_go(&mut self, undo: Undo) {
        match undo {
            Undo::Restore { taken, .. } => self.let_go_taken(taken),
            Undo::Relink {
                put: Linked { taken, nodes, .. },
                ..
            } => {
                self.let_go_taken(taken);
                self.let_go_taken(nodes);
            }
            Undo::Model { inner, nodes, .. } => {
                self.let_go_taken(nodes);
                self.let_go(*inner);
            }
            Undo::Exclusive { undo, .. } => self.let_go(*undo),
            Undo::Apply(_)
            | Undo::TakeOut { .. }
            | Undo::Set { .. }
            | Undo::Put { .. }
            | Undo::Uncreate(_)
            | Undo::Link { .. } => {}
            #[cfg(feature = "dev")]
            Undo::Lost(_) => {}
        }
    }

    /// The inverse of applied `operation`, given `undo`, its inverse without exclusive fields.
    ///
    /// For each exclusive field the operation made true, this makes the field false on every
    /// other entity. The result sets them true again.
    fn exclude(&mut self, operation: &Operation, undo: Undo) -> Undo {
        // Each component it gave or set, with the path. A set reaches a field by the field's own
        // path or by the whole component.
        let written: Vec<(&str, &str)> = match operation {
            Operation::Create { components, .. } => {
                components.iter().map(|(name, _)| (&**name, "")).collect()
            }
            Operation::Add { component, .. } => vec![(component, "")],
            Operation::Set {
                component, path, ..
            }
            | Operation::Revert {
                component, path, ..
            } => vec![(component, path)],
            // A duplicate's copies have their exclusive fields false.
            Operation::Duplicate { .. }
            | Operation::Delete { .. }
            | Operation::Remove { .. }
            | Operation::Reparent { .. }
            | Operation::ReparentInPlace { .. }
            | Operation::Unlink { .. }
            | Operation::Link { .. } => {
                return undo;
            }
        };
        let id = operation.entity().expect("an applied create has its ID");
        let entity = self.entity(id).expect("applied: alive");
        let created = matches!(operation, Operation::Create { .. });
        let mut excluded = Vec::new();
        for (component, path) in written {
            let of = self.named(component).expect("applied: registered");
            let Some(field) = self.components.exclusive(of) else {
                continue;
            };
            let true_on = |entity| {
                let value = self.get_field(entity, component, field);
                matches!(value.expect("a field of its own"), Value::Bool(true))
            };
            if !(path.is_empty() || path == field) || !true_on(entity) {
                continue;
            }
            let others = self.entities(Some(component)).expect("registered");
            let others: Vec<Entity> = others
                .filter(|&other| other != entity && true_on(other))
                .collect();
            for other in others {
                let set = self.set_field(other, component, field, &Value::Bool(false));
                set.expect("a `bool` of a component it has");
                // What a create's prefab gave goes and comes back with its root, the field false.
                let mut above = iter::successors(Some(other), |&at| self.parent(at).ok().flatten());
                if created && above.any(|above| above == entity) {
                    continue;
                }
                excluded.push(Excluded {
                    entity: self.id(other).expect("alive"),
                    component: component.to_owned().into(),
                    field,
                });
            }
        }
        if excluded.is_empty() {
            return undo;
        }
        Undo::Exclusive {
            undo: Box::new(undo),
            excluded,
            to: true,
        }
    }

    /// Whether `excluded`'s field can be set again: its entity is alive with the component.
    fn can_reset(&self, excluded: &Excluded, to: bool) -> Result<()> {
        let Excluded {
            entity,
            component,
            field,
        } = excluded;
        let refused = |error: Error| {
            let at = reflect::join(component, field);
            let message = format!("can't set `{at}` of {entity} to {to} again: {error}");
            let about = About::default().entity(entity.get());
            let about = about.component(&**component).field(*field);
            crate::about_too(error.with_message(message), about)
        };
        let handle = self.living(*entity).map_err(refused)?;
        let at = self.location(handle).expect("alive");
        let id = self.named(component).map_err(refused)?;
        self.column(at, id, component).map_err(refused)?;
        Ok(())
    }

    fn applied(&mut self, operation: &mut Operation) -> Result<Undo> {
        if !operation.identify(self) {
            return self.applied_inner(operation, true);
        }
        // Resolve at this operation, after earlier creates and deletes in the same edit.
        let mut local = operation.clone();
        let mut missing = None;
        local.references(|value| {
            if let Value::EntityId(id) = *value
                && missing.is_none()
            {
                match self.living(id) {
                    Ok(entity) => *value = Value::Entity(entity),
                    Err(error) => missing = Some(error),
                }
            }
        });
        if let Some(error) = missing {
            let message = format!("can't {operation}: {error}");
            return Err(error.with_message(message));
        }
        self.applied_inner(&local, true)
    }

    fn applied_inner(&mut self, operation: &Operation, fit_models: bool) -> Result<Undo> {
        self.applied_as(operation, false, None, fit_models)
    }

    /// Applies `operation`, an inverse, which may do what a tool may not, to put back what code did.
    ///
    /// It may put an entity under a model's node, and move what the instance rooted at `out_of`
    /// gives.
    fn applied_back(
        &mut self,
        operation: &Operation,
        out_of: Option<EntityId>,
        fit_models: bool,
    ) -> Result<Undo> {
        self.applied_as(operation, true, out_of, fit_models)
    }

    fn applied_as(
        &mut self,
        operation: &Operation,
        back: bool,
        out_of: Option<EntityId>,
        fit_models: bool,
    ) -> Result<Undo> {
        let refused = |error: Error| operation.refused(error);
        // A model's nodes belong to the model. They change with their root and take no children but
        // code's.
        let touched = match operation {
            Operation::Create { parent, .. } => [*parent, None],
            Operation::Reparent { entity, .. } if back => [Some(*entity), None],
            Operation::Reparent { entity, parent }
            | Operation::ReparentInPlace { entity, parent } => [Some(*entity), *parent],
            Operation::Duplicate { entity, .. }
            | Operation::Delete { entity }
            | Operation::Add { entity, .. }
            | Operation::Remove { entity, .. }
            | Operation::Set { entity, .. }
            | Operation::Unlink { entity }
            | Operation::Link { entity, .. }
            | Operation::Revert { entity, .. } => [Some(*entity), None],
        };
        for touched in touched
            .into_iter()
            .flatten()
            .filter_map(|id| self.entity(id))
        {
            self.not_a_node(touched).map_err(refused)?;
        }
        // Tools change an instance's prefab's entities and components, but never take them away.
        self.prefabs_kept(operation, back, out_of)
            .map_err(refused)?;
        self.applied_unasked(operation, fit_models)
    }

    /// Applies `operation` without asking whether a tool may change what a model or a prefab gives.
    fn applied_unasked(&mut self, operation: &Operation, fit_models: bool) -> Result<Undo> {
        let refused = |error: Error| operation.refused(error);
        let linked = self.component::<PrefabRoot>();
        let link_name = linked.map(|id| self.components.name(id).to_owned());
        let links = |name: &str| link_name.as_deref() == Some(name);
        Ok(match operation {
            Operation::Create {
                entity,
                parent,
                components,
            } => {
                let template = self.created_template(components).map_err(refused)?;
                let made = self.create(*entity, *parent, components, template.as_deref());
                let id = made.map_err(refused)?;
                let made = self.entity(id).expect("made");
                // Its undo takes out its prefab's entities and model's nodes with it.
                if let Some(template) = template {
                    let ids = template.ids(id).expect("checked as it was made");
                    self.spawn_instance(made, &Instance { template, ids });
                }
                self.fit_nodes(made, None);
                Undo::Uncreate(vec![id])
            }
            Operation::Duplicate { entity, copies } => {
                Undo::Uncreate(self.duplicate(*entity, copies).map_err(refused)?)
            }
            Operation::Delete { entity } => {
                let root = self.living(*entity).map_err(refused)?;
                Undo::Restore {
                    // Found before they're taken out.
                    #[cfg(feature = "dev")]
                    instances: self.kept_instances(root),
                    taken: self.vacate_subtree(root),
                    created: false,
                }
            }
            Operation::Add {
                entity,
                component,
                value,
            } => {
                let handle = self.living(*entity).map_err(refused)?;
                let at = self.location(handle).expect("alive");
                let id = self.writable_type(component).map_err(refused)?;
                if self.tables[at.table as usize].has(id) {
                    return Err(refused(Error::new(
                        codes::REFLECT_HAS_COMPONENT,
                        format!(
                            "it has a `{component}` already, which a set of the whole of it \
                             changes"
                        ),
                    )));
                }
                let column = self.build(id, component, value).map_err(refused)?;
                if links(component) {
                    return self.relink(handle, Some(column)).map_err(refused);
                }
                if fit_models && Some(id) == self.component::<ModelRoot>() {
                    let (nodes, aside) = self.take_nodes(handle);
                    let at = self.location(handle).expect("alive");
                    self.give(handle, at, id, column);
                    self.fit_nodes(handle, None);
                    Undo::Model {
                        entity: *entity,
                        inner: Box::new(Undo::Apply(Operation::Remove {
                            entity: *entity,
                            component: component.clone(),
                        })),
                        nodes,
                        stayed: self.place_aside(handle, aside, Change::Model),
                        #[cfg(feature = "dev")]
                        held: None,
                    }
                } else {
                    self.give(handle, at, id, column);
                    if fit_models {
                        self.fit_root(handle, id);
                    }
                    Undo::Apply(Operation::Remove {
                        entity: *entity,
                        component: component.clone(),
                    })
                }
            }
            Operation::Remove { entity, component } => {
                let handle = self.living(*entity).map_err(refused)?;
                let at = self.location(handle).expect("alive");
                let id = self.writable_type(component).map_err(refused)?;
                self.column(at, id, component).map_err(refused)?;
                if links(component) {
                    return self.relink(handle, None).map_err(refused);
                }
                if fit_models && Some(id) == self.component::<ModelRoot>() {
                    #[cfg(feature = "dev")]
                    let held = self.held(self.model_of(handle));
                    let (nodes, aside) = self.take_nodes(handle);
                    let at = self.location(handle).expect("alive");
                    let column = self.take_out(handle, at, id);
                    Undo::Model {
                        entity: *entity,
                        inner: Box::new(Undo::Put {
                            entity: *entity,
                            component: id,
                            column,
                        }),
                        nodes,
                        stayed: self.place_aside(handle, aside, Change::Model),
                        #[cfg(feature = "dev")]
                        held,
                    }
                } else {
                    let column = self.take_out(handle, at, id);
                    if fit_models {
                        self.fit_root(handle, id);
                    }
                    Undo::Put {
                        entity: *entity,
                        component: id,
                        column,
                    }
                }
            }
            Operation::Set {
                entity,
                component,
                path,
                value,
            } => {
                let handle = self.living(*entity).map_err(refused)?;
                // Whole, before anything changes, for a roll back.
                let kept = self.copy_of(handle, component);
                let is_model = fit_models
                    && self
                        .component::<ModelRoot>()
                        .is_some_and(|model_id| self.components.named(component) == Some(model_id));
                let before_model = is_model.then(|| self.model_of(handle)).flatten();
                let turned = self.turned_by(handle, component, path);
                // Writes a link too. The relink below spawns its instance.
                let old = self.write_field_inner(handle, component, path, value, true, false)?;
                let (path, old, angle) = match (turned, old, value) {
                    (Some((rotation, axis, before)), Value::F32(was), &Value::F32(to)) => {
                        let left = self.get_field(handle, component, &rotation);
                        let Ok(Value::Quat(left)) = left else {
                            unreachable!("read before the set too");
                        };
                        let angle = Angle {
                            axis,
                            was,
                            to,
                            left,
                        };
                        (rotation, Value::Quat(before), Some(angle))
                    }
                    (_, old, _) => (path.clone(), old, None),
                };
                let before = drops_opaque(&old, value)
                    .then(|| kept.as_ref().map(|kept| kept.cloned()))
                    .flatten();
                let undo = Undo::Set {
                    set: Operation::Set {
                        entity: *entity,
                        component: component.clone(),
                        path,
                        value: old,
                    },
                    kept,
                    before,
                    angle,
                };
                if is_model {
                    if before_model != self.model_of(handle) {
                        let (nodes, aside) = self.take_nodes(handle);
                        self.fit_nodes(handle, None);
                        return Ok(Undo::Model {
                            entity: *entity,
                            inner: Box::new(undo),
                            nodes,
                            stayed: self.place_aside(handle, aside, Change::Model),
                            #[cfg(feature = "dev")]
                            held: self.held(before_model),
                        });
                    }
                    return Ok(undo);
                }
                let (
                    Undo::Set {
                        kept: Some(kept), ..
                    },
                    true,
                ) = (&undo, links(component))
                else {
                    return Ok(undo);
                };
                // For another prefab, the old one goes back for the relink to take out.
                let id = linked.expect("a link's");
                let set = self.copy_of(handle, component).expect("set");
                if set.value(0) == kept.value(0) {
                    return Ok(undo);
                }
                let Undo::Set {
                    kept: Some(mut kept),
                    ..
                } = undo
                else {
                    unreachable!("matched above");
                };
                self.swap_component(handle, id, &mut *kept);
                return self.relink(handle, Some(set)).map_err(refused);
            }
            Operation::Unlink { entity } => {
                let handle = self.living(*entity).map_err(refused)?;
                let at = self.location(handle).expect("alive");
                let id = linked.filter(|&id| self.tables[at.table as usize].has(id));
                let Some(id) = id else {
                    return Err(refused(Error::new(
                        codes::ECS_NO_PREFAB,
                        "it has no `PrefabRoot`: it's no instance's root",
                    )));
                };
                let instance = self.instance_made(handle, &mut Expanding::as_made());
                Undo::Link {
                    entity: *entity,
                    unlike: instance.map_or_else(Vec::new, |instance| self.unlike(&instance)),
                    column: self.take_out(handle, at, id),
                }
            }
            Operation::Link { entity, prefab } => {
                let handle = self.living(*entity).map_err(refused)?;
                self.link(handle, *prefab).map_err(refused)?;
                Undo::Apply(Operation::Unlink { entity: *entity })
            }
            Operation::Revert {
                entity,
                component,
                path,
            } => {
                let handle = self.living(*entity).map_err(refused)?;
                let value = self.prefab_value(handle, component, path);
                let value = value.map_err(refused)?;
                self.applied_inner(
                    &Operation::Set {
                        entity: *entity,
                        component: component.clone(),
                        path: path.clone(),
                        value,
                    },
                    fit_models,
                )?
            }
            Operation::Reparent { entity, parent }
            | Operation::ReparentInPlace { entity, parent } => {
                let child = self.living(*entity).map_err(refused)?;
                let parent = parent.map(|parent| self.living(parent));
                let parent = parent.transpose().map_err(refused)?;
                let old = self.set_parent(child, parent)?;
                let old = old.map(|old| self.id(old).expect("a parent is alive"));
                let reparent = Operation::Reparent {
                    entity: *entity,
                    parent: old,
                };
                // No instance had it before, or the reparent would have been refused.
                match self.claimer_made(child) {
                    Some((root, ..)) => Undo::TakeOut {
                        reparent,
                        root: self.id(root).expect("alive"),
                    },
                    None => Undo::Apply(reparent),
                }
            }
        })
    }

    /// The rotation that a set of `entity`'s `component` at `path` turns, by its path, with the
    /// axis and the rotation now, if `path` is one of a rotation's Euler angles.
    ///
    /// The set's undo puts back all of it. A rotation can read as other angles than those set, so
    /// one angle set back could leave another rotation.
    fn turned_by(&self, entity: Entity, component: &str, path: &str) -> Option<(String, u8, Quat)> {
        let (rotation, _) = path.rsplit_once('.')?;
        let ty = self.components.ty(self.components.named(component)?);
        let to = reflect::resolve(self.components.types(), &ty, path).ok()?;
        let Some(&Step::Euler(axis)) = to.steps.last() else {
            return None;
        };
        let Ok(Value::Quat(now)) = self.get_field(entity, component, rotation) else {
            return None;
        };
        Some((rotation.to_owned(), axis, now))
    }

    fn copy_of(&self, entity: Entity, name: &str) -> Option<Box<dyn AnyColumn>> {
        let at = self.location(entity)?;
        let table = &self.tables[at.table as usize];
        let column = table.position(self.components.named(name)?)?;
        Some(table.column_at(column).clone_row(at.row as usize))
    }

    /// [`fit_nodes`](Self::fit_nodes) for `entity` if `component`, given or lost, is its
    /// [`ModelRoot`].
    fn fit_root(&mut self, entity: Entity, component: ComponentId) {
        if self.component::<ModelRoot>() == Some(component) {
            self.fit_nodes(entity, None);
        }
    }

    /// Spawns an entity with `components`, like a create, and returns it.
    ///
    /// Each component is a type name and a whole value. The entity is the last of `parent`'s
    /// children or a root. No log keeps it (a script's `gg.spawn`).
    ///
    /// - A `PrefabRoot` spawns its prefab's instance under it. The root's given components replace
    ///   the prefab's.
    /// - A `ModelRoot` spawns its model's nodes.
    ///
    /// Its ID is drawn and its slot taken once nothing can refuse it, like [`World::spawn`].
    ///
    /// Fails, changing nothing, like a create: `ecs.no_entity` for a dead parent,
    /// `ecs.model_node` for a model's node parent.
    #[doc(hidden)]
    pub fn spawn_named(
        &mut self,
        parent: Option<Entity>,
        components: &[(Ident, Value)],
    ) -> Result<Entity> {
        let parent = match parent {
            Some(parent) => {
                self.locate(parent)?;
                self.not_a_node(parent)?;
                self.id(parent)
            }
            None => None,
        };
        let template = self.created_template(components)?;
        let id = self.create(None, parent, components, template.as_deref())?;
        let made = self.entity(id).expect("made");
        if let Some(template) = template {
            let ids = template.ids(id).expect("checked as it was made");
            self.spawn_instance(made, &Instance { template, ids });
        }
        self.fit_nodes(made, None);
        Ok(made)
    }

    /// An add kept by no log (a script's `gg.add`): gives `entity` `component`, built from
    /// `value` like a scene's.
    ///
    /// Fails, changing nothing, with `ecs.no_entity` for a dead `entity`, like an add, and like
    /// [`unlinked_type`](Self::unlinked_type) for its type.
    #[doc(hidden)]
    pub fn add_named(&mut self, entity: Entity, component: &str, value: &Value) -> Result<()> {
        let at = self.locate(entity)?;
        let id = self.unlinked_type(component)?;
        if self.tables[at.table as usize].has(id) {
            // A script may have declared the type's name long: it shows by its first bytes.
            return Err(Error::new(
                codes::REFLECT_HAS_COMPONENT,
                format!("it has a `{}` already", reflect::shown(component)),
            ));
        }
        let column = self.build(id, component, value)?;
        self.give(entity, at, id, column);
        Ok(())
    }

    /// A remove kept by no log (a script's `gg.remove`): takes `entity`'s `component` away.
    ///
    /// Fails, changing nothing, with `ecs.no_entity` for a dead `entity`, like a remove (such as
    /// `reflect.missing_component`), and like [`unlinked_type`](Self::unlinked_type) for its type.
    #[doc(hidden)]
    pub fn remove_named(&mut self, entity: Entity, component: &str) -> Result<()> {
        let at = self.locate(entity)?;
        let id = self.unlinked_type(component)?;
        self.column(at, id, component)?;
        drop(self.take_out(entity, at, id));
        Ok(())
    }

    /// The id of the type `name`, which a script may give and take away.
    ///
    /// The type is not [`Parent`] or [`ModelNode`] (`writable_type`). It is
    /// not [`PrefabRoot`] or [`ModelRoot`] either, because the world spawns and despawns entities
    /// under them, nor a type the engine keeps
    /// ([`Component::read_only`](super::Component::read_only)).
    ///
    /// Fails with `reflect.unknown_type` for an unknown type and `reflect.read_only` for those.
    #[doc(hidden)]
    pub fn unlinked_type(&self, name: &str) -> Result<ComponentId> {
        let id = self.writable_type(name)?;
        if Some(id) == self.component::<PrefabRoot>() {
            return Err(Error::new(
                codes::REFLECT_READ_ONLY,
                "the world keeps `PrefabRoot`, spawning its prefab's entities under the instance's \
                 root: a spawn of the prefab gives it",
            ));
        }
        if Some(id) == self.component::<ModelRoot>() {
            return Err(Error::new(
                codes::REFLECT_READ_ONLY,
                "the world spawns a `ModelRoot`'s model's nodes under it, and despawns them with \
                 it: a script gives and takes away none",
            ));
        }
        if let Some(kept) = self.components.read_only(id) {
            return Err(Error::new(codes::REFLECT_READ_ONLY, kept.given));
        }
        Ok(id)
    }

    /// Fails with `ecs.prefab_entity` if `operation` would take away what an instance's prefab
    /// gives.
    ///
    /// - Deleting, moving or unlinking its entities, except those of the instance rooted at
    ///   `out_of`, which a reparent's undo takes back out.
    /// - Adding, changing or removing a `PrefabRoot` on one. Nested instances' `PrefabRoot`s
    ///   belong to the outer prefab.
    /// - Removing a component the prefab gives an entity or the root.
    ///
    /// It fails too where an instance's prefab doesn't load, unless `back`: an inverse goes by the
    /// instance as it was made ([`instance_made`](Self::instance_made)).
    fn prefabs_kept(
        &self,
        operation: &Operation,
        back: bool,
        out_of: Option<EntityId>,
    ) -> Result<()> {
        let linked = self.component::<PrefabRoot>();
        let links = |name: &str| linked.is_some() && self.components.named(name) == linked;
        let (id, component) = match operation {
            Operation::Delete { entity }
            | Operation::Reparent { entity, .. }
            | Operation::ReparentInPlace { entity, .. }
            | Operation::Unlink { entity }
            | Operation::Link { entity, .. } => (*entity, None),
            Operation::Add {
                entity, component, ..
            }
            | Operation::Set {
                entity, component, ..
            } if links(component) => (*entity, None),
            Operation::Remove { entity, component } if links(component) => (*entity, None),
            Operation::Remove { entity, component } => (*entity, Some(component)),
            _ => return Ok(()),
        };
        // The operation itself refuses an ID no entity has.
        let Some(entity) = self.entity(id) else {
            return Ok(());
        };
        let mut expanding = match back {
            true => Expanding::as_made(),
            false => Expanding::default(),
        };
        let mut instance = |root| match back {
            true => Ok(self.instance_made(root, &mut expanding)),
            false => self.instance(root, &mut expanding),
        };
        let claimer = self.claimer_of(entity, &mut instance)?;
        let Some(component) = component else {
            return match claimer {
                Some((root, ..)) if self.id(root) != out_of => {
                    Err(self.prefabs_own(entity, root, "it"))
                }
                _ => Ok(()),
            };
        };
        let Some(of) = self.components.named(component) else {
            return Ok(());
        };
        let (root, instance, part) = match claimer {
            Some(claimed) => claimed,
            None => match instance(entity)? {
                Some(instance) => (entity, instance, 0),
                None => return Ok(()),
            },
        };
        if instance.components(self, part).contains(&of) {
            return Err(self.prefabs_own(entity, root, &format!("its `{component}`")));
        }
        Ok(())
    }

    /// The template of the prefab a create's `components` link, if they give a `PrefabRoot`.
    ///
    /// Fails like the `PrefabRoot`'s value and the template.
    fn created_template(&self, components: &[(Ident, Value)]) -> Result<Option<Arc<Template>>> {
        let Some(linked) = self.component::<PrefabRoot>() else {
            return Ok(None);
        };
        let name = self.components.name(linked);
        let Some((_, value)) = components.iter().find(|(given, _)| given == name) else {
            return Ok(None);
        };
        let PrefabRoot(prefab) = PrefabRoot::from_value(value)?;
        Expanding::default().template(self, prefab).map(Some)
    }

    /// Changes `root`'s prefab to the one `link` names, or removes it if `link` is `None`.
    ///
    /// `link` is a one-row `PrefabRoot` column. It returns the inverse.
    ///
    /// - First, takes out its `PrefabRoot`, the components its prefab gave it except `Transform`,
    ///   and the entities its prefab gave under it. It keeps slots and IDs like a delete.
    /// - Then gives it `link` and its prefab's instance ([`spawn_instance`](Self::spawn_instance)).
    /// - What the prefab didn't give under its entities stays
    ///   ([`place_aside`](Self::place_aside)).
    ///
    /// Fails, changing nothing, like the instances' templates. Also fails with `ecs.id_taken` for
    /// an ID of the new instance's entities that a living entity has (not one taken out).
    fn relink(&mut self, root: Entity, link: Option<Box<dyn AnyColumn>>) -> Result<Undo> {
        let id = self.id(root).expect("alive");
        let mut expanding = Expanding::default();
        let old = self.instance(root, &mut expanding)?;
        let new = match &link {
            Some(link) => {
                let PrefabRoot(prefab) = PrefabRoot::from_value(&link.value(0))?;
                let template = expanding.template(self, prefab)?;
                let ids = template.ids(id)?;
                Some(Instance { template, ids })
            }
            None => None,
        };
        let given = (old.as_ref()).map_or_else(Vec::new, |old| old.components(self, 0));
        let entities = old.iter().flat_map(|old| old.ids[1..].iter().copied());
        let leaving = self.leaving(root, &entities.collect(), &given);
        if let Some(new) = &new {
            let mut ids = new.ids[1..].iter();
            let taken = ids.find(|&id| self.by_id.contains_key(id) && !leaving.ids.contains(id));
            if let Some(taken) = taken {
                return Err(Error::new(
                    codes::ECS_ID_TAKEN,
                    format!(
                        "entity {taken}, which its prefab gives it, is in the world already, as \
                         an entity of its own under it"
                    ),
                ));
            }
            let root_depth = self.ancestor_depth(root.index);
            if root_depth.saturating_add(new.template.max_depth) > MAX_HIERARCHY_DEPTH {
                return Err(Error::new(
                    codes::ECS_PARENT_TOO_DEEP,
                    format!(
                        "linking its prefab would make the hierarchy deeper than \
                         {MAX_HIERARCHY_DEPTH} levels"
                    ),
                ));
            }
        }
        let aside = self.set_aside(root, &leaving, &[], Change::Prefab);
        let put = self.take_link(root, &given, &leaving.tops);
        let own = self.types_of(root);
        let (given, spawned) = match (link, new) {
            (Some(link), Some(new)) => {
                let at = self.location(root).expect("alive");
                self.give(
                    root,
                    at,
                    self.component::<PrefabRoot>().expect("linked"),
                    link,
                );
                (self.spawn_instance(root, &new), new.ids[1..].to_vec())
            }
            _ => (Vec::new(), Vec::new()),
        };
        Ok(Undo::Relink {
            entity: id,
            put,
            to: self.prefab_of(root),
            given,
            own,
            spawned,
            stayed: self.place_aside(root, aside, Change::Prefab),
        })
    }

    /// Applies `undo`, an [`Undo::Relink`], leaving its reverse in place.
    ///
    /// A refusal changes neither the world nor `undo`. Refusals:
    ///
    /// - `ecs.prefab_entity`: an instance gives the root since, whose prefab gives its link too.
    ///   Not if `exact`, a [roll back](Self::roll_back).
    /// - `ecs.no_entity`: the root is gone since, or was made again.
    /// - `ecs.id_taken`: a living entity has an ID going back since (not those taken out).
    /// - `reflect.has_component`: the root has a component going back since.
    fn relink_back(&mut self, undo: &mut Undo, exact: bool) -> Result<()> {
        let Undo::Relink { entity, .. } = &*undo else {
            unreachable!("a relink's");
        };
        let root = self.living_or_out(*entity)?;
        let (gives, leaving) = self.leaving_link(root, undo);
        let Undo::Relink {
            entity,
            put,
            to,
            given,
            own,
            spawned,
            stayed,
        } = undo
        else {
            unreachable!("a relink's");
        };
        let refused = |error: Error| {
            let message = format!("can't put entity {entity}'s prefab back: {error}");
            let about = About::default().entity(entity.get());
            crate::about_too(error.with_message(message), about)
        };
        if !exact {
            self.not_a_made_prefabs(root).map_err(refused)?;
        }
        self.can_restore_replacing(&put.taken, &leaving.ids)
            .map_err(refused)?;
        self.can_restore_replacing(&put.nodes, &leaving.ids)
            .map_err(refused)?;
        let at = self.location(root).expect("alive");
        for &(component, _) in &put.row {
            if self.tables[at.table as usize].has(component) && !gives.contains(&component) {
                let name = self.components.name(component);
                return Err(refused(Error::new(
                    codes::REFLECT_HAS_COMPONENT,
                    format!("it has a `{name}` again"),
                )));
            }
        }
        let aside = self.set_aside(root, &leaving, stayed, Change::Prefab);
        let current = self.take_link(root, &gives, &leaving.tops);
        *own = self.types_of(root);
        let Linked {
            link,
            row,
            taken,
            nodes,
            #[cfg(feature = "dev")]
            held,
            #[cfg(feature = "dev")]
            instances,
        } = mem::replace(put, current);
        let model = self.component::<ModelRoot>();
        let fits = row.iter().any(|&(component, _)| Some(component) == model);
        let node = self.component::<ModelNode>();
        let is_node = |taken: &&Taken| taken.row.iter().any(|&(of, _)| Some(of) == node);
        let parts = taken.iter().filter(|taken| !is_node(taken));
        *spawned = parts.map(|taken| taken.id).collect();
        #[cfg(feature = "dev")]
        let models = {
            let mut models = held_in(&taken);
            models.extend(held_in(&nodes));
            models.extend(held.map(|held| (root, held)));
            models
        };
        for (component, column) in row {
            let at = self.location(root).expect("alive");
            self.give(root, at, component, column);
        }
        self.restore(taken);
        if let Some(link) = link {
            let at = self.location(root).expect("alive");
            self.give(
                root,
                at,
                self.component::<PrefabRoot>().expect("linked"),
                link,
            );
        }
        if !nodes.is_empty() {
            self.restore(nodes);
        } else if fits {
            self.fit_nodes(root, None);
        }
        *stayed = self.place_aside(root, aside, Change::Prefab);
        *to = self.prefab_of(root);
        #[cfg(feature = "dev")]
        {
            self.refit_models(models);
            self.refit_kept(&instances);
        }
        // What its prefab gives it now, which undoing takes out. That is what went back, plus its
        // prefab file's changes while out.
        let link_type = self.component::<PrefabRoot>();
        *given = self.types_of(root);
        given.retain(|component| !own.contains(component) && Some(*component) != link_type);
        Ok(())
    }

    fn prefab_of(&self, entity: Entity) -> Option<Prefab> {
        self.get::<PrefabRoot>(entity)
            .map(|&PrefabRoot(prefab)| prefab)
    }

    /// The component types live `entity` has.
    fn types_of(&self, entity: Entity) -> Vec<ComponentId> {
        let at = self.location(entity).expect("alive");
        self.tables[at.table as usize].components().to_vec()
    }

    /// The IDs of the live `tops` and their descendants.
    fn subtree_ids(&self, tops: &[Entity]) -> HashSet<EntityId> {
        let subtrees = tops.iter().flat_map(|&top| self.subtree(top));
        subtrees
            .map(|(entity, _)| self.id(entity).expect("alive"))
            .collect()
    }

    /// Takes out of `root` what its prefab gave it, and returns what it took, for an
    /// [`Undo::Relink`].
    ///
    /// It takes out its `PrefabRoot`, its components of the types `given`, and `tops` (under it)
    /// with their subtrees, keeping slots and IDs like a delete. It also takes out its model's
    /// nodes if its `ModelRoot` goes.
    fn take_link(&mut self, root: Entity, given: &[ComponentId], tops: &[Entity]) -> Linked {
        // Found before they're taken out. Only the root's instance and those among what's taken.
        #[cfg(feature = "dev")]
        let mut instances = self.kept_instances(root);
        #[cfg(feature = "dev")]
        {
            let root_id = self.id(root).expect("alive");
            let leaving = self.subtree_ids(tops);
            instances.retain(|(id, _)| *id == root_id || leaving.contains(id));
        }
        #[cfg(feature = "dev")]
        let held = self.held(self.model_of(root));
        let take = |world: &mut World, component: ComponentId| {
            let at = world.location(root).expect("alive");
            let has = world.tables[at.table as usize].has(component);
            has.then(|| world.take_out(root, at, component))
        };
        let link = self.component::<PrefabRoot>().and_then(|id| take(self, id));
        let mut row = Vec::with_capacity(given.len());
        for &component in given {
            if let Some(column) = take(self, component) {
                row.push((component, column));
            }
        }
        let mut taken = Vec::new();
        for &top in tops {
            taken.extend(self.vacate_subtree(top));
        }
        let model = self.component::<ModelRoot>();
        let nodes = if row.iter().any(|&(component, _)| Some(component) == model) {
            self.vacate_model_nodes(root)
        } else {
            Vec::new()
        };
        Linked {
            link,
            row,
            taken,
            #[cfg(feature = "dev")]
            held: held.filter(|_| !nodes.is_empty()),
            nodes,
            #[cfg(feature = "dev")]
            instances,
        }
    }

    /// Swaps `entity`'s component `id` with `column`'s one row, unchecked (a roll back).
    pub(super) fn swap_component(
        &mut self,
        entity: Entity,
        id: ComponentId,
        column: &mut dyn AnyColumn,
    ) {
        let at = self.location(entity).expect("alive");
        let tick = self.change_tick.now();
        let table = &mut self.tables[at.table as usize];
        let position = table.position(id).expect("the entity has the component");
        (table.row_mut(position, at.row as usize, tick)).swap_row(at.row as usize, column);
        self.note_component_write(id);
    }

    /// Spawns a create's entity and returns its ID.
    ///
    /// If the entity links a prefab, the ID leaves free the IDs its `template` instance takes.
    fn create(
        &mut self,
        id: Option<EntityId>,
        parent: Option<EntityId>,
        components: &[(Ident, Value)],
        template: Option<&Template>,
    ) -> Result<EntityId> {
        if let Some(id) = id
            && self.by_id.contains_key(&id)
        {
            return Err(Error::new(
                codes::ECS_ID_TAKEN,
                format!("entity {id} is in the world already"),
            ));
        }
        if let (Some(id), Some(template)) = (id, template)
            && let Some(taken) = template.ids(id)?[1..]
                .iter()
                .find(|id| self.by_id.contains_key(id))
        {
            return Err(Error::new(
                codes::ECS_ID_TAKEN,
                format!(
                    "entity {taken}, which its prefab gives it, is in the world already: give it \
                     another ID"
                ),
            ));
        }
        let parent = parent.map(|parent| self.living(parent)).transpose()?;
        if let Some(parent) = parent {
            let parent_depth = self.ancestor_depth(parent.index);
            let height = template.map_or(0, |template| template.max_depth);
            if parent_depth.saturating_add(1).saturating_add(height) > MAX_HIERARCHY_DEPTH {
                let parent_name = self.name_of(parent);
                return Err(Error::new(
                    codes::ECS_PARENT_TOO_DEEP,
                    format!(
                        "entity {parent_name}'s hierarchy would be deeper than \
                         {MAX_HIERARCHY_DEPTH} levels"
                    ),
                ));
            }
        }
        let mut row = Vec::with_capacity(components.len() + 1);
        for (name, value) in components {
            let component = self.writable_type(name)?;
            if row.iter().any(|&(other, _)| other == component) {
                return Err(Error::new(
                    codes::REFLECT_DUPLICATE_COMPONENT,
                    format!("it's given `{name}` twice, but an entity has one of each component"),
                ));
            }
            row.push((component, self.build(component, name, value)?));
        }
        if let Some(parent) = parent {
            let id = self.component::<Parent>();
            let id = id.expect("every world has registered `Parent`");
            let column: Box<dyn AnyColumn> = Box::new(vec![Parent(parent)]);
            row.push((id, column));
        }
        row.sort_unstable_by_key(|&(component, _)| component);
        // Only once nothing can refuse, so a refusal draws no ID.
        let entity = self.take_slot();
        let id = match (id, template) {
            (Some(id), _) => {
                self.find_by_id(id, entity);
                id
            }
            (None, None) => self.draw_id(entity, &[]),
            // Drawn until its instance's IDs are free too, like a model's nodes' IDs.
            (None, Some(template)) => loop {
                let id = self.draw_id(entity, &[]);
                let ids = template.ids(id).ok();
                if ids.is_some_and(|ids| ids[1..].iter().all(|&id| !self.reserved(id))) {
                    break id;
                }
                self.by_id.remove(&id);
                self.stream.reseed();
            },
        };
        self.place(entity, id, row);
        if let Some(parent) = parent {
            self.append(parent.index, entity.index);
        }
        Ok(id)
    }

    /// Takes live `root` and its descendants out, keeping slots and IDs, in
    /// [`take_apart`](Self::take_apart)'s order: children before parents, root last.
    fn vacate_subtree(&mut self, root: Entity) -> Vec<Taken> {
        let mut taken = Vec::new();
        self.take_apart(root, |world, entity, parent| {
            let id = world.id(entity).expect("alive");
            #[cfg(feature = "dev")]
            let held = world.held(world.model_of(entity));
            world.going(entity, None, parent);
            let row = world.vacate(entity.index);
            taken.push(Taken {
                entity,
                id,
                parent,
                row,
                #[cfg(feature = "dev")]
                held,
            });
        });
        taken
    }

    /// Vacates every direct [`ModelNode`] child subtree of `root`, keeping slots and IDs.
    fn vacate_model_nodes(&mut self, root: Entity) -> Vec<Taken> {
        let mut taken = Vec::new();
        for node in self.model_node_children(root) {
            taken.extend(self.vacate_subtree(node));
        }
        taken
    }

    /// Vacates `root`'s model's nodes for a change of its `ModelRoot`. What code attached to them
    /// moves aside, for [`place_aside`](Self::place_aside) to place after the change.
    fn take_nodes(&mut self, root: Entity) -> (Vec<Taken>, Vec<Aside>) {
        let leaving = self.leaving_nodes(root);
        let aside = self.set_aside(root, &leaving, &[], Change::Model);
        (self.vacate_model_nodes(root), aside)
    }

    /// The root of what a create or duplicate made (`made`, root's ID first), if undo can take
    /// them out.
    ///
    /// Undo can take them out if the root is alive and its subtree is exactly them. Models' nodes
    /// and instances' entities don't count, because they go with their roots at any models and
    /// prefabs those have now.
    fn can_uncreate(&self, made: &[EntityId]) -> Result<Entity> {
        let root = self.living(made[0])?;
        let claims = self.claims_made(&[root]);
        let subtree = self.subtree(root);
        let under = subtree[1..].iter().filter(|&&(entity, _)| {
            let id = self.id(entity).expect("alive");
            self.get::<ModelNode>(entity).is_none() && !claims.has(id)
        });
        let under: Vec<Entity> = under.map(|&(entity, _)| entity).collect();
        let mut ours = made[1..].to_vec();
        ours.sort_unstable();
        let theirs = under.iter().map(|&entity| self.id(entity).expect("alive"));
        if let Some(other) = theirs.clone().find(|id| ours.binary_search(id).is_err()) {
            let child = self.living(other).and_then(|other| self.parent(other));
            let place = if child.is_ok_and(|parent| parent == Some(root)) {
                "its child"
            } else {
                "under it"
            };
            return Err(Error::new(
                codes::ECS_HAS_CHILDREN,
                format!(
                    "entity {other} is {place}, which wasn't made with it: an undo takes only what \
                     was made"
                ),
            ));
        }
        if under.len() != ours.len() {
            let mut found: Vec<EntityId> = theirs.collect();
            found.sort_unstable();
            let gone = ours.iter().find(|id| found.binary_search(id).is_err());
            let gone = gone.expect("fewer under it, all of them made");
            return Err(Error::new(
                codes::ECS_NO_ENTITY,
                format!("entity {gone}, which it made, isn't under it any more"),
            ));
        }
        Ok(root)
    }

    /// Copies `entity`'s subtree ([`Operation::Duplicate`]) under `ids` (drawn if empty) and
    /// returns the copies' IDs, `entity`'s first, omitting the others that take none of `ids`.
    fn duplicate(&mut self, entity: EntityId, ids: &[EntityId]) -> Result<Vec<EntityId>> {
        let root = self.living(entity)?;
        let originals = self.subtree(root);
        let is_node: Vec<bool> = (originals.iter())
            .map(|&(original, _)| self.get::<ModelNode>(original).is_some())
            .collect();
        // Originals an instance in the subtree gives, by instance and part. The instance's copy
        // gives their copies, with IDs mixed from the copy's root's.
        let claims = self.claims(&[root], &mut Expanding::default())?;
        let claimed: Vec<Option<(usize, usize)>> = (originals.iter())
            .map(|&(original, _)| claims.of(self.id(original).expect("alive")))
            .collect();
        let mixes: Vec<bool> = (is_node.iter().zip(&claimed))
            .map(|(&node, claimed)| node || claimed.is_some())
            .collect();
        let at_of: HashMap<Entity, usize> = (originals.iter().enumerate())
            .map(|(at, &(original, _))| (original, at))
            .collect();
        let root_at: Vec<usize> = (claims.instances.iter()).map(|(of, _)| at_of[of]).collect();
        // The instance each original is the root of, if any.
        let mut instance_at: Vec<Option<usize>> = vec![None; originals.len()];
        for (instance, &at) in root_at.iter().enumerate() {
            instance_at[at] = Some(instance);
        }
        // The copies `ids` are for: `entity`'s, even where an instance under it gives it, and those
        // whose IDs nothing mixes.
        let names: Vec<bool> = (mixes.iter().enumerate())
            .map(|(at, &mixed)| at == 0 || !mixed)
            .collect();
        let given_ids: HashSet<EntityId> =
            ids.iter().skip(usize::from(mixes[0])).copied().collect();
        let mut copied_ids: Vec<Option<Vec<EntityId>>> = vec![None; claims.instances.len()];
        let named = names.iter().filter(|&&named| named).count();
        if !ids.is_empty() {
            if ids.len() != named {
                return Err(Error::new(
                    codes::OPS_BAD_COPIES,
                    format!(
                        "it's given {} IDs for {named} copies, one for the entity and one for each \
                         of its descendants but its models' nodes and the entities its \
                         instances' prefabs give",
                        ids.len(),
                    ),
                ));
            }
            let mut seen = HashSet::with_capacity(ids.len());
            for id in ids {
                if self.reserved(*id) {
                    return Err(Error::new(
                        codes::ECS_ID_TAKEN,
                        format!("entity {id} is in the world already, or a delete keeps its ID"),
                    ));
                }
                if !seen.insert(*id) {
                    return Err(Error::new(
                        codes::OPS_BAD_COPIES,
                        format!("it's given ID {id} twice, but each copy has its own"),
                    ));
                }
            }
            // Checks the IDs each instance's copy gives its entities, mixed from its root copy's.
            // None may be given to another copy, and all must be free.
            let mut given = ids.iter();
            let given: Vec<Option<EntityId>> = (names.iter())
                .map(|&named| named.then(|| *given.next().expect("one for each")))
                .collect();
            for (instance, &at) in root_at.iter().enumerate() {
                let Some(copy_root) = given[at] else {
                    continue;
                };
                let template = &claims.instances[instance].1.template;
                for &id in &template.ids(copy_root)?[1..] {
                    if given_ids.contains(&id) {
                        return Err(Error::new(
                            codes::OPS_BAD_COPIES,
                            format!(
                                "it's given ID {id}, which the copy of the instance whose root is \
                                 entity {} gives an entity of its prefab, as its ID {copy_root} \
                                 mixes",
                                self.name_of(originals[at].0)
                            ),
                        ));
                    }
                    if self.reserved(id) {
                        return Err(Error::new(
                            codes::ECS_ID_TAKEN,
                            format!(
                                "entity {id}, which the copy of the instance whose root is entity \
                                 {} gives an entity of its prefab, as its ID {copy_root} mixes, is \
                                 in the world already, or a delete keeps its ID: give the copy \
                                 another ID",
                                self.name_of(originals[at].0)
                            ),
                        ));
                    }
                }
            }
            if let Some((instance, part)) = claimed[0]
                && let Some(copy_root) = given[root_at[instance]]
                && let Some(&mixed) = claims.instances[instance]
                    .1
                    .template
                    .ids(copy_root)?
                    .get(part)
                && mixed != ids[0]
            {
                return Err(Error::new(
                    codes::OPS_BAD_COPIES,
                    format!(
                        "it's given ID {} for the entity's copy, but its instance's copy gives it \
                         {mixed}, as the ID {copy_root} of that copy's root mixes",
                        ids[0],
                    ),
                ));
            }
        }
        let parent_id = self.component::<Parent>();
        let parent_id = parent_id.expect("every world has registered `Parent`");
        // Each original's components, copied before anything changes. Its `Parent` is left out,
        // because its copy has its own.
        let rows: Vec<Row> = originals
            .iter()
            .map(|&(original, _)| {
                let at = self.location(original).expect("alive");
                let table = &self.tables[at.table as usize];
                let columns = table.components().iter().zip(table.columns());
                let columns = columns.filter(|&(&component, _)| component != parent_id);
                let copied = columns
                    .map(|(&component, column)| (component, column.clone_row(at.row as usize)));
                copied.collect()
            })
            .collect();
        let root_parent = self.parent(root).expect("alive");
        let copies: Vec<Entity> = originals.iter().map(|_| self.take_slot()).collect();
        // The IDs given or drawn come first, because code may have moved an entity an instance
        // gives above the instance's root, whose copy's ID mixes its own.
        let mut copy_ids: Vec<Option<EntityId>> = vec![None; originals.len()];
        let mut given = ids.iter().copied();
        let known = |&at: &usize| !mixes[at] || (at == 0 && !ids.is_empty());
        for at in (0..originals.len()).filter(known) {
            let instance = instance_at[at].map(|instance| &claims.instances[instance].1);
            copy_ids[at] = Some(match given.next() {
                Some(id) => {
                    self.find_by_id(id, copies[at]);
                    id
                }
                None => self.draw_copys_id(copies[at], ids, instance),
            });
        }
        for (at, (mut row, &(_, under))) in rows.into_iter().zip(&originals).enumerate() {
            let parent = under.map_or(root_parent, |under| Some(copies[under]));
            if let Some(parent) = parent {
                let column: Box<dyn AnyColumn> = Box::new(vec![Parent(parent)]);
                row.push((parent_id, column));
                row.sort_unstable_by_key(|&(component, _)| component);
            }
            // A node's copy is its root copy's node, with an ID mixed from the root's. The ID is
            // drawn if the mixed one is taken or given, because a given ID goes only to the copy
            // it's for.
            let part = self
                .get::<ModelNode>(originals[at].0)
                .map(|&ModelNode(part)| part);
            let mixed = part.and_then(|part| {
                let mut up = under;
                while let Some(above) = up {
                    if self.get::<ModelRoot>(originals[above].0).is_some() {
                        let id = nodes::node_id(copy_ids[above]?, part as usize);
                        return id.filter(|&id| !self.reserved(id) && !given_ids.contains(&id));
                    }
                    up = originals[above].1;
                }
                None
            });
            // An instance entity's copy has an ID mixed from its root copy's. The checks above or
            // the root copy's draw made it free. It's drawn only if another copy took it by chance.
            let linked = claimed[at].and_then(|(instance, part)| {
                let copy_root = copy_ids[root_at[instance]]?;
                let template = &claims.instances[instance].1.template;
                let copied = copied_ids[instance]
                    .get_or_insert_with(|| template.ids(copy_root).unwrap_or_default());
                let id = copied.get(part).copied();
                id.filter(|&id| !self.reserved(id) && !given_ids.contains(&id))
            });
            let copy = copies[at];
            let id = match (copy_ids[at], if is_node[at] { mixed } else { linked }) {
                (Some(id), _) => id,
                (None, Some(id)) => {
                    self.find_by_id(id, copy);
                    id
                }
                (None, None) => {
                    let instance = instance_at[at].map(|instance| &claims.instances[instance].1);
                    self.draw_copys_id(copy, ids, instance)
                }
            };
            copy_ids[at] = Some(id);
            self.place(copy, id, row);
            if let Some(parent) = parent {
                self.append(parent.index, copy.index);
            }
        }
        // References among the originals now point to their copies. This is done typed, so the
        // rest stays as copied even where a set would refuse it. Exclusive fields are made false.
        let mut retarget = |entity: &mut Entity| {
            if let Some(&at) = at_of.get(entity) {
                *entity = copies[at];
            }
        };
        for &copy in &copies {
            let at = self.location(copy).expect("alive");
            let (row, tick) = (at.row as usize, self.change_tick.now());
            let table = &mut self.tables[at.table as usize];
            let writes = &mut self.component_writes;
            for position in 0..table.components().len() {
                let comp = table.components()[position];
                if comp != parent_id {
                    (table.row_mut(position, row, tick)).entities_mut(row, &mut retarget);
                    super::bump_write(writes, comp);
                }
            }
            let components = self.tables[at.table as usize].components().to_vec();
            for component in components.into_iter().filter(|&id| id != parent_id) {
                let name = self.components.name(component).to_owned();
                if let Some(field) = self.components.exclusive(component) {
                    let set = self.set_field(copy, &name, field, &Value::Bool(false));
                    set.expect("an exclusive field is a `bool` of a component it has");
                }
            }
        }
        let named = copy_ids.into_iter().zip(names);
        Ok(named
            .filter_map(|(id, named)| id.filter(|_| named))
            .collect())
    }

    /// Draws the ID of a duplicate's `copy`, none of `given`.
    ///
    /// For the root of a copy of `instance`, it's drawn until the IDs it mixes are free, like a
    /// create's.
    fn draw_copys_id(
        &mut self,
        copy: Entity,
        given: &[EntityId],
        instance: Option<&Instance>,
    ) -> EntityId {
        loop {
            let id = self.draw_id(copy, given);
            let free = instance.is_none_or(|instance| {
                let mixed = instance.template.ids(id);
                mixed.is_ok_and(|mixed| mixed[1..].iter().all(|&id| !self.reserved(id)))
            });
            if free {
                return id;
            }
            self.by_id.remove(&id);
            self.stream.reseed();
        }
    }

    /// Whether the component a remove took, `component`, can go back on `entity`.
    fn can_put(&self, entity: EntityId, component: ComponentId) -> Result<()> {
        let name = self.components.name(component);
        let refused = |error: Error| {
            let message = format!("can't give {entity} its `{name}` back: {error}");
            let about = About::default().entity(entity.get()).component(name);
            crate::about_too(error.with_message(message), about)
        };
        let handle = self.living_or_out(entity).map_err(refused)?;
        let at = self.location(handle).expect("alive");
        if self.tables[at.table as usize].has(component) {
            return Err(refused(Error::new(
                codes::REFLECT_HAS_COMPONENT,
                format!("it has a `{name}` again"),
            )));
        }
        Ok(())
    }

    /// Whether the entities a delete took, `taken`, can come back.
    fn can_restore(&self, taken: &[Taken]) -> Result<()> {
        self.can_restore_replacing(taken, &HashSet::new())
    }

    /// Whether vacated entities `taken` (possibly multiple disjoint subtrees) can be restored while
    /// living entities with IDs in `replacing` are about to be vacated.
    fn can_restore_replacing(&self, taken: &[Taken], replacing: &HashSet<EntityId>) -> Result<()> {
        if taken.is_empty() {
            return Ok(());
        }
        let anchor = taken.last().expect("non-empty").id;
        let refused = |error: Error| {
            let message = format!("can't put entity {anchor} back: {error}");
            let about = About::default().entity(anchor.get());
            crate::about_too(error.with_message(message), about)
        };
        let mut in_taken: HashSet<Entity> = HashSet::with_capacity(taken.len());
        for item in taken {
            let meta = &self.meta[item.entity.index as usize];
            assert!(
                meta.location.is_none()
                    && meta.generation == item.entity.generation
                    && self.kept.contains_key(&item.id),
                "a slot a delete vacated is freed, and its ID let go, only with its inverse"
            );
            if self.by_id.contains_key(&item.id) && !replacing.contains(&item.id) {
                return Err(refused(Error::new(
                    codes::ECS_ID_TAKEN,
                    format!("entity {} is in the world again", item.id),
                )));
            }
            in_taken.insert(item.entity);
        }
        // `vacate_subtree` records children before parents, so reverse order visits parents first.
        let mut depths: HashMap<Entity, u32> = HashMap::with_capacity(taken.len());
        for item in taken.iter().rev() {
            let depth = match item.parent {
                None => 0,
                Some(parent) if in_taken.contains(&parent) => depths
                    .get(&parent)
                    .copied()
                    .expect("parent visited before child")
                    .saturating_add(1),
                Some(parent) => {
                    if !self.contains(parent) {
                        // A slot freed has another generation. One that a log keeps doesn't.
                        let slot = self.meta.get(parent.index as usize);
                        return Err(refused(
                            match slot.is_some_and(|slot| slot.generation == parent.generation) {
                                true => entity_out("its parent"),
                                false => Error::new(
                                    codes::ECS_NO_ENTITY,
                                    format!("its parent {parent} isn't in the world"),
                                ),
                            },
                        ));
                    }
                    self.ancestor_depth(parent.index).saturating_add(1)
                }
            };
            if depth > MAX_HIERARCHY_DEPTH {
                return Err(refused(Error::new(
                    codes::ECS_PARENT_TOO_DEEP,
                    format!(
                        "restoring it under its parent would make the hierarchy deeper than \
                         {MAX_HIERARCHY_DEPTH} levels"
                    ),
                )));
            }
            depths.insert(item.entity, depth);
        }
        Ok(())
    }

    /// Puts `taken` back, each in its slot under its handle and ID.
    fn restore(&mut self, taken: Vec<Taken>) {
        if taken.is_empty() {
            return;
        }
        let mut links = Vec::with_capacity(taken.len());
        for Taken {
            entity,
            id,
            parent,
            row,
            ..
        } in taken
        {
            self.free_id(id);
            self.find_by_id(id, entity);
            self.place(entity, id, row);
            if let Some(parent) = parent {
                links.push((parent.index, entity.index));
            }
        }
        // Linked in the order the delete took them. Each parent's children are as they were, and
        // the root is the last of its parent's.
        for (parent, child) in links {
            self.append(parent, child);
        }
        // A value naming a put-back entity names a living one again, but with no mark, because
        // nothing touched its column. A row's text, `Dead` while out, is its ID again. So every
        // row is marked, like a rewind does, for what skips tables unmarked since, like a server's
        // states.
        let tick = self.change_tick.now();
        for table in &mut self.tables {
            table.mark_all(tick);
        }
    }

    /// The living entity whose ID is `id`.
    fn living(&self, id: EntityId) -> Result<Entity> {
        self.entity(id).ok_or_else(|| {
            let message = format!("no entity has ID {id}");
            Error::new(codes::ECS_NO_ENTITY, message).with_about(About::default().entity(id.get()))
        })
    }

    /// [`living`](Self::living), for an inverse that puts back there what its operation took.
    ///
    /// Fails with `ops.entity_out` where a log keeps the entity.
    fn living_or_out(&self, id: EntityId) -> Result<Entity> {
        self.living(id).map_err(|error| match self.keeps_id(id) {
            true => entity_out(&format!("entity {id}")),
            false => error,
        })
    }

    /// The id of the component type named `name`, which isn't [`Parent`] or [`ModelNode`].
    fn writable_type(&self, name: &str) -> Result<ComponentId> {
        let id = self.named(name)?;
        if Some(id) == self.component::<Parent>() {
            return Err(Error::new(
                codes::REFLECT_READ_ONLY,
                "the world keeps `Parent`, so that the hierarchy stays whole: a create's parent \
                 and a reparent give it",
            ));
        }
        if Some(id) == self.component::<ModelNode>() {
            return Err(Error::new(
                codes::REFLECT_READ_ONLY,
                "the world keeps `ModelNode`, which a model's nodes have as it spawns them under \
                 the model's root: a `ModelRoot` gives them",
            ));
        }
        Ok(id)
    }

    /// Component `id`, of the type named `name`, made from `value` in a one-row column.
    ///
    /// It is made like a scene's, and checked like `set_field` checks a value.
    pub(super) fn build(
        &self,
        id: ComponentId,
        name: &str,
        value: &Value,
    ) -> Result<Box<dyn AnyColumn>> {
        let at = |error: Error| {
            let (inner, what) = reflect::located(&error);
            let message = format!("at `{}`: {what}", reflect::join(name, &inner));
            error.with_message(message)
        };
        let ty = self.components.ty(id);
        reflect::check(self.components.types(), &ty, &NO_HINTS, value).map_err(at)?;
        let mut column = self.components.new_column(id);
        column.push_value(value).map_err(at)?;
        Ok(column)
    }
}

impl World {
    /// What applying `inverse` takes away beyond the fields its log marked.
    ///
    /// Another author may have set what it takes away since. It is either:
    ///
    /// - a component an add's undo removes, or
    /// - the entities a create's undo or a delete's redo takes out, with their subtrees and what
    ///   instances give, or
    /// - the entities a prefab change's undo takes out, and the root's components, or
    /// - the parents that the undo of a prefab's or a model's change sets.
    ///
    /// Nothing for the rest, and for another world's inverse.
    pub(super) fn reach<'a>(&'a self, inverse: &'a Inverse) -> Vec<Reach<'a>> {
        if inverse.world != self.serial {
            return Vec::new();
        }
        let sorted = |ids: HashSet<EntityId>| {
            let mut entities: Vec<EntityId> = ids.into_iter().collect();
            entities.sort_unstable();
            Reach::Entities(entities)
        };
        let mut reaches = Vec::new();
        let mut undo = &inverse.undo;
        loop {
            undo = match undo {
                Undo::Exclusive { undo, .. } => undo,
                Undo::Model {
                    entity,
                    inner,
                    nodes,
                    stayed,
                    ..
                } => {
                    if let Some(root) = self.entity(*entity) {
                        let moves = self.moves(&self.leaving_nodes(root), nodes.iter(), stayed);
                        reaches.push(Reach::Parents(moves));
                    }
                    inner
                }
                _ => break,
            };
        }
        match undo {
            Undo::Apply(Operation::Remove { entity, component }) => {
                reaches.push(Reach::Component(*entity, component));
            }
            Undo::Apply(Operation::Delete { entity }) => {
                let top: Vec<Entity> = self.entity(*entity).into_iter().collect();
                reaches.push(sorted(self.subtree_ids(&top)));
            }
            Undo::Uncreate(made) => {
                reaches.push(Reach::Entities(made.clone()));
                if let Some(root) = self.entity(made[0]) {
                    let instances = self.claims_made(&[root]).instances;
                    let given = instances.iter().flat_map(|(_, given)| &given.ids[1..]);
                    reaches.push(Reach::Given(given.copied().collect()));
                }
            }
            Undo::Relink {
                entity,
                put,
                stayed,
                ..
            } => {
                let Some(root) = self.entity(*entity) else {
                    return reaches;
                };
                let (gives, leaving) = self.leaving_link(root, undo);
                let back = put.taken.iter().chain(&put.nodes);
                reaches.push(Reach::Parents(self.moves(&leaving, back, stayed)));
                reaches.push(sorted(leaving.ids));
                for component in gives {
                    let name = self.components.name(component);
                    reaches.push(Reach::Component(*entity, name));
                }
            }
            _ => {}
        }
        reaches
    }
}

/// The field an operation sets. Adding a component sets the whole of it, and so does what gives an
/// instance's link or takes it.
pub(super) fn field_of(operation: &Operation) -> Option<Field> {
    match operation {
        Operation::Set {
            entity,
            component,
            path,
            ..
        }
        | Operation::Revert {
            entity,
            component,
            path,
        } => Some(Field {
            entity: *entity,
            component: component.clone(),
            path: Field::path(path),
        }),
        Operation::Add {
            entity, component, ..
        } => Some(Field {
            entity: *entity,
            component: component.clone(),
            path: String::new(),
        }),
        Operation::Reparent { entity, .. } | Operation::ReparentInPlace { entity, .. } => {
            Some(Field {
                entity: *entity,
                component: "Parent".into(),
                path: String::new(),
            })
        }
        Operation::Remove { entity, component } if *component == *"PrefabRoot" => Some(Field {
            entity: *entity,
            component: component.clone(),
            path: String::new(),
        }),
        Operation::Unlink { entity } | Operation::Link { entity, .. } => Some(Field {
            entity: *entity,
            component: "PrefabRoot".into(),
            path: String::new(),
        }),
        _ => None,
    }
}

impl Inverse {
    /// Whether it's of `world`, whose serial it holds.
    pub(super) fn of(&self, world: &World) -> bool {
        self.world == world.serial
    }

    /// The exclusive fields it sets on other entities as it applies, in each of its
    /// [`Undo::Exclusive`]s.
    ///
    /// They are those its operation made false, or that its undo or redo made false.
    pub(super) fn excluded(&self) -> Vec<Field> {
        let mut fields = Vec::new();
        let mut undo = &self.undo;
        while let Undo::Exclusive {
            undo: inner,
            excluded,
            ..
        } = undo
        {
            fields.extend(excluded.iter().map(Excluded::field));
            undo = inner;
        }
        fields
    }

    /// The set that applying it makes, if it does nothing else.
    pub(super) fn set(&self) -> Option<&Operation> {
        match &self.undo {
            Undo::Set { set, .. } => Some(set),
            _ => None,
        }
    }

    /// The field that `operation`, which it reverses, sets, if it sets one.
    ///
    /// A set of one of a rotation's angles sets all of the rotation, as its undo may.
    pub(super) fn field(&self, operation: &Operation) -> Option<Field> {
        match self.innermost() {
            Undo::Set { set, .. } => field_of(set),
            _ => field_of(operation),
        }
    }

    /// The entities it keeps out of the world until it's applied.
    pub(super) fn kept_out(&self) -> impl Iterator<Item = (Entity, EntityId)> + '_ {
        self.undo.taken().map(|taken| (taken.entity, taken.id))
    }

    /// The parents that it puts entities back under.
    pub(super) fn goes_under(&self) -> impl Iterator<Item = Entity> + '_ {
        self.undo.taken().filter_map(|taken| taken.parent)
    }

    /// The entity that it puts components back on.
    pub(super) fn goes_on(&self) -> Option<EntityId> {
        match self.innermost() {
            Undo::Put { entity, .. } | Undo::Link { entity, .. } | Undo::Relink { entity, .. } => {
                Some(*entity)
            }
            _ => None,
        }
    }

    /// Whether undoing this set also undoes a later set of the same field or of a part of it, whose
    /// inverse is `later`.
    ///
    /// It doesn't where each took something else out: an instance's entities as each relinks it,
    /// or something opaque that only `later` keeps. Nor where each set another of a rotation's
    /// angles, because either may have to go back without the other.
    pub(super) fn covers(&self, later: &Inverse) -> bool {
        let axis = |inverse: &Inverse| match inverse.innermost() {
            Undo::Set { angle, .. } => angle.map(|angle| angle.axis),
            _ => None,
        };
        let turns = axis(self).is_none_or(|ours| axis(later).is_none_or(|theirs| ours == theirs));
        !later.relinks() && (self.keeps_before() || !later.keeps_before()) && turns
    }

    /// Takes the turn of `later`, a set that joins this one's gesture, into this one's undo.
    fn join_turn(&mut self, later: &Inverse) {
        let (
            Undo::Set {
                set:
                    Operation::Set {
                        value: Value::Quat(before),
                        ..
                    },
                angle: ours,
                ..
            },
            Undo::Set {
                set:
                    Operation::Set {
                        value: Value::Quat(found),
                        ..
                    },
                angle: theirs,
                ..
            },
        ) = (&mut self.undo, &later.undo)
        else {
            return;
        };
        let Some(angle) = ours else {
            return;
        };
        // What turned it between the two stays.
        *before = angle.back(*found, *before);
        match theirs {
            Some(theirs) => angle.join(theirs),
            // A set of the whole rotation, whose undo puts back all of it.
            None => *ours = None,
        }
    }

    /// Whether a set's inverse keeps the component as it was before, for its undo.
    pub(super) fn keeps_before(&self) -> bool {
        match self.innermost() {
            Undo::Set { before, .. } => before.is_some(),
            _ => false,
        }
    }

    /// Whether it puts an instance's prefab back, with the entities that gave.
    pub(super) fn relinks(&self) -> bool {
        matches!(self.innermost(), Undo::Relink { .. })
    }

    /// Its undo without the exclusive fields and models' nodes round it.
    fn innermost(&self) -> &Undo {
        let mut undo = &self.undo;
        while let Undo::Exclusive { undo: inner, .. } | Undo::Model { inner, .. } = undo {
            undo = inner;
        }
        undo
    }

    /// The exclusive fields its last [`World::undo`] made false on other entities, where they
    /// were true then.
    ///
    /// Read it right after that undo, because anything else that turns it leaves this stale.
    pub(super) fn excluded_again(&self) -> Vec<Field> {
        let wrapped = self.turned.as_ref().is_some_and(|turned| turned.wrapped);
        match &self.undo {
            Undo::Exclusive { excluded, .. } if wrapped => {
                excluded.iter().map(Excluded::field).collect()
            }
            _ => Vec::new(),
        }
    }

    /// What its last [`World::undo`] gave back otherwise than it was taken. Settling forgets it.
    pub(super) fn changed(&self) -> &[String] {
        self.turned.as_ref().map_or(&[], |turned| &turned.changed)
    }

    /// The entity it links to its prefab again, and that prefab, if it reverses an unlink.
    #[cfg(feature = "dev")]
    pub(super) fn unlinked(&self) -> Option<(EntityId, Prefab)> {
        fn unlinked(undo: &Undo) -> Option<(EntityId, Prefab)> {
            match undo {
                Undo::Exclusive { undo, .. } => unlinked(undo),
                Undo::Link { entity, column, .. } => {
                    let link = column.vec::<PrefabRoot>().first()?;
                    Some((*entity, link.0))
                }
                _ => None,
            }
        }
        unlinked(&self.undo)
    }

    /// The entity whose link it puts back, and the prefab linked, if it reverses an undo or redo
    /// of a link change that took the link out.
    #[cfg(feature = "dev")]
    pub(super) fn relinked(&self) -> Option<(EntityId, Prefab)> {
        let Undo::Relink { entity, put, .. } = self.innermost() else {
            return None;
        };
        let link = put.link.as_ref()?.vec::<PrefabRoot>().first()?;
        Some((*entity, link.0))
    }

    /// Lets go of what only a [roll back](World::roll_back) reads, once nothing will roll its
    /// operation back.
    ///
    /// That is a set's component kept whole, and what an undo changed beyond its own.
    pub(super) fn settle(&mut self) {
        self.turned = None;
        fn settle(undo: &mut Undo) {
            match undo {
                Undo::Set { kept, .. } => *kept = None,
                Undo::Exclusive { undo, .. } => settle(undo),
                Undo::Model { inner, .. } => settle(inner),
                Undo::Apply(_)
                | Undo::TakeOut { .. }
                | Undo::Put { .. }
                | Undo::Uncreate(_)
                | Undo::Restore { .. }
                | Undo::Relink { .. }
                | Undo::Link { .. } => {}
                #[cfg(feature = "dev")]
                Undo::Lost(_) => {}
            }
        }
        settle(&mut self.undo);
    }

    /// A copy for a log copy, or for a step staged on a copy of the world, still this world's.
    ///
    /// It keeps what this keeps. Once [rebound](Self::rebind) to a world copy taken meanwhile, it
    /// undoes there like this undoes here.
    pub(super) fn copied(&self) -> Inverse {
        fn copied(undo: &Undo) -> Undo {
            match undo {
                Undo::Apply(operation) => Undo::Apply(operation.clone()),
                Undo::Set {
                    set,
                    kept,
                    before,
                    angle,
                } => Undo::Set {
                    set: set.clone(),
                    kept: kept.as_ref().map(|kept| kept.cloned()),
                    before: before.as_ref().map(|before| before.cloned()),
                    angle: *angle,
                },
                Undo::Put {
                    entity,
                    component,
                    column,
                } => Undo::Put {
                    entity: *entity,
                    component: *component,
                    column: column.cloned(),
                },
                Undo::Uncreate(made) => Undo::Uncreate(made.clone()),
                Undo::Restore {
                    taken,
                    created,
                    #[cfg(feature = "dev")]
                    instances,
                } => Undo::Restore {
                    taken: copied_taken(taken),
                    created: *created,
                    #[cfg(feature = "dev")]
                    instances: instances.clone(),
                },
                Undo::Relink {
                    entity,
                    put,
                    to,
                    given,
                    own,
                    spawned,
                    stayed,
                } => Undo::Relink {
                    entity: *entity,
                    put: Linked {
                        link: put.link.as_ref().map(|link| link.cloned()),
                        row: copied_row(&put.row),
                        taken: copied_taken(&put.taken),
                        nodes: copied_taken(&put.nodes),
                        #[cfg(feature = "dev")]
                        held: put.held.clone(),
                        #[cfg(feature = "dev")]
                        instances: put.instances.clone(),
                    },
                    to: *to,
                    given: given.clone(),
                    own: own.clone(),
                    spawned: spawned.clone(),
                    stayed: stayed.clone(),
                },
                Undo::Link {
                    entity,
                    column,
                    unlike,
                } => Undo::Link {
                    entity: *entity,
                    column: column.cloned(),
                    unlike: unlike.clone(),
                },
                Undo::TakeOut { reparent, root } => Undo::TakeOut {
                    reparent: reparent.clone(),
                    root: *root,
                },
                Undo::Model {
                    entity,
                    inner,
                    nodes,
                    stayed,
                    #[cfg(feature = "dev")]
                    held,
                } => Undo::Model {
                    entity: *entity,
                    inner: Box::new(copied(inner)),
                    nodes: copied_taken(nodes),
                    stayed: stayed.clone(),
                    #[cfg(feature = "dev")]
                    held: held.clone(),
                },
                Undo::Exclusive { undo, excluded, to } => Undo::Exclusive {
                    undo: Box::new(copied(undo)),
                    excluded: excluded.clone(),
                    to: *to,
                },
                #[cfg(feature = "dev")]
                Undo::Lost(why) => Undo::Lost(Arc::clone(why)),
            }
        }
        fn copied_row(row: &Row) -> Row {
            let row = row.iter();
            row.map(|(id, column)| (*id, column.cloned())).collect()
        }
        fn copied_taken(taken: &[Taken]) -> Vec<Taken> {
            let taken = taken.iter().map(|taken| Taken {
                row: copied_row(&taken.row),
                #[cfg(feature = "dev")]
                held: taken.held.clone(),
                ..*taken
            });
            taken.collect()
        }
        Inverse {
            world: self.world,
            undo: copied(&self.undo),
            trues: self.trues.clone(),
            turned: self.turned.as_ref().map(|turned| Turned {
                wrapped: turned.wrapped,
                changed: turned.changed.clone(),
            }),
            changed: self.changed.clone(),
        }
    }

    /// Makes it the world's with serial `to` if it's `from`'s (see [`copied`](Self::copied)).
    #[cfg(any(feature = "dev", test))]
    pub(super) fn rebind(&mut self, from: u64, to: u64) {
        if self.world == from {
            self.world = to;
        }
    }
}

/// Whether `value` holds [`Value::Opaque`] anywhere, which a set of it may take out.
fn holds_opaque(value: &Value) -> bool {
    match value {
        Value::Opaque => true,
        Value::Option(Some(value)) => holds_opaque(value),
        Value::List(items) => items.iter().any(holds_opaque),
        Value::Struct(fields) | Value::Variant(_, fields) => {
            fields.iter().any(|(_, value)| holds_opaque(value))
        }
        _ => false,
    }
}

/// Whether setting `old` to `new` may take out something opaque, which a set's undo can't remake.
///
/// That happens over something holding opaque parts when the set removes or adds a list element,
/// switches an enum variant, makes an option `None`, or gives another kind of value. Struct fields
/// go by name.
fn drops_opaque(old: &Value, new: &Value) -> bool {
    match (old, new) {
        (Value::List(old), Value::List(new)) if old.len() == new.len() => {
            old.iter().zip(new).any(|(old, new)| drops_opaque(old, new))
        }
        (Value::Struct(old), Value::Struct(new)) => fields_drop_opaque(old, new),
        (Value::Variant(was, old), Value::Variant(is, new)) if was == is => {
            fields_drop_opaque(old, new)
        }
        (Value::Option(Some(old)), Value::Option(Some(new))) => drops_opaque(old, new),
        (Value::Opaque, Value::Opaque) => false,
        (old, _) => holds_opaque(old),
    }
}

/// Whether setting fields `old` to `new`, by name, may take out something opaque (see
/// [`drops_opaque`]).
fn fields_drop_opaque(old: &[(Ident, Value)], new: &[(Ident, Value)]) -> bool {
    old.iter().any(
        |(name, old)| match new.iter().find(|(given, _)| given == name) {
            Some((_, new)) => drops_opaque(old, new),
            None => holds_opaque(old),
        },
    )
}

/// Fixed content-only overhead constants for deterministic log byte accounting.
const OPERATION_BASE_BYTES: u64 = 64;
const INVERSE_BASE_BYTES: u64 = 64;
const ID_PAIR_BYTES: u64 = 16;
const COLUMN_ROW_BASE_BYTES: u64 = 32;
const EXCLUDED_BASE_BYTES: u64 = 32;
const UNLIKE_BYTES: u64 = 32;

/// Deterministic content-only byte estimate for `operation`, reading no capacities or host sizes.
pub(super) fn operation_bytes(operation: &Operation) -> u64 {
    let extra = match operation {
        Operation::Create { components, .. } => {
            components.iter().fold(0u64, |acc, (name, value)| {
                acc.saturating_add(FIELD_BYTES)
                    .saturating_add(name.len() as u64)
                    .saturating_add(measure::value_bytes(value))
            })
        }
        Operation::Duplicate { copies, .. } => (copies.len() as u64).saturating_mul(8),
        Operation::Delete { .. }
        | Operation::Reparent { .. }
        | Operation::ReparentInPlace { .. }
        | Operation::Unlink { .. }
        | Operation::Link { .. } => 0,
        Operation::Add {
            component, value, ..
        } => (component.len() as u64).saturating_add(measure::value_bytes(value)),
        Operation::Remove { component, .. } => component.len() as u64,
        Operation::Set {
            component,
            path,
            value,
            ..
        } => (component.len() as u64)
            .saturating_add(path.len() as u64)
            .saturating_add(measure::value_bytes(value)),
        Operation::Revert {
            component, path, ..
        } => (component.len() as u64).saturating_add(path.len() as u64),
    };
    OPERATION_BASE_BYTES.saturating_add(extra)
}

/// Deterministic content-only byte estimate for `inverse`, reading no capacities or host sizes.
pub(super) fn inverse_bytes(inverse: &Inverse, world: &World) -> u64 {
    fn column_bytes(column: &dyn AnyColumn, world: &World) -> u64 {
        let content = if column.is_empty() {
            0
        } else {
            column.content_row(0, world)
        };
        COLUMN_ROW_BASE_BYTES.saturating_add(content)
    }
    fn row_bytes(row: &Row, world: &World) -> u64 {
        row.iter().fold(0u64, |acc, (_, column)| {
            acc.saturating_add(column_bytes(&**column, world))
        })
    }
    fn taken_bytes(taken: &[Taken], world: &World) -> u64 {
        taken.iter().fold(0u64, |acc, item| {
            acc.saturating_add(ENTITY_BYTES)
                .saturating_add(row_bytes(&item.row, world))
        })
    }
    fn undo_bytes(undo: &Undo, world: &World) -> u64 {
        match undo {
            Undo::Apply(operation) => operation_bytes(operation),
            Undo::Set {
                set, kept, before, ..
            } => {
                let kept = kept.as_deref().map_or(0, |col| column_bytes(col, world));
                let before = before.as_deref().map_or(0, |col| column_bytes(col, world));
                operation_bytes(set)
                    .saturating_add(kept)
                    .saturating_add(before)
            }
            Undo::TakeOut { reparent, .. } => operation_bytes(reparent).saturating_add(8),
            Undo::Put { column, .. } => column_bytes(&**column, world),
            Undo::Link { column, unlike, .. } => column_bytes(&**column, world)
                .saturating_add((unlike.len() as u64).saturating_mul(UNLIKE_BYTES)),
            Undo::Uncreate(ids) => (ids.len() as u64).saturating_mul(8),
            Undo::Restore { taken, .. } => taken_bytes(taken, world),
            Undo::Exclusive { undo, excluded, .. } => {
                let ex = excluded.iter().fold(0u64, |acc, item| {
                    acc.saturating_add(EXCLUDED_BASE_BYTES)
                        .saturating_add(item.component.len() as u64)
                        .saturating_add(item.field.len() as u64)
                });
                undo_bytes(undo, world).saturating_add(ex)
            }
            Undo::Relink {
                put,
                given,
                own,
                spawned,
                stayed,
                ..
            } => {
                let link = put
                    .link
                    .as_deref()
                    .map_or(0, |col| column_bytes(col, world));
                link.saturating_add(row_bytes(&put.row, world))
                    .saturating_add(taken_bytes(&put.taken, world))
                    .saturating_add(taken_bytes(&put.nodes, world))
                    .saturating_add(((given.len() + own.len()) as u64).saturating_mul(4))
                    .saturating_add((spawned.len() as u64).saturating_mul(8))
                    .saturating_add((stayed.len() as u64).saturating_mul(ID_PAIR_BYTES))
            }
            Undo::Model {
                inner,
                nodes,
                stayed,
                ..
            } => undo_bytes(inner, world)
                .saturating_add(taken_bytes(nodes, world))
                .saturating_add((stayed.len() as u64).saturating_mul(ID_PAIR_BYTES)),
            #[cfg(feature = "dev")]
            Undo::Lost(why) => why.len() as u64,
        }
    }
    let trues = (inverse.trues.len() as u64).saturating_mul(ID_PAIR_BYTES);
    let changed = (inverse.changed.iter()).fold(0u64, |sum, text| sum + text.len() as u64);
    INVERSE_BASE_BYTES
        .saturating_add(changed)
        .saturating_add(trues)
        .saturating_add(undo_bytes(&inverse.undo, world))
}

#[cfg(test)]
impl Inverse {
    /// How many slots it keeps.
    pub(super) fn kept(&self) -> usize {
        self.undo.taken().count()
    }
}

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod reach_tests {
    use super::*;

    /// `World::reach` returns a delete redo's subtree entities in deterministic sorted ID order.
    #[test]
    fn reach_returns_subtree_entities_in_sorted_order() {
        let mut world = World::seeded(1);
        let root = world.spawn(());
        let mut expected = vec![world.id(root).expect("alive")];
        for i in 0..8 {
            let child = world.spawn(());
            world.set_parent(child, Some(root)).expect("parented");
            expected.push(world.id(child).expect("alive"));
            if i % 2 == 0 {
                let grand = world.spawn(());
                world.set_parent(grand, Some(child)).expect("parented");
                expected.push(world.id(grand).expect("alive"));
            }
        }
        expected.sort_unstable();
        let root_id = world.id(root).expect("alive");
        let mut delete = Operation::Delete { entity: root_id };
        let mut inverse = world.apply(&mut delete).expect("deleted");
        world.undo(&mut inverse).expect("restored");
        for _ in 0..16 {
            let reaches = world.reach(&inverse);
            let [Reach::Entities(ids)] = &reaches[..] else {
                panic!("expected entity reach for delete redo");
            };
            assert_eq!(*ids, expected);
        }
    }
}

#[cfg(test)]
mod model_undo_tests {
    use super::*;
    use crate::ecs::id::{check_ids, vacated};
    use crate::ecs::log::Log;
    use crate::models::{Nodes, Part};
    use crate::{Model, Transform, WorldInternal};

    fn make_nodes(names: &[(&str, Option<usize>)]) -> Nodes {
        Nodes {
            parts: names
                .iter()
                .map(|&(name, parent)| Part {
                    name: Some(Arc::from(name)),
                    transform: Transform::IDENTITY,
                    parent,
                    primitive: None,
                    light: None,
                    skin: None,
                })
                .collect(),
            ..Nodes::default()
        }
    }

    fn setup_models() -> (World, Model, Model) {
        let mut world = World::seeded(7);
        world.register::<Transform>().expect("registered");
        world.register::<ModelRoot>().expect("registered");
        world.register::<ModelNode>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        let m1 = world.assets_mut().add_model(
            "models/a.glb".into(),
            "models/a.glb".into(),
            make_nodes(&[("hull", None), ("turret", Some(0)), ("wing", None)]),
        );
        let m2 = world.assets_mut().add_model(
            "models/b.glb".into(),
            "models/b.glb".into(),
            make_nodes(&[("body", None), ("head", Some(0))]),
        );
        (world, m1, m2)
    }

    fn model_node_tree(world: &World, root: Entity) -> Vec<(Entity, EntityId)> {
        let mut out = Vec::new();
        for node in world.model_node_children(root) {
            for (entity, _) in world.subtree(node) {
                out.push((entity, world.id(entity).expect("alive")));
            }
        }
        out
    }

    #[test]
    fn model_root_swap_undo_redo_and_rollback_preserve_handles_and_hash() {
        let (mut world, m1, m2) = setup_models();
        let root = m1.spawn(&mut world, Transform::IDENTITY);
        let root_id = world.id(root).expect("alive");
        // Direct non-node child under root must stay alive throughout.
        let direct_child = world.spawn(Transform::IDENTITY);
        world
            .set_parent(direct_child, Some(root))
            .expect("parented");
        let m1_nodes = model_node_tree(&world, root);
        assert_eq!(m1_nodes.len(), 3);
        // Nested non-node child under a ModelNode (attached by code) must survive undo too.
        let nested_child = world.spawn(Transform::IDENTITY);
        let nested_id = world.id(nested_child).expect("alive");
        world
            .set_parent(nested_child, Some(m1_nodes[0].0))
            .expect("parented under node");
        let m1_with_nested = model_node_tree(&world, root);
        assert_eq!(m1_with_nested.len(), 4);
        assert!(m1_with_nested.contains(&(nested_child, nested_id)));

        let hash_before = world.hash();
        let mut log = Log::default();
        let set_m2 = Operation::Set {
            entity: root_id,
            component: "ModelRoot".into(),
            path: "0".into(),
            value: Value::Model(m2),
        };
        log.apply(&mut world, set_m2).expect("swap to m2");
        assert!(
            world.contains(direct_child),
            "direct non-node child stays alive"
        );
        assert_eq!(vacated(&world), log.kept());
        assert_eq!(vacated(&world), m1_nodes.len());
        let m2_nodes = model_node_tree(&world, root);
        assert_eq!(m2_nodes.len(), 3);
        assert!(m2_nodes.contains(&(nested_child, nested_id)));
        let hash_after_m2 = world.hash();
        check_ids(&world);

        // Undo restores exact original M1 ModelNode handles and nested child handle.
        log.undo(&mut world).expect("undo swap");
        assert!(world.contains(direct_child));
        assert_eq!(model_node_tree(&world, root), m1_with_nested);
        assert_eq!(world.hash().content, hash_before.content);
        assert_eq!(vacated(&world), log.kept());
        assert_eq!(vacated(&world), m2_nodes.len() - 1);
        check_ids(&world);

        // Redo restores exact M2 ModelNode handles.
        log.redo(&mut world).expect("redo swap");
        assert!(world.contains(direct_child));
        assert_eq!(model_node_tree(&world, root), m2_nodes);
        assert_eq!(world.hash().content, hash_after_m2.content);
        assert_eq!(vacated(&world), log.kept());
        check_ids(&world);

        // Rollback of a partly refused edit (swap back to M1 followed by an invalid op)
        // restores exact M2 handles, world content hash, and frees the rolled-back M1 nodes.
        let bad_edit = vec![
            Operation::Set {
                entity: root_id,
                component: "ModelRoot".into(),
                path: "0".into(),
                value: Value::Model(m1),
            },
            Operation::Remove {
                entity: root_id,
                component: "NoSuchComponent".into(),
            },
        ];
        log.apply_all(&mut world, bad_edit)
            .expect_err("second op fails");
        assert_eq!(model_node_tree(&world, root), m2_nodes);
        assert_eq!(world.hash().content, hash_after_m2.content);
        assert_eq!(vacated(&world), log.kept());
        check_ids(&world);

        // Clearing the log releases all vacated slots cleanly.
        log.clear(&mut world);
        assert_eq!(vacated(&world), 0);
        check_ids(&world);
    }

    #[test]
    fn same_model_set_is_noop_and_gesture_join_promotes_to_model_undo() {
        let (mut world, m1, m2) = setup_models();
        let root = m1.spawn(&mut world, Transform::IDENTITY);
        let root_id = world.id(root).expect("alive");
        let m1_nodes = model_node_tree(&world, root);
        let hash_before = world.hash();

        // Direct no-op produces plain `Undo::Set` and leaves handles live without vacating.
        let mut op = Operation::Set {
            entity: root_id,
            component: "ModelRoot".into(),
            path: "0".into(),
            value: Value::Model(m1),
        };
        let inv = world.apply(&mut op).expect("noop set");
        assert!(matches!(inv.undo, Undo::Set { .. }));
        assert_eq!(vacated(&world), 0);
        assert_eq!(model_node_tree(&world, root), m1_nodes);
        assert_eq!(world.hash(), hash_before);
        world.release(inv);

        // Gesture: first set is same-model no-op, second set changes to M2.
        // Undo of the joined gesture must still preserve M1's exact handles!
        let mut log = Log::default();
        log.amend(
            &mut world,
            Operation::Set {
                entity: root_id,
                component: "ModelRoot".into(),
                path: "0".into(),
                value: Value::Model(m1),
            },
        )
        .expect("gesture start noop");
        assert_eq!(vacated(&world), 0);
        log.amend(
            &mut world,
            Operation::Set {
                entity: root_id,
                component: "ModelRoot".into(),
                path: "0".into(),
                value: Value::Model(m2),
            },
        )
        .expect("gesture swap to m2");
        assert_eq!(vacated(&world), log.kept());
        assert_eq!(vacated(&world), m1_nodes.len());

        log.undo(&mut world).expect("undo joined gesture");
        assert_eq!(model_node_tree(&world, root), m1_nodes);
        assert_eq!(world.hash().content, hash_before.content);
        log.clear(&mut world);
        assert_eq!(vacated(&world), 0);
        check_ids(&world);
    }

    #[test]
    fn add_remove_relink_and_snapshot_retire_preserve_model_node_invariants() {
        let (mut world, m1, m2) = setup_models();
        let root = world.spawn(Transform::IDENTITY);
        let root_id = world.id(root).expect("alive");
        let mut log = Log::default();

        // Add ModelRoot -> undo -> redo preserves the spawned handles.
        log.apply(
            &mut world,
            Operation::Add {
                entity: root_id,
                component: "ModelRoot".into(),
                value: Value::Struct(vec![("0".into(), Value::Model(m1))]),
            },
        )
        .expect("add model");
        let added_nodes = model_node_tree(&world, root);
        assert_eq!(added_nodes.len(), 3);
        log.undo(&mut world).expect("undo add");
        assert!(model_node_tree(&world, root).is_empty());
        assert_eq!(vacated(&world), 3);
        log.redo(&mut world).expect("redo add");
        assert_eq!(model_node_tree(&world, root), added_nodes);
        assert_eq!(vacated(&world), 0);

        // Remove ModelRoot -> undo -> redo preserves handles.
        log.apply(
            &mut world,
            Operation::Remove {
                entity: root_id,
                component: "ModelRoot".into(),
            },
        )
        .expect("remove model");
        assert!(model_node_tree(&world, root).is_empty());
        assert_eq!(vacated(&world), 3);
        log.undo(&mut world).expect("undo remove");
        assert_eq!(model_node_tree(&world, root), added_nodes);
        assert_eq!(vacated(&world), 0);

        // Swap to M2 so vacated slots exist, then renew the world -> retire_inverses cleans up.
        log.apply(
            &mut world,
            Operation::Set {
                entity: root_id,
                component: "ModelRoot".into(),
                path: "0".into(),
                value: Value::Model(m2),
            },
        )
        .expect("swap");
        assert_eq!(vacated(&world), 3);
        world.renew();
        assert_eq!(vacated(&world), 0);
        check_ids(&world);
        assert_eq!(
            log.undo(&mut world).expect_err("old world").code(),
            codes::OPS_OTHER_WORLD.as_str()
        );
        log.clear(&mut world);

        // Relink prefab providing ModelRoot preserves its ModelNode handles across undo/redo.
        let p_a = world.assets_mut().add_prefab(
            "prefabs/a.prefab".into(),
            "prefabs/a.prefab".into(),
            Some(
                "(entities: {\"0000000000000001\": (ModelRoot: (\"models/a.glb\"), Transform: ())})\n"
                    .into(),
            ),
        );
        let p_b = world.assets_mut().add_prefab(
            "prefabs/b.prefab".into(),
            "prefabs/b.prefab".into(),
            Some(
                "(entities: {\"0000000000000001\": (ModelRoot: (\"models/b.glb\"), Transform: ())})\n"
                    .into(),
            ),
        );
        let inst = world.spawn(Transform::IDENTITY);
        let inst_id = world.id(inst).expect("alive");
        log.apply(
            &mut world,
            Operation::Add {
                entity: inst_id,
                component: "PrefabRoot".into(),
                value: Value::Struct(vec![("0".into(), Value::Prefab(p_a))]),
            },
        )
        .expect("link p_a");
        let a_nodes = model_node_tree(&world, inst);
        assert_eq!(a_nodes.len(), 3);
        log.apply(
            &mut world,
            Operation::Set {
                entity: inst_id,
                component: "PrefabRoot".into(),
                path: "0".into(),
                value: Value::Prefab(p_b),
            },
        )
        .expect("relink p_b");
        let b_nodes = model_node_tree(&world, inst);
        assert_eq!(b_nodes.len(), 2);
        assert_eq!(vacated(&world), log.kept());
        log.undo(&mut world).expect("undo relink");
        assert_eq!(model_node_tree(&world, inst), a_nodes);
        log.redo(&mut world).expect("redo relink");
        assert_eq!(model_node_tree(&world, inst), b_nodes);
        log.clear(&mut world);
        assert_eq!(vacated(&world), 0);
        check_ids(&world);
    }

    /// An instance given another prefab keeps what code attached to its model's nodes: under the
    /// node of the same ID, or else under its root.
    #[test]
    fn a_relink_keeps_what_code_attached_to_its_models_nodes() {
        let (mut world, _, _) = setup_models();
        let [a, b] = ["a", "b"].map(|name| {
            let root = format!("\"0000000000000001\": (ModelRoot: (\"models/{name}.glb\"))");
            let (path, text) = (
                format!("{name}.prefab"),
                format!("(entities: {{{root}}})\n"),
            );
            let assets = world.assets_mut();
            assets.add_prefab((*path).into(), (*path).into(), Some(text.into()))
        });
        let root = a.spawn(&mut world, Transform::IDENTITY).expect("spawned");
        let nodes = world.nodes_of(root);
        let attached = [1, 2].map(|part: usize| {
            let attached = world.spawn(Transform::IDENTITY);
            let up = world.set_parent(attached, Some(nodes[part].1));
            up.expect("code may");
            attached
        });
        let ups = |world: &World| attached.map(|at| world.parent(at).expect("alive"));
        let (before, had) = (world.hash().content, ups(&world));
        let mut log = Log::default();
        let relink = Operation::Set {
            entity: world.id(root).expect("alive"),
            component: "PrefabRoot".into(),
            path: "0".into(),
            value: Value::Prefab(b),
        };
        log.apply(&mut world, relink).expect("relinked");
        for _ in 0..2 {
            // Model `b` has two parts.
            let head = world.nodes_of(root)[1].1;
            assert_eq!(ups(&world), [Some(head), Some(root)]);
            assert!(log.undo(&mut world).expect("undone"));
            assert_eq!((world.hash().content, ups(&world)), (before, had));
            assert!(log.redo(&mut world).expect("redone"));
        }
        assert_eq!(vacated(&world), log.kept());
        check_ids(&world);
    }

    /// An edit of a `ModelRoot` keeps what code attached to the old model's nodes: under the node of
    /// the same ID, or else under the root, warning `ecs.node_left`.
    ///
    /// Undo and redo give each the parent it had. They're refused where another author has moved
    /// one since.
    #[test]
    fn an_edit_of_a_model_keeps_what_code_attached_to_its_nodes() {
        let (mut world, m1, m2) = setup_models();
        let root = m1.spawn(&mut world, Transform::IDENTITY);
        let entity = world.id(root).expect("alive");
        let nodes = world.nodes_of(root);
        let attached = [1, 2].map(|part: usize| {
            let attached = world.spawn(Transform::IDENTITY);
            let up = world.set_parent(attached, Some(nodes[part].1));
            up.expect("code may");
            attached
        });
        let ups = |world: &World| attached.map(|at| world.parent(at).expect("alive"));
        let had = ups(&world);
        let logged = crate::test_support::logged();
        let left = || {
            let codes = logged.codes.try_iter();
            codes.filter(|code| code == "ecs.node_left").count()
        };
        let set = |model| Operation::Set {
            entity,
            component: "ModelRoot".into(),
            path: "0".into(),
            value: Value::Model(model),
        };
        let remove = Operation::Remove {
            entity,
            component: "ModelRoot".into(),
        };
        let hash = |world: &World| world.hash().content;
        let before = hash(&world);
        let mut log = Log::default();
        // Model `m2` has two parts. A gesture's undo gives back what each of its sets moved.
        for (edits, warned) in [
            (vec![set(m2)], 1),
            (vec![remove], 2),
            (vec![set(m2), set(m1)], 1),
        ] {
            for edit in edits.clone() {
                log.amend(&mut world, edit).expect("applied");
            }
            log.seal();
            assert_eq!(left(), warned, "{edits:?}");
            let node = world.nodes_of(root).get(1).map(|&(_, node)| node);
            assert_eq!(ups(&world), [node.or(Some(root)), Some(root)]);
            let (after, moved) = (hash(&world), ups(&world));
            for _ in 0..2 {
                assert!(log.undo(&mut world).expect("undone"));
                assert_eq!((hash(&world), ups(&world)), (before, had), "{edits:?}");
                assert!(log.redo(&mut world).expect("redone"));
                assert_eq!((hash(&world), ups(&world)), (after, moved), "{edits:?}");
            }
            assert_eq!(vacated(&world), log.kept());
            assert!(log.undo(&mut world).expect("undone"));
            assert_eq!(left(), 0, "each parent is exactly as it was: {edits:?}");
        }

        log.apply(&mut world, set(m2)).expect("applied");
        let mut theirs = Log::default();
        let away = Operation::Reparent {
            entity: world.id(attached[0]).expect("alive"),
            parent: None,
        };
        theirs.apply(&mut world, away).expect("moved");
        let refused = log.undo(&mut world).expect_err("theirs to move");
        assert_eq!(refused.code(), codes::OPS_OVERWRITES, "{refused}");
        assert_eq!(world.parent(attached[0]).ok(), Some(None));
        assert!(log.undo_forced(&mut world).expect("forced"));
        assert_eq!((hash(&world), ups(&world)), (before, had));
        check_ids(&world);
    }

    /// An undo saved for the next run says if a model's file has changed since its nodes were taken
    /// out, because that run can't tell. It keeps no more of the old file than its nodes.
    #[cfg(feature = "dev")]
    #[test]
    fn a_saved_undo_says_that_its_nodes_miss_their_files_changes() {
        let (mut world, m1, m2) = setup_models();
        let clips = Arc::default();
        let file = Nodes {
            clips: Arc::clone(&clips),
            ..make_nodes(&[("hull", None), ("turret", Some(0))])
        };
        world.assets_mut().set_nodes(m1, file);
        let roots = [0; 2].map(|_| m1.spawn(&mut world, Transform::IDENTITY));
        let [deleted, swapped] = roots.map(|root| world.id(root).expect("alive"));
        let mut edits = [
            Operation::Delete { entity: deleted },
            Operation::Set {
                entity: swapped,
                component: "ModelRoot".into(),
                path: "0".into(),
                value: Value::Model(m2),
            },
        ];
        let inverses = edits
            .each_mut()
            .map(|edit| world.apply(edit).expect("applied"));
        let says = |world: &World| {
            inverses.each_ref().map(|inverse| {
                let saved = inverse.saved(&Saving {
                    world,
                    vacated: &HashMap::new(),
                    encode: &|_| (String::new(), None),
                    texts: std::cell::RefCell::default(),
                    full: std::cell::Cell::default(),
                });
                let saved = serde_json::to_string(&saved).expect("text");
                saved.contains("without its model's file's changes since")
            })
        };
        assert_eq!(says(&world), [false; 2]);
        world
            .assets_mut()
            .set_nodes(m1, make_nodes(&[("hull", None)]));
        assert_eq!(says(&world), [true; 2]);
        assert_eq!(
            Arc::strong_count(&clips),
            1,
            "edits keep only what fits nodes"
        );
        for inverse in inverses {
            world.release(inverse);
        }
    }

    #[test]
    fn model_undo_rejects_colliding_external_id_cleanly() {
        let (mut world, m1, m2) = setup_models();
        let root = m1.spawn(&mut world, Transform::IDENTITY);
        let root_id = world.id(root).expect("alive");
        let m1_nodes = model_node_tree(&world, root);
        // Swap M1 -> M2 so M1's third node's ID is vacated, then spawn an external entity reusing
        // that exact ID.
        let wing_id = m1_nodes[2].1;

        let mut set_m2 = Operation::Set {
            entity: root_id,
            component: "ModelRoot".into(),
            path: "0".into(),
            value: Value::Model(m2),
        };
        let mut inv = world.apply(&mut set_m2).expect("swap to m2");
        let m2_nodes = model_node_tree(&world, root);

        // External entity takes the vacated node's ID.
        let mut create = Operation::Create {
            entity: Some(wing_id),
            parent: None,
            components: vec![],
        };
        let create_inv = world.apply(&mut create).expect("create colliding id");
        let hash_before_refusal = world.hash();

        // Undo must fail cleanly with `ecs.id_taken` and leave the world unchanged.
        let err = world.undo(&mut inv).expect_err("colliding external id");
        assert_eq!(err.code(), codes::ECS_ID_TAKEN.as_str(), "{err}");
        assert_eq!(model_node_tree(&world, root), m2_nodes);
        assert_eq!(world.hash(), hash_before_refusal);

        world.release(create_inv);
        world.release(inv);
        assert_eq!(vacated(&world), 0);
        check_ids(&world);
    }

    #[test]
    fn set_back_from_top_level_enum_preserves_sibling_field_edits() {
        #[derive(Clone, Debug, PartialEq)]
        struct OpaqueToken(u32);

        #[derive(Clone, Debug, PartialEq, crate::Reflect)]
        enum InnerPayload {
            Held(#[reflect(opaque)] OpaqueToken),
            Empty,
        }

        #[derive(Clone, Debug, PartialEq, crate::Reflect)]
        struct InnerWithOpaque {
            payload: InnerPayload,
            tag: u32,
        }

        #[derive(Clone, Debug, PartialEq, crate::Component)]
        enum TopMode {
            Active {
                payload: InnerPayload,
                sibling: u32,
                opt: Option<InnerWithOpaque>,
            },
            Idle,
        }

        let mut world = World::seeded(91);
        let entity = world.spawn(TopMode::Active {
            payload: InnerPayload::Held(OpaqueToken(123)),
            sibling: 1,
            opt: Some(InnerWithOpaque {
                payload: InnerPayload::Held(OpaqueToken(456)),
                tag: 10,
            }),
        });
        let id = world.id(entity).expect("alive");

        // Edit 1 drops an opaque payload inside a top-level enum variant.
        let mut drop_payload = Operation::Set {
            entity: id,
            component: "TopMode".into(),
            path: "Active.payload".into(),
            value: Value::Variant("Empty".into(), Vec::new()),
        };
        let mut inv_payload = world.apply(&mut drop_payload).expect("drop payload");

        // Edit 2 mutates a sibling field in the same top-level enum variant.
        let mut edit_sibling = Operation::Set {
            entity: id,
            component: "TopMode".into(),
            path: "Active.sibling".into(),
            value: Value::UInt(99),
        };
        let inv_sibling = world.apply(&mut edit_sibling).expect("edit sibling");

        // Undoing Edit 1 hits `set_back_from` (because restoring `Held` hits `reflect.opaque`).
        // It must restore `payload` with its opaque token WITHOUT clobbering `sibling == 99`.
        world.undo(&mut inv_payload).expect("undo drop payload");
        assert_eq!(
            *world.get::<TopMode>(entity).expect("alive"),
            TopMode::Active {
                payload: InnerPayload::Held(OpaqueToken(123)),
                sibling: 99,
                opt: Some(InnerWithOpaque {
                    payload: InnerPayload::Held(OpaqueToken(456)),
                    tag: 10,
                }),
            }
        );

        // Same check through an Option nested inside the top-level enum.
        let mut drop_opt_payload = Operation::Set {
            entity: id,
            component: "TopMode".into(),
            path: "Active.opt.payload".into(),
            value: Value::Variant("Empty".into(), Vec::new()),
        };
        let mut inv_opt_payload = world
            .apply(&mut drop_opt_payload)
            .expect("drop opt payload");
        let mut edit_opt_tag = Operation::Set {
            entity: id,
            component: "TopMode".into(),
            path: "Active.opt.tag".into(),
            value: Value::UInt(77),
        };
        let inv_opt_tag = world.apply(&mut edit_opt_tag).expect("edit opt tag");

        world
            .undo(&mut inv_opt_payload)
            .expect("undo drop opt payload");
        assert_eq!(
            *world.get::<TopMode>(entity).expect("alive"),
            TopMode::Active {
                payload: InnerPayload::Held(OpaqueToken(123)),
                sibling: 99,
                opt: Some(InnerWithOpaque {
                    payload: InnerPayload::Held(OpaqueToken(456)),
                    tag: 77,
                }),
            }
        );

        world.release(inv_opt_tag);
        world.release(inv_opt_payload);
        world.release(inv_sibling);
        world.release(inv_payload);
    }
}
