//! The world and what describes it: the ECS, reflection, transforms, the asset registry and the
//! components every layer above reads.
//!
//! It is the crate `gg-world` will be. Its files, tests included, name nothing above it: a
//! `crate::` path here names one of its modules, or what the crate's root imports from them.
//! `tests::names_nothing_above` checks it. The tests that need what's above stay in the engine
//! (`world_tests`).
//!
//! The crate's root keeps every path to these modules (`crate::ecs`, `crate::transform`…).

// Counting a unit test's allocations takes a global allocator: unsafe code, allowed only here.
#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) mod allocations;
pub(crate) mod asks;
pub(crate) mod billboard;
pub(crate) mod cell_state;
pub mod ecs;
pub(crate) mod environment;
pub(crate) mod files;
pub(crate) mod interpolation;
#[doc(hidden)]
pub mod jobs;
pub(crate) mod lens;
pub(crate) mod light;
pub(crate) mod models;
pub(crate) mod name;
pub(crate) mod owner;
pub(crate) mod placed;
pub mod reflect;
pub(crate) mod registry;
pub(crate) mod renderer_components;
pub(crate) mod rng;
pub(crate) mod scene_change;
pub(crate) mod sheet;
pub(crate) mod skeleton;
pub(crate) mod sky;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
pub(crate) mod tick;
pub(crate) mod time_scale;
pub(crate) mod tint;
pub(crate) mod transform;

/// Keeps the extension traits of `World` (`WorldPhysics` and the like) to `World` alone.
pub(crate) mod sealed {
    pub trait Sealed {}

    impl Sealed for crate::World {}
}

/// `text`, cut to its first `most` bytes where it's longer, at a character's start, with how many
/// bytes it had: `[cut at 64 bytes of 1048576]`.
///
/// It's for text a script or another run gives, which a log line quotes or the world keeps for
/// one, such as a name no sound has. So that text can't fill the log or the world's copies.
pub(crate) fn cut(text: &str, most: usize) -> std::borrow::Cow<'_, str> {
    match text.len() > most {
        true => cut_had(text, most, text.len()).into(),
        false => text.into(),
    }
}

/// [`cut`] of text that had `had` bytes, of which `text` holds at least the first `most`, as
/// `print`'s line reads only what fits of a string.
pub(crate) fn cut_had(text: &str, most: usize, had: usize) -> String {
    let mut end = most.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} [cut at {most} bytes of {had}]", &text[..end])
}
