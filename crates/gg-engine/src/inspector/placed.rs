//! Where a remote Inspector's pick is, as its link gives it.
//!
//! Builds without `dev` have the type too, with a link that gives none. A layer that reads it
//! builds in both.

use gg_core::math::DVec3;

use crate::ecs::GlobalTransform;
use crate::{EntityId, Transform};

/// Where a remote Inspector's pick is in the game's world, as the game's last read gave it.
///
/// It is for a tool's handles, like [`World::global_transform`] for an entity of an app's own
/// world.
///
/// Given by [`InspectorLink::placed`](crate::inspector::InspectorLink::placed).
///
/// [`World::global_transform`]: crate::World::global_transform
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The pick's ID.
    pub id: EntityId,
    /// Its own transform.
    pub local: Transform,
    /// Where its transform's space sits in the world.
    ///
    /// That is its parent's global transform as the game's latest tick left it, or the identity for
    /// a root.
    pub space: GlobalTransform,
    /// The world-space sphere (center, radius) round what it and every entity under it draw.
    ///
    /// A tool frames the pick by it. `None` if nothing there draws, or the game doesn't say.
    pub bounds: Option<(DVec3, f32)>,
    /// Whether it's a model's node.
    ///
    /// The world spawns a node from the model under its root. Tools' operations refuse to change a
    /// node, as [`ModelRoot`](crate::ModelRoot) says, so no handles move it.
    pub node: bool,
    /// How many times the Inspector has been reached, to a game or to none.
    ///
    /// It goes up at each reach, and the Inspector's reads of the game before it are gone. It
    /// changes like [`World::serial`](crate::World::serial) changes for another world.
    pub generation: u64,
}
