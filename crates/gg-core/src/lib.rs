//! The math, logging, profiling, errors, base64 and turns on the GPU that the other `gg-*` crates
//! use.
//!
//! It needs no other `gg-*` crate but gg-diag, whose codes and `About` its errors carry, and nothing
//! GPU- or window-specific. So any crate can use it.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

pub mod base64;
/// The codes of gg-core's log events, and of the engine's events logged in builds without gg-api.
pub mod codes;
mod error;
pub mod gpu_turn;
pub mod log;
pub mod math;
pub mod profile;

pub use error::{Error, Result};
