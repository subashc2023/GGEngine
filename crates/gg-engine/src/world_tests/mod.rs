//! Tests of gg-world's modules that need what's above the world: layers, contexts, drawing,
//! recordings, packages and the simulations.
//!
//! They reach the world only as the rest of the engine does, and its internals through gg-world's
//! `testing`.

mod deferred;
mod hierarchy;
mod interpolation;
mod measure;
mod memory;
mod nodes;
mod prefab;
mod scale;
mod scene_change;
