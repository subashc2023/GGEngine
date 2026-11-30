//! The math, logging, profiling and errors that every other `gg-*` crate except `gg-macros` uses.
//!
//! It needs no other `gg-*` crate and nothing GPU- or window-specific, so any crate can use it.

mod error;
pub mod log;
pub mod math;
pub mod profile;

pub use error::{Error, Result};
