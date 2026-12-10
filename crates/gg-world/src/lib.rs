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
pub use ecs::{Bundle, Component, Deferred, Entity, EntityId, Parent, Query, Resource, World};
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

/// Keeps the world's extension traits of `World` (`WorldCells`) to `World` alone.
mod sealed {
    pub trait Sealed {}

    impl Sealed for crate::World {}
}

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
