//! Math that gives the same bits on every CPU, because the simulation needs that.
//!
//! The types are glam's, built without SIMD and with libm's functions. Every crate and game uses
//! them through here, so all share one version. [`libm`] is a Rust port of musl's libm. It has the
//! float functions, such as `libm::sinf`, that std leaves to the platform's C library. clippy.toml
//! bans std's versions.

pub use glam::*;
pub use libm;

/// Converts `radians` to degrees by one multiplication on every platform.
///
/// `f32::to_degrees` doesn't promise one multiplication. The constant is core's, so the result
/// matches what `f32::to_degrees` gives today.
pub fn to_degrees(radians: f32) -> f32 {
    radians * 57.29578
}

/// Converts `degrees` to radians by one multiplication, like [`to_degrees`].
pub fn to_radians(degrees: f32) -> f32 {
    degrees * (std::f32::consts::PI / 180.0)
}
