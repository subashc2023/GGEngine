//! The operations the Inspector's menus and link choose.

use crate::EntityId;
use crate::reflect::{Ident, Value};

/// An operation the panels' menus or the link chose.
///
/// The Inspector sends it as an edit of its own.
pub(super) enum Command {
    /// Creates an entity with `components`, each a type's name and whole value.
    ///
    /// The entity becomes the last of `parent`'s children, or a root.
    Create {
        parent: Option<EntityId>,
        components: Vec<(Ident, Value)>,
    },
    /// Deletes the entities and their descendants as one edit.
    ///
    /// None is under another, because the other's delete would take it.
    Delete(Vec<EntityId>),
    /// Copies the entities and their descendants as one edit.
    ///
    /// None is under another, because the other's copy would copy it.
    Duplicate(Vec<EntityId>),
    /// Gives the entity a component of the type named, made from the value.
    Add(EntityId, String, Value),
    /// Takes the component of the type named away from the entity.
    Remove(EntityId, String),
    /// Sets a field of the entity's component back to its prefab's.
    ///
    /// The component is of the type named. The field is at the path, and an empty path means the
    /// whole component.
    Revert(EntityId, String, String),
    /// Unlinks the instance whose root is the entity.
    Unlink(EntityId),
    /// Makes the entity the last of the second's children, or a root for `None`.
    ///
    /// The entity keeps where it is in the world, as
    /// [`World::reparent_in_place`](crate::World::reparent_in_place) says.
    Reparent(EntityId, Option<EntityId>),
    /// Sets the entity's [`Name`](crate::Name), or gives it one.
    Rename(EntityId, String),
    /// Sets each entity's component of the type named to the value, whole, as one edit.
    ///
    /// The Inspector's Paste Component Values chooses it, of the component last copied.
    Paste(Vec<EntityId>, String, Value),
}
