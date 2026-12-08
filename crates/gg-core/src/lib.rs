//! The math, logging, profiling, errors and base64 that the other `gg-*` crates use.
//!
//! It needs no other `gg-*` crate but gg-diag, whose codes and `About` its errors carry, and nothing
//! GPU- or window-specific. So any crate can use it.

pub mod base64;
mod error;
pub mod log;
pub mod math;
pub mod profile;

pub use error::{Error, Result};
