//! The simulations that run on the world: physics, animation, navigation, tile maps, falling sand,
//! hordes, factories, colonies, fields on tiles and the clock, and the players' input that ticks
//! read.
//!
//! - Each is components and resources in the world, stepped by a call in a layer's tick, such as
//!   [`step_physics`] or [`step_animation`]. Their state is the world's, so snapshots, hashes,
//!   recordings and peers carry it.
//! - It names nothing above it: no layer, window, sound or scripts. Code that needs them stays in
//!   gg-engine, and so do frame drawing and this crate's tests that need them. This crate names
//!   gg-renderer only for plain component data.
//! - Games use it through gg-engine, which re-exports it at the same paths:
//!   `gg_engine::RigidBody2D`, `gg_engine::step_physics`.
//! - Development builds (`dev`) add what the tool API's edits and the debug overlays read of the
//!   simulations.
//! - `testing` exposes the helpers and counters gg-engine's tests read of the simulations.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

// For the derives' code, which names `::gg_engine`, as games have only gg-engine.
extern crate gg_world as gg_engine;

pub mod animation;
pub mod belts;
pub mod camera_rig;
pub mod chunk_index;
pub mod clock;
/// The codes of gg-sim's errors and log events.
pub mod codes;
pub mod colony;
pub mod data;
pub mod fields;
pub mod fog_of_war;
pub mod footprint;
pub mod happenings;
pub mod hitboxes;
pub mod horde;
pub mod look;
pub mod machines;
pub mod motor_juice;
pub mod navigation;
pub mod networks;
pub mod parallax;
pub mod particles;
pub mod physics;
pub mod player_input;
pub mod sand;
pub mod schedule;
pub mod sleep;
pub mod terrain;
pub mod tile_gen;
pub mod tile_joins;
pub mod tile_light;
pub mod tile_map;
pub mod tile_rules;
pub mod tile_world;

// gg-world's modules and items keep their paths at the root, as in gg-engine.
#[cfg(any(test, doc))]
use gg_world::Tint;
#[cfg(doc)]
use gg_world::{Billboard, Resource};
use gg_world::{
    Component, Deferred, Entity, EntityId, Light, Model, ModelRoot, Name, Parent, Prefab,
    PrefabRoot, Reflect, StreamingSource, Tick, Transform, World,
};
#[cfg(test)]
use gg_world::{allocations, test_support as testing};
use gg_world::{ecs, jobs, models, reflect, skeleton};

use gg_core::{Error, Result};
#[cfg(doc)]
use gg_renderer::SpriteSheet;
use gg_renderer::{Circle, Sprite, Texture};

pub use animation::{
    AnimationParam, AnimationPlayer, AnimationState, AnimationStates, BakedSprite, BlendPoint,
    Curve, Ease, Flipbook, Gait, GaitPace, ParamCondition, ParamTest, ParamValue, Play, Playback,
    SheetClip, StateMotion, StateTransition, Tween, TweenValue, Tweens, WorldAnimation,
    step_animation,
};
pub use belts::{BELT_STEPS, Belt, BeltItem, BeltItems, ItemLooks, step_belts};
pub use camera_rig::{CameraFollow, CameraShake, step_cameras};
pub use chunk_index::{CHUNK, ChunkIndex, WorldChunks};
pub use clock::{Clock, Daylight, WorldClock};
pub use colony::{
    Colony, Haul, Job, JobClip, Need, Needs, PathGrid, RoomAt, RoomId, Stock, TILE_STEPS, Walker,
    Worker, WorldColony, step_colony,
};
pub use data::{Data, DataValue, ItemNames, Prototype, number_items};
pub use fields::{
    FieldCells, FieldChunk, FieldKind, FieldRule, FieldSource, FieldTrade, Fields, FireRule,
    Matter, TileFields, WorldFields, fields_at, step_fields,
};
pub use fog_of_war::{EXPLORED, FogOfWar, HideInFog, Sight};
pub use footprint::{Footprint, MOST_ACROSS, fits, footprints_on};
pub use hitboxes::{Hit, Hitbox, HitboxKind, Hitboxes};
pub use horde::{
    Collector2D, Horde2D, Pickup2D, Strike2D, SwarmContact, SwarmHit, SwarmSpawner2D, Swarmer2D,
    nearest_swarmer, strike_swarm,
};
pub use look::{Look, LookTurns, turn_looks};
pub use machines::{MACHINE_SLOTS, Machine, step_machines};
pub use motor_juice::MotorJuice;
pub use navigation::{
    NavAgent, NavMeshVolume, NavMeshVolume2D, Navigation, WorldNavigation, step_navigation,
};
pub use networks::{Pipe, PipeNetwork, Power, PowerNetwork, step_networks};
pub use parallax::Parallax;
pub use particles::{DespawnWhenDone, EmitterShape, ParticleBlend, ParticleEmitter};
pub use physics::{
    BodyType, BoxCollider2D, BoxCollider3D, Bullet2D, BulletEmitter2D, BulletHit,
    CapsuleCollider3D, CastShape, CastShape2D, CharacterController2D, CharacterController3D,
    CircleCollider2D, Contact, ContactEvent, Fired, Hit2D, Hit3D, Joint2D, Joint3D, JointKind2D,
    JointKind3D, MeshCollider3D, Physics2D, Physics3D, Ray, Ray2D, RigidBody2D, RigidBody3D,
    SphereCollider3D, step_physics,
};
pub use physics::{MotorEvent, PlatformerMotor, WorldPhysics};
pub use player_input::{ActionState, UiChange, WorldInput};
pub use sand::{
    Sand, SandCells, SandForm, SandMaterial, SandMotion, SandReaction, SandShape, paint_sand,
    world_sand,
};
pub use schedule::{Schedule, ScheduleArrived, ScheduleClip, ScheduleEntry, Spot};
pub use sleep::{Asleep, DeferredSleep, WorldSleep, wake_due};
pub use terrain::{Biome, Deposit, Site, Slope, TerrainGen};
pub use tile_gen::{Generator, TileGen};
pub use tile_joins::Joins;
pub use tile_light::{TileLamp, TileLight, TileShine};
pub use tile_map::{
    Tile, TileLegend, TileMap, carve_tiles, set_world_tile, world_fits, world_tile,
};
pub use tile_rules::{Neighbors, TileRule, TileRules};
pub use tile_world::{
    ChunkEdits, ChunkKey, OpenDoor, Peeks, Roof, RoomRoof, Stands, TileChunks, TileEdits,
    TileWorld, chunk_corner, chunk_of, set_world_floor, world_floor,
};

// Counting a unit test's allocations takes the test binary's own global allocator.
#[cfg(test)]
#[global_allocator]
static ALLOCATOR: allocations::Counting = allocations::Counting;

/// Keeps the simulations' extension traits of `World` and `Deferred` (`WorldPhysics`,
/// `DeferredSleep` and the like) to those types alone.
mod sealed {
    pub trait Sealed {}

    impl Sealed for crate::World {}
    impl Sealed for crate::Deferred {}
    #[cfg(any(test, feature = "testing"))]
    impl Sealed for crate::Horde2D {}
    #[cfg(any(test, feature = "testing"))]
    impl Sealed for crate::Physics3D {}
}
