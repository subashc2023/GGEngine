//! 2D physics: bodies rapier moves in the XY plane at the world's ticks, characters, and the
//! resource holding rapier's bodies and contacts.
//!
//! - Bodies: rapier moves them at the world's ticks, as their entities' components describe them.
//! - Characters: a kinematic character controller moves them ([`character`]).
//! - Bullets: physics flies and sweeps them without bodies ([`bullet`]).
//! - The resource: snapshots copy it, and snapshot files hold it.

use std::collections::HashSet;
use std::f64::consts::FRAC_PI_4;

#[cfg(feature = "dev")]
use gg_core::math::DVec3;
use gg_core::math::{DVec2, Mat4, Quat, Vec2, Vec3, libm};
use rapier2d::control::CharacterCollision;
use rapier2d::dynamics::{RigidBody, RigidBodyPosition};
use rapier2d::pipeline::{ContactModificationContext, PhysicsHooks};
use rapier2d::prelude::{
    ActiveCollisionTypes, ActiveHooks, BroadPhaseBvh, CCDSolver, Collider, ColliderBuilder,
    ColliderHandle, ColliderSet, Group, ImpulseJoint, ImpulseJointSet, IntegrationParameters,
    InteractionGroups, InteractionTestMode, IslandManager, MultibodyJointSet, NarrowPhase,
    PhysicsPipeline, Pose, QueryFilter, RigidBodyBuilder, RigidBodyHandle, RigidBodySet,
    RigidBodyType, Rotation, SoftBodySet, Vector,
};
use serde::{Deserialize, Serialize};

use super::contacts::{Contacts, SavedContacts};
use super::{
    BodyType, Contact, ContactEvent, Finite, Link, Links, MADE_PHYSICS, MAX_SPEED, Outline, Sent,
    kept, kept_collider, max_speed, normalized_speed, unfinite,
};
use crate::draw::DrawnTransforms;
use crate::ecs::{Budget, Saved};
use crate::recording::text;
use crate::{
    Component, Entity, EntityId, Error, Reflect, Result, Sand, Tick, TileMap, TileWorld, Transform,
    World,
};

mod bullet;
mod character;
#[path = "checks.rs"]
#[allow(
    clippy::duplicate_mod,
    reason = "one source, compiled for each dimension like rapier's"
)]
mod checks;
mod joint;
mod motor;
mod sand;
mod tiles;
mod world_tiles;

pub use bullet::{Bullet2D, BulletEmitter2D, BulletHit, Fired};
use character::Character;
pub use character::CharacterController2D;
use checks::Claim;
pub(super) use joint::joint_lines;
pub use joint::{Joint2D, JointKind2D};
use joint::{Jointed, SavedJoint};
pub(super) use motor::step as step_motors;
pub use motor::{MotorEvent, PlatformerMotor};
use sand::SandColliders;
use tiles::TileColliders;
use world_tiles::{Near, WorldColliders};

/// A body 2D physics moves at each [`step_physics`](crate::step_physics), in the XY plane.
///
/// Physics moves its entity's [`Transform`] (position, turn about Z) and the velocities here. Each
/// step reads them and writes them back. The body collides as its entity's [`BoxCollider2D`] and
/// [`CircleCollider2D`], either or both. Those colliders also give a dynamic body its mass.
/// [`Joint2D`]s hold it to other bodies. A body under a parent isn't moved, because its transform
/// is in its parent's space (`physics.child_body`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct RigidBody2D {
    /// How it moves.
    ///
    /// - Dynamic: by its velocity, which gravity and collisions change.
    /// - Kinematic: only by its velocity, pushing dynamic bodies aside, like a moving platform.
    ///   A set transform, such as a tween's, moves it there as a velocity would
    ///   ([`BodyType::Kinematic`]).
    /// - Static: not at all, like a floor.
    pub body_type: BodyType,
    /// Whether it never turns, like an upright character.
    pub fixed_rotation: bool,
    /// Whether a fast step also sweeps it along its path against moving bodies (rapier's
    /// continuous collision).
    ///
    /// A small fast ball then stops at a thin kinematic or dynamic wall instead of passing through
    /// between steps. Fast dynamic bodies are swept against static ones anyway. This flag adds all
    /// bodies except others with the flag, like rapier's bullets, at some cost.
    pub continuous_collision: bool,
    /// Speed across and up, in units per second.
    ///
    /// A step slows it to [`Physics2D::max_speed`], 400 by default.
    pub velocity: Vec2,
    /// Turn rate, counterclockwise, in radians per second.
    #[reflect(degrees)]
    pub angular_velocity: f32,
}

/// The box a [`RigidBody2D`] on the same entity collides as, in the entity's space.
///
/// The box turns and scales with the entity. The default is a unit square, like a sprite's.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct BoxCollider2D {
    /// Its middle, from the entity's origin.
    pub offset: Vec2,
    /// Width and height.
    #[reflect(min = 0.0, default = Vec2::ONE)]
    pub size: Vec2,
    /// Mass per square unit. A dynamic body's mass comes from it.
    #[reflect(min = 0.0, default = 1.0)]
    pub density: f32,
    /// How much it resists sliding: 0 none, like ice.
    #[reflect(min = 0.0, default = 0.5)]
    pub friction: f32,
    /// Fraction of impact speed it bounces back with: 0 none, 1 all.
    #[reflect(min = 0.0, max = 1.0)]
    pub restitution: f32,
    /// Whether it's a sensor, like a trigger zone. A sensor finds overlaps ([`World::contacts`])
    /// but pushes nothing, and nothing pushes it. Its density still weighs its body.
    #[reflect(default = false, hashed_when_set)]
    pub sensor: bool,
    /// The groups it's in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub membership: u32,
    /// The groups whose colliders it meets, a bit for each: all by default. Two colliders touch or
    /// overlap only where each is in a group the other's filter has.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub filter: u32,
    /// Whether it stops only what comes down onto its top, like a ledge to jump up through.
    ///
    /// Its top faces its entity's +Y, turned as the entity is. It stops what meets that face
    /// within 45 degrees of it, and lets through what meets another face or is already inside it.
    /// It works for characters and dynamic bodies alike. A character drops through it by
    /// [`CharacterController2D::drop_through`]. A sensor's doesn't matter.
    #[reflect(default = false, hashed_when_set)]
    pub one_way: bool,
}

impl Default for BoxCollider2D {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            size: Vec2::ONE,
            density: 1.0,
            friction: 0.5,
            restitution: 0.0,
            sensor: false,
            membership: u32::MAX,
            filter: u32::MAX,
            one_way: false,
        }
    }
}

impl BoxCollider2D {
    /// Scales size and offset across and up, for mirrored entities too.
    fn collider(&self, scale: Vec3) -> Collider {
        let scale = scale.truncate();
        let half = (self.size * scale).abs() * 0.5;
        let shape = ColliderBuilder::cuboid(half.x.into(), half.y.into())
            .translation(vector(self.offset * scale))
            .density(self.density.into())
            .friction(self.friction.into())
            .restitution(self.restitution.into());
        let shape = if self.one_way && !self.sensor {
            shape.active_hooks(ActiveHooks::MODIFY_SOLVER_CONTACTS)
        } else {
            shape
        };
        met(shape, self.sensor, self.membership, self.filter).build()
    }
}

/// The circle a [`RigidBody2D`] on the same entity collides as, in the entity's space.
///
/// It's centered on its offset, which turns and scales with the entity. The radius scales by the
/// larger of the entity's scales across and up, because a circle stays a circle. The default
/// radius is half a unit, so the circle is a unit across, like a circle drawn on a sprite's square.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct CircleCollider2D {
    /// Its middle, from the entity's origin.
    pub offset: Vec2,
    /// Distance from its middle to its edge.
    #[reflect(min = 0.0, default = 0.5)]
    pub radius: f32,
    /// Mass per square unit. A dynamic body's mass comes from it.
    #[reflect(min = 0.0, default = 1.0)]
    pub density: f32,
    /// How much it resists sliding: 0 none, like ice.
    #[reflect(min = 0.0, default = 0.5)]
    pub friction: f32,
    /// Fraction of impact speed it bounces back with: 0 none, 1 all.
    #[reflect(min = 0.0, max = 1.0)]
    pub restitution: f32,
    /// Whether it's a sensor, like a trigger zone. A sensor finds overlaps ([`World::contacts`])
    /// but pushes nothing, and nothing pushes it. Its density still weighs its body.
    #[reflect(default = false, hashed_when_set)]
    pub sensor: bool,
    /// The groups it's in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub membership: u32,
    /// The groups whose colliders it meets, a bit for each: all by default. Two colliders touch or
    /// overlap only where each is in a group the other's filter has.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub filter: u32,
}

impl Default for CircleCollider2D {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            radius: 0.5,
            density: 1.0,
            friction: 0.5,
            restitution: 0.0,
            sensor: false,
            membership: u32::MAX,
            filter: u32::MAX,
        }
    }
}

impl CircleCollider2D {
    fn collider(&self, scale: Vec3) -> Collider {
        let scale = scale.truncate();
        let shape = ColliderBuilder::ball((self.radius * scale.abs().max_element()).into())
            .translation(vector(self.offset * scale))
            .density(self.density.into())
            .friction(self.friction.into())
            .restitution(self.restitution.into());
        met(shape, self.sensor, self.membership, self.filter).build()
    }
}

/// `shape` with a collider's sensor flag and groups.
///
/// A sensor finds kinematic and static bodies too, while rapier's default finds only dynamic ones.
/// A static sensor doesn't find static bodies.
fn met(shape: ColliderBuilder, sensor: bool, membership: u32, filter: u32) -> ColliderBuilder {
    let shape = shape
        .sensor(sensor)
        .collision_groups(groups(membership, filter));
    if sensor {
        let types = ActiveCollisionTypes::all().difference(ActiveCollisionTypes::FIXED_FIXED);
        shape.active_collision_types(types)
    } else {
        shape
    }
}

/// The angle from a one-way collider's top within which what meets it is stopped.
const ONE_WAY_ANGLE: f64 = FRAC_PI_4;

/// Which way a one-way collider's top faces, in the world's space, if `collider` is one.
///
/// One-way colliders are those whose solver contacts its hooks modify ([`OneWay`]), so rapier's
/// state alone says which they are.
fn one_way_up(collider: &Collider) -> Option<Vector> {
    let hooks = collider.active_hooks();
    (hooks.contains(ActiveHooks::MODIFY_SOLVER_CONTACTS)).then(|| collider.rotation() * Vector::Y)
}

/// rapier's hooks: dynamic bodies' contacts with one-way colliders
/// ([`BoxCollider2D::one_way`]).
///
/// rapier's helper keeps each pair's state in its manifold's user data, which snapshots hold. So
/// a body that met a one-way collider from below passes until it's out, as it would without the
/// snapshot.
struct OneWay;

impl PhysicsHooks for OneWay {
    fn modify_solver_contacts(&self, context: &mut ContactModificationContext) {
        let first = &context.colliders[context.collider1];
        let second = &context.colliders[context.collider2];
        // `update_as_oneway_platform` takes the normal out of the first collider, in its space.
        let allowed = match (one_way_up(first), one_way_up(second)) {
            (Some(_), None) => Vector::Y,
            (None, Some(up)) => first.rotation().inverse() * -up,
            _ => return,
        };
        context.update_as_oneway_platform(allowed, ONE_WAY_ANGLE);
    }
}

fn groups(membership: u32, filter: u32) -> InteractionGroups {
    InteractionGroups::new(
        Group::from_bits_retain(membership),
        Group::from_bits_retain(filter),
        InteractionTestMode::And,
    )
}

/// The world's 2D physics, a [`Resource`](crate::Resource) holding rapier's state.
///
/// It has rapier's bodies, colliders, joints and contacts, which each step continues from. It also
/// has each body's, character's and joint's entity, so a restored snapshot steps like its world
/// did. [`step_physics`](crate::step_physics) adds it at the first step of a world with a
/// [`RigidBody2D`], [`CharacterController2D`], [`Bullet2D`] or [`BulletEmitter2D`] and no
/// `Physics2D`. A game may insert one first,
/// with its gravity. A world keeps it when cleared, or when a scene replaced its entities. The next
/// step follows the entities there.
///
/// A world sent to another run, such as a lockstep joiner or a server's client, holds only its
/// gravity, speed cap and contacts. That run makes the rest again from the world's components, as
/// the host does as it sends: rapier's state from another run is never stepped.
pub struct Physics2D {
    /// Which way dynamic bodies fall, and how fast they speed up, in units per second squared.
    ///
    /// The default is down at 9.81, Earth's if a unit is a meter. Each character falls as much as
    /// its [`CharacterController2D::gravity`] says.
    pub gravity: Vec2,
    /// The fastest a body moves, in units per second. Each step slows a faster body to it,
    /// kinematic bodies and set velocities included.
    ///
    /// - The default is 400, rapier's.
    /// - `f32::INFINITY` caps nothing. Below 0 reads as 0.
    /// - A body this fast moves far in a tick. It passes through thin colliders unless swept
    ///   ([`RigidBody2D::continuous_collision`]).
    pub max_speed: f32,
    rapier: Rapier,
    /// rapier's workspace. A copy makes it anew, because no step carries over anything in it.
    pipeline: PhysicsPipeline,
    links: Links<Linked>,
    characters: Links<Character>,
    joints: Links<Jointed>,
    /// Controllers whose entities aren't characters (no box or circle collider, or a
    /// `RigidBody2D`), warned of once each.
    unmoved: Vec<Entity>,
    /// What a character hit as it moved. It is a workspace like `pipeline`.
    hits: Vec<CharacterCollision>,
    /// For each character, what it hit as it moved in the last step, where, and the normal there,
    /// in the world's space.
    ///
    /// It serves the Contacts overlay and the tool API's `entity`, because rapier's contacts leave
    /// characters out. It is a workspace too.
    touched: Vec<(Entity, Option<Entity>, Vector, Vector)>,
    /// The kinematic bodies that go by their velocities, with those velocities, while characters
    /// move. A workspace too.
    moving: Vec<character::Moving>,
    /// The kinematic bodies a transform's change drives this step ([`drive`]). A workspace too.
    driven: Vec<Driven>,
    pub(super) contacts: Contacts,
    /// The bullets' workspace too.
    bullets: bullet::Bullets,
    /// Tile worlds' workspace too.
    near: Near,
}

#[derive(Clone, Serialize, Deserialize)]
struct Rapier {
    bodies: RigidBodySet,
    colliders: ColliderSet,
    islands: IslandManager,
    broad_phase: BroadPhaseBvh,
    narrow_phase: NarrowPhase,
    impulse_joints: ImpulseJointSet,
    multibody_joints: MultibodyJointSet,
    soft_bodies: SoftBodySet,
    ccd: CCDSolver,
    parameters: IntegrationParameters,
    /// What a rebuild charges before it makes each part ([`rebuild`]): unbounded otherwise.
    #[serde(skip)]
    charged: Budget,
}

impl Rapier {
    /// Charges `bytes` for what a rebuild makes next, and says whether they fit its budget.
    ///
    /// Once one doesn't fit, none does, and the rebuild fails: what it makes after is dropped.
    fn charge(&self, bytes: usize) -> bool {
        super::charge(&self.charged, bytes)
    }

    /// [`charge`](Self::charge)s for a collider of `boxes` boxes, if it has any.
    fn charge_boxes(&self, boxes: usize) -> bool {
        boxes == 0 || self.charge(MADE_COLLIDER + boxes * MADE_PART)
    }
}

/// What a rebuild charges before it makes each part of physics, in bytes ([`rebuild`]).
///
/// Each is rapier's part and the engine's link to it, twice for their sets' room to double, and
/// what rapier's islands, broad phase and joint graph keep for it. A body's covers its box and
/// circle. A tile map's, sand grid's or tile world's chunk is a collider of its boxes, a part each.
/// A debug build made a box's body of 2,950 bytes, a character of 2,320, a joint of 2,000 and a
/// part of 490 (`rebuilt_physics_is_charged_for_what_it_makes`).
const MADE_BODY: usize = 2 * (size_of::<RigidBody>() + size_of::<Linked>()) + 2 * MADE_COLLIDER;
const MADE_CHARACTER: usize = 2 * (size_of::<RigidBody>() + size_of::<Character>() + MADE_COLLIDER);
const MADE_JOINT: usize = 4 * (size_of::<ImpulseJoint>() + size_of::<Jointed>()) + 256;
const MADE_COLLIDER: usize = 2 * size_of::<Collider>() + 512;
/// About twice the 490 bytes made, because rapier's compound shape and its tree of boxes, which
/// no size here measures, may grow with an upgrade of rapier's.
const MADE_PART: usize = 1024;

/// An entity's body, with its components as the last step left them, or as it took them in.
/// A change since then is a game's or an edit's. The next step takes it in.
#[derive(Clone)]
struct Linked {
    entity: Entity,
    body: RigidBodyHandle,
    /// Colliders of its `BoxCollider2D` and `CircleCollider2D`, in that order, for those it has.
    colliders: [Option<ColliderHandle>; 2],
    rigid_body: RigidBody2D,
    transform: Transform,
    box_collider: Option<BoxCollider2D>,
    circle_collider: Option<CircleCollider2D>,
    /// The colliders of its `TileMap`'s solid tiles, a chunk's each, and the map as the last step
    /// took it in.
    tiles: TileColliders,
    tile_map: Option<TileMap>,
    /// The colliders of its `Sand` grid's solid cells, a chunk's each.
    sand: SandColliders,
    /// The colliders of its `TileWorld`'s chunks near what moves, a chunk's each.
    world_tiles: WorldColliders,
    /// The body's turn as rapier gave it. The next step writes the change into the transform.
    angle: f64,
}

impl Link for Linked {
    fn entity(&self) -> Entity {
        self.entity
    }
}

impl Default for Physics2D {
    fn default() -> Self {
        Self {
            gravity: Vec2::new(0.0, -9.81),
            max_speed: MAX_SPEED,
            rapier: Rapier {
                bodies: RigidBodySet::new(),
                colliders: ColliderSet::new(),
                islands: IslandManager::new(),
                broad_phase: BroadPhaseBvh::new(),
                narrow_phase: NarrowPhase::new(),
                impulse_joints: ImpulseJointSet::new(),
                multibody_joints: MultibodyJointSet::new(),
                soft_bodies: SoftBodySet::new(),
                ccd: CCDSolver::new(),
                parameters: checks::parameters(MAX_SPEED),
                charged: Budget::default(),
            },
            pipeline: PhysicsPipeline::new(),
            links: Links::default(),
            characters: Links::default(),
            joints: Links::default(),
            unmoved: Vec::new(),
            hits: Vec::new(),
            touched: Vec::new(),
            moving: Vec::new(),
            driven: Vec::new(),
            contacts: Contacts::default(),
            bullets: bullet::Bullets::default(),
            near: Near::default(),
        }
    }
}

impl Clone for Physics2D {
    fn clone(&self) -> Self {
        Self {
            gravity: self.gravity,
            max_speed: self.max_speed,
            rapier: self.rapier.clone(),
            pipeline: PhysicsPipeline::new(),
            links: self.links.clone(),
            characters: self.characters.clone(),
            joints: self.joints.clone(),
            unmoved: self.unmoved.clone(),
            hits: Vec::new(),
            touched: Vec::new(),
            moving: Vec::new(),
            driven: Vec::new(),
            contacts: self.contacts.clone(),
            bullets: bullet::Bullets::default(),
            near: Near::default(),
        }
    }

    /// Copies `source` into this one's memory where rapier's types allow, except the workspace.
    ///
    /// The workspace's pipeline keeps the joints it last solved and the solver's layout for them.
    /// It keeps them by counts the copied joint set restores. So a kept workspace would solve
    /// another world's joints or gone ones. A new workspace reallocates in the next step.
    fn clone_from(&mut self, source: &Self) {
        self.gravity = source.gravity;
        self.max_speed = source.max_speed;
        self.rapier.clone_from(&source.rapier);
        self.pipeline = PhysicsPipeline::new();
        self.links.clone_from(&source.links);
        self.characters.clone_from(&source.characters);
        self.joints.clone_from(&source.joints);
        self.unmoved.clone_from(&source.unmoved);
        self.contacts.clone_from(&source.contacts);
    }
}

/// What a snapshot file holds of [`Physics2D`]. `R` is rapier's state, owned or borrowed.
///
/// - Gravity.
/// - rapier's state through its own serialization, which continues exactly.
/// - Each body, character and joint with its entity's ID.
/// - IDs of entities warned of as children, or as controllers that aren't characters.
/// - Contacts and events.
///
/// Missing joints, characters or contacts read as none, and a missing speed cap as 400. So a
/// world saved without them loads. A world without characters saves none of their fields, so it
/// saves as it did before 2D had characters.
#[derive(Serialize, Deserialize)]
struct SavedPhysics<R> {
    gravity: [f32; 2],
    #[serde(default = "max_speed")]
    max_speed: f32,
    rapier: R,
    linked: Vec<SavedLinked>,
    children: Vec<Option<u64>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    characters: Vec<SavedCharacter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    character_children: Vec<Option<u64>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unmoved: Vec<Option<u64>>,
    #[serde(default)]
    joints: Vec<SavedJoint>,
    #[serde(default)]
    contacts: SavedContacts,
    /// Whether tile worlds' colliders hold placeholders in place of their shapes, which a load
    /// builds again. A world without tile worlds saves none of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    stripped: bool,
}

/// A character in a snapshot file, like [`SavedLinked`]. It holds the collider it moves as: its
/// box, or its circle.
#[derive(Serialize, Deserialize)]
struct SavedCharacter {
    entity: Option<u64>,
    body: RigidBodyHandle,
    collider: ColliderHandle,
    controller: String,
    transform: String,
    box_collider: Option<String>,
    circle_collider: Option<String>,
}

/// A body in a snapshot file.
///
/// - Its entity's ID: none if the entity went since the last step. The next step takes the body
///   out.
/// - Handles.
/// - The components, as a recording's text writes values. A changed component type is then
///   matched the same way as the component.
/// - Its turn.
#[derive(Serialize, Deserialize)]
struct SavedLinked {
    entity: Option<u64>,
    body: RigidBodyHandle,
    colliders: [Option<ColliderHandle>; 2],
    rigid_body: String,
    transform: String,
    box_collider: Option<String>,
    circle_collider: Option<String>,
    angle: f64,
    /// Its tile map's collider and the map. A body without a map saves neither, so it saves as it
    /// did before tile maps. A save before chunks has `tiles`, the whole map's collider; a save
    /// since has `chunks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tiles: Option<ColliderHandle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tile_map: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chunks: Option<TileColliders>,
    /// Whether the map is the entity's own as saved, so `tile_map` isn't written: a large map
    /// is written once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    map_as_saved: bool,
    /// Its sand grid's colliders, and their solid cells unless they are the grid's own, as they
    /// are after a step. A body without a grid saves neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sand: Option<SandColliders>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sand_solid: Option<Vec<u64>>,
    /// Its tile world's colliders, whose shapes rapier's state holds as placeholders: a load builds
    /// them again from the world's tiles. A body without them saves none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    world_tiles: Option<WorldColliders>,
}

/// rapier's state as a snapshot file holds it, borrowed: [`Rapier`]'s fields, its colliders
/// perhaps a copy with tile worlds' shapes stripped ([`world_tiles::stripped`]).
#[derive(Serialize)]
struct RapierRef<'a> {
    bodies: &'a RigidBodySet,
    colliders: &'a ColliderSet,
    islands: &'a IslandManager,
    broad_phase: &'a BroadPhaseBvh,
    narrow_phase: &'a NarrowPhase,
    impulse_joints: &'a ImpulseJointSet,
    multibody_joints: &'a MultibodyJointSet,
    soft_bodies: &'a SoftBodySet,
    ccd: &'a CCDSolver,
    parameters: &'a IntegrationParameters,
}

impl<'a> RapierRef<'a> {
    fn new(rapier: &'a Rapier, colliders: &'a ColliderSet) -> Self {
        Self {
            bodies: &rapier.bodies,
            colliders,
            islands: &rapier.islands,
            broad_phase: &rapier.broad_phase,
            narrow_phase: &rapier.narrow_phase,
            impulse_joints: &rapier.impulse_joints,
            multibody_joints: &rapier.multibody_joints,
            soft_bodies: &rapier.soft_bodies,
            ccd: &rapier.ccd,
            parameters: &rapier.parameters,
        }
    }
}

/// Saved through rapier's own serialization as RON, so a world restored in another process steps
/// on like the saved one would.
///
/// Contacts' warm starts, islands' sleep and handles stay. Bodies remade from components would
/// lose them. Text a different rapier version can't read leaves physics out, to be remade from the
/// entities (`physics.load`). So does text whose bodies or joints name a rigid body, collider or
/// joint that its rapier state doesn't hold as theirs. So does text whose rapier state holds more
/// than they name, or what the engine never makes, or whose gravity isn't finite
/// (physics/checks.rs). A load sets rapier's integration parameters to the engine's.
///
/// A world sent to another run holds only gravity, the speed cap and contacts.
impl Saved for Physics2D {
    const NAME: &'static str = "Physics2D";

    /// What another run's text takes: contacts and their events, at most 12 bytes a byte as
    /// `sent_physics_reads_within_its_growth` measures.
    const GROWTH: usize = 16;

    fn save(&self, world: &World) -> Result<String> {
        let id = |entity: Entity| world.id(entity).map(EntityId::get);
        let value = |component: &dyn Reflect| {
            let mut out = String::new();
            text::write(&mut out, &component.to_value(), world);
            out
        };
        let linked = self.links.linked.iter().map(|linked| SavedLinked {
            entity: id(linked.entity),
            body: linked.body,
            colliders: linked.colliders,
            rigid_body: value(&linked.rigid_body),
            transform: value(&linked.transform),
            box_collider: linked.box_collider.as_ref().map(|it| value(it)),
            circle_collider: linked.circle_collider.as_ref().map(|it| value(it)),
            angle: linked.angle,
            tiles: None,
            tile_map: (linked.tile_map.as_ref())
                .filter(|&map| Some(map) != world.get::<TileMap>(linked.entity))
                .map(|it| value(it)),
            chunks: (!linked.tiles.chunks.is_empty()).then(|| linked.tiles.clone()),
            map_as_saved: (linked.tile_map.as_ref())
                .is_some_and(|map| Some(map) == world.get::<TileMap>(linked.entity)),
            sand: (!linked.sand.chunks.is_empty()).then(|| linked.sand.clone()),
            sand_solid: (!linked.sand.chunks.is_empty())
                .then_some(&linked.sand.solid)
                .filter(|&solid| {
                    let grid = world.get::<Sand>(linked.entity);
                    grid.is_none_or(|grid| *solid != SandColliders::solid_of(grid))
                })
                .cloned(),
            world_tiles: (!linked.world_tiles.is_empty()).then(|| linked.world_tiles.clone()),
        });
        let stripped = || {
            (self.links.linked.iter()).flat_map(|it| {
                let maps = (it.tile_map.is_some() && it.tiles.strips()).then(|| it.tiles.handles());
                (it.world_tiles.handles()).chain(maps.into_iter().flatten())
            })
        };
        let stripped = match stripped().next() {
            Some(_) => world_tiles::stripped(&self.rapier.colliders, stripped())?,
            None => None,
        };
        let colliders = stripped.as_ref().unwrap_or(&self.rapier.colliders);
        let characters = (self.characters.linked.iter()).map(|character| SavedCharacter {
            entity: id(character.entity),
            body: character.body,
            collider: character.collider,
            controller: value(&character.controller),
            transform: value(&character.transform),
            box_collider: character.box_collider.as_ref().map(|it| value(it)),
            circle_collider: character.circle_collider.as_ref().map(|it| value(it)),
        });
        let joints = joint::save(&self.joints, id, value);
        let ids = |entities: &[Entity]| entities.iter().map(|&entity| id(entity)).collect();
        let saved = SavedPhysics {
            gravity: self.gravity.to_array(),
            max_speed: self.max_speed,
            rapier: RapierRef::new(&self.rapier, colliders),
            linked: linked.collect(),
            children: ids(&self.links.children),
            characters: characters.collect(),
            character_children: ids(&self.characters.children),
            unmoved: ids(&self.unmoved),
            joints,
            contacts: self.contacts.save(),
            stripped: stripped.is_some(),
        };
        ron::to_string(&saved).map_err(|error| Error::new("physics.save", error.to_string()))
    }

    /// Gravity, the speed cap and contacts, which another run can't make from the world's
    /// components ([`Sent`]). That run makes the rest again from those components.
    fn save_sent(&self, _: &World, _: &dyn Fn(Entity) -> bool) -> Result<String> {
        let sent = Sent {
            gravity: self.gravity.to_array(),
            max_speed: self.max_speed,
            contacts: self.contacts.save(),
        };
        ron::to_string(&sent).map_err(|error| Error::new("physics.save", error.to_string()))
    }

    /// Physics holding only what [`save_sent`](Saved::save_sent) wrote, to be made again from
    /// `world`'s components.
    ///
    /// Text holding any other field, such as rapier's state, is refused at that field's name
    /// (`physics.load`). So is gravity that isn't finite.
    fn load_sent(text: &str, world: &World) -> Result<Self> {
        let sent: Sent<[f32; 2]> =
            ron::from_str(text).map_err(|error| Error::new("physics.load", error.to_string()))?;
        let gravity = Vec2::from_array(sent.gravity);
        if !gravity.is_finite() {
            let message = format!("its gravity isn't finite: {gravity}");
            return Err(Error::new("physics.load", message));
        }
        Ok(Self {
            gravity,
            max_speed: sent.max_speed,
            contacts: Contacts::load(sent.contacts, world),
            ..Self::default()
        })
    }

    fn load(text: &str, world: &World) -> Result<Self> {
        let mut saved: SavedPhysics<Rapier> =
            ron::from_str(text).map_err(|error| Error::new("physics.load", error.to_string()))?;
        let entity = |id: Option<u64>| {
            let id = id.and_then(EntityId::new);
            id.and_then(|id| world.entity(id)).unwrap_or(Entity::DEAD)
        };
        let mut linked = Vec::with_capacity(saved.linked.len());
        for body in saved.linked {
            let boxed = body.box_collider.as_ref();
            let circled = body.circle_collider.as_ref();
            linked.push(Linked {
                entity: entity(body.entity),
                body: body.body,
                colliders: body.colliders,
                rigid_body: world.component_from_text(&body.rigid_body)?,
                transform: world.component_from_text(&body.transform)?,
                box_collider: boxed
                    .map(|text| world.component_from_text(text))
                    .transpose()?,
                circle_collider: circled
                    .map(|text| world.component_from_text(text))
                    .transpose()?,
                tiles: body
                    .chunks
                    .unwrap_or_else(|| TileColliders::whole(body.tiles)),
                tile_map: match body.map_as_saved {
                    true => world.get::<TileMap>(entity(body.entity)).cloned(),
                    false => (body.tile_map.as_ref())
                        .map(|text| world.component_from_text(text))
                        .transpose()?,
                },
                sand: match body.sand {
                    Some(mut sand) => {
                        // Words left out are the grid's own.
                        let grid = world.get::<Sand>(entity(body.entity));
                        sand.solid = (body.sand_solid)
                            .or_else(|| grid.map(SandColliders::solid_of))
                            .unwrap_or_default();
                        sand
                    }
                    None => SandColliders::default(),
                },
                world_tiles: body.world_tiles.unwrap_or_default(),
                angle: body.angle,
            });
        }
        let mut characters = Vec::with_capacity(saved.characters.len());
        for character in saved.characters {
            let boxed = character.box_collider.as_ref();
            let circled = character.circle_collider.as_ref();
            characters.push(Character {
                entity: entity(character.entity),
                body: character.body,
                collider: character.collider,
                controller: world.component_from_text(&character.controller)?,
                transform: world.component_from_text(&character.transform)?,
                box_collider: boxed
                    .map(|text| world.component_from_text(text))
                    .transpose()?,
                circle_collider: circled
                    .map(|text| world.component_from_text(text))
                    .transpose()?,
            });
        }
        // A step reaches rapier by the links' handles. A snapshot file edited or broken may
        // name them wrongly. So each body must be there and linked once, with its colliders on it,
        // and each entity must be linked once. Then rapier may hold only what's named (`checks`).
        let refused = |entity: Entity, what: &str| {
            let who = world.id(entity);
            let who = who.map_or_else(|| "an entity gone".to_owned(), |id| format!("entity {id}"));
            Error::new("physics.load", format!("{who}'s body {what}"))
        };
        let rapier = &mut saved.rapier;
        let body_of = |it: &Linked| -> Claim {
            let [boxed, round] = it.colliders;
            let colliders = [boxed, round].into_iter().flatten();
            (
                it.entity,
                it.body,
                (colliders.chain(it.tiles.handles()))
                    .chain(it.sand.handles())
                    .chain(it.world_tiles.handles())
                    .collect(),
            )
        };
        let character_of = |it: &Character| -> Claim { (it.entity, it.body, vec![it.collider]) };
        let claims: Vec<Claim> = (linked.iter().map(body_of))
            .chain(characters.iter().map(character_of))
            .collect();
        let mut bodies = HashSet::with_capacity(claims.len());
        let mut entities = HashSet::with_capacity(claims.len());
        for &(entity, handle, ref colliders) in &claims {
            let body = rapier.bodies.get(handle);
            let Some(body) = body.filter(|_| bodies.insert(handle)) else {
                let what = "names no rigid body of rapier's, or another body's";
                return Err(refused(entity, what));
            };
            let alive = entity != Entity::DEAD;
            // Text from a build whose bodies held no entity has user data 0, and no entity's bits
            // are 0. Set the user data, because contacts find the entity by it.
            if alive && body.user_data == 0 {
                let body = rapier.bodies.get_mut(handle).expect("there");
                body.user_data = user_data(entity);
            } else if alive && body.user_data != user_data(entity) {
                return Err(refused(entity, "names another entity in rapier's state"));
            }
            if alive && !entities.insert(entity) {
                return Err(refused(entity, "is its second"));
            }
            let on = |collider: &ColliderHandle| {
                rapier.colliders.get(*collider).and_then(Collider::parent) == Some(handle)
            };
            if !colliders.iter().all(on) {
                let what = "names a collider that isn't on its rigid body";
                return Err(refused(entity, what));
            }
        }
        if saved.stripped {
            // A body whose entity or world went since the last step loses its chunks at the next,
            // so their placeholders never step.
            let mut shapes = Vec::new();
            for it in &linked {
                let scale = it.transform.scale;
                if let Some(map) = &it.tile_map
                    && !it.tiles.shapes(rapier, map, scale, &mut shapes)
                {
                    return Err(refused(
                        it.entity,
                        "has tile colliders its map doesn't make",
                    ));
                }
                if let Some(tiles) = world.get::<TileWorld>(it.entity) {
                    let footprints = crate::footprint::blocked(world, it.entity);
                    let generator = crate::tile_gen::Generator::of(world, it.entity);
                    shapes.extend(it.world_tiles.shapes(
                        rapier,
                        (tiles, generator, &footprints),
                        scale,
                    ));
                }
            }
            world_tiles::restore(&mut rapier.colliders, shapes)?;
        }
        let joints = joint::load(saved.joints, &rapier.impulse_joints, world, entity)?;
        checks::check(rapier, &saved.gravity, &claims, &joints.linked, world)?;
        rapier.parameters = checks::parameters(saved.max_speed);
        let entities = |ids: Vec<Option<u64>>| ids.into_iter().map(entity).collect();
        let links = Links::new(linked, entities(saved.children));
        let links = links.map_err(|twice| refused(twice, "is its second"))?;
        let characters = Links::new(characters, entities(saved.character_children));
        let characters = characters.map_err(|twice| refused(twice, "is its second"))?;
        Ok(Self {
            gravity: Vec2::from_array(saved.gravity),
            max_speed: saved.max_speed,
            rapier: saved.rapier,
            pipeline: PhysicsPipeline::new(),
            links,
            characters,
            joints,
            unmoved: entities(saved.unmoved),
            hits: Vec::new(),
            touched: Vec::new(),
            moving: Vec::new(),
            driven: Vec::new(),
            contacts: Contacts::load(saved.contacts, world),
            bullets: bullet::Bullets::default(),
            near: Near::default(),
        })
    }
}

/// Steps `world`'s 2D physics a tick ([`step_physics`](crate::step_physics)), adding
/// [`Physics2D`] first if there's a [`RigidBody2D`] or [`CharacterController2D`] and no
/// `Physics2D`.
pub(super) fn step(world: &mut World) {
    if world.resource::<Physics2D>().is_none() {
        if !needs_physics(world) {
            return;
        }
        world.insert_resource(Physics2D::default());
    }
    world.resource_scope(|world, physics: &mut Physics2D| physics.step(world));
}

/// Whether a step would give `world` a [`Physics2D`] it lacks: it has a body, character, bullet
/// or emitter.
fn needs_physics(world: &World) -> bool {
    world.query::<&RigidBody2D>().next().is_some()
        || world.query::<&CharacterController2D>().next().is_some()
        || world.query::<&Bullet2D>().next().is_some()
        || world.query::<&BulletEmitter2D>().next().is_some()
}

/// Makes `world`'s 2D physics again from its components ([`rebuild`](super::rebuild)), where it
/// has a [`Physics2D`] or a step would give it one.
///
/// What `warned` warned of isn't warned of again, or else what the physics it had warned of.
///
/// Fails with `snapshot.too_large` past `budget`, putting the physics it had back.
pub(super) fn rebuild(
    world: &mut World,
    budget: &Budget,
    warned: Option<&Physics2D>,
) -> Result<()> {
    let (mut had, kept) = match world.remove_resource::<Physics2D>() {
        Some(had) => (had, true),
        None if needs_physics(world) => (Physics2D::default(), false),
        None => return Ok(()),
    };
    let mut made = Physics2D {
        gravity: had.gravity,
        max_speed: had.max_speed,
        contacts: std::mem::take(&mut had.contacts),
        ..Physics2D::default()
    };
    made.rapier.charged = budget.clone();
    let warned = warned.unwrap_or(&had);
    made.links.children.clone_from(&warned.links.children);
    made.links.refused.clone_from(&warned.links.refused);
    made.characters
        .children
        .clone_from(&warned.characters.children);
    made.characters
        .refused
        .clone_from(&warned.characters.refused);
    made.unmoved.clone_from(&warned.unmoved);
    // The resource, and each link's index by its entity's slot, for bodies, characters and joints.
    // Past the budget, nothing is made, and the check below fails.
    let _ = made
        .rapier
        .charge(MADE_PHYSICS + 3 * size_of::<u32>() * world.slots());
    made.link_joints(world, &warned.joints);
    // Past the budget, a take-in would link the joints left unlinked, uncharged.
    if budget.check().is_ok() {
        made.take_in(world);
    }
    made.rapier.charged = Budget::default();
    if let Err(error) = budget.check() {
        if kept {
            had.contacts = made.contacts;
            world.insert_resource(had);
        }
        return Err(error);
    }
    made.prime();
    world.insert_resource(made);
    Ok(())
}

impl Physics2D {
    /// Takes in changes, moves characters, flies bullets, steps rapier, and writes back.
    ///
    /// Joints are taken in after the bodies and characters they join. Characters move as far as
    /// what they move into lets them. Stepping rapier carries them there.
    fn step(&mut self, world: &mut World) {
        self.take_in(world);
        self.move_characters(world);
        self.fly_bullets(world);
        self.step_rapier();
        self.release_driven();
        self.contacts.take(world, touching(&self.rapier));
        self.write_back(world);
        self.write_back_characters(world);
    }

    /// Takes in what changed since the last step: bodies, characters, joints and tile worlds'
    /// chunks near what moves ([`step_physics`](crate::step_physics)).
    ///
    /// A rebuild charges what it makes ([`Rapier::charge`]), and makes nothing past its budget.
    fn take_in(&mut self, world: &mut World) {
        self.unlink_gone(world);
        self.unlink_gone_characters(world);
        let rapier = &mut self.rapier;
        let driven = &mut self.driven;
        driven.clear();
        let cap = normalized_speed(self.max_speed, rapier.parameters.length_unit)
            * rapier.parameters.length_unit;
        let refused = |entity| {
            (unfinite::<Transform>(world, entity, "Transform"))
                .or_else(|| unfinite::<RigidBody2D>(world, entity, "RigidBody2D"))
                .or_else(|| unfinite::<BoxCollider2D>(world, entity, "BoxCollider2D"))
                .or_else(|| unfinite::<CircleCollider2D>(world, entity, "CircleCollider2D"))
        };
        self.links
            .find::<RigidBody2D>(world, "RigidBody2D", refused, |links, entity| {
                match links.get_mut(entity) {
                    Some(linked) => take_changes(rapier, linked, world, (cap, driven)),
                    None if rapier.charge(MADE_BODY) => {
                        links.push(make_body(rapier, world, entity));
                    }
                    None => {}
                }
            });
        self.find_characters(world);
        self.join(world);
        self.stream_worlds(world);
    }

    /// Puts each collider into rapier's broad phase where it is, as a step leaves it.
    ///
    /// So characters, motors and queries find colliders made since the last step before the next.
    /// The next step takes them as changed, as it takes those a step moved.
    fn prime(&mut self) {
        let Rapier {
            bodies,
            colliders,
            broad_phase,
            parameters,
            ..
        } = &mut self.rapier;
        for (handle, collider) in colliders.iter() {
            let bounds = collider.compute_broad_phase_aabb(parameters, bodies);
            // A bound that isn't finite would break the tree. A step leaves such a collider out.
            if bounds.mins.is_finite() && bounds.maxs.is_finite() {
                broad_phase.set_aabb(parameters, handle, bounds);
            }
        }
    }

    /// Puts each body a transform's change drove this step exactly where the change put it, going
    /// at its own velocities again ([`drive`]).
    fn release_driven(&mut self) {
        for &(by, to, linvel, angvel) in &self.driven {
            let body = &mut self.rapier.bodies[by];
            body.set_linvel(linvel, false);
            body.set_angvel(angvel, false);
            body.set_position(to, false);
        }
    }

    fn step_rapier(&mut self) {
        let Rapier {
            bodies,
            colliders,
            islands,
            broad_phase,
            narrow_phase,
            impulse_joints,
            multibody_joints,
            soft_bodies,
            ccd,
            parameters,
            charged: _,
        } = &mut self.rapier;
        parameters.normalized_max_linear_velocity =
            normalized_speed(self.max_speed, parameters.length_unit);
        self.pipeline.step(
            vector(self.gravity),
            parameters,
            islands,
            broad_phase,
            narrow_phase,
            bodies,
            colliders,
            impulse_joints,
            multibody_joints,
            soft_bodies,
            ccd,
            &OneWay,
            &(),
        );
    }

    /// Only 2D's part of [`World::contacts`].
    pub fn contacts(&self) -> impl Iterator<Item = Contact> + '_ {
        self.contacts.touching()
    }

    /// Only 2D's part of [`World::contact_events`].
    pub fn contact_events(&self) -> impl Iterator<Item = ContactEvent> + '_ {
        self.contacts.events()
    }

    /// The entity of the lowest ID whose collider holds `point` ([`World::collider_at_2d`]).
    ///
    /// It looks only at entities alive in `world`, and skips sensors and `exclude`'s colliders.
    fn collider_at(&self, world: &World, point: DVec2, exclude: Option<Entity>) -> Option<Entity> {
        let rapier = &self.rapier;
        let alive = |collider| body_entity(rapier, collider).filter(|&e| world.contains(e));
        let predicate = |handle: ColliderHandle, _: &Collider| alive(handle).is_some();
        let mut filter = QueryFilter::new().exclude_sensors().predicate(&predicate);
        if let Some(body) = exclude.and_then(|entity| self.body_of(entity)) {
            filter = filter.exclude_rigid_body(body);
        }
        let dispatcher = rapier.narrow_phase.query_dispatcher();
        let queries = (rapier.broad_phase).as_query_pipeline(
            dispatcher,
            &rapier.bodies,
            &rapier.colliders,
            filter,
        );
        let holding = queries.intersect_point(at(point));
        (holding.filter_map(|(handle, _)| alive(handle))).min_by_key(|&entity| world.id(entity))
    }

    /// The body of `entity`, a body's or a character's.
    fn body_of(&self, entity: Entity) -> Option<RigidBodyHandle> {
        let body = self.links.get(entity).map(|linked| linked.body);
        body.or_else(|| self.characters.get(entity).map(|character| character.body))
    }

    /// Each character and what it hit as it moved in the last step, one pair per hit.
    #[cfg(feature = "dev")]
    fn character_hits(&self) -> impl Iterator<Item = (Entity, Entity)> + '_ {
        (self.touched.iter()).filter_map(|&(character, hit, ..)| Some((character, hit?)))
    }

    /// Takes out each body whose entity is gone, lost its `RigidBody2D` or `Transform`, or came
    /// under a parent. The rest keep their order.
    fn unlink_gone(&mut self, world: &World) {
        let rapier = &mut self.rapier;
        self.links.retain(|linked| {
            let entity = linked.entity;
            let has = world.get::<RigidBody2D>(entity).is_some()
                && world.get::<Transform>(entity).is_some();
            if has && matches!(world.parent(entity), Ok(None)) {
                return true;
            }
            remove_body(rapier, linked.body);
            false
        });
    }

    /// Writes each moving body's position, turn and velocities into its entity's components.
    ///
    /// It writes each only if it changed, to the bit. So a sleeping body leaves its rows unchanged,
    /// and the hash's incremental parts and the open scene's check read that. It writes from what
    /// the step took in, so a refused transform's NaNs aren't carried over.
    fn write_back(&mut self, world: &mut World) {
        for linked in &mut self.links.linked {
            let body = &self.rapier.bodies[linked.body];
            if body.body_type() == RigidBodyType::Fixed {
                continue;
            }
            let at = body.translation();
            let turned = body.rotation().angle();
            // Rapier's velocities are `f64` and the components' are `f32`. A step takes them in
            // only once they change from what was written.
            let linvel = body.linvel();
            let velocity = Vec2::new(linvel.x as f32, linvel.y as f32);
            let angular_velocity = body.angvel() as f32;
            let was = &mut linked.transform;
            let moved = at.x.to_bits() != was.translation.x.to_bits()
                || at.y.to_bits() != was.translation.y.to_bits();
            let bits = |a: f32, b: f32| a.to_bits() != b.to_bits();
            if moved || turned != linked.angle {
                if turned != linked.angle {
                    // Normalized, because otherwise each step's `f32` rounding builds up. A body
                    // turning for minutes would leave unit length, and loads and scene saves
                    // refuse that.
                    let by = Quat::from_rotation_z((turned - linked.angle) as f32);
                    was.rotation = (by * was.rotation).normalize();
                    linked.angle = turned;
                }
                was.translation.x = at.x;
                was.translation.y = at.y;
                let transform = world.get_mut::<Transform>(linked.entity);
                let transform = transform.expect("linked this step: alive, with one");
                transform.translation.x = at.x;
                transform.translation.y = at.y;
                transform.rotation = was.rotation;
            }
            let went = &mut linked.rigid_body;
            let sped = bits(velocity.x, went.velocity.x) || bits(velocity.y, went.velocity.y);
            if sped || bits(angular_velocity, went.angular_velocity) {
                went.velocity = Vec2::new(velocity.x, velocity.y);
                went.angular_velocity = angular_velocity;
                let rigid_body = world.get_mut::<RigidBody2D>(linked.entity);
                let rigid_body = rigid_body.expect("linked this step: alive, with one");
                rigid_body.velocity = went.velocity;
                rigid_body.angular_velocity = angular_velocity;
            }
        }
    }
}

impl World {
    /// The entity whose 2D collider holds `point`, in the XY plane 2D physics lies in.
    ///
    /// This is what's under a 2D game's cursor, where [`Context::ray`](crate::Context::ray) meets
    /// z = 0 ([`Ray::meets_plane`](crate::Ray::meets_plane)).
    ///
    /// It skips sensors, `exclude`'s colliders and the colliders of entities gone. Of several
    /// entities, it returns the one of the lowest ID. It returns nothing for a world that has never
    /// stepped 2D physics. It sees the colliders as the last step left them, and none made since.
    pub fn collider_at_2d(&self, point: DVec2, exclude: Option<Entity>) -> Option<Entity> {
        (self.resource::<Physics2D>()?).collider_at(self, point, exclude)
    }
}

/// Each touching pair of colliders, or overlapping pair with a sensor, in rapier's order.
/// Each pair is given as its bodies' entities and whether it is a sensor's.
fn touching(rapier: &Rapier) -> impl Iterator<Item = (Entity, Entity, bool)> + '_ {
    let entity = |collider| body_entity(rapier, collider);
    let narrow_phase = &rapier.narrow_phase;
    let contacts = (narrow_phase.contact_pairs())
        .filter(|pair| pair.has_any_active_contact())
        .map(|pair| (pair.collider1, pair.collider2, false));
    let overlaps = (narrow_phase.intersection_pairs())
        .filter(|&(.., intersecting)| intersecting)
        .map(|(a, b, _)| (a, b, true));
    let pairs = contacts.chain(overlaps);
    pairs.filter_map(move |(a, b, sensor)| Some((entity(a)?, entity(b)?, sensor)))
}

/// The entity of the body `collider` is on, if any.
fn body_entity(rapier: &Rapier, collider: ColliderHandle) -> Option<Entity> {
    let body = rapier
        .bodies
        .get(rapier.colliders.get(collider)?.parent()?)?;
    Entity::from_bits(u64::try_from(body.user_data).ok()?)
}

/// Adds what `entity` touches by 2D physics to `out`, each with whether it's a sensor's touch.
/// See [`touching`](super::touching).
///
/// The last step's contacts and characters' hits hold between bodies that haven't changed since. A
/// body or character whose transform or colliders were set since is tested where it is now,
/// against every other collider. Its colliders are made afresh from its components where they or
/// its scale changed.
#[cfg(feature = "dev")]
pub(super) fn touching_now(world: &World, entity: Entity, out: &mut Vec<(Entity, bool)>) {
    let Some(physics) = world.resource::<Physics2D>() else {
        return;
    };
    let rapier = &physics.rapier;
    let bodies = (physics.links.linked.iter()).filter_map(|it| changed(rapier, it, world));
    let characters =
        (physics.characters.linked.iter()).filter_map(|it| changed_character(rapier, it, world));
    let changed: Vec<Changed> = bodies.chain(characters).collect();
    let has_changed = |entity: Entity| changed.iter().any(|it| it.entity == entity);
    let held =
        (physics.contacts()).filter_map(|contact| Some((contact.other(entity)?, contact.sensor)));
    let hits = (physics.character_hits()).filter_map(|(character, hit)| match entity {
        _ if character == entity => Some((hit, false)),
        _ if hit == entity => Some((character, false)),
        _ => None,
    });
    let held = held.chain(hits);
    out.extend(held.filter(|&(other, _)| !has_changed(entity) && !has_changed(other)));
    let Some(own) = physics.body_of(entity).filter(|_| !changed.is_empty()) else {
        return;
    };
    // Each body's colliders where they are now: a changed body's as `Changed` has them, another's
    // as the last step left them.
    let colliders = |entity: Entity, body: RigidBodyHandle| -> Vec<(&Collider, Pose)> {
        match changed.iter().find(|it| it.entity == entity) {
            Some(changed) => changed.colliders(rapier),
            None => (rapier.bodies.get(body).into_iter())
                .flat_map(|body| body.colliders())
                .filter_map(|&handle| rapier.colliders.get(handle))
                .map(|collider| (collider, *collider.position()))
                .collect(),
        }
    };
    let own_colliders = colliders(entity, own);
    let others = (physics.links.linked.iter()).map(|it| (it.entity, it.body));
    let others = others.chain((physics.characters.linked.iter()).map(|it| (it.entity, it.body)));
    for (other_entity, other) in others {
        // The held contacts cover a pair where neither changed.
        if other == own || !(has_changed(entity) || has_changed(other_entity)) {
            continue;
        }
        let other_colliders = colliders(other_entity, other);
        let touch = (own_colliders.iter()).find_map(|(a, at_a)| {
            (other_colliders.iter())
                .find_map(|(b, at_b)| touches(rapier, (own, a, at_a), (other, b, at_b)))
        });
        if let Some(sensor) = touch {
            out.push((other_entity, sensor));
        }
    }
}

/// A body or character whose transform or colliders were set since the last step, as its
/// components are now.
#[cfg(feature = "dev")]
struct Changed {
    entity: Entity,
    /// Where its transform puts it.
    at: Pose,
    /// The last step's colliders that still hold: those whose components and scale are unchanged.
    held: Vec<ColliderHandle>,
    /// Its other colliders, made afresh from its components.
    made: Vec<Collider>,
}

#[cfg(feature = "dev")]
impl Changed {
    /// A body of `colliders` (each the last step's handle, whether its component is unchanged, and
    /// the collider its component makes now) at `transform`, if anything changed since it was
    /// `was`. `None` if nothing did.
    fn of(
        rapier: &Rapier,
        (entity, body): (Entity, RigidBodyHandle),
        (transform, was): (Transform, Transform),
        colliders: impl IntoIterator<Item = (Option<ColliderHandle>, bool, Option<Collider>)>,
    ) -> Option<Self> {
        let turned = transform.rotation != was.rotation;
        let moved = transform.translation.truncate() != was.translation.truncate() || turned;
        let rescaled = transform.scale.truncate() != was.scale.truncate();
        let (mut held, mut made, mut reshaped) = (Vec::new(), Vec::new(), false);
        for (handle, same, now) in colliders {
            match handle {
                Some(handle) if same && !rescaled => held.push(handle),
                _ => {
                    reshaped |= handle.is_some() || now.is_some();
                    made.extend(now);
                }
            }
        }
        if !moved && !reshaped {
            return None;
        }
        let body = rapier.bodies.get(body)?;
        let at = if moved {
            let rotation = if turned {
                Rotation::new(angle(transform.rotation))
            } else {
                *body.rotation()
            };
            Pose::from_parts(at(transform.translation.truncate()), rotation)
        } else {
            *body.position()
        };
        Some(Self {
            entity,
            at,
            held,
            made,
        })
    }

    /// Its colliders, each with where it is now.
    fn colliders<'a>(&'a self, rapier: &'a Rapier) -> Vec<(&'a Collider, Pose)> {
        let held = (self.held.iter()).filter_map(|&handle| rapier.colliders.get(handle));
        (held.chain(&self.made))
            .map(|collider| {
                // A collider on a body is placed from it. One made afresh is at its offset.
                let on_body = collider.position_wrt_parent().copied();
                (collider, self.at * on_body.unwrap_or(*collider.position()))
            })
            .collect()
    }
}

/// `linked`'s body as its entity's components are now, if its transform or colliders were set since
/// the last step. A value that isn't finite is taken as it was, as a step takes it.
#[cfg(feature = "dev")]
fn changed(rapier: &Rapier, linked: &Linked, world: &World) -> Option<Changed> {
    let entity = linked.entity;
    let was = linked.transform;
    let transform = kept(*world.get::<Transform>(entity)?, was);
    let box_collider = world.get::<BoxCollider2D>(entity).copied();
    let box_collider = kept_collider(box_collider, linked.box_collider);
    let circle_collider = world.get::<CircleCollider2D>(entity).copied();
    let circle_collider = kept_collider(circle_collider, linked.circle_collider);
    let scale = transform.scale;
    let [boxed, round] = linked.colliders;
    let tile_map = world.get::<TileMap>(entity);
    let same_tiles = tile_map == linked.tile_map.as_ref();
    let rescaled = scale.truncate() != was.scale.truncate();
    let slots = [
        (
            boxed,
            box_collider == linked.box_collider,
            box_collider.map(|it| it.collider(scale)),
        ),
        (
            round,
            circle_collider == linked.circle_collider,
            circle_collider.map(|it| it.collider(scale)),
        ),
    ];
    // The chunks' colliders hold while the map does. Else the whole map's is made afresh in their
    // place, only where it's needed, because merging a map's rows costs more than a box.
    let chunks = (linked.tiles.handles()).map(|handle| (Some(handle), same_tiles, None));
    // A sand grid's chunks hold, but for a new scale.
    let sand = (linked.sand.handles()).map(|handle| (Some(handle), !rescaled, None));
    let worlds = (linked.world_tiles.handles()).map(|handle| (Some(handle), true, None));
    let whole = (!same_tiles || rescaled)
        .then(|| tile_map.and_then(|map| tiles_collider(map, scale)))
        .flatten();
    let slots = slots
        .into_iter()
        .chain(chunks)
        .chain(sand)
        .chain(worlds)
        .chain(whole.map(|made| (None, false, Some(made))));
    Changed::of(rapier, (entity, linked.body), (transform, was), slots)
}

/// `character` as its entity's components are now, if its transform or collider were set since
/// the last step. Like [`changed`].
#[cfg(feature = "dev")]
fn changed_character(rapier: &Rapier, character: &Character, world: &World) -> Option<Changed> {
    let entity = character.entity;
    let transform = kept(*world.get::<Transform>(entity)?, character.transform);
    let was = (character.box_collider, character.circle_collider);
    let (boxed, round) = character::taken(world, entity, was);
    let same = (boxed, round) == was;
    let rescaled = transform.scale.truncate() != character.transform.scale.truncate();
    // A character that lost both has none until the next step takes it out.
    let made = (!same || rescaled).then(|| character::made(boxed, round, transform));
    let made = made.flatten();
    Changed::of(
        rapier,
        (entity, character.body),
        (transform, character.transform),
        [(Some(character.collider), same, made)],
    )
}

/// Whether `a` on `body_a` at `at_a` and `b` on `body_b` at `at_b` touch as a step would find
/// them, and if so whether either is a sensor.
///
/// - It filters pairs as rapier's narrow phase does: by body types, groups and joints.
/// - A sensor's pair overlaps. Another pair touches within rapier's prediction distance.
/// - A character's controller meets what its body type doesn't, such as floors. It also keeps a
///   gap, a hundredth of its height, so a character's pair touches within that gap too.
#[cfg(feature = "dev")]
fn touches(
    rapier: &Rapier,
    (body_a, a, at_a): (RigidBodyHandle, &Collider, &Pose),
    (body_b, b, at_b): (RigidBodyHandle, &Collider, &Pose),
) -> Option<bool> {
    let types = [body_a, body_b].map(|body| rapier.bodies.get(body).map(|it| it.body_type()));
    let types = [types[0]?, types[1]?];
    let sensor = a.is_sensor() || b.is_sensor();
    // Only characters are kinematic bodies moved by position.
    let character = [(a, types[0]), (b, types[1])]
        .into_iter()
        .find(|&(_, kind)| kind == RigidBodyType::KinematicPositionBased && !sensor);
    let active = |collider: &Collider| collider.active_collision_types().test(types[0], types[1]);
    let met = character.is_some() || active(a) || active(b);
    let mut joints = rapier.impulse_joints.joints_between(body_a, body_b);
    let apart = joints.any(|(_, joint)| !joint.data.contacts_enabled);
    if apart || !met || !a.collision_groups().test(b.collision_groups()) {
        return None;
    }
    let dispatcher = rapier.narrow_phase.query_dispatcher();
    let between = at_a.inv_mul(at_b);
    let touch = if sensor {
        let test = dispatcher.intersection_test(&between, a.shape(), b.shape());
        test.ok()?.intersecting
    } else {
        let gap = character.map_or(0.0, |(it, _)| {
            0.01 * it.shape().compute_local_aabb().extents().y
        });
        let distance = dispatcher.distance(&between, a.shape(), b.shape());
        distance.ok()?.distance < rapier.parameters.prediction_distance() + gap
    };
    touch.then_some(sensor)
}

/// Gives `each` the contacts of the last step. See [`contact_points`](super::contact_points).
#[cfg(feature = "dev")]
pub(super) fn contact_points(world: &World, each: &mut impl FnMut(Option<Entity>, DVec3, DVec3)) {
    let Some(physics) = world.resource::<Physics2D>() else {
        return;
    };
    let rapier = &physics.rapier;
    for pair in rapier.narrow_phase.contact_pairs() {
        let entity = body_entity(rapier, pair.collider1);
        for manifold in pair.solver_manifolds() {
            let n = manifold.data.normal;
            let normal = DVec3::new(n.x, n.y, 0.0);
            for contact in &manifold.data.solver_contacts {
                let (a, b) = manifold
                    .data
                    .solver_contact_world_points(contact, &rapier.bodies);
                let middle = DVec3::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0, 0.0);
                each(entity, middle, normal);
            }
        }
    }
    for &(entity, _, at, normal) in &physics.touched {
        let [at, normal] = [at, normal].map(|v| DVec3::new(v.x, v.y, 0.0));
        each(Some(entity), at, normal);
    }
}

/// Body user data: how contacts find the entity.
fn user_data(entity: Entity) -> u128 {
    u128::from(entity.to_bits())
}

fn remove_body(rapier: &mut Rapier, body: RigidBodyHandle) {
    rapier.bodies.remove(
        body,
        &mut rapier.islands,
        &mut rapier.colliders,
        &mut rapier.impulse_joints,
        &mut rapier.multibody_joints,
        &mut rapier.soft_bodies,
        true,
    );
}

/// Makes `entity`'s body, its colliders and its link.
///
/// A rebuild charges the copy of its tile map the link keeps, and past its budget makes the body
/// without the map ([`Rapier::charge`]).
fn make_body(rapier: &mut Rapier, world: &World, entity: Entity) -> Linked {
    let rigid_body = *world.get::<RigidBody2D>(entity).expect("found with one");
    let transform = *world.get::<Transform>(entity).expect("found with one");
    let box_collider = world.get::<BoxCollider2D>(entity).copied();
    let circle_collider = world.get::<CircleCollider2D>(entity).copied();
    let tile_map = world.get::<TileMap>(entity);
    let tile_map = tile_map
        .filter(|map| rapier.charge(copied_bytes(map)))
        .cloned();
    let mut built = RigidBodyBuilder::new(body_type(rigid_body.body_type))
        .translation(at(transform.translation.truncate()))
        .rotation(angle(transform.rotation))
        .linvel(vector(rigid_body.velocity))
        .angvel(rigid_body.angular_velocity.into())
        .ccd_enabled(rigid_body.continuous_collision)
        .user_data(user_data(entity));
    if rigid_body.fixed_rotation {
        built = built.lock_rotations();
    }
    let body = rapier.bodies.insert(built);
    // The angle as rapier returns it, possibly another float than the one given.
    let angle = rapier.bodies[body].rotation().angle();
    let mut colliders = [None; 2];
    let made = [
        box_collider.map(|made| made.collider(transform.scale)),
        circle_collider.map(|made| made.collider(transform.scale)),
    ];
    for (handle, made) in colliders.iter_mut().zip(made) {
        replace(rapier, handle, made, body);
    }
    let mut tiles = TileColliders::default();
    if let Some(map) = &tile_map {
        tiles.build(rapier, map, transform.scale, body);
    }
    let mut sand = SandColliders::default();
    if let Some(grid) = world.get::<Sand>(entity) {
        sand.build(rapier, grid, transform.scale, body);
    }
    Linked {
        entity,
        body,
        colliders,
        rigid_body,
        transform,
        box_collider,
        circle_collider,
        tiles,
        tile_map,
        sand,
        world_tiles: WorldColliders::default(),
        angle,
    }
}

/// The bytes a copy of `map` allocates: its rows and legend, and their texts.
fn copied_bytes(map: &TileMap) -> usize {
    let rows = (map.tiles.iter()).map(|row| size_of::<String>() + row.len());
    let tile = |tile: &crate::Tile| {
        let texts = [&tile.symbol, &tile.joins_with, &tile.under];
        size_of::<crate::Tile>() + texts.iter().map(|text| text.len()).sum::<usize>()
    };
    rows.chain(map.legend.iter().map(tile)).sum()
}

/// Takes into `linked`'s body what changed in its components since the last step left them.
///
/// It wakes the body. A component that isn't finite is taken as it was ([`Links`] refuses it).
///
/// A kinematic body's new place or turn is reached by a velocity, if a step can reach it
/// ([`drive`]): `cap` is the speed cap, in rapier's units, and `driven` takes the body. Else the
/// body is put there.
fn take_changes(
    rapier: &mut Rapier,
    linked: &mut Linked,
    world: &World,
    (cap, driven): (f64, &mut Vec<Driven>),
) {
    let entity = linked.entity;
    let rigid_body = *world.get::<RigidBody2D>(entity).expect("found with one");
    let rigid_body = kept(rigid_body, linked.rigid_body);
    let transform = *world.get::<Transform>(entity).expect("found with one");
    let transform = kept(transform, linked.transform);
    let box_collider = world.get::<BoxCollider2D>(entity).copied();
    let box_collider = kept_collider(box_collider, linked.box_collider);
    let circle_collider = world.get::<CircleCollider2D>(entity).copied();
    let circle_collider = kept_collider(circle_collider, linked.circle_collider);
    let tile_map = world.get::<TileMap>(entity);
    let body = &mut rapier.bodies[linked.body];
    let was = linked.rigid_body;
    if rigid_body.body_type != was.body_type {
        body.set_body_type(body_type(rigid_body.body_type), true);
    }
    if rigid_body.fixed_rotation != was.fixed_rotation {
        body.lock_rotations(rigid_body.fixed_rotation, true);
    }
    if rigid_body.continuous_collision != was.continuous_collision {
        body.enable_ccd(rigid_body.continuous_collision);
    }
    if rigid_body.velocity != was.velocity {
        body.set_linvel(vector(rigid_body.velocity), true);
    }
    if rigid_body.angular_velocity != was.angular_velocity {
        body.set_angvel(rigid_body.angular_velocity.into(), true);
    }
    let moved = transform.translation.truncate() != linked.transform.translation.truncate();
    let turned = transform.rotation != linked.transform.rotation;
    let was_at = *body.position();
    let to = Pose::from_parts(
        if moved {
            at(transform.translation.truncate())
        } else {
            was_at.translation
        },
        if turned {
            Rotation::new(angle(transform.rotation))
        } else {
            was_at.rotation
        },
    );
    let kinematic = rigid_body.body_type == BodyType::Kinematic;
    let drove = ((moved || turned) && kinematic).then(|| drive(body, to, cap));
    match drove.flatten() {
        Some((linvel, angvel)) => {
            driven.push((linked.body, to, body.linvel(), body.angvel()));
            body.set_linvel(linvel, true);
            body.set_angvel(angvel, true);
        }
        None => {
            if moved {
                body.set_translation(to.translation, true);
            }
            if turned {
                body.set_rotation(to.rotation, true);
            }
        }
    }
    if turned {
        linked.angle = to.rotation.angle();
    }
    let rescaled = transform.scale.truncate() != linked.transform.scale.truncate();
    let [boxed, round] = &mut linked.colliders;
    if box_collider != linked.box_collider || rescaled {
        let made = box_collider.map(|made| made.collider(transform.scale));
        replace(rapier, boxed, made, linked.body);
    }
    if circle_collider != linked.circle_collider || rescaled {
        let made = circle_collider.map(|made| made.collider(transform.scale));
        replace(rapier, round, made, linked.body);
    }
    match (tile_map, &mut linked.tile_map) {
        (Some(map), Some(was)) => {
            let scaled = (transform.scale, rescaled);
            (linked.tiles).take(rapier, (map, was), scaled, linked.body);
        }
        (Some(map), None) => {
            (linked.tiles).build(rapier, map, transform.scale, linked.body);
            linked.tile_map = Some(map.clone());
        }
        (None, Some(_)) => {
            linked.tiles.clear(rapier, linked.body);
            linked.tile_map = None;
        }
        (None, None) => {}
    }
    match world.get::<Sand>(entity) {
        Some(grid) => {
            let scaled = (transform.scale, rescaled);
            (linked.sand).take(rapier, grid, scaled, linked.body);
        }
        None if !linked.sand.chunks.is_empty() => linked.sand.clear(rapier, linked.body),
        None => {}
    }
    if world.get::<TileWorld>(entity).is_none() && !linked.world_tiles.is_empty() {
        linked.world_tiles.clear(rapier, linked.body);
    }
    linked.rigid_body = rigid_body;
    linked.transform = transform;
    linked.box_collider = box_collider;
    linked.circle_collider = circle_collider;
}

impl Finite for RigidBody2D {
    fn finite(&self) -> bool {
        self.velocity.is_finite() && self.angular_velocity.is_finite()
    }
}

impl Finite for BoxCollider2D {
    fn finite(&self) -> bool {
        let numbers = [self.density, self.friction, self.restitution];
        self.offset.is_finite() && self.size.is_finite() && numbers.iter().all(|it| it.is_finite())
    }
}

impl Finite for CircleCollider2D {
    fn finite(&self) -> bool {
        let numbers = [self.radius, self.density, self.friction, self.restitution];
        self.offset.is_finite() && numbers.iter().all(|it| it.is_finite())
    }
}

/// A kinematic body a transform's change drives this step: its handle, where the change put it,
/// and its velocities to go at again after the step.
type Driven = (RigidBodyHandle, Pose, Vector, f64);

/// The velocities that take a kinematic `body` to `to` in a step, if a step can.
///
/// A game or edit that sets a kinematic body's transform, such as a tween, moves it this way. What
/// it carries and pushes, characters included, sees it move rather than appear there. It can't
/// once it would go faster than `cap`, the speed cap, or turn more than an eighth of a turn,
/// rapier's limit in a step. The step after, it goes at its own velocities again.
fn drive(body: &RigidBody, to: Pose, cap: f64) -> Option<(Vector, f64)> {
    let step = Tick::DT.as_secs_f64();
    let poses = RigidBodyPosition {
        position: *body.position(),
        next_position: to,
    };
    let velocities = poses.interpolate_velocity(1.0 / step, body.local_center_of_mass());
    let (linvel, angvel) = (velocities.linvel, velocities.angvel);
    let reached = linvel.length() <= cap && angvel.abs() * step <= FRAC_PI_4;
    (reached && linvel.is_finite() && angvel.is_finite()).then_some((linvel, angvel))
}

/// rapier's kind of body. A kinematic body moves by velocity, like Box2D's.
fn body_type(body_type: BodyType) -> RigidBodyType {
    match body_type {
        BodyType::Dynamic => RigidBodyType::Dynamic,
        BodyType::Kinematic => RigidBodyType::KinematicVelocityBased,
        BodyType::Static => RigidBodyType::Fixed,
    }
}

/// The collider of `map`'s solid tiles, scaled across and up by `scale`: a box for each of its
/// rectangles. `None` for a map without solid tiles.
///
/// Its tiles don't slide on each other's edges, because the boxes are as few as the rows let them
/// be, and as wide. It has no density, like a static body's, and no friction, like a wall's.
#[cfg(feature = "dev")]
fn tiles_collider(map: &TileMap, scale: Vec3) -> Option<Collider> {
    tiles::boxes_collider(&map.solid_rects(), scale, [map.membership, map.filter])
}

fn replace(
    rapier: &mut Rapier,
    handle: &mut Option<ColliderHandle>,
    made: Option<Collider>,
    body: RigidBodyHandle,
) {
    if let Some(collider) = handle.take() {
        rapier.colliders.remove(
            collider,
            &mut rapier.islands,
            &mut rapier.bodies,
            &mut rapier.soft_bodies,
            true,
        );
    }
    *handle = made.map(|made| {
        rapier
            .colliders
            .insert_with_parent(made, body, &mut rapier.bodies)
    });
}

/// Gives `each` the outline and entity ID of each [`BoxCollider2D`], [`CircleCollider2D`] and
/// [`TileMap`]'s solid rectangle on an entity with a [`Transform`], by table, then row.
///
/// An outline sits where the entity draws this frame per `drawn_transforms`: between ticks, carried
/// by ancestors. It is shaped like physics shapes the collider. A collider is outlined whether or
/// not physics moves the entity (no [`RigidBody2D`], or under a parent), so what's being made
/// shows.
pub(super) fn outlines(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    each: &mut impl FnMut(Outline, u64),
) {
    let (Some(transform), boxed, round, tiled) = (
        world.component::<Transform>(),
        world.component::<BoxCollider2D>(),
        world.component::<CircleCollider2D>(),
        world.component::<TileMap>(),
    ) else {
        return;
    };
    for (index, table) in world.tables().iter().enumerate() {
        let boxes = boxed.and_then(|id| table.column::<BoxCollider2D>(id));
        let circles = round.and_then(|id| table.column::<CircleCollider2D>(id));
        let maps = tiled.and_then(|id| table.column::<TileMap>(id));
        if boxes.is_none() && circles.is_none() && maps.is_none() || !table.has(transform) {
            continue;
        }
        for (row, &entity) in table.entities().iter().enumerate() {
            let matrix = drawn_transforms.matrix(index, row);
            let id = world.id(entity).expect("a table's rows are alive").get();
            if let Some(boxes) = boxes {
                let BoxCollider2D { offset, size, .. } = boxes[row];
                let placed = matrix
                    * Mat4::from_translation(offset.extend(0.0))
                    * Mat4::from_scale(size.extend(1.0));
                each(Outline::Rect(placed), id);
            }
            if let Some(circles) = circles {
                let CircleCollider2D { offset, radius, .. } = circles[row];
                let (scales, rotation, _) = matrix.to_scale_rotation_translation();
                let middle = matrix.transform_point3(offset.extend(0.0));
                let radius = radius * scales.truncate().abs().max_element();
                let placed = Mat4::from_scale_rotation_translation(
                    Vec3::new(radius, radius, 1.0),
                    rotation,
                    middle,
                );
                each(Outline::Circle(placed), id);
            }
            if let Some(maps) = maps {
                for (middle, size) in maps[row].solid_boxes(Vec3::ONE) {
                    let placed = matrix
                        * Mat4::from_translation(middle.extend(0.0))
                        * Mat4::from_scale(size.extend(1.0));
                    each(Outline::Rect(placed), id);
                }
            }
        }
    }
}

/// How far `rotation` turns +X about Z, counterclockwise from +Z.
///
/// This is an entity's turn in the XY plane, as 2D physics has it, in `f64` like rapier's.
fn angle(rotation: Quat) -> f64 {
    let x = rotation * Vec3::X;
    libm::atan2f(x.y, x.x).into()
}

/// `v` as rapier's vector of `f64`s. rapier's vector comes from another glam.
fn vector(v: Vec2) -> Vector {
    Vector::new(v.x.into(), v.y.into())
}

fn at(v: DVec2) -> Vector {
    Vector::new(v.x, v.y)
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Vec4};
    use rapier2d::prelude::FixedJointBuilder;

    use super::super::tests::edited;
    use super::*;
    use crate::interpolation::Past;
    use crate::placed::Placed;

    /// A floor 10 units wide and a unit tall, its top at y 0.5, static.
    fn floor(world: &mut World) -> Entity {
        let at = Transform {
            scale: Vec3::new(10.0, 1.0, 1.0),
            ..Transform::IDENTITY
        };
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        world.spawn((at, body, BoxCollider2D::default()))
    }

    /// A dynamic unit box at `x`, `y`, z 2, turned `angle` about Z.
    pub(super) fn crate_at(world: &mut World, x: f32, y: f32, angle: f32) -> Entity {
        let at = Transform {
            translation: Vec3::new(x, y, 2.0).as_dvec3(),
            rotation: Quat::from_rotation_z(angle),
            ..Transform::IDENTITY
        };
        world.spawn((at, RigidBody2D::default(), BoxCollider2D::default()))
    }

    pub(super) use super::super::tests::{step, transform};

    /// `entity`'s character controller.
    pub(super) fn controller(world: &World, entity: Entity) -> CharacterController2D {
        *world
            .get::<CharacterController2D>(entity)
            .expect("alive, with one")
    }

    /// `world` with its physics made again from its components, unbounded, as a host does as it
    /// sends its world.
    pub(super) fn rebuilt(world: &World) -> World {
        let mut copy = world.clone();
        let unbounded = Budget::default();
        crate::physics::rebuild(&mut copy, &unbounded, None).expect("unbounded");
        copy
    }

    /// Physics sent to another run holds only gravity, the speed cap and contacts. A client's
    /// world reads it and makes the rest from the entities it sees, and steps as the server's world
    /// without the hidden ones does once made again.
    ///
    /// A chain's near link stays, and the far links and their joints are hidden. rapier's state
    /// of the server's, without them, would hold a joint in the near link's island, which a debug
    /// build's rapier panics at.
    #[test]
    fn physics_sent_is_made_again_from_what_a_client_sees() {
        let mut world = World::seeded(3);
        let gravity = Vec2::new(0.5, -12.0);
        world.insert_resource(Physics2D {
            gravity,
            max_speed: 300.0,
            ..Physics2D::default()
        });
        floor(&mut world);
        let near = crate_at(&mut world, 0.0, 3.0, 0.0);
        let links = [-1.5, 0.0, 1.5].map(|x| crate_at(&mut world, x, 1.0, 0.0));
        let mut tie = |a, b| {
            let tie = Joint2D {
                body_a: Some(a),
                body_b: Some(b),
                anchor_a: Vec2::new(0.75, 0.0),
                anchor_b: Vec2::new(-0.75, 0.0),
                ..Joint2D::default()
            };
            world.spawn(tie)
        };
        let ties = [tie(links[0], links[1]), tie(links[1], links[2])];
        step(&mut world, 30);
        assert!(world.contacts().next().is_some());
        let gone = [links[1], links[2], ties[0], ties[1]];
        let hides = |entity: Entity| gone.contains(&entity);
        let physics = world.resource::<Physics2D>().expect("stepped");
        let sent = physics.save_sent(&world, &hides).expect("saved");
        assert!(
            !sent.contains("rapier") && !sent.contains("bodies"),
            "{sent}"
        );
        let mut client = world.clone();
        for entity in gone {
            client.despawn(entity).expect("alive");
        }
        let mut server = rebuilt(&client);
        client.remove_resource::<Physics2D>();
        let read = Physics2D::load_sent(&sent, &client).expect("read");
        assert_eq!((read.gravity, read.max_speed), (gravity, 300.0));
        assert_eq!(read.contacts().count(), physics.contacts().count());
        client.insert_resource(read);
        let mut client = rebuilt(&client);
        let physics = client.resource::<Physics2D>().expect("made again");
        let held = (physics.rapier.bodies.len(), physics.joints.linked.len());
        assert_eq!(
            held,
            (3, 0),
            "the floor's, the near box's and the near link's"
        );
        step(&mut client, 60);
        step(&mut server, 60);
        assert_eq!(client.hash(), server.hash());
        assert!(transform(&client, near).translation.y < 2.0, "it fell");
    }

    /// A run reading another's world again and again, as a client reads states, warns once of
    /// what its physics made again warns of: a body under a parent (`physics.child_body`), and a
    /// joint naming a body gone (`physics.joint_no_body`).
    #[test]
    fn worlds_from_another_run_warn_once_of_what_physics_finds() {
        let logged = crate::testing::logged();
        let mut world = World::seeded(3);
        world.register_saved::<Physics2D>().expect("saved");
        let ground = floor(&mut world);
        let child = crate_at(&mut world, 0.0, 2.0, 0.0);
        world.set_parent(child, Some(ground)).expect("alive");
        let gone = crate_at(&mut world, 3.0, 2.0, 0.0);
        let tie = Joint2D {
            body_a: Some(child),
            body_b: Some(gone),
            ..Joint2D::default()
        };
        world.spawn(tie);
        world.despawn(gone).expect("alive");
        step(&mut world, 1);
        let mut text = String::new();
        world.save_seen(&mut text, None, true).expect("saved");
        let codes = || logged.codes.try_iter().collect::<Vec<_>>();
        let warned = codes();
        let count = |codes: &[String], code: &str| codes.iter().filter(|it| *it == code).count();
        assert_eq!(count(&warned, "physics.child_body"), 1, "{warned:?}");
        assert_eq!(count(&warned, "physics.joint_no_body"), 1, "{warned:?}");
        let mut client = registered();
        client.register::<Joint2D>().expect("registered");
        for _ in 0..3 {
            let lines = (1..).zip(text.lines());
            let budget = Budget::another_run();
            client
                .load_whole_within(lines, true, &budget)
                .expect("loaded");
        }
        let warned = codes();
        assert_eq!(count(&warned, "physics.child_body"), 1, "{warned:?}");
        assert_eq!(count(&warned, "physics.joint_no_body"), 1, "{warned:?}");
    }

    /// Physics made again keeps its joints in query order, whatever the physics it replaces warned
    /// of. So a lockstep host, whose physics warned of a joint joining nothing, and its joiner,
    /// whose own world never did, join and take out joints alike, and step alike.
    ///
    /// Here the warned joint joins a body given later, and goes in one tick with a joint before it.
    /// rapier's joint graph swap-removes them, so taken out in another order, the joints left would
    /// solve in another order.
    #[test]
    fn joints_made_again_keep_query_order_whatever_was_warned() {
        let mut world = World::seeded(3);
        floor(&mut world);
        let boxes: Vec<Entity> = (0..6u8)
            .map(|i| crate_at(&mut world, f32::from(i) * 1.5 - 4.0, 3.0, 0.0))
            .collect();
        let at = Transform {
            translation: DVec3::new(6.0, 3.0, 0.0),
            ..Transform::IDENTITY
        };
        let late = world.spawn(at);
        let tie = |world: &mut World, a, b| {
            world.spawn(Joint2D {
                body_a: Some(a),
                body_b: Some(b),
                anchor_a: Vec2::new(0.75, 0.0),
                anchor_b: Vec2::new(-0.75, 0.0),
                ..Joint2D::default()
            })
        };
        let first = tie(&mut world, boxes[0], boxes[1]);
        let warned = tie(&mut world, boxes[1], late);
        step(&mut world, 1);
        let physics = world.resource::<Physics2D>().expect("stepped");
        let jointed = physics.joints.get(warned).expect("linked");
        assert!(jointed.warned.is_some(), "it joins nothing, warned of");
        // The host, as at its Renew: its own physics warned of the joint.
        let mut host = rebuilt(&world);
        // The joiner: physics as another run's text gives it, which warned of nothing.
        let mut joiner = world.clone();
        let had = joiner.remove_resource::<Physics2D>().expect("stepped");
        let sent = had.save_sent(&joiner, &|_| false).expect("saved");
        let read = Physics2D::load_sent(&sent, &joiner).expect("read");
        joiner.insert_resource(read);
        let mut joiner = rebuilt(&joiner);
        let order = |world: &World| {
            let physics = world.resource::<Physics2D>().expect("made");
            let linked = physics.joints.linked.iter();
            linked.map(|it| it.entity).collect::<Vec<_>>()
        };
        assert_eq!(order(&host), [first, warned], "the host's");
        assert_eq!(order(&joiner), [first, warned], "the joiner's");
        for world in [&mut host, &mut joiner] {
            world.insert(late, RigidBody2D::default()).expect("alive");
            world.insert(late, BoxCollider2D::default()).expect("alive");
            step(world, 1);
            for pair in boxes[2..].windows(2) {
                tie(world, pair[0], pair[1]);
            }
            step(world, 1);
            world.despawn(first).expect("alive");
            world.despawn(warned).expect("alive");
        }
        for tick in 0..240 {
            step(&mut host, 1);
            step(&mut joiner, 1);
            assert_eq!(host.hash(), joiner.hash(), "tick {tick}");
        }
    }

    /// Physics from another run holding any other field, such as rapier's state, is refused at
    /// its name (`physics.load`), and so is gravity that isn't finite.
    #[test]
    fn physics_sent_with_more_than_it_holds_is_refused() {
        let mut world = World::seeded(3);
        pile(&mut world);
        step(&mut world, 4);
        let physics = world.resource::<Physics2D>().expect("stepped");
        let sent = physics.save_sent(&world, &|_| false).expect("saved");
        Physics2D::load_sent(&sent, &world).expect("its own text loads");
        let own = physics.save(&world).expect("saved");
        let rapier = sent.replacen("contacts:", "rapier:(),contacts:", 1);
        let nan = edited(&sent, "(", "gravity:", "(0.0,NaN)");
        for (text, says) in [
            (&own, "rapier"),
            (&rapier, "rapier"),
            (&nan, "gravity isn't finite"),
        ] {
            let refused = Physics2D::load_sent(text, &world).err();
            let refused = refused.unwrap_or_else(|| panic!("loaded {text}"));
            assert_eq!(refused.code(), "physics.load", "{refused}");
            assert!(refused.to_string().contains(says), "{refused}");
        }
    }

    /// Text sent to another run reads into at most 12 bytes a byte, within its growth: contacts
    /// and events of entity IDs as short as text writes them.
    #[test]
    fn sent_physics_reads_within_its_growth() {
        let world = World::seeded(3);
        let touching = (1..100_000u64).map(|id| format!("(({id},{}),false)", id + 1));
        let events = (1..100_000u64).map(|id| format!("(({id},{}),true,false)", id + 1));
        let text = format!(
            "(gravity:(0.0,-9.8),max_speed:400.0,contacts:(touching:[{}],events:[{}]))",
            touching.collect::<Vec<_>>().join(","),
            events.collect::<Vec<_>>().join(",")
        );
        let (bytes, read) = crate::allocations::bytes(|| Physics2D::load_sent(&text, &world));
        assert_eq!(read.expect("read").contacts.touching().count(), 99_999);
        let growth = bytes as f64 / text.len() as f64;
        assert!(growth <= 12.0, "{growth:.1} bytes a byte");
        assert!(growth <= Physics2D::GROWTH as f64);
    }

    /// A dropped box falls, lands and rests on a floor, its z and scale unchanged. The static
    /// floor stays as it was.
    #[test]
    fn a_box_falls_onto_a_floor_and_rests_on_it() {
        let mut world = World::default();
        let floor = floor(&mut world);
        let dropped = crate_at(&mut world, 0.0, 3.0, 0.0);
        step(&mut world, 16);
        let falling = transform(&world, dropped);
        assert!(falling.translation.y < 3.0, "{falling:?}");
        let body = *world.get::<RigidBody2D>(dropped).expect("alive");
        assert!(body.velocity.y < -1.0, "{body:?}");
        step(&mut world, 240);
        let rested = transform(&world, dropped);
        assert!(
            (rested.translation.y - 1.0).abs() < 0.02,
            "on the floor's top: {rested:?}"
        );
        assert_eq!(rested.translation.z, 2.0);
        assert_eq!(rested.scale, Vec3::ONE);
        let body = *world.get::<RigidBody2D>(dropped).expect("alive");
        assert!(body.velocity.length() < 0.01, "at rest: {body:?}");
        assert_eq!(
            transform(&world, floor),
            Transform {
                scale: Vec3::new(10.0, 1.0, 1.0),
                ..Transform::IDENTITY
            }
        );
    }

    /// 1,000 km from the origin, a turned box falls, tips and rests like one at the origin.
    ///
    /// Every step agrees within 0.1 mm, and its quaternion within 1e-4. `f32` would place it only
    /// to 6 cm.
    #[test]
    fn far_from_the_origin_a_box_falls_and_rests_as_at_it() {
        let way = |offset: DVec3| {
            let mut world = World::default();
            let floor = floor(&mut world);
            let dropped = crate_at(&mut world, 0.5, 3.0, 0.3);
            for entity in [floor, dropped] {
                let at = world.get_mut::<Transform>(entity).expect("one");
                at.translation += offset;
            }
            let mut way = Vec::new();
            for _ in 0..30 {
                step(&mut world, 8);
                way.push(transform(&world, dropped));
            }
            way
        };
        let far = DVec3::new(1.0e6, -1.0e6, 0.0);
        let (near, far_way) = (way(DVec3::ZERO), way(far));
        let (mut most_apart, mut most_turned) = (0.0f64, 0.0f32);
        for (near, far_at) in near.iter().zip(&far_way) {
            let apart = far_at.translation - far - near.translation;
            most_apart = most_apart.max(apart.abs().max_element());
            let turned = Vec4::from(near.rotation) - Vec4::from(far_at.rotation);
            most_turned = most_turned.max(turned.abs().max_element());
        }
        // The fall agrees within nanometers. While settling, rapier's contacts (up to 5 mm into
        // the floor) agree within hundredths of a millimeter.
        assert!(most_apart < 1e-4, "{most_apart}");
        assert!(most_turned < 1e-4, "{most_turned}");
        let rested = near.last().expect("stepped").translation;
        assert!(
            (rested.y - 1.0).abs() < 0.02,
            "on the floor's top: {rested}"
        );
    }

    /// A sleeping body leaves its entity's components unchanged, so change followers (the hash's
    /// incremental parts, the open scene's check) have nothing to do for it. A moving body changes
    /// them.
    #[test]
    fn bodies_at_rest_change_nothing() {
        let mut world = World::default();
        floor(&mut world);
        let dropped = crate_at(&mut world, 0.0, 1.2, 0.0);
        let pushed = crate_at(&mut world, 3.0, 1.0, 0.0);
        step(&mut world, 480);
        let physics = world.resource::<Physics2D>().expect("stepped");
        let linked = physics.links.get(dropped).expect("linked");
        assert!(physics.rapier.bodies[linked.body].is_sleeping());
        world
            .get_mut::<RigidBody2D>(pushed)
            .expect("alive")
            .velocity = Vec2::new(2.0, 0.0);
        world.advance();
        let tick = world.change_tick();
        step(&mut world, 8);
        let changed = |entity: Entity| {
            let mut tables = world.tables().iter();
            let table = tables.find(|table| table.entities().contains(&entity));
            let table = table.expect("in a table");
            let row = table.entities().iter().position(|&it| it == entity);
            let row = row.expect("a row");
            [
                world.component::<Transform>(),
                world.component::<RigidBody2D>(),
            ]
            .map(|id| {
                let changed = table.changed(id.expect("registered")).expect("a column");
                changed.row(row) >= tick
            })
        };
        assert_eq!(changed(dropped), [false, false], "at rest");
        assert_eq!(changed(pushed), [true, true], "moving");
    }

    /// A NaN or infinity in a component is refused, and warned of once while it stays
    /// (`physics.not_finite`).
    ///
    /// - A resting body with such a transform stays put through 30 steps, and the box touching it
    ///   stays finite. Once the transform is set finite, it's taken.
    /// - An angular velocity keeps its last finite value.
    /// - A circle with such a radius is made once the radius is finite.
    /// - A body with such a transform from the start isn't made until the transform is finite.
    #[test]
    fn what_isnt_finite_is_refused() {
        let logged = crate::testing::logged();
        let warned = || {
            let codes = logged.codes.try_iter();
            codes.filter(|code| code == "physics.not_finite").count()
        };
        let mut world = World::default();
        floor(&mut world);
        let blown = crate_at(&mut world, 0.0, 1.0, 0.0);
        let touching = crate_at(&mut world, 1.0, 1.0, 0.0);
        step(&mut world, 240);
        let held = transform(&world, blown);
        world
            .get_mut::<Transform>(blown)
            .expect("alive")
            .translation
            .x = f64::from(f32::NAN);
        step(&mut world, 30);
        assert_eq!(warned(), 1, "once, though it stepped 30 times");
        assert!(
            transform(&world, blown).translation.x.is_nan(),
            "left to the game"
        );
        let physics = world.resource::<Physics2D>().expect("stepped");
        let body = &physics.rapier.bodies[physics.links.get(blown).expect("linked").body];
        assert!(
            body.is_sleeping() && body.translation().is_finite(),
            "where it was"
        );
        assert!((body.translation().x - held.translation.x).abs() < 1e-4);
        assert!(transform(&world, touching).translation.is_finite());
        // A velocity and a circle's radius keep their last values.
        let rigid_body = world.get_mut::<RigidBody2D>(touching).expect("alive");
        rigid_body.angular_velocity = f32::INFINITY;
        let round = CircleCollider2D {
            radius: f32::NAN,
            ..CircleCollider2D::default()
        };
        world.insert(touching, round).expect("alive");
        step(&mut world, 30);
        assert_eq!(warned(), 1, "once for both");
        let physics = world.resource::<Physics2D>().expect("stepped");
        let linked = physics.links.get(touching).expect("linked");
        let body = &physics.rapier.bodies[linked.body];
        assert!(body.angvel().is_finite() && body.translation().is_finite());
        assert!(linked.colliders[1].is_none(), "no circle made");
        world
            .get_mut::<Transform>(blown)
            .expect("alive")
            .translation = DVec3::new(-2.0, 1.0, 2.0);
        step(&mut world, 1);
        let taken = transform(&world, blown).translation;
        assert!((taken.x - -2.0).abs() < 1e-3, "{taken}");
        let spawned = Transform {
            scale: Vec3::new(1.0, f32::INFINITY, 1.0),
            ..Transform::IDENTITY
        };
        let unmade = world.spawn((spawned, RigidBody2D::default(), BoxCollider2D::default()));
        step(&mut world, 4);
        let physics = world.resource::<Physics2D>().expect("stepped");
        assert!(physics.links.get(unmade).is_none(), "not made");
        assert_eq!(warned(), 1);
        world.get_mut::<Transform>(unmade).expect("alive").scale = Vec3::ONE;
        step(&mut world, 1);
        let physics = world.resource::<Physics2D>().expect("stepped");
        assert!(physics.links.get(unmade).is_some(), "made once it's finite");
    }

    /// Boxes and balls (every third a ball), turned and overlapping, over a floor.
    fn pile(world: &mut World) -> Vec<Entity> {
        floor(world);
        let mut bodies = Vec::new();
        for i in 0..12u8 {
            let i = f32::from(i);
            let x = (i % 4.0) * 0.8 - 1.2;
            let y = 1.5 + i * 0.7;
            let body = crate_at(world, x, y, i * 0.3);
            if i % 3.0 == 2.0 {
                world.remove::<BoxCollider2D>(body).expect("alive");
                (world.insert(body, CircleCollider2D::default())).expect("alive");
            }
            bodies.push(body);
        }
        bodies
    }

    /// A snapshot of moving, touching bodies, restored or copied, steps like its source did, bit
    /// for bit. Except the workspace, the world holds all that physics carries between steps.
    #[test]
    fn a_snapshot_steps_as_its_world_did() {
        let mut world = World::seeded(7);
        pile(&mut world);
        step(&mut world, 40);
        let snapshot = world.clone();
        step(&mut world, 60);
        let went = world.hash();
        let mut copy = snapshot.clone();
        step(&mut copy, 60);
        assert_eq!(copy.hash(), went, "a copy");
        world.clone_from(&snapshot);
        step(&mut world, 60);
        assert_eq!(world.hash(), went, "restored");
        let mut remade = snapshot.clone();
        remade.remove_resource::<Physics2D>();
        step(&mut remade, 60);
        assert_ne!(remade.hash(), went, "its bodies made again");
    }

    /// A world of moving, touching bodies, saved whole to text and loaded into another process's
    /// world, steps like the saved one did, bit for bit.
    ///
    /// A component change since the last step is taken by the next step.
    #[test]
    #[cfg(feature = "dev")]
    fn a_world_saved_whole_steps_as_it_did() {
        let mut world = World::seeded(7);
        world.register_saved::<Physics2D>().expect("saved");
        let bodies = pile(&mut world);
        // Steps until contacts start or stop. The loaded world must have those events too.
        step(&mut world, 40);
        for _ in 0..40 {
            if world.contact_events().next().is_some() {
                break;
            }
            step(&mut world, 1);
        }
        // An edit since the last step.
        let pushed = world.get_mut::<RigidBody2D>(bodies[5]).expect("a body");
        pushed.velocity = Vec2::new(3.0, 1.0);
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        assert!(text.contains("\nresource Physics2D "), "{text}");
        let mut loaded = World::seeded(1);
        for registered in [
            loaded.register::<Transform>(),
            loaded.register::<RigidBody2D>(),
            loaded.register::<BoxCollider2D>(),
            loaded.register::<CircleCollider2D>(),
            loaded.register_saved::<Physics2D>(),
        ] {
            registered.expect("registered");
        }
        let lines = (1..).zip(text.lines());
        let changes = loaded.load_whole(lines, true).expect("loaded");
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(loaded.hash(), world.hash(), "loaded");
        // Contacts and events too, by entity ID (the loaded world's own).
        let ids = |world: &World| {
            let id = |entity| world.id(entity).map(EntityId::get);
            let events = world.contact_events().map(|event| {
                let contact = event.contact;
                (contact.entities.map(id), contact.sensor, event.started)
            });
            events.collect::<Vec<_>>()
        };
        assert!(!ids(&world).is_empty());
        assert_eq!(ids(&loaded), ids(&world), "loaded");
        for _ in 0..60 {
            step(&mut world, 1);
            step(&mut loaded, 1);
            assert_eq!(ids(&loaded), ids(&world), "stepped on");
        }
        assert_eq!(loaded.hash(), world.hash(), "stepped on");
    }

    /// Text from before bodies held their entities (user data 0) loads, each given its link's
    /// entity, and steps like its source. A body naming another entity is refused.
    #[test]
    fn saved_bodies_without_their_entities_are_given_them() {
        let mut world = World::seeded(7);
        pile(&mut world);
        step(&mut world, 40);
        let physics = world.resource::<Physics2D>().expect("stepped");
        let text = physics.save(&world).expect("saved");
        let mut saved: SavedPhysics<Rapier> = ron::from_str(&text).expect("read");
        for (_, body) in saved.rapier.bodies.iter_mut() {
            body.user_data = 0;
        }
        let old = ron::to_string(&saved).expect("written");
        let loaded = Physics2D::load(&old, &world).expect("loaded");
        let mut copy = world.clone();
        copy.insert_resource(loaded);
        for _ in 0..60 {
            step(&mut world, 1);
            step(&mut copy, 1);
            assert!(copy.contact_events().eq(world.contact_events()));
        }
        assert!(copy.contacts().next().is_some());
        assert!(copy.contacts().eq(world.contacts()));
        assert_eq!(copy.hash(), world.hash());
        let (_, body) = saved.rapier.bodies.iter_mut().next().expect("a body");
        body.user_data = 1;
        let other = ron::to_string(&saved).expect("written");
        let refused = Physics2D::load(&other, &world)
            .err()
            .map(|error| error.code());
        assert_eq!(refused, Some("physics.load"));
    }

    /// Text naming what its rapier state doesn't hold as the body's is refused (`physics.load`).
    ///
    /// It isn't stepped into a panic. The cases are a missing rigid body, another body's rigid
    /// body, another body's collider, and an entity's second body.
    #[test]
    fn saved_bodies_naming_what_rapier_holds_not_are_refused() {
        let mut world = World::seeded(7);
        pile(&mut world);
        step(&mut world, 4);
        let physics = world.resource::<Physics2D>().expect("stepped");
        let text = physics.save(&world).expect("saved");
        Physics2D::load(&text, &world).expect("its own text loads");
        let changes: [fn(&mut SavedPhysics<Rapier>); 4] = [
            |saved| saved.linked[0].body = RigidBodyHandle::invalid(),
            |saved| saved.linked[1].body = saved.linked[0].body,
            |saved| saved.linked[0].colliders = saved.linked[1].colliders,
            |saved| saved.linked[1].entity = saved.linked[0].entity,
        ];
        for (i, change) in changes.into_iter().enumerate() {
            let mut saved: SavedPhysics<Rapier> = ron::from_str(&text).expect("read");
            change(&mut saved);
            let changed = ron::to_string(&saved).expect("written");
            let refused = Physics2D::load(&changed, &world)
                .err()
                .map(|error| error.code());
            assert_eq!(refused, Some("physics.load"), "change {i}");
        }
    }

    /// Text whose rapier state holds more than its bodies, characters and joints name, or what
    /// the engine never makes, is refused (`physics.load`) for its reason, so it never steps.
    ///
    /// - Changes through rapier: a joint naming a missing body, a body listing another body's
    ///   collider, a collider and a body that nothing names, a joint no `Joint2D` names, a joint
    ///   moved to other bodies, multibody joints, gravity that isn't finite, and a body asking for
    ///   more solver iterations of either kind.
    /// - Changes to the text: rapier's bodies counting fewer than they hold, their free list
    ///   starting at a body, a body or a collider of a soft body, soft bodies' set changed, and two
    ///   joints' handles each reaching the other's joint.
    /// - Both: a joint joining bodies rapier lacks, as its `Joint2D` names them too.
    ///
    /// A load sets rapier's integration parameters to the engine's.
    #[test]
    fn rapier_state_beyond_what_physics_names_is_refused() {
        let mut world = World::seeded(7);
        let bodies = pile(&mut world);
        for [a, b] in [[0, 1], [2, 3]] {
            let joint = Joint2D {
                body_a: Some(bodies[a]),
                body_b: Some(bodies[b]),
                ..Joint2D::default()
            };
            world.spawn(joint);
        }
        step(&mut world, 4);
        let physics = world.resource::<Physics2D>().expect("stepped");
        let text = physics.save(&world).expect("saved");
        Physics2D::load(&text, &world).expect("its own text loads");
        let refused = |text: &str, says: &str| {
            let refused = Physics2D::load(text, &world).err();
            let refused = refused.unwrap_or_else(|| panic!("loaded, where it {says}"));
            assert_eq!(refused.code(), "physics.load", "{refused}");
            assert!(refused.to_string().contains(says), "{refused}, not {says}");
        };
        let read = || -> SavedPhysics<Rapier> { ron::from_str(&text).expect("read") };
        // Each change, with what its refusal says.
        type Change = (fn(&mut SavedPhysics<Rapier>), &'static str);
        let changes: [Change; 10] = [
            (
                |saved| {
                    let body = saved.linked[1].body;
                    let missing = RigidBodyHandle::from_raw_parts(9999, 0);
                    let fixed = FixedJointBuilder::new();
                    let joints = &mut saved.rapier.impulse_joints;
                    joints.insert(body, missing, fixed, true);
                },
                "holds 3 joints, and its joints name 2",
            ),
            (
                |saved| {
                    let [a, b] = [saved.linked[1].body, saved.linked[2].body];
                    let (Some(a), Some(b)) = saved.rapier.bodies.get_pair_mut(a, b) else {
                        panic!("two bodies");
                    };
                    std::mem::swap(a, b);
                    std::mem::swap(&mut a.user_data, &mut b.user_data);
                },
                "rigid body lists colliders other than its own",
            ),
            (
                |saved| {
                    let rapier = &mut saved.rapier;
                    let ball = ColliderBuilder::ball(0.5);
                    let body = saved.linked[1].body;
                    let colliders = &mut rapier.colliders;
                    colliders.insert_with_parent(ball, body, &mut rapier.bodies);
                },
                "holds 14 colliders, and its bodies name 13",
            ),
            (
                |saved| {
                    saved.rapier.bodies.insert(RigidBodyBuilder::dynamic());
                },
                "holds 14 rigid bodies, and its bodies name 13",
            ),
            (
                |saved| {
                    let [a, b] = [saved.linked[2].body, saved.linked[3].body];
                    let fixed = FixedJointBuilder::new();
                    saved.rapier.impulse_joints.insert(a, b, fixed, true);
                },
                "holds 3 joints, and its joints name 2",
            ),
            (
                |saved| {
                    let joints = &mut saved.rapier.impulse_joints;
                    let (handle, joint) = joints.iter().next().expect("a joint");
                    let joined = [joint.body1(), joint.body2()];
                    let linked = saved.linked.iter().map(|it| it.body);
                    let mut others = linked.filter(|body| !joined.contains(body));
                    let (a, b) = (
                        others.next().expect("a body"),
                        others.next().expect("another"),
                    );
                    joints.set_bodies(handle, a, b, false);
                },
                "joins other bodies in rapier's state than it names",
            ),
            (
                |saved| {
                    let [a, b] = [saved.linked[2].body, saved.linked[3].body];
                    let fixed = FixedJointBuilder::new();
                    saved.rapier.multibody_joints.insert(a, b, fixed, true);
                },
                "multibody joints, which the engine never makes",
            ),
            (|saved| saved.gravity[1] = f32::NAN, "gravity isn't finite"),
            (
                |saved| {
                    let body = saved.rapier.bodies.get_mut(saved.linked[1].body);
                    body.expect("a body")
                        .set_additional_solver_iterations(usize::MAX);
                },
                "asks for more solver iterations",
            ),
            (
                |saved| {
                    let body = saved.rapier.bodies.get_mut(saved.linked[1].body);
                    body.expect("a body")
                        .set_additional_pgs_iterations(usize::MAX);
                },
                "asks for more solver iterations",
            ),
        ];
        for (change, says) in changes {
            let mut saved = read();
            change(&mut saved);
            refused(&ron::to_string(&saved).expect("written"), says);
        }
        let soft_mesh = "Some((body:((index:0,generation:0)),id:(cluster:0,mesh:0)))";
        let soft_body = "((index:0,generation:0))";
        let edits = [
            ("free_list_head:", "len:", "1", "count 1 and hold 13"),
            (
                "bodies:(bodies:",
                "free_list_head:",
                "Some(0)",
                "a held, missing or repeated",
            ),
            (
                "bodies:(bodies:",
                "soft_body:",
                soft_body,
                "part of a soft body",
            ),
            (
                "colliders:(colliders:",
                "deformable_mesh_ref:",
                soft_mesh,
                "part of a soft body",
            ),
            (
                "soft_bodies:(bodies:",
                "generation:",
                "1",
                "soft bodies, which",
            ),
        ];
        for (marker, field, value, says) in edits {
            let changed = edited(&text, marker, field, value);
            assert_ne!(changed, text, "{field}");
            refused(&changed, says);
        }
        let at = text.find("joint_ids:").expect("rapier's joints");
        let placed = "value:(0)),Occupied(generation:0,value:(1))";
        let swapped = "value:(1)),Occupied(generation:0,value:(0))";
        let changed = format!("{}{}", &text[..at], text[at..].replacen(placed, swapped, 1));
        assert_ne!(changed, text, "joint_ids");
        refused(&changed, "handle reaches another joint");
        let mut saved = read();
        let joints = &mut saved.rapier.impulse_joints;
        let (handle, _) = joints.iter().next().expect("a joint");
        let [a, b] = [9998, 9999].map(|index| RigidBodyHandle::from_raw_parts(index, 0));
        joints.set_bodies(handle, a, b, false);
        let changed = ron::to_string(&saved).expect("written");
        let missing = "(((index:9998,generation:0)),((index:9999,generation:0)))";
        refused(
            &edited(&changed, ",joints:[(", "bodies:", missing),
            "joins a body that rapier's state lacks",
        );
        let mut saved = read();
        saved.rapier.parameters.num_solver_iterations = usize::MAX;
        let changed = ron::to_string(&saved).expect("written");
        let loaded = Physics2D::load(&changed, &world).expect("loaded");
        let written = |it: &IntegrationParameters| ron::to_string(it).expect("written");
        let engine = written(&physics.rapier.parameters);
        assert_eq!(written(&loaded.rapier.parameters), engine, "the engine's");
    }

    /// A world with a pile's types, as another run that loads it registers them.
    fn registered() -> World {
        let mut world = World::seeded(1);
        for registered in [
            world.register::<Transform>(),
            world.register::<RigidBody2D>(),
            world.register::<BoxCollider2D>(),
            world.register::<CircleCollider2D>(),
            world.register_saved::<Physics2D>(),
        ] {
            registered.expect("registered");
        }
        world
    }

    /// A world from another run whose physics holds rapier's state, such as an older host's, is
    /// never stepped from that state. Here its island manager names an awake island it lacks,
    /// which rapier's step would index past its islands. Its physics is refused and noted
    /// (`physics.load`), and made again from its components.
    #[test]
    fn rapier_state_from_another_run_is_never_stepped() {
        let mut world = World::seeded(7);
        world.register_saved::<Physics2D>().expect("saved");
        pile(&mut world);
        step(&mut world, 30);
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        let physics = world.resource::<Physics2D>().expect("stepped");
        let own = physics.save(&world).expect("saved");
        let broken = edited(&own, "islands:(", "awake_island:", "Some(4096)");
        assert_ne!(broken, own);
        let text = text.replacen(&format!(" {own}\n"), &format!(" {broken}\n"), 1);
        assert!(text.contains(&broken));
        let mut loaded = registered();
        let lines = (1..).zip(text.lines());
        let budget = Budget::another_run();
        let changes = loaded.load_whole_within(lines, true, &budget);
        let changes = changes.expect("loaded");
        let noted = |change: &str| change.contains("Physics2D") && change.contains("`rapier`");
        assert!(
            changes.iter().any(|(change, _)| noted(change)),
            "{changes:?}"
        );
        // Made again from the components, as the world's own physics made again.
        let mut made = rebuilt(&world);
        assert_eq!(loaded.hash(), made.hash());
        step(&mut loaded, 60);
        step(&mut made, 60);
        assert_eq!(loaded.hash(), made.hash());
    }

    /// A rebuild charges at least the bytes it allocates, and less than four times them: for boxes
    /// and balls, joints, characters, a tile map of a box a tile, a sand grid of a box a cell, a
    /// sand grid of air, a ragged tile map, a long row over many empty ones, and a tile world's
    /// solid footprints, wide and of a tile each.
    #[test]
    fn rebuilt_physics_is_charged_for_what_it_makes() {
        type Spawn = fn(&mut World);
        let bodies: Spawn = |world| {
            for i in 0..1_000u16 {
                crate_at(world, f32::from(i) * 2.0, 1.0, 0.0);
            }
        };
        let joints: Spawn = |world| {
            for i in 0..500u16 {
                let [a, b] = [0.0, 1.5].map(|x| crate_at(world, f32::from(i) * 4.0 + x, 1.0, 0.0));
                let tie = Joint2D {
                    body_a: Some(a),
                    body_b: Some(b),
                    ..Joint2D::default()
                };
                world.spawn(tie);
            }
        };
        let characters: Spawn = |world| {
            for i in 0..1_000u16 {
                let at = Transform {
                    translation: DVec3::new(f64::from(i) * 2.0, 1.0, 0.0),
                    ..Transform::IDENTITY
                };
                world.spawn((
                    at,
                    CharacterController2D::default(),
                    BoxCollider2D::default(),
                ));
            }
        };
        let tiles: Spawn = |world| {
            let row =
                |y: usize| (0..256).map(move |x| if (x + y).is_multiple_of(2) { '#' } else { '.' });
            let map = TileMap {
                tiles: (0..256).map(|y| row(y).collect()).collect(),
                legend: vec![crate::Tile::new('#', 0).solid(), crate::Tile::new('.', 0)],
                ..TileMap::default()
            };
            let body = RigidBody2D {
                body_type: BodyType::Static,
                ..RigidBody2D::default()
            };
            world.spawn((Transform::IDENTITY, body, map));
        };
        let sand: Spawn = |world| {
            use crate::{SandMaterial, SandMotion};
            let materials = vec![
                SandMaterial::new("air", SandMotion::Static, 0.0, Vec4::ZERO),
                SandMaterial::new("rock", SandMotion::Static, 3.0, Vec4::ONE),
            ];
            let mut sand = Sand::new(256, 256, materials);
            for (x, y) in (0..256u32).flat_map(|x| (0..256).map(move |y| (x, y))) {
                if (x + y).is_multiple_of(2) {
                    sand.set(x, y, 1);
                }
            }
            let body = RigidBody2D {
                body_type: BodyType::Static,
                ..RigidBody2D::default()
            };
            world.spawn((Transform::IDENTITY, body, sand));
        };
        let air: Spawn = |world| {
            use crate::{SandMaterial, SandMotion};
            let materials = vec![SandMaterial::new(
                "air",
                SandMotion::Static,
                0.0,
                Vec4::ZERO,
            )];
            let body = RigidBody2D {
                body_type: BodyType::Static,
                ..RigidBody2D::default()
            };
            world.spawn((Transform::IDENTITY, body, Sand::new(1024, 1024, materials)));
        };
        let ragged: Spawn = |world| {
            // A grid of a million chunks, all but a row of them past every row's end.
            let mut tiles = vec!["#.".repeat(16_000)];
            tiles.extend(std::iter::repeat_n(String::new(), 32_000));
            let map = TileMap {
                tiles,
                legend: vec![crate::Tile::new('#', 0).solid(), crate::Tile::new('.', 0)],
                ..TileMap::default()
            };
            let body = RigidBody2D {
                body_type: BodyType::Static,
                ..RigidBody2D::default()
            };
            world.spawn((Transform::IDENTITY, body, map));
        };
        let plain: Spawn = |world| {
            // No solid tile: what's made is mostly the copy of the map the body keeps.
            let map = TileMap {
                tiles: vec![".".repeat(200_000); 32],
                legend: vec![crate::Tile::new('#', 0).solid(), crate::Tile::new('.', 0)],
                ..TileMap::default()
            };
            let body = RigidBody2D {
                body_type: BodyType::Static,
                ..RigidBody2D::default()
            };
            world.spawn((Transform::IDENTITY, body, map));
        };
        // A tile world's solid footprints: `across` by 20, of `size` tiles each way, `apart` tiles
        // from the next, off the chunks' corners.
        fn footprints(world: &mut World, across: i64, size: u32, apart: i64) {
            let body = RigidBody2D {
                body_type: BodyType::Static,
                ..RigidBody2D::default()
            };
            let tiles = world.spawn((Transform::IDENTITY, body, crate::TileWorld::default()));
            for (x, y) in (0..across).flat_map(|x| (0..20).map(move |y| (x, y))) {
                let tile = [x * apart + 17, y * apart + 9];
                let at = Transform::from_translation(crate::TileWorld::middle(tile).extend(0.0));
                let footprint = crate::Footprint {
                    columns: size,
                    rows: size,
                    solid: true,
                };
                let building = world.spawn((at, footprint));
                world.set_parent(building, Some(tiles)).expect("parented");
            }
        }
        let wide: Spawn = |world| footprints(world, 10, 64, 100);
        let small: Spawn = |world| footprints(world, 100, 1, 40);
        let kinds = [
            ("bodies", bodies),
            ("joints", joints),
            ("characters", characters),
            ("tiles", tiles),
            ("sand", sand),
            ("air", air),
            ("ragged", ragged),
            ("plain", plain),
            ("wide footprints", wide),
            ("small footprints", small),
        ];
        for (kind, spawn) in kinds {
            let mut world = World::seeded(3);
            spawn(&mut world);
            step(&mut world, 1);
            let budget = Budget::another_run();
            let made = crate::allocations::bytes(|| {
                crate::physics::rebuild(&mut world, &budget, None).expect("made");
            });
            let (made, charged) = (made.0, budget.used());
            println!("{kind}: made {made} bytes, charged {charged}");
            assert!(made <= charged, "{kind}: made {made}, charged {charged}");
            assert!(charged < 4 * made, "{kind}: made {made}, charged {charged}");
        }
    }

    /// A ragged tile map from another run, whose chunk grid would pass the load's budget, is
    /// refused before the grid is made (`snapshot.too_large`). Its text is a few megabytes: a row
    /// of 640,000 tiles over 640,000 empty rows. Its grid would be 400 million chunks.
    #[test]
    fn a_ragged_tile_map_past_the_budget_is_refused_unmade() {
        let mut world = World::seeded(3);
        let mut tiles = vec!["#".repeat(640_000)];
        tiles.extend(std::iter::repeat_n(String::new(), 640_000));
        let map = TileMap {
            tiles,
            legend: vec![crate::Tile::new('#', 0).solid()],
            ..TileMap::default()
        };
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        world.spawn((Transform::IDENTITY, body, map));
        let budget = Budget::another_run();
        let (made, refused) = crate::allocations::bytes(|| {
            crate::physics::rebuild(&mut world, &budget, None).expect_err("past the budget")
        });
        assert_eq!(refused.code(), "snapshot.too_large", "{refused}");
        assert!(made < 64 << 20, "made {made} bytes");
        assert!(world.resource::<Physics2D>().is_none(), "none made");
    }

    /// A rebuild whose joints pass its budget makes nothing after: 20,000 joints, of which the
    /// budget links about 300, aren't linked by a take-in, uncharged, before the refusal
    /// (`snapshot.too_large`).
    #[test]
    fn joints_past_the_budget_are_refused_unlinked() {
        let mut world = World::seeded(3);
        let [a, b] = [0.0, 1.5].map(|x| crate_at(&mut world, x, 1.0, 0.0));
        for _ in 0..20_000 {
            let tie = Joint2D {
                body_a: Some(a),
                body_b: Some(b),
                ..Joint2D::default()
            };
            world.spawn(tie);
        }
        let before = MADE_PHYSICS + 3 * size_of::<u32>() * world.slots();
        let budget = Budget::new((before + 300 * 2 * size_of::<Jointed>()) as u64);
        let (made, refused) = crate::allocations::bytes(|| {
            crate::physics::rebuild(&mut world, &budget, None).expect_err("past the budget")
        });
        assert_eq!(refused.code(), "snapshot.too_large", "{refused}");
        assert!(made < 512 << 10, "made {made} bytes");
    }

    /// A tile world's footprints from another run, whose blocked tiles would pass the load's
    /// budget, are refused before the tiles are found (`snapshot.too_large`). There are 200 of 64
    /// tiles each way: about 17 MB of tiles, against a budget of 4 MB.
    #[test]
    fn footprints_past_the_budget_are_refused_unmade() {
        let mut world = World::seeded(3);
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        let tiles = world.spawn((Transform::IDENTITY, body, crate::TileWorld::default()));
        for (x, y) in (0..10).flat_map(|x| (0..20).map(move |y| (x, y))) {
            let tile = [x * 100, y * 100];
            let at = Transform::from_translation(crate::TileWorld::middle(tile).extend(0.0));
            let footprint = crate::Footprint {
                columns: 64,
                rows: 64,
                solid: true,
            };
            let building = world.spawn((at, footprint));
            world.set_parent(building, Some(tiles)).expect("parented");
        }
        let budget = Budget::new(4 << 20);
        let (made, refused) = crate::allocations::bytes(|| {
            crate::physics::rebuild(&mut world, &budget, None).expect_err("past the budget")
        });
        assert_eq!(refused.code(), "snapshot.too_large", "{refused}");
        assert!(made < 4 << 20, "made {made} bytes");
    }

    /// A tile world's chunks near what moves are built with one lookup of its legend, not one a
    /// chunk. Here a legend of 70,000 tiles, whose lookup sorts its characters as it's made, and a
    /// box near 248 chunks: 4.3 million comparisons, where a lookup a chunk made 57 million.
    #[test]
    fn a_tile_world_s_chunks_share_a_lookup() {
        let mut world = World::seeded(3);
        let legend = (0..70_000u32).map(|index| {
            let symbol = char::from_u32(0x4e00 + index % 20_000).expect("a character");
            crate::Tile::new(symbol, 0).solid()
        });
        let tiles = crate::TileWorld {
            legend: legend.collect(),
            ..crate::TileWorld::default()
        };
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        world.spawn((Transform::IDENTITY, body, tiles));
        let wide = BoxCollider2D {
            size: Vec2::splat(320.0),
            ..BoxCollider2D::default()
        };
        world.spawn((Transform::IDENTITY, RigidBody2D::default(), wide));
        let (looked, ()) = crate::tile_map::looks(|| step(&mut world, 1));
        let tiles = world.query::<(Entity, &crate::TileWorld)>().next();
        let tiles = tiles.expect("a tile world").0;
        let physics = world.resource::<Physics2D>().expect("stepped");
        let [near, _] = physics.tile_world_chunks(tiles);
        assert!(near > 200, "{near} chunks near");
        assert!(looked < 10_000_000, "compared {looked} times");
    }

    /// What physics makes of a world from another run is charged within the load's budget. Past
    /// it, the load is refused (`snapshot.too_large`) and the world it would replace is unchanged.
    #[test]
    fn physics_made_past_the_budget_refuses_the_load() {
        let mut world = World::seeded(7);
        world.register_saved::<Physics2D>().expect("saved");
        for i in 0..2_000u16 {
            crate_at(&mut world, f32::from(i) * 2.0, 1.0, 0.0);
        }
        step(&mut world, 1);
        let physics = world.resource::<Physics2D>().expect("stepped");
        let mut text = String::new();
        world.save_seen(&mut text, None, true).expect("saved");
        let load = |budget: &Budget| {
            let mut loaded = registered();
            let before = loaded.hash();
            let lines = (1..).zip(text.lines());
            let done = loaded.load_whole_within(lines, true, budget).map(|_| ());
            (done, loaded, before)
        };
        let probe = Budget::another_run();
        let (done, loaded, _) = load(&probe);
        done.expect("loaded");
        let physics_made = loaded.resource::<Physics2D>().expect("made");
        assert_eq!(physics_made.links.linked.len(), physics.links.linked.len());
        let used = probe.used();
        let made = Budget::another_run();
        let mut copy = world.clone();
        crate::physics::rebuild(&mut copy, &made, None).expect("made");
        let charged = made.used();
        assert!(charged > 2_000 * MADE_BODY as u64, "{charged}");
        let (done, loaded, before) = load(&Budget::new(used - charged / 2));
        let refused = done.expect_err("past the budget");
        assert_eq!(refused.code(), "snapshot.too_large", "{refused}");
        assert!(
            refused.to_string().contains("physics made again"),
            "{refused}"
        );
        assert_eq!(loaded.hash(), before, "unchanged");
        assert!(loaded.resource::<Physics2D>().is_none());
    }

    /// Physics from another run builds no more than its charge, `GROWTH` bytes a byte of its
    /// text, past what the same world without that text builds.
    ///
    /// Here rapier's arena holds 100,000 free places, about 25 bytes of text each, each of which
    /// rapier would read into a body's room.
    #[test]
    fn physics_from_another_run_builds_within_its_charge() {
        let mut world = World::seeded(7);
        world.register_saved::<Physics2D>().expect("saved");
        crate_at(&mut world, 0.0, 1.0, 0.0);
        step(&mut world, 2);
        let own = (world.resource::<Physics2D>().expect("stepped"))
            .save(&world)
            .expect("saved");
        let mut saved: SavedPhysics<Rapier> = ron::from_str(&own).expect("read");
        let fixed = || RigidBodyBuilder::fixed();
        let made: Vec<_> = (0..100_000)
            .map(|_| saved.rapier.bodies.insert(fixed()))
            .collect();
        for handle in made {
            remove_body(&mut saved.rapier, handle);
        }
        let free = ron::to_string(&saved).expect("written");
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        let with = text.replacen(&format!(" {own}\n"), &format!(" {free}\n"), 1);
        assert!(with.contains(&free));
        let without: String = (text.lines())
            .filter(|line| !line.starts_with("resource Physics2D "))
            .map(|line| format!("{line}\n"))
            .collect();
        let built = |text: &str| {
            let mut loaded = registered();
            let budget = crate::ecs::Budget::another_run();
            let lines = (1..).zip(text.lines());
            let (bytes, loaded) =
                crate::allocations::bytes(|| loaded.load_whole_within(lines, true, &budget));
            loaded.expect("loaded");
            bytes
        };
        let charged = (free.len() * Physics2D::GROWTH) as u64;
        let more = built(&with).saturating_sub(built(&without));
        assert!(more <= charged, "built {more} more, charged {charged}");
    }

    /// The world's hash after four seconds of a pile.
    ///
    /// CI checks it on every platform. A difference on only some platforms is a determinism bug,
    /// not a value to change here.
    #[test]
    fn a_pile_hashes_as_its_reference_says() {
        let mut world = World::seeded(7);
        pile(&mut world);
        step(&mut world, 256);
        let content = world.hash().content;
        assert_eq!(content, 0x09b7_2e7a_6994_e978, "{content:#018x}");
    }

    /// Changes between steps to a body's position, turn, velocity, type and collider reach it.
    #[test]
    fn changes_between_steps_reach_the_bodies() {
        let mut world = World::default();
        floor(&mut world);
        let moved = crate_at(&mut world, 0.0, 1.0, 0.0);
        step(&mut world, 4);
        world
            .get_mut::<Transform>(moved)
            .expect("alive")
            .translation
            .x = 3.0;
        step(&mut world, 1);
        assert_eq!(transform(&world, moved).translation.x, 3.0);
        world.get_mut::<RigidBody2D>(moved).expect("alive").velocity = Vec2::new(0.0, 8.0);
        step(&mut world, 1);
        assert!(transform(&world, moved).translation.y > 1.1);
        let rigid_body = world.get_mut::<RigidBody2D>(moved).expect("alive");
        rigid_body.body_type = BodyType::Static;
        let held = transform(&world, moved);
        step(&mut world, 30);
        assert_eq!(transform(&world, moved), held, "static: where it was put");
        let rigid_body = world.get_mut::<RigidBody2D>(moved).expect("alive");
        rigid_body.body_type = BodyType::Dynamic;
        rigid_body.velocity = Vec2::ZERO;
        let collider = world.get_mut::<BoxCollider2D>(moved).expect("alive");
        collider.size = Vec2::new(1.0, 3.0);
        step(&mut world, 240);
        let rested = transform(&world, moved);
        assert!(
            (rested.translation.y - 2.0).abs() < 0.02,
            "on the floor, 3 tall: {rested:?}"
        );
        let turned = Quat::from_rotation_z(0.5);
        world.get_mut::<Transform>(moved).expect("alive").rotation = turned;
        step(&mut world, 1);
        let rotation = transform(&world, moved).rotation;
        assert!(rotation.angle_between(turned) < 0.05, "{rotation:?}");
    }

    /// A body turning for minutes keeps a rotation of unit length, so loads and scene saves take
    /// it. The write-back normalizes what each step's `f32` turn builds up.
    #[test]
    fn a_body_turning_for_minutes_keeps_a_unit_rotation() {
        let mut world = World::default();
        let body = RigidBody2D {
            body_type: BodyType::Kinematic,
            angular_velocity: 7.0,
            ..RigidBody2D::default()
        };
        let spinner = world.spawn((Transform::IDENTITY, body, BoxCollider2D::default()));
        step(&mut world, 64 * 60 * 5);
        let rotation = transform(&world, spinner).rotation;
        let off = (rotation.length() - 1.0).abs();
        assert!(off < 1e-6, "{rotation:?}, {off} off unit length");
    }

    /// A small ball fast enough to cross a thin kinematic wall in one step passes through it; one
    /// with continuous collision stops at it.
    #[test]
    fn continuous_collision_stops_what_a_step_would_carry_through_a_thin_wall() {
        let mut world = World::default();
        let wall = Transform {
            translation: DVec3::new(5.0, 0.0, 0.0),
            scale: Vec3::new(0.05, 8.0, 1.0),
            ..Transform::IDENTITY
        };
        let kinematic = RigidBody2D {
            body_type: BodyType::Kinematic,
            ..RigidBody2D::default()
        };
        world.spawn((wall, kinematic, BoxCollider2D::default()));
        // 0.9375 units a step: from x 0, at 4.6875, short of the wall, then at 5.625, past it.
        let fired = |world: &mut World, y: f32, continuous_collision: bool| {
            let at = Transform {
                translation: DVec3::new(0.0, f64::from(y), 0.0),
                ..Transform::IDENTITY
            };
            let body = RigidBody2D {
                continuous_collision,
                velocity: Vec2::new(60.0, 0.0),
                ..RigidBody2D::default()
            };
            let ball = CircleCollider2D {
                radius: 0.1,
                ..CircleCollider2D::default()
            };
            world.spawn((at, body, ball))
        };
        let through = fired(&mut world, 2.0, false);
        let stopped = fired(&mut world, -2.0, true);
        step(&mut world, 16);
        let x = |entity| transform(&world, entity).translation.x;
        assert!(x(through) > 5.5, "through the wall: {}", x(through));
        assert!(x(stopped) < 4.975, "stopped this side: {}", x(stopped));
    }

    /// A ball's size is its radius times the larger scale: half a unit, scaled 2 across and 1 up,
    /// rests a unit over the floor's top.
    #[test]
    fn a_ball_is_as_large_as_its_larger_scale() {
        let mut world = World::default();
        floor(&mut world);
        let at = Transform {
            translation: DVec3::new(0.0, 3.0, 0.0),
            scale: Vec3::new(2.0, 1.0, 1.0),
            ..Transform::IDENTITY
        };
        let ball = (at, RigidBody2D::default(), CircleCollider2D::default());
        let ball = world.spawn(ball);
        step(&mut world, 240);
        let rested = transform(&world, ball);
        assert!(
            (rested.translation.y - 1.5).abs() < 0.02,
            "a unit over the floor's top: {rested:?}"
        );
    }

    /// A body collides as both its box and its circle, and as each changes. An upright box with a
    /// circle under it rests on the circle, then on its box once the circle's removed.
    #[test]
    fn a_body_collides_as_its_box_and_its_circle() {
        let mut world = World::default();
        floor(&mut world);
        let at = Transform {
            translation: DVec3::new(0.0, 4.0, 0.0),
            ..Transform::IDENTITY
        };
        let upright = RigidBody2D {
            fixed_rotation: true,
            ..RigidBody2D::default()
        };
        let foot = CircleCollider2D {
            offset: Vec2::new(0.0, -1.0),
            ..CircleCollider2D::default()
        };
        let body = world.spawn((at, upright, BoxCollider2D::default(), foot));
        step(&mut world, 240);
        // Floor top, circle radius, offset.
        let on_foot = transform(&world, body).translation.y;
        assert!((on_foot - 2.0).abs() < 0.02, "on its foot: {on_foot}");
        world.remove::<CircleCollider2D>(body).expect("alive");
        step(&mut world, 240);
        let on_box = transform(&world, body).translation.y;
        assert!((on_box - 1.0).abs() < 0.02, "on its box: {on_box}");
    }

    /// Outlines go where their entity draws, with its ID.
    ///
    /// - A box is sized and offset by the scale.
    /// - A circle is around its scaled offset, with its radius times the larger scale.
    /// - An entity with both gets both, box first.
    /// - One under a parent is carried by the parent.
    /// - An entity without a transform gets none.
    #[test]
    fn colliders_outline_where_their_entities_draw() {
        let mut world = World::default();
        let stretched = Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: Quat::from_rotation_z(0.4),
            scale: Vec3::new(2.0, 0.5, 1.0),
        };
        let boxed = BoxCollider2D {
            offset: Vec2::new(0.25, -0.5),
            size: Vec2::new(1.5, 2.0),
            ..BoxCollider2D::default()
        };
        let round = CircleCollider2D {
            offset: Vec2::new(0.5, 1.0),
            radius: 0.75,
            ..CircleCollider2D::default()
        };
        let both = world.spawn((stretched, boxed, round));
        let parent = world.spawn(Transform {
            translation: DVec3::new(-3.0, 0.0, 0.0),
            ..Transform::IDENTITY
        });
        let child = world.spawn((Transform::IDENTITY, round));
        world.set_parent(child, Some(parent)).expect("no cycle");
        world.spawn(boxed);
        let past = Past::default();
        let placed = Placed::of(&world, &past, 1.0);
        let drawn_transforms =
            DrawnTransforms::new(&world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
        let mut found = Vec::new();
        outlines(&world, &drawn_transforms, &mut |outline, id| {
            found.push((outline, id))
        });
        let id = |entity| world.id(entity).expect("alive").get();
        let [
            (Outline::Rect(boxy), first),
            (Outline::Circle(ring), second),
            (Outline::Circle(carried), third),
        ] = found[..]
        else {
            panic!("{found:?}");
        };
        assert_eq!([first, second, third], [id(both), id(both), id(child)]);
        let near = |a: Vec3, b: Vec3| a.abs_diff_eq(b, 1e-5);
        // The box's top-right corner: offset plus half its size, in the entity's space.
        let corner = boxy.transform_point3(Vec3::new(0.5, 0.5, 0.0));
        let entitys = stretched.matrix();
        assert!(near(
            corner,
            (entitys.transform_point3(DVec3::new(1.0, 0.5, 0.0))).as_vec3()
        ));
        // The circle's middle, and its edge 0.75 times 2 from it.
        let middle = ring.transform_point3(Vec3::ZERO);
        assert!(near(
            middle,
            (entitys.transform_point3(DVec3::new(0.5, 1.0, 0.0))).as_vec3()
        ));
        for axis in [Vec3::X, Vec3::Y] {
            let reach = ring.transform_point3(axis).distance(middle);
            assert!((reach - 1.5).abs() < 1e-5, "{reach}");
        }
        let middle = carried.transform_point3(Vec3::ZERO);
        assert!(near(middle, Vec3::new(-2.5, 1.0, 0.0)), "{middle}");
        let reach = carried.transform_point3(Vec3::X).distance(middle);
        assert!((reach - 0.75).abs() < 1e-5, "{reach}");
    }

    /// A body goes with its entity, or when it loses its `RigidBody2D`. What rested on it falls,
    /// and its entity stays as it was. A cleared world keeps its physics, without bodies.
    #[test]
    fn bodies_go_with_their_entities() {
        let mut world = World::default();
        let floor = floor(&mut world);
        let dropped = crate_at(&mut world, 0.0, 1.0, 0.0);
        let stripped = crate_at(&mut world, 3.0, 1.0, 0.0);
        step(&mut world, 30);
        let resting = transform(&world, dropped).translation.y;
        world.despawn(floor).expect("alive");
        world.remove::<RigidBody2D>(stripped).expect("alive");
        let held = transform(&world, stripped);
        step(&mut world, 30);
        assert!(transform(&world, dropped).translation.y < resting - 0.5);
        assert_eq!(transform(&world, stripped), held);
        let physics = world.resource::<Physics2D>().expect("stepped");
        assert_eq!(physics.links.linked.len(), 1);
        assert_eq!(physics.rapier.bodies.len(), 1);
        world.clear();
        step(&mut world, 1);
        let physics = world.resource::<Physics2D>().expect("kept");
        assert_eq!(physics.rapier.bodies.len(), 0);
        assert_eq!(physics.rapier.colliders.len(), 0);
    }

    /// A body under a parent isn't moved, and is warned of once. Once a root again, it falls.
    #[test]
    fn a_body_under_a_parent_isnt_moved() {
        let mut world = World::default();
        let parent = world.spawn(Transform::IDENTITY);
        let child = crate_at(&mut world, 0.0, 1.0, 0.0);
        world.set_parent(child, Some(parent)).expect("no cycle");
        let held = transform(&world, child);
        step(&mut world, 10);
        assert_eq!(transform(&world, child), held);
        let physics = world.resource::<Physics2D>().expect("stepped");
        assert_eq!(physics.links.children, [child], "warned once");
        assert!(physics.links.linked.is_empty());
        world.set_parent(child, None).expect("a root");
        step(&mut world, 10);
        assert!(transform(&world, child).translation.y < held.translation.y);
        let physics = world.resource::<Physics2D>().expect("stepped");
        assert!(physics.links.children.is_empty());
    }

    /// A body set faster than [`Physics2D::max_speed`] moves at the cap, and its velocity reads
    /// it. The default cap is 400 units a second. A cap of 2,000 lets 1,000 through. Kinematic
    /// bodies are capped alike.
    #[test]
    fn bodies_move_no_faster_than_the_speed_cap() {
        let dt = Tick::DT.as_secs_f64();
        for body_type in [BodyType::Dynamic, BodyType::Kinematic] {
            for (max_speed, speed) in [(None, 400.0), (Some(2000.0), 1000.0)] {
                let mut world = World::default();
                let mut physics = Physics2D {
                    gravity: Vec2::ZERO,
                    ..Physics2D::default()
                };
                physics.max_speed = max_speed.unwrap_or(physics.max_speed);
                world.insert_resource(physics);
                let rigid_body = RigidBody2D {
                    body_type,
                    velocity: Vec2::new(1000.0, 0.0),
                    ..RigidBody2D::default()
                };
                let body = world.spawn((Transform::IDENTITY, rigid_body, BoxCollider2D::default()));
                step(&mut world, 1);
                let went = world.get::<RigidBody2D>(body).expect("alive").velocity;
                let at = transform(&world, body).translation;
                let why = format!("{body_type:?} under a cap of {max_speed:?}");
                assert!((f64::from(went.x) - speed).abs() < 1e-3, "{why}: {went}");
                assert!((at.x - speed * dt).abs() < 1e-3, "{why}: at {at}");
            }
        }
    }

    /// Physics saved before the speed cap was a field loads with the default cap.
    #[test]
    fn physics_saved_without_a_speed_cap_loads_with_400() {
        let mut world = World::default();
        crate_at(&mut world, 0.0, 2.0, 0.0);
        step(&mut world, 1);
        (world.resource_mut::<Physics2D>().expect("stepped")).max_speed = 50.0;
        let physics = world.resource::<Physics2D>().expect("stepped");
        let text = physics.save(&world).expect("saved");
        let older = text.replacen("max_speed:50.0,", "", 1);
        assert_ne!(older, text, "the cap is saved");
        assert_eq!(
            Physics2D::load(&text, &world).expect("loaded").max_speed,
            50.0
        );
        assert_eq!(
            Physics2D::load(&older, &world).expect("loaded").max_speed,
            400.0
        );
    }

    /// A kinematic body moves only by its velocity and pushes a dynamic box in its way. A dynamic
    /// box with fixed rotation doesn't tip off the floor's edge, and one without does.
    #[test]
    fn kinematic_bodies_push_and_fixed_rotations_stay() {
        let mut world = World::default();
        floor(&mut world);
        let pusher = world.spawn((
            Transform {
                translation: DVec3::new(-3.0, 1.0, 0.0),
                ..Transform::IDENTITY
            },
            RigidBody2D {
                body_type: BodyType::Kinematic,
                velocity: Vec2::new(2.0, 0.0),
                ..RigidBody2D::default()
            },
            BoxCollider2D::default(),
        ));
        let pushed = crate_at(&mut world, -1.0, 1.0, 0.0);
        step(&mut world, 64);
        let at = transform(&world, pusher).translation;
        assert!((at.x - -1.0).abs() < 1e-4 && at.y == 1.0, "{at}");
        // A unit ahead of the pusher: half each, touching.
        let ahead = transform(&world, pushed).translation.x;
        assert!((ahead - at.x - 1.0).abs() < 0.02, "{ahead}");
        let mut world = World::default();
        floor(&mut world);
        let tipping = crate_at(&mut world, 5.2, 1.0, 0.0);
        let upright = crate_at(&mut world, -5.2, 1.0, 0.0);
        world
            .get_mut::<RigidBody2D>(upright)
            .expect("alive")
            .fixed_rotation = true;
        step(&mut world, 120);
        assert!(angle(transform(&world, tipping).rotation).abs() > 0.3);
        assert_eq!(transform(&world, upright).rotation, Quat::IDENTITY);
    }

    /// A kinematic platform 8 wide and half a unit tall, its top at y 0.25, with no velocity.
    fn still_platform(world: &mut World) -> Entity {
        let body = RigidBody2D {
            body_type: BodyType::Kinematic,
            ..RigidBody2D::default()
        };
        let boxed = BoxCollider2D {
            size: Vec2::new(8.0, 0.5),
            ..BoxCollider2D::default()
        };
        world.spawn((Transform::IDENTITY, body, boxed))
    }

    /// A kinematic platform that a game moves by its transform, as a tween does, goes there as a
    /// velocity would. A crate on it rides up, across and round with it as with a platform moved
    /// by its velocities, rather than being left behind or passed through. The platform's
    /// transform stays exactly as set, and its velocities at 0.
    #[test]
    fn a_kinematic_body_its_transform_moves_carries_what_it_holds() {
        // The first world's platform goes by its velocities, the second's by its transform.
        let mut worlds = [World::default(), World::default()];
        let made = worlds.each_mut().map(|world| {
            let carrier = still_platform(world);
            let held = crate_at(world, 0.0, 0.75, 0.0);
            step(world, 32);
            (carrier, held)
        });
        assert_eq!(made[0], made[1], "the same entities");
        let (carrier, held) = made[0];
        let dt = Tick::DT.as_secs_f64();
        let moves = [
            (Vec2::new(0.0, 2.0), 0.0),
            (Vec2::new(1.5, 0.0), 0.0),
            (Vec2::ZERO, 0.125),
        ];
        let [by_velocity, by_transform] = &mut worlds;
        for (velocity, turn) in moves {
            let body = by_velocity.get_mut::<RigidBody2D>(carrier).expect("alive");
            (body.velocity, body.angular_velocity) = (velocity, turn);
            for _ in 0..64 {
                let set = by_transform.get_mut::<Transform>(carrier).expect("alive");
                set.translation += velocity.as_dvec2().extend(0.0) * dt;
                set.rotation = Quat::from_rotation_z(turn * dt as f32) * set.rotation;
                let want = *set;
                step(by_velocity, 1);
                step(by_transform, 1);
                assert_eq!(transform(by_transform, carrier), want);
                let body = by_transform.get::<RigidBody2D>(carrier).expect("alive");
                assert_eq!((body.velocity, body.angular_velocity), (Vec2::ZERO, 0.0));
            }
            let [a, b] = [&*by_velocity, &*by_transform].map(|world| transform(world, held));
            assert!(
                a.translation.abs_diff_eq(b.translation, 0.01),
                "{b:?}, not {a:?}, going {velocity}"
            );
            assert!((angle(a.rotation) - angle(b.rotation)).abs() < 0.01);
        }
    }

    /// A kinematic body set further than the speed cap reaches in a step is put there, leaving
    /// what it held where it was.
    #[test]
    fn a_kinematic_body_set_far_is_put_there() {
        let mut world = World::default();
        floor(&mut world);
        let carrier = still_platform(&mut world);
        world
            .get_mut::<Transform>(carrier)
            .expect("alive")
            .translation
            .y = 3.0;
        let held = crate_at(&mut world, 0.0, 3.75, 0.0);
        step(&mut world, 32);
        let was = transform(&world, held).translation;
        let set = world.get_mut::<Transform>(carrier).expect("alive");
        set.translation.x = 100.0;
        step(&mut world, 1);
        assert_eq!(transform(&world, carrier).translation.x, 100.0);
        let now = transform(&world, held).translation;
        assert!((now.x - was.x).abs() < 0.01, "left behind: {now}");
        let body = world.get::<RigidBody2D>(carrier).expect("alive");
        assert_eq!(body.velocity, Vec2::ZERO);
    }

    /// `touching` right after a teleport shows what the entity touches where it is now, before
    /// the next step. What it touched before reads it no longer.
    #[cfg(feature = "dev")]
    #[test]
    fn touching_follows_a_teleport_before_the_next_step() {
        let mut world = World::default();
        let floor = floor(&mut world);
        let zone = zone(&mut world);
        let dropped = crate_at(&mut world, 0.0, 1.0, 0.0);
        step(&mut world, 30);
        let touching = |world: &World, entity| crate::physics::touching(world, entity);
        assert_eq!(touching(&world, dropped), [(floor, false)]);
        let teleport = |world: &mut World, x, y| {
            let at = &mut world
                .get_mut::<Transform>(dropped)
                .expect("alive")
                .translation;
            *at = DVec3::new(x, y, 2.0);
        };
        teleport(&mut world, 0.0, 4.0);
        assert_eq!(touching(&world, dropped), [(zone, true)]);
        assert_eq!(touching(&world, zone), [(dropped, true)]);
        assert_eq!(touching(&world, floor), []);
        teleport(&mut world, 3.0, 1.0);
        assert_eq!(touching(&world, dropped), [(floor, false)]);
        assert_eq!(touching(&world, zone), []);
        step(&mut world, 1);
        assert_eq!(touching(&world, dropped), [(floor, false)]);
    }

    /// `touching` right after a scale or collider edit shows what the entity touches with its
    /// colliders as its components now make them, before the next step.
    #[cfg(feature = "dev")]
    #[test]
    fn touching_follows_a_resize_before_the_next_step() {
        let mut world = World::default();
        let floor = floor(&mut world);
        let zone = zone(&mut world);
        let dropped = crate_at(&mut world, 0.0, 1.0, 0.0);
        step(&mut world, 30);
        let touching = |world: &World, entity| crate::physics::touching(world, entity);
        assert_eq!(touching(&world, dropped), [(floor, false)]);
        // Eight units tall about its middle a unit above the floor's top, it reaches the zone.
        world.get_mut::<Transform>(dropped).expect("alive").scale = Vec3::new(1.0, 8.0, 1.0);
        let mut both = [(floor, false), (zone, true)];
        both.sort_by_key(|&(it, _)| world.id(it));
        assert_eq!(touching(&world, dropped), both);
        assert_eq!(touching(&world, zone), [(dropped, true)]);
        // A tenth of a unit across, it hangs clear of the floor.
        world.get_mut::<Transform>(dropped).expect("alive").scale = Vec3::ONE;
        let shrunk = &mut world.get_mut::<BoxCollider2D>(dropped).expect("alive").size;
        *shrunk = Vec2::splat(0.1);
        assert_eq!(touching(&world, dropped), []);
        assert_eq!(touching(&world, floor), []);
        assert_eq!(touching(&world, zone), []);
    }

    /// A static box 4 units wide around (0, 4), a sensor.
    fn zone(world: &mut World) -> Entity {
        let at = Transform {
            translation: DVec3::new(0.0, 4.0, 0.0),
            scale: Vec3::new(4.0, 1.0, 1.0),
            ..Transform::IDENTITY
        };
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        let sensor = BoxCollider2D {
            sensor: true,
            ..BoxCollider2D::default()
        };
        world.spawn((at, body, sensor))
    }

    fn events(world: &mut World, ticks: u32) -> Vec<Vec<ContactEvent>> {
        (0..ticks)
            .map(|_| {
                step(world, 1);
                world.contact_events().collect()
            })
            .collect()
    }

    /// A box falls through a sensor, unpushed, and lands on the floor.
    ///
    /// The overlap starts and stops, and the floor contact starts and stays, each once. At the end
    /// only the floor is in contact.
    #[test]
    fn a_sensor_finds_what_overlaps_it_and_pushes_nothing() {
        let mut world = World::default();
        let floor = floor(&mut world);
        let zone = zone(&mut world);
        let dropped = crate_at(&mut world, 0.0, 7.0, 0.0);
        let mut free = World::default();
        let falling = crate_at(&mut free, 0.0, 7.0, 0.0);
        let mut found = Vec::new();
        for tick in 0..240 {
            step(&mut world, 1);
            step(&mut free, 1);
            found.extend(world.contact_events());
            // Falls as without the sensor, to just above the floor.
            let y = transform(&world, dropped).translation.y;
            if y > 1.6 {
                assert_eq!(y, transform(&free, falling).translation.y, "tick {tick}");
            }
        }
        let event = |other, sensor, started| {
            let entities = if world.id(dropped) < world.id(other) {
                [dropped, other]
            } else {
                [other, dropped]
            };
            ContactEvent {
                contact: Contact { entities, sensor },
                started,
            }
        };
        let want = [
            event(zone, true, true),
            event(zone, true, false),
            event(floor, false, true),
        ];
        assert_eq!(found, want);
        let rested = transform(&world, dropped).translation.y;
        assert!((rested - 1.0).abs() < 0.02, "on the floor: {rested}");
        let contacts: Vec<_> = world.contacts().collect();
        assert_eq!(contacts, [want[2].contact]);
        assert_eq!(contacts[0].other(dropped), Some(floor));
    }

    /// Colliders meet only where each is in a group the other's filter has.
    ///
    /// A box in group 2 falls through a floor whose filter omits group 2. A box also falls through
    /// a floor outside the box's filter. A box in every group lands on both floors. No contact is
    /// left with what a box passed. A sensor whose filter omits a box's group doesn't find it.
    #[test]
    fn groups_choose_which_colliders_meet() {
        let mut world = World::default();
        let floor = floor(&mut world);
        let zone = zone(&mut world);
        world.get_mut::<BoxCollider2D>(zone).expect("alive").filter = !2;
        world.get_mut::<BoxCollider2D>(floor).expect("alive").filter = !2;
        let through = crate_at(&mut world, -3.0, 7.0, 0.0);
        world
            .get_mut::<BoxCollider2D>(through)
            .expect("alive")
            .membership = 2;
        let landing = crate_at(&mut world, 3.0, 2.0, 0.0);
        step(&mut world, 120);
        assert!(transform(&world, through).translation.y < -2.0);
        assert!((transform(&world, landing).translation.y - 1.0).abs() < 0.02);
        let touched: Vec<_> = world.contacts().filter_map(|it| it.other(floor)).collect();
        assert_eq!(touched, [landing]);
        // A floor only in group 4, outside the box's filter.
        let floor = world.get_mut::<BoxCollider2D>(floor).expect("alive");
        floor.filter = u32::MAX;
        floor.membership = 4;
        world
            .get_mut::<BoxCollider2D>(landing)
            .expect("alive")
            .filter = !4;
        step(&mut world, 60);
        assert!(transform(&world, landing).translation.y < -2.0);
        assert_eq!(world.contacts().count(), 0);
    }

    /// After a restore (as a rollback does) or copy, each step's contact events match the
    /// source's, in order. A pile with a sensor has both kinds.
    #[test]
    fn contact_events_are_alike_after_a_restore() {
        let mut world = World::seeded(7);
        pile(&mut world);
        zone(&mut world);
        step(&mut world, 30);
        let snapshot = world.clone();
        let went = events(&mut world, 90);
        for kind in [false, true] {
            let any = went
                .iter()
                .flatten()
                .any(|event| event.contact.sensor == kind);
            assert!(any, "a sensor's: {kind}");
        }
        let mut copy = snapshot.clone();
        assert_eq!(events(&mut copy, 90), went, "a copy");
        world.clone_from(&snapshot);
        assert!(world.contact_events().eq(snapshot.contact_events()));
        assert_eq!(events(&mut world, 90), went, "restored");
    }

    /// A walled room of tiles at the origin, static: its floor's top at y -3, its inside from x 1
    /// to 4.
    fn room(world: &mut World) -> Entity {
        let map = TileMap {
            tiles: vec![
                "#####".into(),
                "#...#".into(),
                "#...#".into(),
                "#####".into(),
            ],
            legend: vec![crate::Tile::new('#', 0).solid(), crate::Tile::new('.', 0)],
            ..TileMap::default()
        };
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        world.spawn((Transform::IDENTITY, body, map))
    }

    /// A box falls onto a tile map's solid tiles and rests there. With the tile under it taken out
    /// of the map between steps, it falls through.
    #[test]
    fn a_box_rests_on_solid_tiles_until_they_go() {
        let mut world = World::seeded(5);
        let room = room(&mut world);
        let at = Transform {
            translation: DVec3::new(2.5, -1.5, 0.0),
            scale: Vec3::new(0.5, 0.5, 1.0),
            ..Transform::IDENTITY
        };
        let dropped = world.spawn((at, RigidBody2D::default(), BoxCollider2D::default()));
        step(&mut world, 120);
        let y = transform(&world, dropped).translation.y;
        assert!((y - -2.75).abs() < 0.02, "rests on the floor's top: {y}");
        let map = world.get_mut::<TileMap>(room).expect("a map");
        map.tiles[3] = "##.##".into();
        step(&mut world, 120);
        let y = transform(&world, dropped).translation.y;
        assert!(y < -5.0, "falls through the gap: {y}");
    }

    /// A world with a tile map's body, saved whole and loaded, steps as it did. A map without
    /// solid tiles makes no collider.
    #[test]
    #[cfg(feature = "dev")]
    fn a_tile_map_saved_whole_steps_as_it_did() {
        let mut world = World::seeded(9);
        world.register_saved::<Physics2D>().expect("saved");
        room(&mut world);
        let mut empty = TileMap::default();
        empty.tiles.push("...".into());
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        let open = world.spawn((Transform::IDENTITY, body, empty));
        crate_at(&mut world, 2.5, -1.5, 0.3);
        step(&mut world, 30);
        let physics = world.resource::<Physics2D>().expect("stepped");
        assert!(physics.links.get(open).expect("linked").tiles.is_empty());
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        let mut loaded = World::seeded(1);
        for registered in [
            loaded.register::<Transform>(),
            loaded.register::<RigidBody2D>(),
            loaded.register::<BoxCollider2D>(),
            loaded.register::<TileMap>(),
            loaded.register_saved::<Physics2D>(),
        ] {
            registered.expect("registered");
        }
        let lines = (1..).zip(text.lines());
        let changes = loaded.load_whole(lines, true).expect("loaded");
        assert!(changes.is_empty(), "{changes:?}");
        step(&mut world, 60);
        step(&mut loaded, 60);
        assert_eq!(loaded.hash(), world.hash(), "stepped on");
    }

    /// A static map of solid rock `width` tiles across and `height` down, its top at y 0.
    fn rock(world: &mut World, width: usize, height: usize) -> Entity {
        let map = TileMap {
            tiles: vec!["#".repeat(width); height],
            legend: vec![crate::Tile::new('#', 0).solid()],
            ..TileMap::default()
        };
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        world.spawn((Transform::IDENTITY, body, map))
    }

    fn chunks(world: &World, entity: Entity) -> Vec<Option<ColliderHandle>> {
        let physics = world.resource::<Physics2D>().expect("stepped");
        physics
            .links
            .get(entity)
            .expect("linked")
            .tiles
            .chunks
            .clone()
    }

    /// A tile dug rebuilds only its chunk's collider; a map's rows emptied leave it none.
    #[test]
    fn digging_rebuilds_only_the_chunk_dug() {
        let mut world = World::seeded(3);
        let rock = rock(&mut world, 96, 64);
        step(&mut world, 1);
        let before = chunks(&world, rock);
        assert_eq!(before.len(), 6, "3 chunks across, 2 down");
        assert!(before.iter().all(Option::is_some));
        // Column 40, row 5: chunk 1 of the top row.
        assert!(crate::set_world_tile(
            &mut world,
            Vec2::new(40.5, -5.5),
            ' '
        ));
        step(&mut world, 1);
        let after = chunks(&world, rock);
        for (chunk, (was, now)) in before.iter().zip(&after).enumerate() {
            assert_eq!(
                was == now,
                chunk != 1,
                "chunk {chunk}: {was:?} then {now:?}"
            );
        }
        let map = world.get_mut::<TileMap>(rock).expect("a map");
        map.tiles.iter_mut().for_each(String::clear);
        step(&mut world, 1);
        let physics = world.resource::<Physics2D>().expect("stepped");
        assert!(physics.links.get(rock).expect("linked").tiles.is_empty());
    }

    /// A character standing on rock falls into a hole dug under it, and stands on the hole's floor.
    #[test]
    fn a_character_falls_into_a_hole_dug_under_it() {
        let mut world = World::seeded(4);
        rock(&mut world, 64, 40);
        let at = Transform::from_translation(DVec3::new(32.0, 1.5, 0.0));
        let boxed = BoxCollider2D {
            size: Vec2::new(0.8, 1.8),
            ..BoxCollider2D::default()
        };
        let character = world.spawn((at, CharacterController2D::default(), boxed));
        step(&mut world, 60);
        let y = transform(&world, character).translation.y;
        assert!((y - 0.9).abs() < 0.05, "stands on the rock: {y}");
        // A hole 2 wide and 5 deep under it, across chunks 0 and 1's border.
        for row in 0..5 {
            for column in [31, 32] {
                let at = TileMap::middle(column, row);
                assert!(crate::set_world_tile(&mut world, at, ' '));
            }
        }
        step(&mut world, 120);
        let y = transform(&world, character).translation.y;
        assert!((y - -4.1).abs() < 0.05, "stands on the hole's floor: {y}");
    }
}
