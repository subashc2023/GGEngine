//! Tests of the world's modules that need what's above the world: layers, contexts, drawing,
//! recordings, packages and the simulations.
//!
//! They stay in gg-engine when the world becomes a crate of its own, and reach the world only as
//! the rest of the engine does.

mod deferred;
mod hierarchy;
mod interpolation;
mod measure;
mod memory;
mod nodes;
mod prefab;
mod scale;
mod scene_change;
