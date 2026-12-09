//! Tests of gg-sim's modules that need what's above the simulations: contexts and their registered
//! types, models read from glTF, drawing, layers and the main loop, and sessions' packing.
//!
//! They reach the simulations only as the rest of the engine does, and gg-sim's test helpers
//! through its `testing`.

mod animation_player;
mod animation_states;
mod clock;
mod colony;
mod horde;
mod navigation;
mod parallax;
mod particles;
mod physics;
mod tile_light;
mod tile_world_probe;
