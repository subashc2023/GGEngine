//! The world: the ECS, reflection, and the state every layer above reads, such as transforms,
//! the asset registry, lights and the tick.
//!
//! - It names nothing of what's above it: no window, input, sound, physics or scripts. Their
//!   modules hook their types into the world ([`ecs::Hooks`]).
//! - Games use it through gg-engine, which re-exports it at the same paths: `gg_engine::World`,
//!   `gg_engine::ecs`, `gg_engine::reflect`.
//! - Development builds (`dev`) add assets' ID files and what the tool API's edits need.
//! - `testing` exposes what gg-engine's tests share with the world's own.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]
#![cfg_attr(
    not(feature = "dev"),
    allow(
        rustdoc::broken_intra_doc_links,
        reason = "docs name what only `dev` has, and the workspace's docs, made with it, check them"
    )
)]

// For the derives' code, which names `::gg_engine`, as games have only gg-engine.
extern crate self as gg_engine;

// Counting allocations takes a global allocator's methods: unsafe code, allowed only here.
#[cfg(any(test, feature = "testing"))]
#[allow(unsafe_code)]
pub mod allocations;
pub mod asks;
pub mod billboard;
pub mod cell_state;
/// The codes of gg-world's errors and log events.
pub mod codes;
pub mod ecs;
pub mod environment;
pub mod files;
pub mod interpolation;
#[doc(hidden)]
pub mod jobs;
pub mod lens;
pub mod light;
pub mod models;
pub mod name;
pub mod owner;
pub mod placed;
pub mod reflect;
pub mod registry;
pub mod renderer_components;
pub mod rng;
pub mod scene_change;
pub mod sheet;
pub mod skeleton;
pub mod sky;
#[cfg(any(test, feature = "testing"))]
pub mod test_support;
pub mod tick;
pub mod time_scale;
pub mod tint;
pub mod transform;

pub use billboard::Billboard;
pub use cell_state::{Cell, Cells, Streamed, StreamingSource, WorldCells};
#[doc(inline)]
pub use ecs::{
    Bundle, Component, Deferred, Entity, EntityId, MAX_HIERARCHY_DEPTH, Parent, Query, Resource,
    World,
};
pub use environment::Environment;
pub use light::{Light, LightKind};
pub use models::{Model, ModelNode, ModelRoot};
pub use name::Name;
pub use owner::Owner;
pub use reflect::Reflect;
pub use registry::{Font, Prefab, PrefabRoot};
pub use rng::Rng;
pub use sky::Sky;
pub use tick::Tick;
pub use time_scale::{MAX_TIME_SCALE, MIN_TIME_SCALE};
pub use tint::{Emissive, Tint};
pub use transform::Transform;

/// Keeps the world's extension traits of `World` (`WorldCells`, `WorldInternal`) to `World` alone.
mod sealed {
    pub trait Sealed {}

    impl Sealed for crate::World {}
}

/// Methods on [`World`] that only `gg-sim` and `gg-engine` call.
#[doc(hidden)]
pub trait WorldInternal: sealed::Sealed {
    /// Moves the change tick on.
    fn advance(&mut self);
    /// How many times entities have jumped ([`World::reset_interpolation`]).
    fn interpolation_resets(&self) -> u64;
    /// Whether living `entity` or an ancestor jumped since the world counted `count` jumps.
    fn jumped_since(&self, entity: Entity, count: u64) -> bool;
    /// Counts a tick begun, as each tick takes its input.
    fn begin_tick(&mut self);
    /// Turns the events sent since the last tick began into the ones scripts receive.
    fn turn_events(&mut self);
    /// Drops the edits queued, and returns how many there were.
    fn drop_deferred(&mut self) -> usize;
    /// Like [`clear`](World::clear), but keeps the entities.
    fn renew(&mut self);
    /// Applies `operation` and returns its inverse.
    fn apply(&mut self, operation: &mut ecs::Operation) -> gg_core::Result<ecs::Inverse>;
    /// Undoes or redoes `inverse`.
    fn undo(&mut self, inverse: &mut ecs::Inverse) -> gg_core::Result<()>;
    /// Restores `inverse`'s kept component whole and unchecked.
    fn roll_back(&mut self, inverse: &mut ecs::Inverse) -> gg_core::Result<()>;
    /// Drops `inverse`, never to be applied.
    fn release(&mut self, inverse: ecs::Inverse);
    /// Shares the context's `assets` unless it does already.
    fn share_assets(&mut self, assets: &std::sync::Arc<registry::Assets>);
    /// Mutable access to the world's assets, for tests.
    #[cfg(any(test, feature = "testing"))]
    fn assets_mut(&mut self) -> &mut registry::Assets;
    /// From now on, refuses a Rust type that hasn't registered, because mods load in the world.
    fn mods_loaded(&mut self);
    /// Forgets the types scripts declared since the world had `len` component types.
    fn forget_types(&mut self, len: usize);
    /// Takes what the ticks asked since the last time.
    fn take_asks(&mut self) -> asks::Asks;
    /// Takes the scene a tick asked for, by path from the asset root.
    fn take_asked_scene(&mut self) -> Option<String>;
    /// Whether a tick asked for a scene that hasn't been taken yet.
    fn asks_scene(&self) -> bool;
    /// The revision of the world's registered and declared component types.
    fn types_revision(&self) -> u64;
    /// Moves the change tick on through shared access and returns the tick before.
    fn take_change_tick(&self) -> u64;
    /// Whether any table has a row that joined or changed after `tick`.
    fn any_changed_since(&self, tick: u64) -> bool;
    /// Whether any table holding `T` has a row that joined or changed after `tick`.
    fn component_tables_changed<T: Component>(&self, tick: u64) -> bool;
    /// Whether any table's `T` column changed after `tick`.
    fn component_changed_since<T: Component>(&self, tick: u64) -> bool;
    /// Whether living `entity` joined its table or changed any component after `tick`.
    fn entity_changed_since(&self, entity: Entity, tick: u64) -> bool;
    /// Fills `out` with every living entity that joined a table or changed a component after `tick`.
    fn entities_changed_since(&self, tick: u64, out: &mut Vec<Entity>);
    /// Whether any entity spawned, came back or left the world after `tick`.
    fn lived_since(&self, tick: u64) -> bool;
    /// Whether any 64-slot block marked in `slot_mask` saw an entity spawn, come back or leave
    /// after `tick`.
    fn any_slot_lived_since(&self, slot_mask: &[u64], tick: u64) -> bool;
    /// Builds `set` for `owned` as [`World::save_entities`] collects and claims saved entities.
    #[cfg(feature = "dev")]
    fn prepare_saved_set(&self, owned: &[Entity], set: &mut SavedSet) -> gg_core::Result<()>;
    /// Whether `entity` (with `id` in `set`) serializes to `expected` under `set`'s claims.
    #[cfg(feature = "dev")]
    fn entity_matches_baseline(
        &self,
        set: &mut SavedSet,
        id: EntityId,
        entity: Entity,
        expected: &str,
        scratch_out: &mut String,
    ) -> bool;
}

#[cfg(feature = "dev")]
#[doc(hidden)]
pub use ecs::scene::{SavedSet, SceneBaseline};

/// `text`, cut to its first `most` bytes where it's longer, at a character's start, with how many
/// bytes it had: `[cut at 64 bytes of 1048576]`.
///
/// It's for text a script or another run gives, which a log line quotes or the world keeps for
/// one, such as a name no sound has. So that text can't fill the log or the world's copies.
pub fn cut(text: &str, most: usize) -> std::borrow::Cow<'_, str> {
    match text.len() > most {
        true => cut_had(text, most, text.len()).into(),
        false => text.into(),
    }
}

/// [`cut`] of text that had `had` bytes, of which `text` holds at least the first `most`, as
/// `print`'s line reads only what fits of a string.
pub fn cut_had(text: &str, most: usize, had: usize) -> String {
    let mut end = most.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} [cut at {most} bytes of {had}]", &text[..end])
}

/// `error`, about what `more` names too. A part the error knows already stays, as the site that
/// made it knew best.
pub(crate) fn about_too(error: gg_core::Error, more: gg_diag::About) -> gg_core::Error {
    let Some(had) = error.about().cloned() else {
        return error.with_about(more);
    };
    let about = gg_diag::About {
        entity: had.entity.or(more.entity),
        asset: had.asset.or(more.asset),
        path: had.path.or(more.path),
        line: had.line.or(more.line),
        column: had.column.or(more.column),
        component: had.component.or(more.component),
        field: had.field.or(more.field),
    };
    error.with_about(about)
}
