//! What apps build on. An app's `main` starts the engine, so there's no entry-point crate.
//!
//! - The main loop ticks at a fixed rate at any frame rate. The crate also has the window, input,
//!   and actions that name what a game does with the input.
//! - Layers change the world at its ticks. A game's own UI draws on the view's canvas. UI files of
//!   named nodes lay it out, and keys, pads and the mouse move its focus.
//! - The world holds entities and components, drawn between ticks. Each frame's render data goes
//!   to `gg-renderer` on its own thread, a frame behind. The job system splits a query's rows
//!   across threads.
//! - Reflection describes component types so tools reach them by name. The Inspector edits them.
//! - The world, its ECS, reflection and jobs are `gg-world`'s, and the simulations on it
//!   `gg-sim`'s. This crate re-exports both at the same paths ([`World`], [`ecs`], [`reflect`],
//!   [`step_physics`]), so games depend on gg-engine alone.
//! - Scripts are components that act at ticks.
//! - Physics, 2D and 3D, runs through rapier, and its state is a world resource.
//!   [`World::cast_ray`](crate::WorldPhysics::cast_ray) and
//!   [`World::cast_shape`](crate::WorldPhysics::cast_shape) find what a ray or a moving shape meets
//!   in 3D, and [`World::cast_ray_2d`](crate::WorldPhysics::cast_ray_2d) and
//!   [`World::cast_shape_2d`](crate::WorldPhysics::cast_shape_2d) in 2D.
//! - A seed draws random numbers alike on every machine ([`Rng`]). Logging goes to the run's JSON
//!   log through [`tracing`].
//! - Navigation bakes a navmesh from static colliders and finds paths over it. Agents walk the
//!   paths round each other.
//!   [`FogOfWar`] hides a tile map until [`Sight`]s explore it, and a [`Minimap`] shows the map
//!   small in a corner.
//! - [`Rewind`] keeps the world's last seconds of ticks and plays them back while an action is
//!   held ([`step_rewind`]).
//! - Animation has flipbooks and tweens. The frames emit and own particle emitters' particles.
//!   [`Hitboxes`] set per flipbook cell resolve into hits at each tick, as fighting games' do.
//! - A [`TileMap`]'s [`TileRules`] change its tiles by their neighbors, so fire spreads and water
//!   flows as data says. [`carve_tiles`] destroys its terrain. Its tiles may join their neighbors
//!   ([`Joins`]), so walls connect and coasts round.
//! - A [`TerrainGen`] makes terrain seen from above from a seed: biomes from noise, rivers, ore
//!   patches, and sites built by wave function collapse, for a map or a world without edges.
//! - A [`Sand`] grid's every cell is a material that falls, flows, burns or stays, as in a
//!   falling-sand game. [`paint_sand`] pours and digs it.
//! - Scenes and prefabs hold entities as canonical text. Worlds of cells, each cell a scene file,
//!   come in around streaming sources and go out as text as each tick ends.
//! - Operations are authoring changes with inverses, in a log that undoes and redoes them.
//! - Recordings hold a run's tick commands. They replay without a GPU to the same world, and name
//!   where a replay diverges.
//! - Per-frame measures go to the log and the Performance panel. A tool's view shows a grid in an
//!   axis plane.
//! - Assets are images as textures, and glTF models, whose nodes spawn as entities. Models have
//!   metallic-roughness materials the world's lights light. Built-in [`Shape`]s are models without
//!   a file. A [`Tint`] per entity goes over the colors it draws, and an [`Emissive`] adds to its
//!   models' emission. A [`Parallax`] layer scrolls by a share of the view's movement. Fonts are
//!   baked into fields that draw text crisp at any size, shaped and laid out.
//! - Audio runs through kira. Sounds that ticks queue and that layers play are panned and faded
//!   as the view hears them: a 2D view by where they show, a perspective camera by direction
//!   and distance. Music is decoded as it plays, loops, and plays one track at a time. Audio
//!   also has volume buses.
//! - Gamepads connect, report and shake as they come and go. Ticks and layers start a [`Rumble`],
//!   which only its player feels.
//! - Lockstep runs each tick between two peers on both peers' inputs.
//! - Windowed runs keep the pipeline cache's file.
//! - A [`Clock`] keeps the game's time of day, day, weekday and season, and the daylight they
//!   make. A [`Schedule`] walks its entity to places at times of day, by weekday and season.
//! - Hordes of tens of thousands of [`Swarmer2D`]s seek a target, keep apart on a grid, take
//!   bullets' and [`Strike2D`]s' hits, die and drop [`Pickup2D`]s, without a body each.
//! - Factories run at scale. A [`ChunkIndex`] finds what's where by chunk, an [`Asleep`] row costs
//!   ticks nothing until [`wake_due`] or an event wakes it, and a resting [`Machine`] nothing until
//!   its rest ends. A [`Belt`] moves its items as gaps, and [`Pipe`]s and [`Power`] pieces form
//!   networks that ticks solve whole ([`step_networks`]).
//!   [`Machine`]s craft the recipes mods declare in their [`Data`] ([`step_machines`]), and
//!   [`ItemNames`] keep a scene's items themselves as that data changes.
//! - Colonies run on tile grids ([`step_colony`]). [`Walker`]s find paths over a [`PathGrid`]'s
//!   regions, then its tiles; [`Worker`]s claim [`Job`]s one each; [`Needs`] send them to the jobs
//!   that fill them; a [`Haul`] has its worker carry items from one [`Stock`] to another; and rooms
//!   are flooded up to doors ([`World::room_at`](crate::WorldColony::room_at)). A tile world draws
//!   a roof over each room ([`RoomRoof`]) and doors open as walkers pass ([`OpenDoor`]).
//! - Fields on tiles: temperature, gas, liquid and fire on a tile world's tiles ([`TileFields`]),
//!   flowing and burning by the [`Matter`] its characters are made of, liquid down its levels,
//!   venting outdoors, traded with [`FieldSource`]s and machines, in chunks that sleep once settled
//!   ([`step_fields`]).
//!
//! Development builds (`dev`) add:
//!
//! - the project's manifest and assets' ID files;
//! - hot reload of shaders, textures, models, fonts, prefabs, UIs, sounds and music;
//! - the OS's file dialogs;
//! - egui's UI, which layers draw in `Layer::dev_ui`, through `DevUi`: the dock, its title bars,
//!   the Inspector and Performance panels, and a game's [`DebugOverlays`].
//!
//! Below is a game in one file: a square turning before a camera. [`prelude`] names what most games
//! use. `cargo gg new` makes a game like it, with its world in a scene file. `app` builds the game.
//! It names itself so `gg run` can restart the game in place with an edit to its types
//! ([`App::hot`]).
//!
//! ```no_run
//! use std::process::ExitCode;
//!
//! use gg_engine::Camera;
//! use gg_engine::math::DVec3;
//! use gg_engine::prelude::*;
//!
//! fn main() -> ExitCode {
//!     gg_engine::run(app())
//! }
//!
//! fn app() -> App {
//!     App::new("Hello").hot(app).layer(Hello).debug_overlays()
//! }
//!
//! struct Hello;
//!
//! impl Layer for Hello {
//!     fn attach(&mut self, cx: &mut Context) {
//!         let projection = Projection::Orthographic {
//!             height: 4.0,
//!             near: 0.1,
//!             far: 100.0,
//!         };
//!         let camera = Camera {
//!             projection,
//!             primary: true,
//!         };
//!         let above = Transform {
//!             translation: DVec3::Z * 10.0,
//!             ..Transform::IDENTITY
//!         };
//!         let world = cx.world_mut();
//!         world.spawn((above, camera));
//!         world.spawn((Transform::IDENTITY, Sprite::default()));
//!     }
//!
//!     fn ticks(&mut self) -> Option<Ticks> {
//!         Some(Ticks::each(|world, _| {
//!             let turn = Quat::from_rotation_z(Tick::DT.as_secs_f32());
//!             for (at, _) in world.query_mut::<(&mut Transform, &Sprite)>() {
//!                 at.rotation = (turn * at.rotation).normalize();
//!             }
//!         }))
//!     }
//! }
//! ```

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]
#![cfg_attr(
    not(feature = "dev"),
    allow(
        rustdoc::broken_intra_doc_links,
        reason = "docs name what only `dev` has, and the workspace's docs, made with it, check them"
    )
)]

// For the derives' code, which names `::gg_engine`.
extern crate self as gg_engine;

mod actions;
// The tool API's viewpoints, for tools that show the game's view, like the editor.
#[doc(hidden)]
pub mod api;
mod args;
#[cfg(feature = "dev")]
mod asset_watch;
// macOS's precise timers come from C functions. Calling them is unsafe code, allowed only in this
// module.
#[allow(unsafe_code)]
mod alarm;
mod assets;
mod audio;
// Asking the OS to keep the display on is unsafe, allowed only in this module.
#[allow(unsafe_code)]
mod awake;
mod bake;
#[cfg(feature = "dev")]
mod bounds;
// Setting an environment variable needs unsafe code, allowed only in this module.
#[allow(unsafe_code)]
mod bundle;
mod camera;
mod canvas;
mod cells;
// Only `dev` has the UI.
#[cfg(feature = "dev")]
mod chrome;
/// The codes of gg-engine's errors and log events.
pub mod codes;
#[doc(hidden)]
pub mod cook;
mod cooked;
// Without `dev`'s UI, `none.rs` holds a layer that does nothing.
#[cfg(feature = "dev")]
mod debug_overlays;
#[cfg(not(feature = "dev"))]
#[path = "debug_overlays/none.rs"]
mod debug_overlays;
#[cfg(feature = "dev")]
pub mod dialog;
mod dirs;
// Without `dev`'s UI, only where a panel first docks, which `App::dock` takes.
#[cfg(feature = "dev")]
pub mod dock;
#[cfg(not(feature = "dev"))]
#[path = "dock/docked.rs"]
pub mod dock;
mod draw;
mod edits;
mod event;
mod fatal;
// The flagship's whole world, for its probe and tests.
#[cfg(test)]
mod flagship;
mod font;
mod frame_rate;
mod front_end;
#[cfg(feature = "dev")]
mod game_scale;
mod game_ui;
mod gltf;
pub mod grant;
pub mod grid;
mod hang;
#[cfg(feature = "dev")]
mod hot_reload;
mod image;
mod input;
mod input_device;
mod player_settings;
// Installing the OS's Ctrl+C handler needs unsafe code, allowed only in this module.
#[allow(unsafe_code)]
mod interrupt;
mod launch;
// Without `dev`'s UI, `none.rs` holds the Inspector's items games name, doing nothing.
#[cfg(feature = "dev")]
pub mod inspector;
#[cfg(not(feature = "dev"))]
#[path = "inspector/none.rs"]
pub mod inspector;
mod layer;
mod loader;
mod luau;
// Giving macOS's Quit another meaning takes Objective-C's runtime: unsafe code, allowed only in
// this module.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac_quit;
mod main_loop;
// The process's memory counts come from C functions on Windows and macOS. Calling them is unsafe
// code, allowed only in this module.
#[allow(unsafe_code)]
mod memory;
// The OS's message box comes from C functions on Windows and macOS. Calling them is unsafe code,
// allowed only in this module.
#[allow(unsafe_code)]
mod message_box;
mod minimap;
mod model;
mod modeler;
mod mods_in_play;
mod mouse_look;
#[cfg(test)]
mod mutation;
mod net;
mod opaque;
mod pace;
mod package;
mod pads;
// subsecond patches the game's code only through unsafe code, allowed only in this module.
#[cfg(feature = "dev")]
#[allow(unsafe_code)]
mod patch;
mod perf;
mod pipeline_cache;
mod placement;
mod pointer;
mod prefab;
// For tests, which replay recordings.
#[doc(hidden)]
pub mod recording;
mod render_thread;
#[cfg(feature = "dev")]
mod restart;
mod rewind;
mod rumble;
mod scene_files;
mod script;
mod shape;
#[cfg(test)]
mod sim_tests;
mod skins;
mod snapshot;
mod state;
mod sync_test;
// Each OS's readings of the machine allow unsafe code in their own modules.
mod system;
#[cfg(test)]
mod testing;
#[cfg(feature = "dev")]
mod thumbnail;
// Only `dev` has the UI.
#[cfg(feature = "dev")]
mod view_input;
// Only `dev` has the UI.
#[cfg(feature = "dev")]
mod viewports;
mod window;
// Windows' own frame around a window whose title bar the UI draws needs a window procedure in
// front of winit's. Installing it is unsafe, allowed only in this module.
#[cfg(all(target_os = "windows", feature = "dev"))]
#[allow(unsafe_code)]
mod windows_frame;
// An owner-only file, such as the tool API's session file or a host's key file, needs its own
// security descriptor on Windows. Passing it is unsafe, allowed only in this module.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows_private;
// The main thread's wait for the render thread answers its windows' messages meanwhile.
// Answering them is unsafe, allowed only in this module.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows_wait;
#[cfg(test)]
mod world_tests;

use gg_core::files;
// gg-world's modules keep their paths at the root.
#[doc(hidden)]
pub use gg_world::jobs;
#[cfg(test)]
use gg_world::{allocations, test_support};
use gg_world::{
    asks, billboard, cell_state, environment, interpolation, light, models, name, owner, placed,
    registry, rng, scene_change, sheet, skeleton, sky, tick, time_scale, tint, transform,
};
use gg_world::{cut, cut_had};
#[doc(inline)]
pub use gg_world::{ecs, reflect};
// gg-sim's modules keep their paths at the root too.
use gg_sim::{
    animation, belts, camera_rig, chunk_index, clock, colony, data, fields, fog_of_war, footprint,
    happenings, hitboxes, horde, look, machines, motor_juice, navigation, networks, parallax,
    particles, physics, player_input, sand, schedule, sleep, terrain, tile_gen, tile_joins,
    tile_light, tile_map, tile_rules, tile_world,
};

/// The codes of the world's errors and log events, which gg-world declares. [`codes`](mod@codes)
/// holds the rest of the engine's.
pub use gg_world::codes as world_codes;

use std::ffi::OsString;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use args::Args;
use package::{Files, Package};

pub use actions::{
    ActionFile, ActionName, Actions, Binding, BoundAction, BoundSlot, Change, Control, Controls,
    Direction, SlotWay, Source, Taken,
};
pub use animation::{
    AnimationParam, AnimationPlayer, AnimationState, AnimationStates, BakedSprite, BlendPoint,
    Curve, Ease, Flipbook, Gait, GaitPace, ParamCondition, ParamTest, ParamValue, Play, Playback,
    SheetClip, StateMotion, StateTransition, Tween, TweenValue, Tweens, WorldAnimation,
    step_animation,
};
pub use audio::{Bus, Music, Place, Sound, SoundLoop, SoundOptions, WorldAudio};
#[cfg(feature = "dev")]
pub use audio::{
    Comparison, DecodedSound, NoiseBand, PitchLine, PitchPoint, SoundBrush, SoundFit, SoundImage,
    SoundLines, SoundNumber, SoundRecorder, SoundRefined, SoundSpan, SoundStroke, refine_sound,
    spectrogram,
};
pub use belts::{BELT_STEPS, Belt, BeltItem, BeltItems, ItemLooks, step_belts};
pub use billboard::Billboard;
pub use camera::{
    Camera, CameraAction, FlyAction, FlyCameraController, OrthographicCameraController, PixelArt,
};
pub use camera_rig::{CameraFollow, CameraShake, step_cameras};
pub use canvas::{CANVAS_HEIGHT, Canvas};
pub use cell_state::{Cell, Cells, Streamed, StreamingSource, WorldCells};
pub use chunk_index::{CHUNK, ChunkIndex, WorldChunks};
pub use clock::{Clock, Daylight, WorldClock};
pub use colony::{
    Colony, Haul, Job, JobClip, Need, Needs, PathGrid, RoomAt, RoomId, Stock, TILE_STEPS, Walker,
    Worker, WorldColony, step_colony,
};
pub use data::{Data, DataValue, ItemNames, Prototype, number_items};
pub use debug_overlays::DebugOverlays;
#[cfg(feature = "dev")]
#[doc(inline)]
pub use dock::DevUi;
pub use ecs::Deferred;
#[doc(inline)]
pub use ecs::{Bundle, Component, Entity, EntityId, Parent, Query, Resource, World};
/// The UI library [`Layer::dev_ui`] draws with. Apps use it from here to share the engine's
/// version.
#[cfg(feature = "dev")]
pub use egui;
pub use environment::Environment;
pub use event::{Event, Key, MouseButton, Pad, PadButton, Scroll, Stick, Trigger};
pub use fields::{
    FieldCells, FieldChunk, FieldKind, FieldRule, FieldSource, FieldTrade, Fields, FireRule,
    Matter, TileFields, WorldFields, fields_at, step_fields,
};
pub use fog_of_war::{EXPLORED, FogOfWar, HideInFog, Sight};
pub use font::{Align, Text, TextEffects, TextStyle};
pub use footprint::{Footprint, MOST_ACROSS, fits, footprints_on};
pub use front_end::{FrontEnd, GameSetting, GameSettingKind, Level};
pub use game_ui::{
    GameUi, GameUis, UiData, UiEvent, UiHost, UiItemWriter, UiKey, UiListWriter, UiRect, UiValue,
    UiWay, key_of, number_of,
};
/// The engine's vectors, matrices and quaternions. Apps use them from here to share the engine's
/// version.
pub use gg_core::math;
/// The engine's error, with its stable code, and its result.
pub use gg_core::{Error, Result};
/// Logs an [`Error`] with its code, `About` fields and cause chain.
pub use gg_core::{log_debug, log_error, log_warn};
/// Tracy zones, plots and frame marks. They compile to nothing without the `tracy` feature. Apps
/// use them from here: `let _zone = gg_engine::zone!();`.
pub use gg_core::{plot, profile, zone};
/// Declares a game's codes in its `codes.rs`, as each engine crate declares its own: a constant
/// for each code, whose one doc line says what it means.
///
/// A game's codes are its own, outside the engine's registry. [`tracing`] shows one logged.
pub use gg_diag::codes;
/// A mesh with its shader and parameters, their types erased so an entity can have one.
///
/// The engine draws it with the world.
pub use gg_renderer::MeshDraw;
/// What layers add and draw through their [`Context`], and what goes with it.
///
/// - What layers add and draw: sprites, sprite sheets, circles, meshes, shaders for their vertex
///   types (each added with its blend), the data those read ([`ShaderData`]), textures and samplers.
/// - The view's viewpoint and projection (a [`Camera`] has one too) and its place in the window.
/// - An [`Environment`]'s tonemapper, antialiasing, auto exposure, atmosphere, color grading,
///   ambient occlusion, bounce light, fog, reflections, depth of field, motion blur and lens.
/// - The least render scale ([`Context::set_render_scale`]).
/// - How the player's settings show it on their display ([`Context::display_output`]).
/// - What's still streaming to the GPU ([`Context::loading`]).
pub use gg_renderer::{
    AmbientOcclusion, Antialiasing, Atmosphere, AutoExposure, Blend, BounceLight, Circle,
    ColorGrading, ColorVision, DepthOfField, DisplayLight, DisplayOutput, Fog, Hdr, Lens,
    MIN_RENDER_SCALE, Mesh, MotionBlur, Panel, Projection, Reflections, Sampler, Shader,
    ShaderData, Sprite, SpriteSheet, Streaming, Tells, Texture, TiltShift, Tonemapper, Viewpoint,
    Viewport,
};
// For the code `#[derive(ShaderData)]` writes.
#[doc(hidden)]
pub use gg_renderer::{DataField, DataLayout, NoUninit};
#[doc(inline)]
pub use grant::Grant;
pub use hitboxes::{Hit, Hitbox, HitboxKind, Hitboxes};
pub use horde::{
    Collector2D, Horde2D, Pickup2D, Strike2D, SwarmContact, SwarmHit, SwarmSpawner2D, Swarmer2D,
    nearest_swarmer, strike_swarm,
};
pub use image::decode_rgba8;
pub use input::Input;
pub use input_device::{InputDevice, PadKind};
#[doc(inline)]
pub use inspector::Inspector;
use layer::Stack;
pub use layer::{
    Commands, Context, Layer, Loading, LookMotion, Monitor, Pick, Queue, Queued, Ticker, Ticks,
    UiFolder, Window, WindowMode,
};
pub use light::{Light, LightKind};
pub use look::{Look, LookTurns, turn_looks};
pub use luau::{GameMod, Mods, Scripts};
pub use machines::{MACHINE_SLOTS, Machine, step_machines};
use main_loop::run_headless;
pub use minimap::{MapMarker, Minimap};
pub use models::{Model, ModelNode, ModelRoot};
pub use motor_juice::MotorJuice;
pub use mouse_look::{CursorGrab, Grab};
pub use name::Name;
pub use navigation::{
    NavAgent, NavMeshVolume, NavMeshVolume2D, Navigation, WorldNavigation, step_navigation,
};
pub use net::{LocalRelay, SessionPhase, SessionStatus};
pub use networks::{Pipe, PipeNetwork, Power, PowerNetwork, step_networks};
pub use owner::Owner;
pub use parallax::Parallax;
pub use particles::{DespawnWhenDone, EmitterShape, ParticleBlend, ParticleEmitter};
pub use perf::PerfPanel;
pub use physics::{
    BodyType, BoxCollider2D, BoxCollider3D, Bullet2D, BulletEmitter2D, BulletHit,
    CapsuleCollider3D, CastShape, CastShape2D, CharacterController2D, CharacterController3D,
    CircleCollider2D, Contact, ContactEvent, Fired, Hit2D, Hit3D, Joint2D, Joint3D, JointKind2D,
    JointKind3D, MeshCollider3D, Physics2D, Physics3D, Ray, Ray2D, RigidBody2D, RigidBody3D,
    SphereCollider3D, step_physics,
};
pub use physics::{MotorEvent, PlatformerMotor, WorldPhysics};
pub use player_input::{ActionState, UiChange, WorldInput};
pub use player_settings::{
    AntialiasingChoice, ColorFilter, Graphics, PlayerSettings, ShadowChoice,
};
pub use pointer::{Pointer, PointerKind};
use recording::Recorder;
pub use reflect::Reflect;
pub use registry::Font;
pub use registry::{Prefab, PrefabRoot};
pub use rewind::{Rewind, step_rewind};
pub use rng::Rng;
pub use rumble::{Rumble, WorldRumble};
pub use sand::{
    Sand, SandCells, SandForm, SandMaterial, SandMotion, SandReaction, SandShape, paint_sand,
    world_sand,
};
pub use schedule::{Schedule, ScheduleArrived, ScheduleClip, ScheduleEntry, Spot};
pub use script::{Script, run_scripts};
pub use shape::Shape;
pub use sky::Sky;
pub use sleep::{Asleep, DeferredSleep, WorldSleep, wake_due};
use snapshot::Snapshot;
pub use terrain::{Biome, Deposit, Site, Slope, TerrainGen};
#[cfg(feature = "dev")]
pub use thumbnail::{Thumbnail, Thumbnails, has_thumbnail};
pub use tick::Tick;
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
pub use time_scale::{MAX_TIME_SCALE, MIN_TIME_SCALE};
pub use tint::{Emissive, Tint};
/// Logging, the way the engine logs: to the run's JSON log, which `gg logs` reads, and to its
/// console.
///
/// Log with fields. A warning or error has a stable code, which the game declares
/// ([`codes!`]). Info and above reach the log without `RUST_LOG`.
///
/// ```
/// use gg_engine::prelude::*;
///
/// gg_engine::codes! {
///     /// A scene names no spawn point, so the player starts at the origin.
///     GAME_NO_SPAWN = "game.no_spawn";
/// }
///
/// let name = "arena";
/// warn!(code = GAME_NO_SPAWN.as_str(), %name, "no spawn point");
/// ```
pub use tracing;
pub use transform::Transform;

// Counting a unit test's allocations takes the test binary's own global allocator.
#[cfg(test)]
#[global_allocator]
static ALLOCATOR: allocations::Counting = allocations::Counting;

/// Keeps the extension traits of `World` and `Deferred` (`WorldPhysics`, `DeferredSleep` and the
/// like) to those types alone.
mod sealed {
    pub trait Sealed {}

    impl Sealed for crate::World {}
    impl Sealed for crate::Deferred {}
}

/// What most games name, for `use gg_engine::prelude::*;`.
pub mod prelude {
    pub use crate::math::{Mat4, Quat, Vec2, Vec2Swizzles, Vec3, Vec3Swizzles, Vec4, Vec4Swizzles};
    pub use crate::tracing::{debug, error, info, warn};
    pub use crate::{
        ActionFile, ActionName, ActionState, Actions, Align, App, Binding, Blend, Bus, Camera,
        Change, Circle, Commands, Component, Context, Control, Controls, Direction, Emissive,
        Entity, Error, Event, Font, FrontEnd, GameUi, GameUis, Key, Layer, Mesh, Model, ModelRoot,
        MouseButton, Name, NavAgent, PadButton, Place, Projection, Queue, Queued, Ray, Ray2D,
        Reflect, Rng, Rumble, Scripts, Shader, ShaderData, Shape, Sound, SoundLoop, Source, Sprite,
        Stick, TextEffects, TextStyle, Tick, Ticker, Ticks, Tint, Transform, UiChange, UiEvent,
        UiFolder, UiValue, World, key_of, number_of, step_animation, step_navigation, step_physics,
        step_rewind,
    };
    // A `Transform`'s translation, and the bodies and colliders most games make.
    pub use crate::math::{DVec2, DVec3};
    pub use crate::{
        BodyType, BoxCollider2D, BoxCollider3D, CapsuleCollider3D, CharacterController3D,
        CircleCollider2D, Physics2D, Physics3D, RigidBody2D, RigidBody3D, SphereCollider3D,
    };
    pub use crate::{CameraFollow, CameraShake, step_cameras};
    // What the engine adds to `World`, in scope for its methods: `world.cast_ray(..)` and the like.
    pub use crate::{
        WorldAnimation as _, WorldAudio as _, WorldCells as _, WorldChunks as _, WorldClock as _,
        WorldColony as _, WorldFields as _, WorldInput as _, WorldNavigation as _,
        WorldPhysics as _, WorldRumble as _, WorldSleep as _,
    };
    // What the engine adds to `Deferred`: `deferred.sleep(..)` and `deferred.wake(..)`.
    pub use crate::DeferredSleep as _;
}

const BUILD: &str = if cfg!(debug_assertions) {
    "debug"
} else {
    "release"
};

/// An app's name and layers. Its `main` is
/// `gg_engine::run(gg_engine::App::new("Sandbox").layer(Sandbox::new()))`.
pub struct App {
    name: &'static str,
    /// What keys the player's folders in place of the name ([`identifier`](Self::identifier)).
    identifier: Option<String>,
    /// What does in place of `identifier`, from the manifest or the package.
    project_identifier: Option<String>,
    /// The package's file stem, which keys a [`from_package`](Self::from_package) app's folders
    /// under `GGEngine` in place of its name, unless it has an identifier.
    package_stem: Option<String>,
    stack: Stack,
    #[cfg(feature = "dev")]
    custom_title_bar: bool,
    /// The game view's panel. The dock then fills the main window.
    #[cfg(feature = "dev")]
    view_panel: Option<&'static str>,
    /// Where panels first dock, in the app's order.
    #[cfg(feature = "dev")]
    docked: Vec<(&'static str, dock::Docked)>,
    /// In points.
    window_size: [u32; 2],
    /// Whether the window first opens filling its monitor, if the app says
    /// ([`opens_fullscreen`](Self::opens_fullscreen)).
    fullscreen: Option<bool>,
    /// A PNG's bytes.
    icon: Option<&'static [u8]>,
    /// The game's title, menus and settings ([`App::front_end`]).
    front_end: Option<Rc<FrontEnd>>,
    /// The pointer's PNG and its hotspot ([`App::pointer`]).
    pointer: Option<(&'static [u8], [u32; 2])>,
    /// Seeds the world's IDs; `None` draws a random seed.
    seed: Option<u64>,
    /// Headless frames' spacing; `None` is a tick each.
    headless_step: Option<Duration>,
    /// What the layers' assets are named from ([`root`](Self::root)).
    root: Option<PathBuf>,
    /// Set by [`project`](Self::project).
    is_project: bool,
    #[cfg(feature = "dev")]
    project_dir: Option<PathBuf>,
    /// The manifest [`project`](Self::project) read, or why it couldn't.
    project: Option<Result<Manifest>>,
    /// The start scene, from the manifest or the package.
    start: Option<PathBuf>,
    /// The relay, from the manifest or the package. The run's own sessions meet through it unless
    /// `--relay` names another.
    relay: Option<String>,
    /// The UIs' theme, from the manifest or the package, by its path from the asset root.
    theme: Option<String>,
    /// The fonts text falls back to, from the manifest or the package, by their paths from the
    /// asset root.
    fallback_fonts: Vec<String>,
    /// Set by [`from_package`](Self::from_package).
    from_package: bool,
    /// Where the run reads files under its asset root: the package once opened, else the disk.
    files: Files,
    /// `--mods`'s folder, in place of the installed mods.
    mods: Option<PathBuf>,
    /// The record of installed mods in play, in a run that keeps one ([`mods_in_play`]).
    mods_in_play: Option<std::sync::Arc<mods_in_play::Record>>,
    /// Set by [`hang_limit`](Self::hang_limit).
    hang_limit: Option<u32>,
    /// When [`run`] began. The run's load is timed from it.
    started: Option<Instant>,
    /// How the game starts again, as the player's settings may ask: `None` where the run's
    /// arguments aren't its executable's ([`run_with`]).
    again: Option<hang::Again>,
    /// Whether the run is the game's launcher, which loads nothing of the game
    /// ([`launches`](Self::launches)).
    launcher: bool,
    /// How sessions the layers host and join start ([`Context::host`]).
    ///
    /// The run's arguments fill it in, except [`rollback`](Self::rollback).
    own_sessions: layer::OwnSessions,
    /// Set by [`embeds_game`](Self::embeds_game).
    embeds_game: bool,
    /// Whether frames may trace bounce light and reflections in builds without `dev`
    /// ([`bounce_light`](Self::bounce_light)).
    bounce_light: bool,
    /// The function that builds the app, called again by a restart in place ([`hot`](Self::hot)).
    #[cfg(feature = "dev")]
    hot: Option<fn() -> App>,
}

impl App {
    /// `name` titles the window and names the log file.
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            identifier: None,
            project_identifier: None,
            package_stem: None,
            stack: Stack::default(),
            #[cfg(feature = "dev")]
            custom_title_bar: false,
            #[cfg(feature = "dev")]
            view_panel: None,
            #[cfg(feature = "dev")]
            docked: Vec::new(),
            window_size: [1280, 720],
            fullscreen: None,
            icon: None,
            front_end: None,
            pointer: None,
            seed: None,
            headless_step: None,
            root: None,
            is_project: false,
            #[cfg(feature = "dev")]
            project_dir: None,
            project: None,
            start: None,
            theme: None,
            fallback_fonts: Vec::new(),
            relay: None,
            from_package: false,
            files: Files::default(),
            mods: None,
            mods_in_play: None,
            hang_limit: None,
            started: None,
            again: None,
            launcher: false,
            own_sessions: layer::OwnSessions::default(),
            embeds_game: false,
            bounce_light: false,
            #[cfg(feature = "dev")]
            hot: None,
        }
    }

    /// Names `app`, the function that builds this app, so a development build under `gg run` can
    /// restart in place.
    ///
    /// An edit to the game's own crate that changes a type, a field or what only startup reaches
    /// then applies as a patch. The game builds itself again with the patch, keeping its process,
    /// window and world. `main` runs what `app` returns, as usual:
    ///
    /// ```no_run
    /// use gg_engine::App;
    ///
    /// fn app() -> App {
    ///     App::new("Game").hot(app)
    /// }
    ///
    /// fn main() -> std::process::ExitCode {
    ///     gg_engine::run(app())
    /// }
    /// ```
    ///
    /// The restart takes the layers of the app `app` builds, and what the run's flags set. Layers
    /// that `main` adds to the app are dropped. The restart is refused for an app whose name, seed,
    /// project, root, window size, title bar, view panel or docking differ from this one's. The
    /// game rebuilds instead. Detached threads the layers spawn outlive `subsecond::apply_patch`
    /// and keep running their old code until they end, so hotpatched games should run parallel work
    /// on [`jobs`] (`gg_world::jobs`) instead. A build without `dev` ignores `hot`.
    #[must_use]
    pub fn hot(self, app: fn() -> App) -> Self {
        let _ = app;
        Self {
            #[cfg(feature = "dev")]
            hot: Some(app),
            ..self
        }
    }

    /// Makes sessions the layers start predict the other peer's inputs and roll back where a
    /// prediction missed.
    ///
    /// The sessions are those of [`Context::host`] and [`Context::join`]. This is like `--rollback`
    /// for a session the run's flags start. Both runs of one build agree, as a session's peers
    /// must. Without it, the sessions go in lockstep.
    #[must_use]
    pub fn rollback(mut self) -> Self {
        self.own_sessions.rollback = true;
        self
    }

    /// Enables bounce light and ray-traced reflections for scenes that ask for them
    /// ([`Environment::bounce_light`], [`Reflections::ray_traced`]).
    ///
    /// Off by default in builds without `dev`, so 2D games and tools without either pay no
    /// ray-query or BVH memory overhead. Development builds always keep tracing ready so scenes
    /// can toggle them live. There, a scene that asks for either in an app that doesn't call this
    /// warns once (`engine.untraced`), because its shipped build has neither.
    #[must_use]
    pub fn bounce_light(mut self) -> Self {
        self.bounce_light = true;
        self
    }

    /// Names the app's source by its digest, `env!("GG_SOURCE")`.
    ///
    /// A build script running `gg_api::build::emit()` sets `GG_SOURCE` (gg-api's `build` says what
    /// it reads). A session's hello names the build by this digest and the package's. So runs of
    /// one source and package join whichever OS or machine built them (ARCHITECTURE.md's
    /// Networking). A run reading files from disk, like a development build without `--package`,
    /// is named only by its source. Without a source, the executable's digest names the app, and
    /// no build on another OS or machine shares it.
    ///
    /// # Panics
    ///
    /// - If `digest` isn't 16 hex digits, as `GG_SOURCE` is.
    #[must_use]
    pub fn source(mut self, digest: &'static str) -> Self {
        assert!(
            digest.len() == 16 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "a source's digest is 16 hex digits, as `GG_SOURCE` is, not {digest:?}"
        );
        self.own_sessions.build.source = Some(digest);
        self
    }

    /// Keys the player's folders by `identifier`, such as `com.studio.game`, in place of the app's
    /// name.
    ///
    /// The folders hold saves ([`Context::save_state`]), installed mods and the window's place.
    /// Without an identifier, they're the OS's per-user folders' `GGEngine/<name>`, which another
    /// engine game of that name shares. With one, they're the identifier's own folder there, such
    /// as `~/Library/Application Support/com.studio.game` on macOS. Logs and caches stay under the
    /// name.
    ///
    /// This is for an app that isn't a [project](Self::project)'s game. A project names its
    /// `identifier` in its manifest, which holds in place of this one, and which names its macOS
    /// bundle too.
    ///
    /// # Panics
    ///
    /// - If `identifier` isn't 1 to 255 ASCII letters, digits, `.`, `-` and `_`, or starts with
    ///   `.`, so that it names one folder on every OS.
    #[must_use]
    pub fn identifier(mut self, identifier: &str) -> Self {
        assert!(
            dirs::is_folder_name(identifier),
            "an app's identifier is 1 to 255 ASCII letters, digits, `.`, `-` and `_`, not \
             starting with `.`, not {identifier:?}"
        );
        self.identifier = Some(identifier.to_owned());
        self
    }

    /// The per-user folder for the app's files of `kind`, keyed as
    /// [`identifier`](Self::identifier) says. `None` without the OS's variables.
    pub(crate) fn user_dir(&self, kind: dirs::Kind) -> Option<PathBuf> {
        let (os, var) = (std::env::consts::OS, |name: &str| std::env::var_os(name));
        let identifier = self
            .project_identifier
            .as_ref()
            .or(self.identifier.as_ref());
        match (identifier, &self.package_stem) {
            (Some(identifier), _) => dirs::own_dir(identifier, kind, os, var),
            (None, Some(stem)) => dirs::dir(stem, kind, os, var),
            (None, None) => dirs::dir(self.name, kind, os, var),
        }
    }

    /// The run's record of installed mods in play ([`mods_in_play`]), for a run that keeps one.
    ///
    /// Where the last run left names in it, this asks the player whether to start without those
    /// mods, in a box that blocks. `None` without a folder of installed mods, so a game without
    /// mods makes no files.
    fn record_mods(&self, restarted: bool) -> Option<mods_in_play::Record> {
        let dir = self.user_dir(dirs::Kind::Data)?;
        let installed = self.mods.clone().unwrap_or_else(|| dir.join("mods"));
        if !installed.is_dir() {
            return None;
        }
        let (mut record, names) = mods_in_play::Record::open(&dir, restarted)?;
        if !names.is_empty() {
            match mods_in_play::ask(self.name, &names) {
                mods_in_play::Answer::With => {}
                mods_in_play::Answer::Without => record.hold(names, true),
                mods_in_play::Answer::None => record.hold(names, false),
            }
        }
        Some(record)
    }

    /// Has the run end as hung after `seconds` in any watched region, in place of each region's
    /// limit, for a test of a run that hangs.
    #[doc(hidden)]
    #[must_use]
    pub fn hang_limit(mut self, seconds: u32) -> Self {
        self.hang_limit = Some(seconds);
        self
    }

    /// Gives the window the icon `png`, a PNG's bytes, such as `include_bytes!(env!("GG_ICON"))`.
    ///
    /// gg-api's `build` names `GG_ICON` from the manifest. Only Windows and X11 show a window's own
    /// icon. A PNG that doesn't decode warns `engine.icon`, and the window opens without it.
    #[must_use]
    pub fn icon(mut self, png: &'static [u8]) -> Self {
        self.icon = Some(png);
        self
    }

    /// Gives the game the engine's front end: its logos, title, menus, settings, pause and exit,
    /// with what `front_end` says of them.
    ///
    /// - A run a player opens starts on it. A tool's, a headless one and a server sleep, as if the
    ///   game had none, unless `--menu` opens it.
    /// - The scenes the player chooses open with no code of the game's ([`Event::OpenScene`]).
    /// - A tick goes on to the next level behind the same fade by [`World::open_level`].
    /// - Escape and a pad's Start pause the game, unless a layer handles their event.
    /// - The player's settings apply, and are kept across runs
    ///   ([`Context::player_settings`]).
    #[must_use]
    pub fn front_end(mut self, front_end: FrontEnd) -> Self {
        self.front_end = Some(Rc::new(front_end));
        self
    }

    /// How a run of this app with `args` opens its front end. `restored` is whether the run starts
    /// from a snapshot.
    pub(crate) fn opens(&self, args: &args::Args, restored: bool) -> front_end::Opens {
        match self.front_end {
            Some(_) => front_end::Opens::of(args, restored),
            None => front_end::Opens::Asleep,
        }
    }

    /// Whether a run of this app with `args` is the game's launcher, where the player `keeps` it
    /// on ([`FrontEnd::launcher`]). `keeps` reads a file, so it's asked last.
    ///
    /// A plain windowed run that opens on the menus is, unless the launcher is behind it already
    /// (`--launched`, `--restarted`). A tool's run, a headless one, a replay, and one whose
    /// arguments aren't its executable's ([`run_with`]) never are, because the game's run couldn't
    /// start as they did.
    fn launches(&self, args: &args::Args, keeps: impl FnOnce() -> bool) -> bool {
        let has = (self.front_end.as_ref()).is_some_and(|front_end| front_end.launcher);
        let menus = self.opens(args, args.restore.is_some()) == front_end::Opens::OnMenus;
        let tools = args.supervised || args.embedded || args.stopped || args.paused;
        let plain = !tools && !args.headless && args.replay.is_none();
        let behind = args.launched || args.restarted;
        has && menus && plain && !behind && self.again.is_some() && keeps()
    }

    /// Shows the image `png`, a PNG's bytes, as the game's pointer in place of the OS's cursor.
    ///
    /// `hotspot` is what it points with, in the image's pixels from its top left. The image's
    /// longer side shows 32 logical pixels long, times the player's size
    /// ([`PlayerSettings::pointer_size`]). It's made at the size it shows at, so a large image,
    /// such as 256 pixels square, stays sharp at every size and on every display.
    ///
    /// A PNG that doesn't decode, or a hotspot outside it, warns `engine.pointer`, and the engine's
    /// white arrow shows. Without this, the OS's cursor shows until the player's settings apply
    /// ([`Context::set_player_settings`]), as a front end's do at the start. Then that arrow shows.
    #[must_use]
    pub fn pointer(mut self, png: &'static [u8], hotspot: [u32; 2]) -> Self {
        self.pointer = Some((png, hotspot));
        self
    }

    /// Names each asset the layers add from a file by its path relative to `root`.
    ///
    /// The path has `/` between parts, such as `assets/logo.png`. `root` is the game's directory,
    /// `env!("CARGO_MANIFEST_DIR")`. Scenes, snapshots, recordings and the tool API name textures
    /// this way, so another run or machine finds them. Without a root, or for a file outside it,
    /// an asset is named by the path the layer gave.
    ///
    /// A relative path a layer gives is from the root too ([`Context::resolve_path`]).
    ///
    /// In a development build, each texture, model, font and prefab under `root` has an ID in an ID
    /// file beside it. A run serving the tool API writes missing ID files. A lockstep joiner is the
    /// exception: its host writes them. See ARCHITECTURE.md's Project state.
    #[must_use]
    pub fn root(mut self, root: impl Into<PathBuf>) -> Self {
        self.root = Some(root.into());
        self
    }

    /// Makes the app the game of the project whose manifest, `project.ron`, is in `dir`.
    ///
    /// `dir` is the game's directory, `env!("CARGO_MANIFEST_DIR")` (ARCHITECTURE.md's Project
    /// state). The layers' assets are named from the project's asset root, like
    /// [`root`](Self::root). [`Context::load_start_scene`] loads its start scene. Its UIs draw by
    /// its `theme`, until a layer sets another ([`Context::set_ui_theme`]). Text falls back to its
    /// `fallback_fonts`, which load as the run starts, for characters its own font lacks. Its
    /// `identifier` keys the player's folders, like [`identifier`](Self::identifier) says. The
    /// tool API's session file names the manifest, so tools inside the project find the run. A
    /// manifest that doesn't read ends the run as it starts, with its error.
    ///
    /// A build without `dev` ignores `dir` and reads no manifest. Shipping builds run from cooked
    /// data: the game's package, which `tools/cook` writes. The package holds the asset root's
    /// files, rooted under the package's directory rather than the builder's `CARGO_MANIFEST_DIR`,
    /// and names the start scene. It leaves out an image that only models name, unless the
    /// manifest's `textures` lists it for code to load by path. The package is `<executable>.ggpk`
    /// beside the executable, or in a macOS bundle's `Contents/Resources`, or `--package`'s. A
    /// development build can run from `--package`'s too.
    #[must_use]
    pub fn project(mut self, dir: impl AsRef<Path>) -> Self {
        self.is_project = true;
        #[cfg(feature = "dev")]
        {
            let dir = dir.as_ref();
            self.project_dir = Some(dir.to_owned());
            let manifest = Manifest::read(dir);
            if let Ok(manifest) = &manifest {
                self.root = Some(manifest.root.clone());
                self.start = Some(manifest.start.clone());
                self.relay.clone_from(&manifest.relay);
                self.theme.clone_from(&manifest.theme);
                (self.fallback_fonts).clone_from(&manifest.fallback_fonts);
                (self.project_identifier).clone_from(&manifest.identifier);
            }
            self.project = Some(manifest);
        }
        #[cfg(not(feature = "dev"))]
        let _ = dir;
        self
    }

    /// Runs the app from a game's package in any build, like the reference player runs a game
    /// without its code.
    ///
    /// The package is `--package`'s, else the one beside the executable (see
    /// [`project`](Self::project)). Without one, the run fails as it starts (`engine.no_package`).
    /// Assets are named by the package's IDs, from its asset root under the package's directory.
    /// For a project's game in a development build, the root is under the project's directory.
    /// [`Context::load_start_scene`] loads its start scene. [`Context::package_files`] lists its
    /// files. Without an [`identifier`](Self::identifier), the player's folders are keyed by the
    /// package's file name without `.ggpk`, so each game the app runs keeps its own saves. The
    /// package's own identifier doesn't, because the package may be a stranger's.
    #[must_use]
    pub fn from_package(mut self) -> Self {
        self.from_package = true;
        self
    }

    /// Like `--package path`, for tests, whose arguments are their harness's.
    ///
    /// Fails like [`Package::open`].
    #[doc(hidden)]
    pub fn package(mut self, path: impl AsRef<Path>) -> Result<Self> {
        self.open_package(Some(path.as_ref()))?;
        Ok(self)
    }

    /// Opens the game's package for the files under the asset root.
    ///
    /// The package is `given` (`--package`). Else, for a [`from_package`](Self::from_package) app
    /// or a project's game without `dev`, it is the one beside the executable, unless
    /// [`package`](Self::package) gave one. The package names the start scene and the asset root.
    /// In a development build, the root is under the project's directory, or under the package's
    /// own for an app that isn't a project's game. Without `dev`, the root is always under the
    /// package's directory rather than the builder's `CARGO_MANIFEST_DIR`.
    ///
    /// Fails like [`Package::open`], and with `engine.no_package` for an app that runs from a
    /// package without one beside it.
    fn open_package(&mut self, given: Option<&Path>) -> Result<()> {
        let shipped = !cfg!(feature = "dev") && self.is_project;
        let path = match given {
            Some(path) => path.to_owned(),
            None if (self.from_package || shipped) && self.files.packaged().is_none() => {
                let path =
                    std::env::current_exe().map(|exe| package_beside(&exe, std::env::consts::OS));
                match path {
                    Ok(path) if path.is_file() => path,
                    path => {
                        let path = path.map_or_else(
                            |_| "<executable>.ggpk".to_owned(),
                            |path| path.display().to_string(),
                        );
                        let runs = if self.from_package {
                            "the app runs from a game's package"
                        } else {
                            "a build without `dev` runs from its game's package"
                        };
                        let message = format!(
                            "{runs}, {path}, which isn't there: `tools/cook` writes it, or \
                             `--package` names another"
                        );
                        return Err(Error::new(codes::ENGINE_NO_PACKAGE, message));
                    }
                }
            }
            None => return Ok(()),
        };
        let package = Arc::new(Package::open(&path)?);
        if self.from_package {
            let stem = path.file_stem().and_then(|stem| stem.to_str());
            self.package_stem = stem
                .filter(|stem| dirs::is_folder_name(stem))
                .map(str::to_owned);
        }
        #[cfg(feature = "dev")]
        let dir = (self.project_dir.clone()).unwrap_or_else(|| package_dir(&path));
        #[cfg(not(feature = "dev"))]
        let dir = package_dir(&path);
        let root = package::under(&dir, package.assets());
        self.start = package.start().map(|start| package::under(&dir, start));
        self.relay = package.relay().map(str::to_owned);
        self.theme = package.theme().map(str::to_owned);
        self.fallback_fonts = package.fallback_fonts().map(str::to_owned).collect();
        // An app that runs any package doesn't let one choose its folder.
        if !self.from_package {
            self.project_identifier = package.identifier().map(str::to_owned);
        }
        self.files = Files::package(package, root.clone());
        self.root = Some(root);
        info!(path = %path.display(), "Running from the game's package");
        Ok(())
    }

    /// `None` for an app that isn't a project's game, or whose manifest didn't read.
    fn manifest(&self) -> Option<&Manifest> {
        self.project.as_ref()?.as_ref().ok()
    }
}

/// The directory holding a package file, normalizing a bare relative filename to `.`.
///
/// `Path::parent` returns `Some("")` for a bare filename like `Shards.ggpk`; passing `""` with
/// `assets: "."` to [`package::under`] would yield an empty root that `std::path::absolute`
/// rejects.
fn package_dir(path: &Path) -> PathBuf {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_owned()
}

impl App {
    /// Draws the world's IDs from `seed`, not a random one. For tests.
    ///
    /// IDs and what follows from them, such as the draw order of entities at one z, then repeat
    /// each run.
    #[doc(hidden)]
    #[must_use]
    pub fn seeded(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Spaces headless frames `dt` apart, as their measures take them, rather than a tick each.
    /// For tests.
    ///
    /// The simulation steps like it does in windowed runs, so frames draw the world between ticks.
    /// A `dt` under a tick runs at most one tick a frame, however long a tick takes. `engine.perf`
    /// still measures the time each frame took, not `dt`.
    #[doc(hidden)]
    #[must_use]
    pub fn headless_step(mut self, dt: Duration) -> Self {
        self.headless_step = Some(dt);
        self
    }

    /// Adds a layer above the layers added before it, and below every overlay.
    #[must_use]
    pub fn layer(mut self, layer: impl Layer + 'static) -> Self {
        self.stack.push_layer(layer);
        self
    }

    /// Adds an overlay above everything added before it.
    #[must_use]
    pub fn overlay(mut self, overlay: impl Layer + 'static) -> Self {
        self.stack.push_overlay(overlay);
        self
    }

    /// Adds the [`PerfPanel`] and [`Inspector`] overlays, in that order.
    ///
    /// It is for a tool with a [custom title bar](Self::custom_title_bar), whose View menu closes
    /// them. A game uses [`debug_overlays`](Self::debug_overlays) instead.
    #[must_use]
    pub fn dev_panels(self) -> Self {
        self.overlay(PerfPanel).overlay(Inspector::default())
    }

    /// Adds the [`DebugOverlays`] overlay, which a development build's key below Esc opens.
    ///
    /// Its panels include Performance, Entities and Inspector. Add it last, so it's on top.
    #[must_use]
    pub fn debug_overlays(self) -> Self {
        self.overlay(DebugOverlays::default())
    }

    /// Has the UI draw the app's window frames instead of the OS. It is for tools, which want the
    /// room.
    ///
    /// Games keep the OS's frame, and so does a build without `dev`. On macOS the OS keeps its
    /// buttons and edges.
    ///
    /// - The layers' [`DevUi::menu`] menus sit behind a button in the main window's title bar.
    /// - Torn-off panels' tab bars are their windows' title bars.
    /// - The dock adds a View menu after the layers' menus. It opens and closes panels and saves,
    ///   loads and resets the layout.
    /// - Tabs get a menu that closes their panels.
    /// - Title bar buttons hide and show the panels left of, below and right of the game's view
    ///   ([`DevUi::panel`]).
    #[must_use]
    pub fn custom_title_bar(self) -> Self {
        Self {
            #[cfg(feature = "dev")]
            custom_title_bar: true,
            ..self
        }
    }

    /// Marks a tool that shows a game it embeds, like the editor shows its Play.
    ///
    /// The tool's own frame rate limit starts at Match monitor, unless its title bar's settings
    /// kept another. Match monitor presents at the display's refresh rate, like `--vsync`. Those
    /// settings limit the game's frame rate too.
    ///
    /// The embedded game renders a frame each time the tool takes one, so the tool's rate is the
    /// game's ceiling.
    #[must_use]
    pub fn embeds_game(self) -> Self {
        Self {
            embeds_game: true,
            ..self
        }
    }

    /// Shows the game's view in its own panel, `name`, docked and floated like the layers' panels.
    ///
    /// It is for tools. The dock fills the main window, without games' central area. The view fills
    /// the dock until panels dock beside it, and never goes into a window of its own.
    ///
    /// The layers get:
    ///
    /// - mouse presses and the wheel over the view, and the drags those start;
    /// - keys while no egui widget has focus, no egui modal is open and the view shows, if the view
    ///   has focus or the cursor is over it (or [`DevUi::over_view`]'s content) while egui drags
    ///   none of its widgets;
    /// - modifier keys pressed anywhere while no egui widget has focus, and every release.
    ///
    /// A press on the view or [`DevUi::over_view`]'s content gives the view focus, like
    /// [`DevUi::focus_view`]. A press elsewhere takes focus away. The view has focus as the app
    /// starts, and [`DevUi::view_focused`] tells whether it has. A build without `dev` changes
    /// nothing: the view fills the window, and its input goes to the layers.
    #[must_use]
    pub fn view_panel(self, name: &'static str) -> Self {
        let _ = name;
        Self {
            #[cfg(feature = "dev")]
            view_panel: Some(name),
            ..self
        }
    }

    /// Opens the window `width` by `height` points inside its frame (default 1280 by 720), capped
    /// at its monitor's size less room for the taskbar and title bar. Headless and embedded runs
    /// ignore it.
    ///
    /// A build without `dev` opens the window as the player left it in the last run: its size,
    /// place, maximized state and fullscreen monitor ([`Window::set_mode`]).
    #[must_use]
    pub fn window_size(self, width: u32, height: u32) -> Self {
        Self {
            window_size: [width, height],
            ..self
        }
    }

    /// Opens the window filling its monitor, borderless, until the player leaves fullscreen.
    ///
    /// A build without `dev` of a game with a [front end](Self::front_end) does by itself, unless
    /// it's [`windowed`](Self::windowed). Development builds open windowed without this.
    ///
    /// Alt+Enter (Ctrl+Cmd+F on macOS), the front end's settings and [`Window::set_mode`] switch
    /// it. A build without `dev` then opens as the player left it.
    #[must_use]
    pub fn fullscreen(self) -> Self {
        Self {
            fullscreen: Some(true),
            ..self
        }
    }

    /// Opens the window in its frame, at [`window_size`](Self::window_size), where a game with a
    /// [front end](Self::front_end) would open in [`fullscreen`](Self::fullscreen).
    #[must_use]
    pub fn windowed(self) -> Self {
        Self {
            fullscreen: Some(false),
            ..self
        }
    }

    /// Whether a window that no earlier run placed opens filling its monitor, in a run that opens
    /// its front end as `opens` says. One as a player has it does, unless the app says otherwise.
    fn opens_fullscreen(&self, opens: front_end::Opens) -> bool {
        let player = !cfg!(feature = "dev") && opens != front_end::Opens::Asleep;
        self.fullscreen.unwrap_or(player)
    }

    /// Docks `panel` where `docked` says when the panel first shows in a layout that lacks it.
    ///
    /// That happens on the app's first run, after the View menu's Reset layout, or with a layout
    /// saved before the app had the panel. A build without `dev` ignores `dock`.
    ///
    /// - Docked beside a panel, it takes the share of that panel's place `docked` gives. Tabbed
    ///   with a panel, the showing tab stays showing.
    /// - Panels first showing in one frame dock in the app's order, at any order the layers show
    ///   them in.
    /// - A target the layout lacks stands for its own target, and so on. A panel showing before its
    ///   target docks beside the target's target, and stays there once the target shows.
    /// - A panel whose target floats, or comes to none, floats, like panels the app doesn't dock.
    ///
    /// The editor docks three panels around its view. The Inspector takes a quarter of the window,
    /// Entities a fifth of the rest, and Performance the bottom half of the Inspector's place:
    ///
    /// ```
    /// use gg_engine::App;
    /// use gg_engine::dock::Docked;
    ///
    /// let app = App::new("Editor")
    ///     .custom_title_bar()
    ///     .view_panel("Viewport")
    ///     .dock("Inspector", Docked::RightOf("Viewport", 0.25))
    ///     .dock("Entities", Docked::LeftOf("Viewport", 0.2))
    ///     .dock("Performance", Docked::Below("Inspector", 0.5));
    /// ```
    #[must_use]
    pub fn dock(self, panel: &'static str, docked: dock::Docked) -> Self {
        let _ = (panel, docked);
        Self {
            #[cfg(feature = "dev")]
            docked: [self.docked, vec![(panel, docked)]].concat(),
            ..self
        }
    }
}

impl App {
    /// Whether the run can restart in place ([`hot`](Self::hot)), and why not if its app names its
    /// function.
    ///
    /// A run can restart in place if it is a development build's app that names its function. It
    /// must run on its own or as a lockstep peer, windowed, headless or embedded in a tool. It must
    /// be neither recorded nor sync-tested, because those would hold the run's state across the
    /// restart. A rollback peer may have predicted past the tick it would restart before. A server
    /// and its clients would part from each other.
    fn restarts_in_place(&self, args: &args::Args) -> (bool, Option<&'static str>) {
        #[cfg(feature = "dev")]
        {
            if self.hot.is_none() {
                return (false, None);
            }
            let cold = if args.sync_test {
                Some("it's sync-tested, and its SyncTest couldn't follow a restart in place")
            } else if args.record.is_some() {
                Some("it's recorded, and its replay couldn't follow a restart in place")
            } else if args.rollback {
                Some(layer::ROLLBACK_RESTART)
            } else if matches!(args.net, Some(args::Net::Serve(_) | args::Net::Connect(_))) {
                Some(
                    "it serves clients or connects to a server, which a restart in place would \
                     part from",
                )
            } else {
                None
            };
            (cold.is_none(), cold)
        }
        #[cfg(not(feature = "dev"))]
        {
            let _ = args;
            (false, None)
        }
    }

    /// Takes the layers of `new` in place of this app's layers, which have dropped.
    ///
    /// `new` is the app that [`hot`](Self::hot)'s function built again with a patch's code. What
    /// the run's flags set stays, and so do the files the run reads.
    ///
    /// Fails with `api.restart`, taking nothing, if `new` differs from this app in what the run
    /// started with: its name, seed, project, asset root, window size, title bar, view panel or
    /// docking.
    #[cfg(feature = "dev")]
    pub(crate) fn take_layers(&mut self, new: App) -> Result<()> {
        // A package's asset root replaces the app's.
        let packaged = self.files.packaged().is_some();
        let differs = [
            ("name", self.name != new.name),
            ("seed", self.seed != new.seed),
            ("project", self.project_dir != new.project_dir),
            ("asset root", !packaged && self.root != new.root),
            ("window size", self.window_size != new.window_size),
            ("title bar", self.custom_title_bar != new.custom_title_bar),
            ("view panel", self.view_panel != new.view_panel),
            ("docking", self.docked != new.docked),
        ];
        let differs: Vec<&str> = (differs.iter())
            .filter(|(_, differs)| *differs)
            .map(|(what, _)| *what)
            .collect();
        if !differs.is_empty() {
            let message = format!(
                "the app the patch builds differs in what the run started with, its {}, which a \
                 restart in place keeps",
                differs.join(", ")
            );
            return Err(Error::new(gg_api::codes::API_RESTART, message));
        }
        self.stack.take_layers(new.stack);
        self.front_end = new.front_end;
        self.bounce_light = new.bounce_light;
        self.own_sessions.layers = self.stack.names().to_vec();
        Ok(())
    }
}

/// Begins the app of the game whose crate calls it, named `name`.
///
/// It is [`App::new`], then [`App::project`] with the crate's directory (`CARGO_MANIFEST_DIR` in
/// development builds, empty without `dev` so the builder's path stays out of shipping binaries),
/// and [`App::source`] with the digest the crate's build script sets, `GG_SOURCE`. A macro reads
/// those as the game's crate compiles, where a function would read gg-engine's. A game's `main`
/// runs its `app`, which names itself for a restart in place ([`App::hot`]) and adds its layers:
///
/// `gg_engine::game!("Shards").hot(app).layer(Shards::new()).debug_overlays()`
///
/// `app` stays the game's own function, so a patch of the game's crate carries it and `gg run` sees
/// what it calls.
#[cfg(feature = "dev")]
#[macro_export]
macro_rules! game {
    ($name:expr) => {
        $crate::App::new($name)
            .project(::core::env!("CARGO_MANIFEST_DIR"))
            .source(::core::env!("GG_SOURCE"))
    };
}

/// Begins the app of the game whose crate calls it, named `name`.
///
/// Without `dev`, it passes an empty directory to [`App::project`] so `CARGO_MANIFEST_DIR` isn't
/// compiled into shipping binaries, then sets [`App::source`] from `GG_SOURCE`.
#[cfg(not(feature = "dev"))]
#[macro_export]
macro_rules! game {
    ($name:expr) => {
        $crate::App::new($name)
            .project("")
            .source(::core::env!("GG_SOURCE"))
    };
}

/// Runs `app` until its window closes or `--frames` runs out, or replays a recording
/// (`--replay`). Parses the flags every app shares (`--help`) and starts logging.
///
/// Call `run` before spawning any background threads: on macOS, a run sets variables of the Vulkan
/// loader's and the driver's in the process environment as it starts.
///
/// A windowed run of a build without `dev` has no console. So a run that ends in an error or a
/// panic shows a short summary with the error code and log location. The log keeps the full
/// diagnostic even when the box needs to shorten the message or path.
///
/// Exit codes:
///
/// - 0 on success.
/// - 1 on an engine or layer error ([`Context::fail`]), a Vulkan validation message, or a replay
///   that diverges.
/// - 2 on bad arguments.
///
/// With an installed mod, another run's world or mods, or a server's clients in play, a run that
/// hangs ends the process with 1 too, without returning (`engine.hung`). A build with debug
/// assertions gives each of these 5 times as long:
///
/// - 15 s in one tick, or in one frame's drawing of the world.
/// - Ticks, drawings or loads of over 2 s each, for minutes.
/// - A load of mods, content or another run's world several times as long as a fair one takes.
///
/// A windowed run of a build without `dev` first starts the game again, once, with its arguments
/// except its session's, `--restore` and `--record`.
///
/// Such a windowed run also remembers the installed mods it runs until it ends without an error. If
/// it crashes or hangs, the next start asks the player, in a message box, whether to start without
/// them.
pub fn run(app: App) -> ExitCode {
    let started = Instant::now();
    let mut argv = std::env::args_os();
    let program = argv
        .next()
        .and_then(|path| Some(Path::new(&path).file_stem()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| app.name.to_lowercase());
    let args: Vec<OsString> = argv.collect();
    run_args(app, started, &program, args.clone(), Some(args))
}

/// Like [`run`], with `args` in place of the process's arguments after its name.
///
/// It is for tests, whose own arguments are their harness's, and for apps that take their own flags
/// first, like the editor. `--help`'s usage names the program after the app. A run that hangs never
/// starts again: these arguments aren't the executable's.
pub fn run_with(app: App, args: impl IntoIterator<Item = impl Into<OsString>>) -> ExitCode {
    let program = app.name.to_lowercase();
    let args = args.into_iter().map(Into::into);
    run_args(app, Instant::now(), &program, args, None)
}

/// The body of [`run`] and [`run_with`].
///
/// A run that ends in an error or a panic shows it in a message box where [`fatal::shown`] says.
/// There, one that hangs starts the game again as it was given `own`, the executable's arguments,
/// unless it was itself started so.
fn run_args(
    mut app: App,
    started: Instant,
    program: &str,
    args: impl IntoIterator<Item = OsString>,
    own: Option<Vec<OsString>>,
) -> ExitCode {
    // Before any thread starts.
    bundle::search_only_in_bundle();
    bundle::quicken_loads();
    let args = match args::parse(args) {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{}", args::usage(program));
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!(
                "error[{}]: {error:#}\n\n{}",
                error.code(),
                args::usage(program)
            );
            // The log keeps the refusal, for `gg run` to tell, and for a player's build, which has
            // no console.
            let console = !cfg!(feature = "dev");
            let _log = gg_core::log::init(app.name, Some(&log_dir(app.name)), console);
            gg_core::log_error!(error);
            return ExitCode::from(2);
        }
    };

    // An embedded run's tool reads events through the tool API's `logs`, so stderr would show each
    // event twice.
    let log = gg_core::log::init(app.name, Some(&log_dir(app.name)), !args.embedded);
    let name = app.name;
    // The game starts from its launcher with the launcher's own arguments.
    let launched = own.clone();
    app.again = own.clone().and_then(hang::Again::new);
    let again = own.filter(|_| fatal::shown(&args) && !args.restarted);
    let _watching = hang::watch(app.hang_limit, again.and_then(hang::Again::new));
    let ran = panic::catch_unwind(AssertUnwindSafe(|| {
        run_logged(app, started, &args, log.as_deref())
    }));
    match ran {
        Ok(Ended::Plays) => {
            let own = launched.expect("a launcher's run has its executable's arguments");
            match launch::play(own) {
                // The game showed its own errors.
                Ok(code) => code,
                Err(error) => {
                    gg_core::log_error!(error);
                    if fatal::shown(&args) {
                        fatal::show(name, log.as_deref());
                    }
                    ExitCode::FAILURE
                }
            }
        }
        Ok(Ended::Code(code)) => {
            if code != ExitCode::SUCCESS && fatal::shown(&args) {
                fatal::show(name, log.as_deref());
            }
            code
        }
        // The panic hook logged it.
        Err(panic) => {
            if fatal::shown(&args) {
                fatal::show(name, log.as_deref());
            }
            panic::resume_unwind(panic)
        }
    }
}

/// How [`run_logged`] ended.
enum Ended {
    /// With the run's exit code.
    Code(ExitCode),
    /// As the game's launcher whose player chose Play, so the game starts ([`launch`]).
    Plays,
}

/// [`run_args`] once the flags are parsed and the log, at `log`, has started.
fn run_logged(mut app: App, started: Instant, args: &Args, log: Option<&Path>) -> Ended {
    log_start(&app, args, log);
    if let Err(code) = open(&mut app, started, args) {
        return Ended::Code(code);
    }
    // Vulkan loads while the jobs start and the window opens. A replay and a server render nothing.
    let serves = matches!(args.net, Some(args::Net::Serve(_)));
    let vulkan = (args.replay.is_none() && !serves).then(|| main_loop::load_vulkan(&app, args));
    // Jobs start before the replay too, because the replay ticks on them like a run does.
    if let Err(error) = jobs::start(args.threads) {
        gg_core::log_error!(error);
        return Ended::Code(ExitCode::FAILURE);
    }
    // Once the run has opened, so a run that ends as it starts ends on its error. Dropped, as a
    // replay ends, it reads and logs the end anyway.
    let watch = args.system.then(|| system::Watch::start(started)).flatten();
    // SyncTest is set before the replay too, because the replay's ticks run again like a run's.
    if args.sync_test {
        app.stack.sync_test();
    }
    // The replay goes before any renderer, because a replay doesn't need one. A recording that
    // can't be written would also keep the renderer from starting.
    if let Some(path) = &args.replay {
        return Ended::Code(recording::replay(app, path, args.dump));
    }
    // The snapshot is read before the tool API starts. Tools treat a run serving the API as
    // started, so a snapshot the run can't restore must end it first.
    let snapshot = (args.restore.as_deref())
        .map(|path| Snapshot::read(path, app.name))
        .transpose();
    let recorder = args
        .record
        .as_deref()
        .map(|path| Recorder::create(path, app.name));
    let ran = snapshot.and_then(|snapshot| {
        if let Some(recorder) = recorder.transpose()? {
            app.stack.record(recorder);
        }
        begin_session(&mut app, args)?;
        let system = watch.as_ref().map(system::Watch::shared);
        run_started(&mut app, args, log, vulkan, snapshot, system)
    });
    // `engine.system`'s end comes before `engine.perf`.
    if let Some(watch) = watch {
        watch.finish();
    }
    match ran {
        Ok(ran) => {
            let plays = ran.plays;
            let code = ran.report(started, args, app.stack.failed());
            // A launcher that failed, as under validation, starts nothing.
            match plays && code == ExitCode::SUCCESS {
                true => Ended::Plays,
                false => Ended::Code(code),
            }
        }
        Err(error) => {
            gg_core::log_error!(error);
            Ended::Code(ExitCode::FAILURE)
        }
    }
}

/// Logs the flags and what the run is: the log's first lines.
fn log_start(app: &App, args: &Args, log: Option<&Path>) {
    if args.ignored != (Vec::new(), 0) {
        let (names, others) = &args.ignored;
        warn!(
            code = codes::ENGINE_ARGS.as_str(),
            names = names.join(" "),
            others,
            "Ignored the arguments this game doesn't take, as a launcher passes: {}, and {others} \
             other(s), whose values aren't logged",
            names.join(" ")
        );
    }
    info!(
        version = env!("CARGO_PKG_VERSION"),
        app = app.name,
        build = BUILD,
        source = app.own_sessions.build.source,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        cpus = std::thread::available_parallelism().map_or(0, |cpus| cpus.get()),
        threads = args.threads,
        pid = std::process::id(),
        "Starting GGEngine"
    );
    if let Some(path) = &log {
        info!(path = %path.display(), "Writing the JSON log");
    }
    debug!(
        headless = args.headless,
        embedded = args.embedded,
        supervised = args.supervised,
        restarted = args.restarted,
        frames = args.frames,
        size = args.size.map(|[width, height]| format!("{width}x{height}")),
        capture = args.capture.map(|frame| frame.get()),
        gpu = args.gpu.as_deref(),
        validation = args.validation,
        record = args.record.as_ref().map(|path| path.display().to_string()),
        replay = args.replay.as_ref().map(|path| path.display().to_string()),
        sync_test = args.sync_test,
        rollback = args.rollback,
        link = args.link.map(|link| format!("{link:?}")),
        "Options"
    );
}

/// Opens the project's package and mods, which the run starts from, unless it's the game's
/// launcher ([`App::launches`]). A failure is logged and ends the run with its code.
fn open(app: &mut App, started: Instant, args: &Args) -> std::result::Result<(), ExitCode> {
    if let Some(Err(error)) = &app.project {
        gg_core::log_error!(error);
        return Err(ExitCode::FAILURE);
    }
    // The package opens before the replay too, because the replay's layers load what they add
    // from it.
    if let Err(error) = app.open_package(args.package.as_deref()) {
        gg_core::log_error!(error);
        return Err(ExitCode::FAILURE);
    }
    app.mods.clone_from(&args.mods);
    let keeps = || PlayerSettings::kept_early(app).unwrap_or_default().launcher;
    app.launcher = app.launches(args, keeps);
    if app.launcher {
        info!("The run is the game's launcher, which loads nothing of the game");
        // The game's run attaches them, and keeps the record of mods in play.
        app.stack = Stack::default();
    } else if fatal::shown(args) {
        app.mods_in_play = app.record_mods(args.restarted).map(std::sync::Arc::new);
    }
    app.started = Some(started);
    Ok(())
}

/// Joins the network session the flags name, and tells the tool API's sessions what the run is.
fn begin_session(app: &mut App, args: &Args) -> Result<()> {
    app.own_sessions.build.files = app.files.clone();
    if let Some(net) = &args.net {
        let settings = || app.user_dir(dirs::Kind::Data);
        let key = (args.key.as_ref())
            .map(|key| key.path(settings()))
            .transpose()?;
        let mut net = net.clone();
        let region = args
            .routing
            .as_ref()
            .map(|routing| routing.select(&mut net))
            .transpose()?;
        let given = net::given(&net, args.code, key.as_deref(), args.invite, region)?;
        let (names, rollback) = (app.stack.names(), args.rollback);
        let build = &app.own_sessions.build;
        let mut session =
            net::Session::begin(&net, given, app.name, build, names, rollback, args.link)?;
        if let Some(tag) = region {
            session.show_region(tag);
        }
        app.stack.session(session);
    }
    let own = &mut app.own_sessions;
    (own.app, own.layers) = (app.name, app.stack.names().to_vec());
    own.relay = args.relay.clone().or_else(|| app.relay.clone());
    own.link = args.link;
    own.recorded = args.record.is_some();
    Ok(())
}

/// Runs the app, once its session begins, as a server, headless, embedded or in a window.
///
/// `system` is the machine's readings, which the tool API answers, if the run reads them.
fn run_started(
    app: &mut App,
    args: &Args,
    log: Option<&Path>,
    vulkan: Option<gg_renderer::Vulkan>,
    snapshot: Option<Snapshot>,
    system: Option<Arc<system::Shared>>,
) -> Result<main_loop::Ran> {
    // A server renders nothing, so it serves no tool API: the API's tools look at frames.
    let Some(vulkan) = vulkan else {
        interrupt::watch();
        if args.supervised {
            interrupt::watch_stdin(|| {});
        }
        return main_loop::run_server(app, args, snapshot);
    };
    let api = start_api(app, args, log, system)?;
    if args.headless || args.embedded {
        // An embedded run's tool ends it.
        if args.headless {
            interrupt::watch();
        }
        // Their frames go on without events, so they need no waking.
        if args.supervised {
            interrupt::watch_stdin(|| {});
        }
        run_headless(app, args, vulkan, api, snapshot)
    } else {
        window::run(app, args, vulkan, api, snapshot)
    }
}

/// Starts the tool API, before the renderer, so tools find a run that hangs starting.
fn start_api(
    app: &App,
    args: &Args,
    log: Option<&Path>,
    system: Option<Arc<system::Shared>>,
) -> Result<Option<api::Api>> {
    let player = args.net.as_ref().and_then(|net| match net {
        args::Net::Host(_) => Some(0),
        args::Net::Join(_) => Some(1),
        args::Net::Serve(_) | args::Net::Connect(_) => None,
    });
    match api::start(
        app.name,
        app.restarts_in_place(args),
        log,
        player,
        app.manifest().map(|manifest| manifest.path.as_path()),
        args.api,
        system,
    ) {
        Ok(api) => Ok(api),
        // An embedded run's tool reaches it only through the API, because its console is off.
        // A stopped run plays only on the API's `play`. Either run ends, saying why, rather
        // than running unseen or stopped for good.
        Err(error) if args.embedded || args.stopped => Err(error),
        Err(error) => {
            let consequence = "tools can't reach this run";
            gg_core::log_warn!(error, "{error:#}; {consequence}");
            Ok(None)
        }
    }
}

/// What a run takes from its project's manifest ([`App::project`]).
///
/// `scenes` holds the folders of the scene files the tool API's `scene` opens and saves.
pub(crate) struct Manifest {
    pub(crate) path: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) start: PathBuf,
    #[cfg(feature = "dev")]
    pub(crate) relay: Option<String>,
    #[cfg(feature = "dev")]
    pub(crate) theme: Option<String>,
    #[cfg(feature = "dev")]
    pub(crate) fallback_fonts: Vec<String>,
    #[cfg(feature = "dev")]
    pub(crate) identifier: Option<String>,
    #[cfg(feature = "dev")]
    pub(crate) scenes: Vec<PathBuf>,
}

impl Manifest {
    /// Reads the manifest in `dir`.
    ///
    /// Fails like gg-api's `Project::read`, with `project.read` or `project.bad`. Fails with
    /// `engine.no_project` in a build without `dev`, which reads no manifest.
    pub(crate) fn read(dir: &Path) -> Result<Self> {
        #[cfg(feature = "dev")]
        {
            let project = gg_api::Project::read(dir).map_err(|failure| {
                // An error holds a declared code, so the failure's text maps to its constant.
                let code = if failure.code == gg_api::codes::PROJECT_READ {
                    gg_api::codes::PROJECT_READ
                } else {
                    gg_api::codes::PROJECT_BAD
                };
                Error::new(code, failure.message)
            })?;
            Ok(Self {
                path: dir.join(gg_api::Project::FILE),
                root: project.assets_dir(dir),
                start: project.start_path(dir),
                scenes: project.scene_dirs(dir),
                relay: project.relay,
                theme: project.theme,
                fallback_fonts: project.fallback_fonts,
                identifier: project.identifier,
            })
        }
        #[cfg(not(feature = "dev"))]
        {
            let _ = dir;
            let message = "a build without `dev` reads no project's manifest; shipping builds \
                           start from cooked data";
            Err(Error::new(codes::ENGINE_NO_PROJECT, message))
        }
    }
}

/// The UI's font family for Inter Bold: `egui::FontFamily::Name(BOLD.into())`.
///
/// The Inspector's axis buttons use it, and tools' headings may too.
pub const BOLD: &str = "Bold";

/// egui in the engine's UI font, Inter.
///
/// - Regular is for proportional text. Its digits and minus sign are tabular (a figure space
///   wide), so changing numbers hold still.
/// - Bold is in the family [`BOLD`] names.
/// - Both fall back to egui's proportional fonts for glyphs Inter lacks, such as egui's icons.
///   Monospace text and every size stay egui's.
///
/// Collapsing headers are framed, as wide as their `Ui`, in the light and dark themes. The OS
/// picks the theme. The fonts are in the binary, and egui parses a family's font as it first lays
/// out text in it. egui's quit shortcut, Ctrl or Cmd+Q, is off, because a game may use those keys
/// and apps quit from their own menus.
#[cfg(feature = "dev")]
fn egui_context() -> egui::Context {
    let egui = egui::Context::default();
    egui.options_mut(|options| options.quit_shortcuts.clear());
    let mut fonts = egui::FontDefinitions::default();
    let fallbacks = fonts.families[&egui::FontFamily::Proportional].clone();
    let inter: [(egui::FontFamily, &str, &'static [u8]); 2] = [
        // Inter Regular 4.001, except its cmap maps 0 to 9 and U+2212 to their `tnum` glyphs,
        // like Blender's Inter. egui shapes text without OpenType's optional features. The font
        // was made with fontTools. Each of those code points, in each cmap subtable, is set to
        // the tnum lookups' substitute. The substitute is read from a copy of the font, so its
        // GSUB saves unchanged. The head table's checksum and date are what fontTools wrote as it
        // saved.
        (egui::FontFamily::Proportional, "Inter", font::INTER.file),
        (
            egui::FontFamily::Name(BOLD.into()),
            "Inter Bold",
            font::INTER_BOLD.file,
        ),
    ];
    for (family, name, data) in inter {
        let data = std::sync::Arc::new(egui::FontData::from_static(data));
        fonts.font_data.insert(name.to_owned(), data);
        let mut chain = vec![name.to_owned()];
        chain.extend(fallbacks.iter().cloned());
        fonts.families.insert(family, chain);
    }
    egui.set_fonts(fonts);
    egui.all_styles_mut(dev_style);
    egui
}

/// The developer UI's look, in the light and dark themes: egui's, changed where it's cramped or
/// faint.
///
/// - Gaps are multiples of 4 points.
/// - Widgets are rounded 4 points, and what frames them 8, so corners inside a frame's 4 points of
///   margin run parallel to it.
/// - Text reads at a contrast of 4.5 to 1 or more on a panel, weak text too. egui's weak text has
///   2.3 to 1 in the dark theme.
#[cfg(feature = "dev")]
fn dev_style(style: &mut egui::Style) {
    style.spacing.item_spacing = egui::vec2(8.0, 4.0);
    style.spacing.window_margin = egui::Margin::same(8);
    let visuals = &mut style.visuals;
    visuals.collapsing_header_frame = true;
    visuals.window_corner_radius = egui::CornerRadius::same(8);
    visuals.menu_corner_radius = egui::CornerRadius::same(8);
    let (text, weak) = if visuals.dark_mode {
        (190, 135)
    } else {
        (70, 110)
    };
    visuals.weak_text_color = Some(egui::Color32::from_gray(weak));
    if visuals.dark_mode {
        visuals.error_fg_color = egui::Color32::from_rgb(240, 100, 90);
    }
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.fg_stroke.color = egui::Color32::from_gray(text);
    for state in [
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        state.corner_radius = egui::CornerRadius::same(4);
    }
}

/// The engine's menu style, for each menu the engine shows.
///
/// It is egui's style, with items padded 8 points across and 4 down (egui's are 2 and 0). That is
/// as roomy as Fluent's and JetBrains', so the hover highlight frames an item's text. Submenus take
/// their parent's style.
#[cfg(feature = "dev")]
pub(crate) fn menu_style(style: &mut egui::Style) {
    egui::menu::menu_style(style);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
}

/// Directory `name` beside the executable, such as `target/debug/logs` under `cargo run`.
///
/// If the executable's path is unknown, the directory is in the working directory. It holds logs
/// ([`log_dir`]) and, in development builds, the tool API's session files and captures.
pub(crate) fn beside_exe(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Where app `name` ([`App::new`]) writes its JSON log:
///
/// - In a development build, `logs` beside the executable (`target/debug/logs` under `cargo run`),
///   where agents find it.
/// - Without `dev`, `logs` in the app's per-user state directory, because a shipped executable's
///   directory may be read-only (Program Files, a signed .app). Without the variables the state
///   directory needs, `logs` beside the executable.
///
/// Public for tests, which read the log.
#[doc(hidden)]
pub fn log_dir(name: &str) -> PathBuf {
    if !cfg!(feature = "dev")
        && let Some(dir) = dirs::dir(name, dirs::Kind::State, std::env::consts::OS, |var| {
            std::env::var_os(var)
        })
    {
        return dir.join("logs");
    }
    beside_exe("logs")
}

/// The default package path ([`App::project`]) for the executable `exe` on `os`
/// ([`std::env::consts::OS`]): `<executable>.ggpk` beside it.
///
/// On macOS, for an executable in a bundle's `Contents/MacOS`, the package is in
/// `Contents/Resources`, the way `gg ship` lays bundles out.
fn package_beside(exe: &Path, os: &str) -> PathBuf {
    let macos = exe
        .parent()
        .filter(|dir| os == "macos" && dir.ends_with("MacOS"));
    let contents = macos
        .and_then(Path::parent)
        .filter(|dir| dir.ends_with("Contents"));
    match (contents, exe.file_name()) {
        (Some(contents), Some(name)) => {
            contents.join("Resources").join(name).with_extension("ggpk")
        }
        _ => exe.with_extension("ggpk"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A package sits beside its executable, named after it. On macOS it sits in a bundle's
    /// Resources.
    #[test]
    fn a_package_is_beside_its_executable_or_in_its_bundles_resources() {
        let bundled = Path::new("/Applications/Shards.app/Contents/MacOS/gg-shards");
        assert_eq!(
            package_beside(bundled, "macos"),
            Path::new("/Applications/Shards.app/Contents/Resources/gg-shards.ggpk")
        );
        for (exe, os, package) in [
            (
                bundled,
                "linux",
                "/Applications/Shards.app/Contents/MacOS/gg-shards.ggpk",
            ),
            (
                Path::new("/home/ada/shards/gg-shards"),
                "linux",
                "/home/ada/shards/gg-shards.ggpk",
            ),
            (
                Path::new("/Users/ada/MacOS/gg-shards"),
                "macos",
                "/Users/ada/MacOS/gg-shards.ggpk",
            ),
            (
                Path::new(r"C:\Games\Shards\gg-shards.exe"),
                "windows",
                r"C:\Games\Shards\gg-shards.ggpk",
            ),
        ] {
            assert_eq!(package_beside(exe, os), Path::new(package), "{os}");
        }
    }

    /// A game with menus opens fullscreen as a player runs it, and windowed in development, unless
    /// it says otherwise.
    #[test]
    fn a_shipped_game_with_menus_opens_fullscreen() {
        use front_end::Opens;
        let shipped = cfg!(not(feature = "dev"));
        for (opens, fullscreen) in [
            (Opens::OnMenus, shipped),
            (Opens::InPlay, shipped),
            (Opens::Asleep, false),
        ] {
            let app = || App::new("Game");
            assert_eq!(app().opens_fullscreen(opens), fullscreen, "{opens:?}");
            assert!(app().fullscreen().opens_fullscreen(opens), "{opens:?}");
            assert!(!app().windowed().opens_fullscreen(opens), "{opens:?}");
        }
    }

    /// A plain windowed start of a game with a launcher is its launcher's run, while the player
    /// keeps it on. The game's run, a tool's, a headless one, and one of a test's arguments aren't.
    #[test]
    fn a_plain_start_of_a_game_with_a_launcher_is_the_launchers() {
        let game = || {
            let mut app = App::new("Game").front_end(FrontEnd::new("GAME").launcher());
            app.again = hang::Again::new(Vec::new());
            app
        };
        let launches = |app: &App, given: &[&str], keeps| {
            let args = args::parse_strs(given).unwrap().unwrap();
            app.launches(&args, || keeps)
        };
        assert!(launches(&game(), &[], true));
        assert!(!launches(&game(), &[], false), "turned off");
        assert!(launches(&game(), &["--vsync", "--frames", "60"], true));
        for behind in [
            &["--launched"][..],
            &["--restarted"],
            &["--restore", "a.snapshot"],
        ] {
            assert!(!launches(&game(), behind, true), "{behind:?}");
        }
        // Not even with the menus open.
        for tool in [
            "--supervised",
            "--embedded",
            "--stopped",
            "--paused",
            "--headless",
        ] {
            for given in [&[tool][..], &[tool, "--menu"]] {
                // `--embedded` takes a development build.
                if let Ok(Some(args)) = args::parse_strs(given) {
                    assert!(!game().launches(&args, || true), "{given:?}");
                }
            }
        }
        assert!(!launches(&game(), &["--no-menu"], true));
        assert!(!launches(&game(), &["--replay", "a.recording"], true));
        assert!(!launches(&game(), &["--host", "a:1"], true), "in a session");
        let without = App::new("Game").front_end(FrontEnd::new("GAME"));
        assert!(!launches(&without, &[], true), "no launcher");
        let tests = App::new("Game").front_end(FrontEnd::new("GAME").launcher());
        assert!(!launches(&tests, &[], true), "a test's arguments");
    }

    /// A shipped project ignores the builder's directory and roots its package under the package's
    /// own directory.
    #[cfg(not(feature = "dev"))]
    #[test]
    fn a_shipped_project_roots_its_package_under_the_packages_directory() {
        let scratch = crate::dirs::tests::Scratch::new("shipped-project");
        let dir = &scratch.0;
        std::fs::create_dir_all(dir).expect("a directory");
        let pkg_path = dir.join("shipped.ggpk");
        package::Writer::new("assets", Some("scenes/main.ron"), None)
            .write(&pkg_path)
            .expect("written");
        let app = App::new("Shipped")
            .project("/builder/secret/dir")
            .package(&pkg_path)
            .unwrap_or_else(|error| panic!("{error:#}"));
        let parent = pkg_path.parent().expect("a parent directory");
        assert!(app.is_project);
        assert_eq!(app.root.as_deref(), Some(parent.join("assets").as_path()));
        assert_eq!(
            app.start.as_deref(),
            Some(parent.join("scenes").join("main.ron").as_path())
        );
        assert!(app.project.is_none());
    }

    /// A bare relative package path (`Shards.ggpk`) resolves its directory to `.` rather than `""`,
    /// so packages whose asset root is `.` stay readable.
    #[test]
    fn a_bare_relative_package_path_roots_at_the_current_directory() {
        assert_eq!(package_dir(Path::new("Shards.ggpk")), Path::new("."));
        assert_eq!(package_dir(Path::new("./Shards.ggpk")), Path::new("."));
        assert_eq!(
            package_dir(Path::new("/opt/game/Shards.ggpk")),
            Path::new("/opt/game")
        );
        let root = package::under(&package_dir(Path::new("Shards.ggpk")), ".");
        assert_eq!(root, Path::new("."));
        assert!(std::path::absolute(&root).is_ok());
    }

    /// A run's sessions use the manifest's relay, its UIs the manifest's theme, its text the
    /// manifest's fallback fonts, and its folders the manifest's identifier, like its start scene.
    ///
    /// A run from a package uses the package's, or none. An app for any package names its folders
    /// itself.
    #[cfg(feature = "dev")]
    #[test]
    fn a_run_takes_its_project_s_relay_and_theme_from_its_manifest_or_its_package() {
        let scratch = crate::dirs::tests::Scratch::new("project-relay");
        let dir = &scratch.0;
        std::fs::create_dir_all(dir).expect("a directory");
        let project = gg_api::Project {
            game: "tested".to_owned(),
            identifier: Some("com.studio.manifest".to_owned()),
            assets: ".".to_owned(),
            scenes: vec!["scenes".to_owned()],
            start: "scenes/main.ron".to_owned(),
            theme: Some("ui/manifest.theme".to_owned()),
            fallback_fonts: vec!["fonts/manifest.ttf".to_owned()],
            relay: Some("manifest.example.com:7800".to_owned()),
            icon: None,
            textures: Vec::new(),
        };
        std::fs::write(dir.join(gg_api::Project::FILE), project.text()).expect("written");
        let app = App::new("Relayed").project(dir);
        assert_eq!(app.relay.as_deref(), Some("manifest.example.com:7800"));
        assert_eq!(app.theme.as_deref(), Some("ui/manifest.theme"));
        assert_eq!(app.fallback_fonts, ["fonts/manifest.ttf"]);
        let keyed = |app: &App, by: &str| {
            let dir = app.user_dir(dirs::Kind::Data).expect("the OS's folders");
            assert!(dir.ends_with(by), "{} for {by}", dir.display());
        };
        keyed(&app.identifier("com.studio.code"), "com.studio.manifest");
        let given = (Some("package.example.com:7800"), Some("ui/package.theme"));
        for (relay, theme) in [given, (None, None)] {
            let path = dir.join(format!("{}.ggpk", relay.is_some()));
            let identifier = relay.map(|_| "com.studio.package");
            let writer = package::Writer::new(".", Some("scenes/main.ron"), relay);
            let writer = writer.theme(theme).identifier(identifier);
            let fonts: &[&str] = if relay.is_some() {
                &["fonts/package.otf"]
            } else {
                &[]
            };
            writer
                .fallback_fonts(fonts.iter().copied())
                .write(&path)
                .expect("written");
            let any = App::new("Any").from_package().package(&path);
            let stem = format!("{}", relay.is_some());
            keyed(&any.unwrap_or_else(|error| panic!("{error:#}")), &stem);
            let app = App::new("Relayed").project(dir).package(&path);
            let app = app.unwrap_or_else(|error| panic!("{error:#}"));
            assert_eq!((app.relay.as_deref(), app.theme.as_deref()), (relay, theme));
            assert_eq!(app.fallback_fonts, fonts);
            keyed(&app, identifier.unwrap_or("Relayed"));
        }
    }

    /// [`egui_context`]'s fonts, tabular figures, fallbacks and framed headers in both themes.
    #[cfg(feature = "dev")]
    #[test]
    fn the_ui_draws_in_inter_with_its_headers_framed() {
        let egui = egui_context();
        // egui makes its fonts as its first pass begins.
        let mut output = egui.run_ui(egui::RawInput::default(), |_| {});
        // Cleared as the renderer would have.
        output.textures_delta.clear();
        let icon = egui::special_emojis::GITHUB.to_string();
        egui.fonts_mut(|fonts| {
            for (family, font) in [
                (egui::FontFamily::Proportional, "Inter"),
                (egui::FontFamily::Name(BOLD.into()), "Inter Bold"),
            ] {
                let chain = fonts.definitions().families[&family].clone();
                assert_eq!(chain[0], font);
                assert!(chain.iter().any(|name| name == "egui-icons"), "{chain:?}");
                let in_font = |names: &Vec<String>| names.iter().any(|name| name == font);
                let characters = fonts.characters(&family);
                // The axes' letters, and the ellipsis ending menu items (Save layout as…) and
                // names cut short.
                let has = |c| characters.get(&c).is_some_and(in_font);
                assert!("XYZW…".chars().all(has), "{font} lacks one");
                let id = egui::FontId::new(14.0, family);
                assert!(fonts.has_glyphs(&id, &icon), "{font} falls back");
            }
            // Tabular: a number's width doesn't change with its digits, its sign or the figure
            // space in its place. It doesn't change with kerning either, which Inter's
            // proportional digits have.
            let font = egui::FontId::proportional(13.0);
            let mut width = |text: &str| {
                let white = egui::Color32::WHITE;
                fonts
                    .layout_no_wrap(text.to_owned(), font.clone(), white)
                    .size()
                    .x
            };
            for (zeros, numbers) in [
                (
                    "\u{2007}0000",
                    ["\u{2007}1111", "\u{2007}7474", "\u{2212}4170"],
                ),
                (
                    "\u{2007}0.00",
                    ["\u{2007}1.11", "\u{2007}7.41", "\u{2212}9.17"],
                ),
            ] {
                let figures = width(zeros);
                for number in numbers {
                    assert_eq!(width(number), figures, "{number}");
                }
            }
            let monospace = &fonts.definitions().families[&egui::FontFamily::Monospace];
            assert_eq!(monospace[0], "Hack");
        });
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let style = egui.style_of(theme);
            assert!(style.visuals.collapsing_header_frame, "{theme:?}");
        }
        let preference = egui.options(|options| options.theme_preference);
        assert_eq!(preference, egui::ThemePreference::System);
    }
}

/// Engine-only lifecycle methods and fields stay hidden from crates depending on `gg-engine`.
///
/// ```no_run
/// use gg_engine::{ecs::*, prelude::*, *};
/// fn check(w: &mut World, _h: &mut Horde2D, _p: &mut Physics3D, _e: Entity) {
///     w.clear();
/// }
/// ```
///
/// ```compile_fail,E0599
/// use gg_engine::{ecs::*, prelude::*, *};
/// fn bad(w: &mut World) { w.advance(); }
/// ```
///
/// ```compile_fail,E0599
/// use gg_engine::{ecs::*, prelude::*, *};
/// fn bad(w: &mut World) { w.begin_tick(); }
/// ```
///
/// ```compile_fail,E0599
/// use gg_engine::{ecs::*, prelude::*, *};
/// fn bad(w: &mut World) { let _ = w.assets_mut(); }
/// ```
///
/// ```compile_fail,E0599
/// use gg_engine::{ecs::*, prelude::*, *};
/// fn bad(h: &mut Horde2D) { h.set_most_drops(None); }
/// ```
///
/// ```compile_fail,E0616
/// use gg_engine::{ecs::*, prelude::*, *};
/// fn bad(h: &mut Horde2D) { h.most_drops = None; }
/// ```
///
/// ```compile_fail,E0599
/// use gg_engine::{ecs::*, prelude::*, *};
/// fn bad(p: &mut Physics3D, e: Entity) { p.forget_surfaces(e); }
/// ```
///
/// ```compile_fail,E0599
/// use gg_engine::{ecs::*, prelude::*, *};
/// fn bad(g: Generator<'_>) { let _ = g.levels(); }
/// ```
#[cfg(doctest)]
struct SealedInternalBoundaries;

/// Shader data has no padding, because the GPU is given its bytes and padding's aren't set.
///
/// ```compile_fail,E0080
/// #[repr(C)]
/// #[derive(Clone, Copy, gg_engine::ShaderData)]
/// struct Padded {
///     small: u8,
///     wide: f32,
/// }
/// ```
#[cfg(doctest)]
struct PaddedShaderData;
