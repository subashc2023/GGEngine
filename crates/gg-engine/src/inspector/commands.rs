//! The operations the Inspector's menus and link choose.

use crate::EntityId;
use crate::reflect::{Ident, Value};

/// An operation the panels' menus or the link chose, which the Inspector sends as an edit of its
/// own.
pub(super) enum Command {
    /// Creates an entity with `components`, each a type's name and whole value: the last of
    /// `parent`'s children, or a root.
    Create {
        parent: Option<EntityId>,
        components: Vec<(Ident, Value)>,
    },
    /// Deletes the entities and their descendants as one edit. None is under another, whose
    /// delete would take it.
    Delete(Vec<EntityId>),
    /// Copies the entities and their descendants as one edit. None is under another, whose copy
    /// would copy it.
    Duplicate(Vec<EntityId>),
    /// Gives the entity a component of the type named, made from the value.
    Add(EntityId, String, Value),
    /// Takes the component of the type named away from the entity.
    Remove(EntityId, String),
    /// Sets the field at the path (the whole component for an empty one) of the entity's component
    /// of the type named back to its prefab's.
    Revert(EntityId, String, String),
    /// Unlinks the instance whose root is the entity.
    Unlink(EntityId),
    /// Makes the entity the last of the second's children, or a root for `None`, keeping where it
    /// is in the world, as [`World::reparent_in_place`](crate::World::reparent_in_place) says.
    Reparent(EntityId, Option<EntityId>),
    /// Sets the entity's [`Name`](crate::Name), or gives it one.
    Rename(EntityId, String),
}
