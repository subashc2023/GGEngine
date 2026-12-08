//! The Inspector's items that games name, in a build without `dev`.
//!
//! A game's code compiles unchanged in both builds. The Inspector is a layer with [`Layer`]'s
//! defaults. Its link is a handle whose calls change nothing. [`Placement`] is a development
//! build's type, and the link never gives one.

use crate::reflect::{Ident, Value};
use crate::{EntityId, Layer};

#[path = "placed.rs"]
mod placed;

pub use placed::Placement;

/// A layer that does nothing here, and the Entities and Inspector panels in a development build.
///
/// A game adds it as an overlay with `.overlay(gg_engine::Inspector::default())`. A game makes one
/// only through `default`, like in a development build.
#[derive(Default)]
#[non_exhaustive]
pub struct Inspector;

impl Layer for Inspector {}

impl Inspector {
    /// A link to the Inspector.
    pub fn link(&self) -> InspectorLink {
        InspectorLink
    }
}

/// A link to an [`Inspector`], for another layer to pick and edit like its panels do.
///
/// Here, the link is a handle whose calls change nothing:
///
/// - Nothing is picked, placed or framed (`None`, or no picks).
/// - Nothing waits (`waiting` is false, `idle` true).
/// - Nothing is stepped through (0) or pending.
#[derive(Clone)]
#[non_exhaustive]
pub struct InspectorLink;

impl InspectorLink {
    pub fn picked(&self) -> Option<EntityId> {
        None
    }

    pub fn picks(&self) -> Vec<EntityId> {
        Vec::new()
    }

    pub fn pick(&self, _: Option<EntityId>) {}

    pub fn pick_all(&self, _: &[EntityId]) {}

    pub fn toggle(&self, _: EntityId) {}

    pub fn set(&self, _: EntityId, _: &str, _: &str, _: Value) {}

    pub fn create(&self, _: Vec<(Ident, Value)>) {}

    pub fn delete(&self) {}

    pub fn seal(&self) {}

    pub fn waiting(&self) -> bool {
        false
    }

    pub fn idle(&self) -> bool {
        true
    }

    pub fn placed(&self) -> Option<Placement> {
        None
    }

    pub fn along(&self) -> Option<Vec<Placement>> {
        None
    }

    pub fn framed(&self) -> Option<EntityId> {
        None
    }

    pub fn stepped(&self) -> u64 {
        0
    }

    #[doc(hidden)]
    pub fn pending(&self) -> Vec<Option<(EntityId, String, String, Value)>> {
        Vec::new()
    }

    #[doc(hidden)]
    pub fn creates(&self) -> Vec<Vec<(Ident, Value)>> {
        Vec::new()
    }

    #[doc(hidden)]
    pub fn deletes(&self) -> usize {
        0
    }
}
