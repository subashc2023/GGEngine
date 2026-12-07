//! 3D physics: bodies, characters, casts, and the resource holding rapier's bodies and contacts.
//!
//! - Bodies: rapier moves them at the world's ticks, as their entities' components describe them.
//! - Characters: rapier's character controller moves them ([`character`]).
//! - Casts: they go through the colliders ([`query`]).
//! - The resource: snapshots copy it, and snapshot files hold it.

use std::collections::HashSet;
use std::f64::consts::FRAC_PI_4;
use std::sync::Arc;

use gg_core::math::{DVec3, Mat4, Quat, Vec3, Vec4};
use rapier3d::control::CharacterCollision;
use rapier3d::dynamics::{RigidBody, RigidBodyPosition};
use rapier3d::prelude::{
    ActiveCollisionTypes, BroadPhaseBvh, CCDSolver, Collider, ColliderBuilder, ColliderHandle,
    ColliderSet, Group, ImpulseJoint, ImpulseJointSet, IntegrationParameters, InteractionGroups,
    InteractionTestMode, IslandManager, MassProperties, MultibodyJointSet, NarrowPhase,
    PhysicsPipeline, Pose, RigidBodyBuilder, RigidBodyHandle, RigidBodySet, RigidBodyType,
    Rotation, SoftBodySet, TriMeshFlags, Vector,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::contacts::{Contacts, SavedContacts};
use super::{
    BodyType, Contact, ContactEvent, Finite, Link, Links, MADE_PHYSICS, MAX_SPEED, Outline, Sent,
    kept, kept_collider, max_speed, normalized_speed, unfinite,
};
use crate::draw::DrawnTransforms;
use crate::ecs::{Budget, Saved};
use crate::model::{ModelRoot, Surface};
use crate::recording::text;
use crate::{Component, Entity, EntityId, Error, Reflect, Result, Tick, Transform, World};

mod character;
#[path = "checks.rs"]
#[allow(
    clippy::duplicate_mod,
    reason = "one source, compiled for each dimension like rapier's"
)]
mod checks;
mod joint;
mod query;

use character::Character;
pub use character::CharacterController3D;
use checks::Claim;
pub(super) use joint::joint_lines;
pub use joint::{Joint3D, JointKind3D};
use joint::{Jointed, SavedJoint};
pub use query::{CastShape, Hit3D, Ray};

/// A body 3D physics moves at each [`step_physics`](crate::step_physics).
///
/// Physics moves its entity's [`Transform`] (translation, rotation) and the velocities here. Each
/// step reads them and writes them back. The body collides as its entity's [`BoxCollider3D`],
/// [`SphereCollider3D`] and [`CapsuleCollider3D`], any or all. Those colliders also give a dynamic
/// body its mass. [`Joint3D`]s hold it to other bodies. A body under a parent isn't moved, because
/// its transform is in its parent's space (`physics.child_body`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct RigidBody3D {
    /// How it moves.
    ///
    /// - Dynamic: by its velocity, which gravity and collisions change.
    /// - Kinematic: only by its velocity, pushing dynamic bodies aside, like a moving platform.
    ///   A set transform, such as a tween's, moves it there as a velocity would
    ///   ([`BodyType::Kinematic`]).
    /// - Static: not at all, like a floor.
    pub body_type: BodyType,
    /// Whether it never turns, like an upright character. Setting its rotation still turns it.
    pub fixed_rotation: bool,
    /// Whether a fast step also sweeps it along its path against moving bodies (rapier's
    /// continuous collision).
    ///
    /// A small fast ball then stops at a thin kinematic or dynamic wall instead of passing through
    /// between steps. Fast dynamic bodies are swept against static ones anyway. This flag adds all
    /// bodies except others with the flag, like rapier's bullets, at some cost.
    pub continuous_collision: bool,
    /// Speed, in units per second.
    ///
    /// A step slows it to [`Physics3D::max_speed`], 400 by default.
    pub velocity: Vec3,
    /// Turn rate about the axis it points along, in radians per second, counterclockwise seen
    /// from the axis's tip.
    pub angular_velocity: Vec3,
}

/// The box a [`RigidBody3D`] on the same entity collides as, in the entity's space.
///
/// The box turns and scales with the entity. The default is a unit cube.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct BoxCollider3D {
    /// Its middle, from the entity's origin.
    pub offset: Vec3,
    /// Width, height and depth.
    #[reflect(min = 0.0, default = Vec3::ONE)]
    pub size: Vec3,
    /// Mass per cubic unit. A dynamic body's mass comes from it.
    #[reflect(min = 0.0, default = 1.0)]
    pub density: f32,
    /// How much it resists sliding: 0 none, like ice.
    #[reflect(min = 0.0, default = 0.5)]
    pub friction: f32,
    /// Fraction of impact speed it bounces back with: 0 none, 1 all.
    #[reflect(min = 0.0, max = 1.0)]
    pub restitution: f32,
    /// Whether it's a sensor, like a trigger zone. A sensor finds overlaps
    /// ([`World::contacts`](crate::World::contacts)) but pushes nothing, and nothing pushes it.
    /// Characters move through it, like casts pass through it. Its density still weighs its body.
    #[reflect(default = false, hashed_when_set)]
    pub sensor: bool,
    /// The groups it's in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub membership: u32,
    /// The groups whose colliders it meets, a bit for each: all by default. Two colliders touch or
    /// overlap only where each is in a group the other's filter has. A character moves through
    /// what its capsule doesn't meet.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub filter: u32,
}

impl Default for BoxCollider3D {
    fn default() -> Self {
        Self {
            offset: Vec3::ZERO,
            size: Vec3::ONE,
            density: 1.0,
            friction: 0.5,
            restitution: 0.0,
            sensor: false,
            membership: u32::MAX,
            filter: u32::MAX,
        }
    }
}

impl BoxCollider3D {
    /// Scales size and offset, for mirrored entities too.
    fn collider(&self, scale: Vec3) -> Collider {
        let half = (self.size * scale).abs() * 0.5;
        let shape = ColliderBuilder::cuboid(half.x.into(), half.y.into(), half.z.into());
        let Self {
            offset,
            density,
            friction,
            restitution,
            sensor,
            membership,
            filter,
            ..
        } = *self;
        let shape = built(shape, offset * scale, density, friction, restitution);
        met(shape, sensor, membership, filter).build()
    }
}

/// The sphere a [`RigidBody3D`] on the same entity collides as, in the entity's space.
///
/// It's centered on its offset, which turns and scales with the entity. The radius scales by the
/// largest of the entity's scales, because a sphere stays a sphere. The default radius is half a
/// unit, so the sphere is a unit across.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct SphereCollider3D {
    /// Its middle, from the entity's origin.
    pub offset: Vec3,
    /// Distance from its middle to its surface.
    #[reflect(min = 0.0, default = 0.5)]
    pub radius: f32,
    /// Mass per cubic unit. A dynamic body's mass comes from it.
    #[reflect(min = 0.0, default = 1.0)]
    pub density: f32,
    /// How much it resists sliding: 0 none, like ice.
    #[reflect(min = 0.0, default = 0.5)]
    pub friction: f32,
    /// Fraction of impact speed it bounces back with: 0 none, 1 all.
    #[reflect(min = 0.0, max = 1.0)]
    pub restitution: f32,
    /// Whether it's a sensor, like a trigger zone. A sensor finds overlaps
    /// ([`World::contacts`](crate::World::contacts)) but pushes nothing, and nothing pushes it.
    /// Characters move through it, like casts pass through it. Its density still weighs its body.
    #[reflect(default = false, hashed_when_set)]
    pub sensor: bool,
    /// The groups it's in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub membership: u32,
    /// The groups whose colliders it meets, a bit for each: all by default. Two colliders touch or
    /// overlap only where each is in a group the other's filter has. A character moves through
    /// what its capsule doesn't meet.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub filter: u32,
}

impl Default for SphereCollider3D {
    fn default() -> Self {
        Self {
            offset: Vec3::ZERO,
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

impl SphereCollider3D {
    fn collider(&self, scale: Vec3) -> Collider {
        let shape = ColliderBuilder::ball((self.radius * scale.abs().max_element()).into());
        let Self {
            offset,
            density,
            friction,
            restitution,
            sensor,
            membership,
            filter,
            ..
        } = *self;
        let shape = built(shape, offset * scale, density, friction, restitution);
        met(shape, sensor, membership, filter).build()
    }
}

/// The capsule a [`RigidBody3D`] on the same entity collides as, in the entity's space.
///
/// It's what's within its radius of a segment along the entity's Y: a cylinder capped by half
/// spheres, upright like a standing character. It's centered on its offset, which turns and scales
/// with the entity. Its height scales by the entity's scale along Y. Its radius scales by the
/// larger of the entity's scales along X and Z, so it stays round. A capsule no taller than twice
/// its radius is a sphere of that radius. The default is 2 units tall and half a unit in radius, a
/// person's size where a unit is a meter.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct CapsuleCollider3D {
    /// Its middle, from the entity's origin.
    pub offset: Vec3,
    /// Height from the bottom of its lower cap to the top of its upper cap.
    #[reflect(min = 0.0, default = 2.0)]
    pub height: f32,
    /// Distance from the segment through its middle to its side.
    #[reflect(min = 0.0, default = 0.5)]
    pub radius: f32,
    /// Mass per cubic unit. A dynamic body's mass comes from it.
    #[reflect(min = 0.0, default = 1.0)]
    pub density: f32,
    /// How much it resists sliding: 0 none, like ice.
    #[reflect(min = 0.0, default = 0.5)]
    pub friction: f32,
    /// Fraction of impact speed it bounces back with: 0 none, 1 all.
    #[reflect(min = 0.0, max = 1.0)]
    pub restitution: f32,
    /// Whether it's a sensor, like a trigger zone. A sensor finds overlaps
    /// ([`World::contacts`](crate::World::contacts)) but pushes nothing, and nothing pushes it.
    /// Characters move through it, like casts pass through it. Its density still weighs its body.
    #[reflect(default = false, hashed_when_set)]
    pub sensor: bool,
    /// The groups it's in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub membership: u32,
    /// The groups whose colliders it meets, a bit for each: all by default. Two colliders touch or
    /// overlap only where each is in a group the other's filter has. A character moves through
    /// what its capsule doesn't meet.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub filter: u32,
}

impl Default for CapsuleCollider3D {
    fn default() -> Self {
        Self {
            offset: Vec3::ZERO,
            height: 2.0,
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

impl CapsuleCollider3D {
    /// Its radius for `scale`, and how far its segment reaches each way from its middle.
    pub(crate) fn shape(&self, scale: Vec3) -> (f32, f32) {
        let scale = scale.abs();
        let radius = self.radius * scale.x.max(scale.z);
        // Compared rather than `max`ed, because std leaves the sign of `max`'s zero to the
        // platform.
        let half = self.height * scale.y * 0.5 - radius;
        (radius, if half > 0.0 { half } else { 0.0 })
    }

    /// Scales the offset, and shapes the collider per [`shape`](Self::shape).
    fn collider(&self, scale: Vec3) -> Collider {
        let (radius, half) = self.shape(scale);
        let shape = ColliderBuilder::capsule_y(half.into(), radius.into());
        let Self {
            offset,
            density,
            friction,
            restitution,
            sensor,
            membership,
            filter,
            ..
        } = *self;
        let shape = built(shape, offset * scale, density, friction, restitution);
        met(shape, sensor, membership, filter).build()
    }
}

/// The triangles a [`RigidBody3D`] on the same entity collides as: those of its entity's model.
///
/// They are the triangles of the model [`ModelRoot`] names, each node's where it is in the model.
/// They are in the entity's space, so they turn with it and scale along each axis with it, like a
/// level's floors and walls. Triangles hold no volume, so the collider gives a body no mass and
/// suits static and kinematic bodies. A dynamic body takes its mass from its other colliders. An
/// entity with no `ModelRoot`, or with a model without triangles (like one that didn't load),
/// collides as nothing, and is warned of when made (`physics.no_surface`). Its outline isn't
/// drawn, because its model shows where it is.
///
/// A world saved whole holds its triangles whole, as rapier serializes them. DEFECTS.md weighs the
/// cost.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct MeshCollider3D {
    /// How much it resists sliding: 0 none, like ice.
    #[reflect(min = 0.0, default = 0.5)]
    pub friction: f32,
    /// Fraction of impact speed it bounces back with: 0 none, 1 all.
    #[reflect(min = 0.0, max = 1.0)]
    pub restitution: f32,
    /// Whether it's a sensor, like a trigger zone. A sensor finds overlaps
    /// ([`World::contacts`](crate::World::contacts)) but pushes nothing, and nothing pushes it.
    ///
    /// Characters move through it, like casts pass through it.
    #[reflect(default = false, hashed_when_set)]
    pub sensor: bool,
    /// The groups it's in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub membership: u32,
    /// The groups whose colliders it meets, a bit for each: all by default. Two colliders touch or
    /// overlap only where each is in a group the other's filter has. A character moves through
    /// what its capsule doesn't meet.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub filter: u32,
}

impl Default for MeshCollider3D {
    fn default() -> Self {
        Self {
            friction: 0.5,
            restitution: 0.0,
            sensor: false,
            membership: u32::MAX,
            filter: u32::MAX,
        }
    }
}

impl MeshCollider3D {
    /// The collider for `entity`, with the surfaces of the model it's made of.
    ///
    /// A model read again replaces the surfaces. The collider is none, with a warning, if the
    /// entity has no model or the model has no triangles.
    fn collider(
        &self,
        world: &World,
        entity: Entity,
        scale: Vec3,
    ) -> (Option<Collider>, Option<Arc<Vec<Surface>>>) {
        let nodes = model_of(world, entity).and_then(|model| world.assets().nodes(model));
        let made = self.made(world, entity, scale);
        if made.is_none() {
            let id = world.id(entity).expect("found alive");
            let why = match model_of(world, entity) {
                Some(_) => "its model has no triangles",
                None => "it has no ModelRoot",
            };
            warn!(
                code = "physics.no_surface",
                entity = %id,
                "Entity {id}'s MeshCollider3D collides as nothing: {why}"
            );
        }
        (made, nodes.map(|nodes| Arc::clone(&nodes.surfaces)))
    }

    /// The collider for `entity`, without a warning if there is none.
    fn made(&self, world: &World, entity: Entity, scale: Vec3) -> Option<Collider> {
        let nodes = world.assets().nodes(model_of(world, entity)?)?;
        let (vertices, indices) = nodes.triangles();
        let vertices = vertices.into_iter().map(|at| vector(at * scale)).collect();
        // No topology or pseudo-normals, because they'd double what the collider holds and what a
        // whole save writes.
        let shape = ColliderBuilder::trimesh_with_flags(vertices, indices, TriMeshFlags::empty());
        let shape = shape.ok()?.mass_properties(MassProperties::default());
        let shape = (shape.friction(self.friction.into())).restitution(self.restitution.into());
        Some(met(shape, self.sensor, self.membership, self.filter).build())
    }
}

fn model_of(world: &World, entity: Entity) -> Option<crate::Model> {
    world.get::<ModelRoot>(entity).map(|root| root.0)
}

/// Whether `collider` holds, to the bit, the triangles [`MeshCollider3D`] would now make.
fn made_of(collider: &Collider, world: &World, entity: Entity, scale: Vec3) -> bool {
    let Some(mesh) = collider.shape().as_trimesh() else {
        return false;
    };
    let nodes = model_of(world, entity).and_then(|model| world.assets().nodes(model));
    let Some(nodes) = nodes else {
        return false;
    };
    let (vertices, indices) = nodes.triangles();
    let bits = |at: Vector| at.to_array().map(f64::to_bits);
    mesh.indices() == indices.as_slice()
        && mesh.vertices().len() == vertices.len()
        && (vertices.iter().zip(mesh.vertices()))
            .all(|(&at, &held)| bits(vector(at * scale)) == bits(held))
}

fn surfaces(world: &World, entity: Entity) -> Option<Arc<Vec<Surface>>> {
    let nodes = world.assets().nodes(model_of(world, entity)?)?;
    Some(Arc::clone(&nodes.surfaces))
}

fn built(
    shape: ColliderBuilder,
    offset: Vec3,
    density: f32,
    friction: f32,
    restitution: f32,
) -> ColliderBuilder {
    shape
        .translation(vector(offset))
        .density(density.into())
        .friction(friction.into())
        .restitution(restitution.into())
}

/// `shape` with a collider's sensor flag and groups.
///
/// A sensor finds kinematic and static bodies too, characters among them, while rapier's default
/// finds only dynamic ones. A static sensor doesn't find static bodies.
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

fn groups(membership: u32, filter: u32) -> InteractionGroups {
    InteractionGroups::new(
        Group::from_bits_retain(membership),
        Group::from_bits_retain(filter),
        InteractionTestMode::And,
    )
}

/// The world's 3D physics, a [`Resource`](crate::Resource) holding rapier's state.
///
/// It has rapier's bodies, colliders, joints and contacts, which each step continues from. It also
/// has each body's and joint's entity, so a restored snapshot steps like its world did.
/// [`step_physics`](crate::step_physics) adds it at the first step of a world with a
/// [`RigidBody3D`] and no `Physics3D`. A game may insert one first, with its gravity. A world keeps
/// it when cleared, or when a scene replaced its entities. The next step follows the entities
/// there.
///
/// A world sent to another run, such as a lockstep joiner or a server's client, holds only its
/// gravity, speed cap and contacts. That run makes the rest again from the world's components, as
/// the host does as it sends: rapier's state from another run is never stepped. A mesh collider is
/// then made of that run's own model.
pub struct Physics3D {
    /// Which way dynamic bodies fall, and how fast they speed up, in units per second squared.
    ///
    /// The default is down along -Y at 9.81, Earth's if a unit is a meter. Each character falls as
    /// much as its [`CharacterController3D::gravity`] says.
    pub gravity: Vec3,
    /// The fastest a body moves, in units per second. Each step slows a faster body to it,
    /// kinematic bodies and set velocities included.
    ///
    /// - The default is 400, rapier's.
    /// - `f32::INFINITY` caps nothing. Below 0 reads as 0.
    /// - A body this fast moves far in a tick. It passes through thin colliders unless swept
    ///   ([`RigidBody3D::continuous_collision`]).
    pub max_speed: f32,
    rapier: Rapier,
    /// rapier's workspace. A copy makes it anew, because no step carries over anything in it.
    pipeline: PhysicsPipeline,
    links: Links<Linked>,
    characters: Links<Character>,
    joints: Links<Jointed>,
    /// Controllers whose entities aren't characters (no `CapsuleCollider3D`, or a `RigidBody3D`),
    /// warned of once each.
    unmoved: Vec<Entity>,
    /// What a character hit as it moved. It is a workspace like `pipeline`.
    hits: Vec<CharacterCollision>,
    /// For each character, what it hit as it moved in the last step, where, and the normal there,
    /// in the world's space.
    ///
    /// It serves the Contacts overlay and the tool API's `entity`, because rapier's contacts leave
    /// characters out. It is a workspace too.
    touched: Vec<(Entity, Option<Entity>, Vector, Vector)>,
    /// The kinematic bodies that go by their velocities, with those velocities.
    /// The characters' moves hold the bodies from those velocities meanwhile. A workspace too.
    moving: Vec<character::Moving>,
    /// The kinematic bodies a transform's change drives this step ([`drive`]). A workspace too.
    driven: Vec<Driven>,
    pub(super) contacts: Contacts,
}

/// What rapier keeps from one step to the next.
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
}

/// What a rebuild charges before it makes each part of physics, in bytes ([`rebuild`]).
///
/// Each is rapier's part and the engine's link to it, twice for their sets' room to double, and
/// what rapier's islands, broad phase and joint graph keep for it. A body's covers its box, sphere
/// and capsule. A mesh collider is charged by its model's triangles. A debug build made a body of
/// 3,360 bytes, a character of 3,070, a joint of 2,840 and a mesh's triangle of 590
/// (`rebuilt_physics_is_charged_for_what_it_makes`).
const MADE_BODY: usize = 2 * (size_of::<RigidBody>() + size_of::<Linked>()) + 3 * MADE_COLLIDER;
const MADE_CHARACTER: usize = 2 * (size_of::<RigidBody>() + size_of::<Character>() + MADE_COLLIDER);
const MADE_JOINT: usize = 4 * (size_of::<ImpulseJoint>() + size_of::<Jointed>()) + 256;
const MADE_COLLIDER: usize = 2 * size_of::<Collider>() + 512;
const MADE_TRIANGLE: usize = 768;

/// An entity's body, with its components as the last step left them, or as it took them in.
/// A change since then is a game's or an edit's. The next step takes it in.
#[derive(Clone)]
struct Linked {
    entity: Entity,
    body: RigidBodyHandle,
    /// Colliders of its `BoxCollider3D`, `SphereCollider3D`, `CapsuleCollider3D` and
    /// `MeshCollider3D`, in that order, for those it has.
    colliders: [Option<ColliderHandle>; 4],
    rigid_body: RigidBody3D,
    transform: Transform,
    box_collider: Option<BoxCollider3D>,
    sphere_collider: Option<SphereCollider3D>,
    capsule_collider: Option<CapsuleCollider3D>,
    mesh_collider: Option<MeshCollider3D>,
    /// Surfaces of the model its mesh collider was made of. A model read again replaces them, and
    /// the collider is remade.
    surfaces: Option<Arc<Vec<Surface>>>,
}

impl Link for Linked {
    fn entity(&self) -> Entity {
        self.entity
    }
}

impl Default for Physics3D {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.81, 0.0),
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
        }
    }
}

impl Clone for Physics3D {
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
        }
    }

    /// Copies `source` into this one's memory where rapier's types allow.
    ///
    /// It keeps its own character workspace, but not rapier's. rapier's pipeline keeps the joints
    /// it last solved and the solver's layout for them. It keeps them by counts the copied joint
    /// set restores. So a kept pipeline would solve another world's joints or gone ones. A new
    /// pipeline reallocates in the next step.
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

/// What a snapshot file holds of [`Physics3D`]. `R` is rapier's state, owned or borrowed.
///
/// - Gravity.
/// - rapier's state through its own serialization, which continues exactly.
/// - Each body, character and joint with its entity's ID.
/// - IDs of entities warned of as children, or as controllers that aren't characters.
/// - Contacts and events.
///
/// Missing joints or contacts read as none, and a missing speed cap as 400. So a world saved
/// without them loads.
#[derive(Serialize, Deserialize)]
struct SavedPhysics<R> {
    gravity: [f32; 3],
    #[serde(default = "max_speed")]
    max_speed: f32,
    rapier: R,
    linked: Vec<SavedLinked>,
    children: Vec<Option<u64>>,
    characters: Vec<SavedCharacter>,
    character_children: Vec<Option<u64>>,
    unmoved: Vec<Option<u64>>,
    #[serde(default)]
    joints: Vec<SavedJoint>,
    #[serde(default)]
    contacts: SavedContacts,
}

/// A body in a snapshot file.
///
/// - Its entity's ID: none if the entity went since the last step. The next step takes the body
///   out.
/// - Handles.
/// - The components, as a recording's text writes values. A changed component type is then
///   matched the same way as the component.
#[derive(Serialize, Deserialize)]
struct SavedLinked {
    entity: Option<u64>,
    body: RigidBodyHandle,
    colliders: [Option<ColliderHandle>; 4],
    rigid_body: String,
    transform: String,
    box_collider: Option<String>,
    sphere_collider: Option<String>,
    capsule_collider: Option<String>,
    mesh_collider: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct SavedCharacter {
    entity: Option<u64>,
    body: RigidBodyHandle,
    collider: ColliderHandle,
    controller: String,
    transform: String,
    capsule: String,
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
impl Saved for Physics3D {
    const NAME: &'static str = "Physics3D";

    /// What another run's text takes: contacts and their events, as 2D's do
    /// ([`Physics2D::GROWTH`](super::Physics2D)).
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
            sphere_collider: linked.sphere_collider.as_ref().map(|it| value(it)),
            capsule_collider: linked.capsule_collider.as_ref().map(|it| value(it)),
            mesh_collider: linked.mesh_collider.as_ref().map(|it| value(it)),
        });
        let characters = self
            .characters
            .linked
            .iter()
            .map(|character| SavedCharacter {
                entity: id(character.entity),
                body: character.body,
                collider: character.collider,
                controller: value(&character.controller),
                transform: value(&character.transform),
                capsule: value(&character.capsule),
            });
        let joints = joint::save(&self.joints, id, value);
        let ids = |entities: &[Entity]| entities.iter().map(|&entity| id(entity)).collect();
        let saved = SavedPhysics {
            gravity: self.gravity.to_array(),
            max_speed: self.max_speed,
            rapier: &self.rapier,
            linked: linked.collect(),
            children: ids(&self.links.children),
            characters: characters.collect(),
            character_children: ids(&self.characters.children),
            unmoved: ids(&self.unmoved),
            joints,
            contacts: self.contacts.save(),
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
        let sent: Sent<[f32; 3]> =
            ron::from_str(text).map_err(|error| Error::new("physics.load", error.to_string()))?;
        let gravity = Vec3::from_array(sent.gravity);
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
        fn collider<C: Component>(world: &World, text: Option<String>) -> Result<Option<C>> {
            let read = text.map(|text| world.component_from_text(&text));
            read.transpose()
        }
        let mut linked = Vec::with_capacity(saved.linked.len());
        for body in saved.linked {
            let entity = entity(body.entity);
            let mesh_collider = collider(world, body.mesh_collider)?;
            let alive = entity != Entity::DEAD;
            let made_of = mesh_collider
                .filter(|_| alive)
                .and_then(|_| surfaces(world, entity));
            linked.push(Linked {
                entity,
                body: body.body,
                colliders: body.colliders,
                rigid_body: world.component_from_text(&body.rigid_body)?,
                transform: world.component_from_text(&body.transform)?,
                box_collider: collider(world, body.box_collider)?,
                sphere_collider: collider(world, body.sphere_collider)?,
                capsule_collider: collider(world, body.capsule_collider)?,
                mesh_collider,
                surfaces: made_of,
            });
        }
        let mut characters = Vec::with_capacity(saved.characters.len());
        for character in saved.characters {
            characters.push(Character {
                entity: entity(character.entity),
                body: character.body,
                collider: character.collider,
                controller: world.component_from_text(&character.controller)?,
                transform: world.component_from_text(&character.transform)?,
                capsule: world.component_from_text(&character.capsule)?,
            });
        }
        // A step reaches rapier by the links' handles. A snapshot file edited or broken may
        // name them wrongly. So each body must be there and linked once, name its entity like its
        // link does (casts find it by that), and have its colliders on it. Each entity must be
        // linked once. Then rapier may hold only what's named (`checks`).
        let refused = |entity: Entity, what: &str| {
            let who = world.id(entity);
            let who = who.map_or_else(|| "an entity gone".to_owned(), |id| format!("entity {id}"));
            Error::new("physics.load", format!("{who}'s body {what}"))
        };
        let rapier = &saved.rapier;
        let body_of = |it: &Linked| -> Claim {
            (
                it.entity,
                it.body,
                it.colliders.iter().flatten().copied().collect(),
            )
        };
        let character_of = |it: &Character| -> Claim { (it.entity, it.body, vec![it.collider]) };
        let claims: Vec<Claim> = (linked.iter().map(body_of))
            .chain(characters.iter().map(character_of))
            .collect();
        let mut bodies = HashSet::with_capacity(claims.len());
        let mut entities = HashSet::with_capacity(claims.len());
        for &(entity, body, ref colliders) in &claims {
            let Some(rigid_body) = rapier.bodies.get(body).filter(|_| bodies.insert(body)) else {
                let what = "names no rigid body of rapier's, or another body's";
                return Err(refused(entity, what));
            };
            let alive = entity != Entity::DEAD;
            if alive && rigid_body.user_data != u128::from(entity.to_bits()) {
                return Err(refused(entity, "names another entity in rapier's state"));
            }
            if alive && !entities.insert(entity) {
                return Err(refused(entity, "is its second"));
            }
            let on = |collider: &ColliderHandle| {
                rapier.colliders.get(*collider).and_then(Collider::parent) == Some(body)
            };
            if !colliders.iter().all(on) {
                let what = "names a collider that isn't on its rigid body";
                return Err(refused(entity, what));
            }
        }
        let joints = joint::load(saved.joints, &rapier.impulse_joints, world, entity)?;
        checks::check(rapier, &saved.gravity, &claims, &joints.linked, world)?;
        saved.rapier.parameters = checks::parameters(saved.max_speed);
        let entities = |ids: Vec<Option<u64>>| ids.into_iter().map(entity).collect();
        let links = Links::new(linked, entities(saved.children));
        let links = links.map_err(|twice| refused(twice, "is its second"))?;
        let characters = Links::new(characters, entities(saved.character_children));
        let characters = characters.map_err(|twice| refused(twice, "is its second"))?;
        Ok(Self {
            gravity: Vec3::from_array(saved.gravity),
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
        })
    }
}

/// Steps `world`'s 3D physics a tick ([`step_physics`](crate::step_physics)), adding
/// [`Physics3D`] first if there's a [`RigidBody3D`] or [`CharacterController3D`] and no
/// `Physics3D`.
pub(super) fn step(world: &mut World) {
    if world.resource::<Physics3D>().is_none() {
        if !needs_physics(world) {
            return;
        }
        world.insert_resource(Physics3D::default());
    }
    world.resource_scope(|world, physics: &mut Physics3D| physics.step(world));
}

/// Whether a step would give `world` a [`Physics3D`] it lacks: it has a body or a character.
fn needs_physics(world: &World) -> bool {
    world.query::<&RigidBody3D>().next().is_some()
        || world.query::<&CharacterController3D>().next().is_some()
}

/// Makes `world`'s 3D physics again from its components ([`rebuild`](super::rebuild)), where it
/// has a [`Physics3D`] or a step would give it one.
///
/// What `warned` warned of isn't warned of again, or else what the physics it had warned of.
///
/// Fails with `snapshot.too_large` past `budget`, putting the physics it had back.
pub(super) fn rebuild(
    world: &mut World,
    budget: &Budget,
    warned: Option<&Physics3D>,
) -> Result<()> {
    let (mut had, kept) = match world.remove_resource::<Physics3D>() {
        Some(had) => (had, true),
        None if needs_physics(world) => (Physics3D::default(), false),
        None => return Ok(()),
    };
    let mut made = Physics3D {
        gravity: had.gravity,
        max_speed: had.max_speed,
        contacts: std::mem::take(&mut had.contacts),
        ..Physics3D::default()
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

impl Physics3D {
    /// Takes in changes, moves characters, steps rapier, and writes back.
    ///
    /// Joints are taken in after the bodies and characters they join. Characters move as far as
    /// what they move into lets them. Stepping rapier carries them there.
    fn step(&mut self, world: &mut World) {
        self.take_in(world);
        self.move_characters(world);
        self.step_rapier();
        self.release_driven();
        self.contacts.take(world, touching(&self.rapier));
        self.write_back(world);
        self.write_back_characters(world);
    }

    /// Takes in what changed since the last step: bodies, characters and joints
    /// ([`step_physics`](crate::step_physics)).
    ///
    /// A rebuild charges what it makes ([`Rapier::charge`]), and makes nothing past its budget.
    fn take_in(&mut self, world: &World) {
        self.unlink_gone(world);
        self.unlink_gone_characters(world);
        let rapier = &mut self.rapier;
        let driven = &mut self.driven;
        driven.clear();
        let cap = normalized_speed(self.max_speed, rapier.parameters.length_unit)
            * rapier.parameters.length_unit;
        let refused = |entity| {
            (unfinite::<Transform>(world, entity, "Transform"))
                .or_else(|| unfinite::<RigidBody3D>(world, entity, "RigidBody3D"))
                .or_else(|| unfinite::<BoxCollider3D>(world, entity, "BoxCollider3D"))
                .or_else(|| unfinite::<SphereCollider3D>(world, entity, "SphereCollider3D"))
                .or_else(|| unfinite::<CapsuleCollider3D>(world, entity, "CapsuleCollider3D"))
                .or_else(|| unfinite::<MeshCollider3D>(world, entity, "MeshCollider3D"))
        };
        self.links
            .find::<RigidBody3D>(world, "RigidBody3D", refused, |links, entity| {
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
    }

    /// Puts each collider into rapier's broad phase where it is, as a step leaves it.
    ///
    /// So characters and casts find colliders made since the last step before the next. The next
    /// step takes them as changed, as it takes those a step moved.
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
            &(),
            &(),
        );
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

    /// Takes out each body whose entity is gone, lost its `RigidBody3D` or `Transform`, or came
    /// under a parent. The rest keep their order.
    fn unlink_gone(&mut self, world: &World) {
        let rapier = &mut self.rapier;
        self.links.retain(|linked| {
            let entity = linked.entity;
            let has = world.get::<RigidBody3D>(entity).is_some()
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
    /// It writes each only if it changed, so a sleeping body leaves its rows unchanged. The
    /// renderer's scene would write changed rows to the GPU again.
    fn write_back(&mut self, world: &mut World) {
        for linked in &mut self.links.linked {
            let body = &self.rapier.bodies[linked.body];
            if body.body_type() == RigidBodyType::Fixed {
                continue;
            }
            // Rapier's rotation and velocities are `f64` and the components' are `f32`. A step
            // takes them in only once they change from what was written.
            let at = DVec3::from_array(body.translation().to_array());
            let turned = Quat::from_array(body.rotation().to_array().map(|x| x as f32));
            let velocity = Vec3::from_array(body.linvel().to_array().map(|x| x as f32));
            let angular_velocity = Vec3::from_array(body.angvel().to_array().map(|x| x as f32));
            // The components as this step took them in. A refused transform stays as it was, so
            // its NaNs aren't kept.
            let (was, went) = (&linked.transform, &linked.rigid_body);
            if (at, turned) != (was.translation, was.rotation) {
                let transform = world.get_mut::<Transform>(linked.entity);
                let transform = transform.expect("linked this step: alive, with one");
                transform.translation = at;
                transform.rotation = turned;
                linked.transform.translation = at;
                linked.transform.rotation = turned;
            }
            if (velocity, angular_velocity) != (went.velocity, went.angular_velocity) {
                let rigid_body = world.get_mut::<RigidBody3D>(linked.entity);
                let rigid_body = rigid_body.expect("linked this step: alive, with one");
                rigid_body.velocity = velocity;
                rigid_body.angular_velocity = angular_velocity;
                linked.rigid_body = *rigid_body;
            }
        }
    }

    /// Only 3D's part of [`World::contacts`].
    pub fn contacts(&self) -> impl Iterator<Item = Contact> + '_ {
        self.contacts.touching()
    }

    /// Only 3D's part of [`World::contact_events`].
    pub fn contact_events(&self) -> impl Iterator<Item = ContactEvent> + '_ {
        self.contacts.events()
    }

    /// Each character and what it hit as it moved in the last step, one pair per hit.
    #[cfg(feature = "dev")]
    fn character_hits(&self) -> impl Iterator<Item = (Entity, Entity)> + '_ {
        (self.touched.iter()).filter_map(|&(character, hit, ..)| Some((character, hit?)))
    }

    fn body_of(&self, entity: Entity) -> Option<RigidBodyHandle> {
        let body = self.links.get(entity).map(|linked| linked.body);
        body.or_else(|| self.characters.get(entity).map(|character| character.body))
    }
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

/// Adds what `entity` touches by 3D physics to `out`, each with whether it's a sensor's touch.
/// See [`touching`](super::touching).
///
/// The last step's contacts and characters' hits hold between bodies that haven't changed since. A
/// body or character whose transform or colliders were set since is tested where it is now,
/// against every other collider. Its colliders are made afresh from its components where they or
/// its scale changed.
#[cfg(feature = "dev")]
pub(super) fn touching_now(world: &World, entity: Entity, out: &mut Vec<(Entity, bool)>) {
    let Some(physics) = world.resource::<Physics3D>() else {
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
        let moved = transform.translation != was.translation || turned;
        let rescaled = transform.scale != was.scale;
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
            let turn = if turned {
                rotation(transform.rotation)
            } else {
                *body.rotation()
            };
            Pose::from_parts(at(transform.translation), turn)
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
///
/// A mesh collider is made afresh only if its component or scale changed, not for a model read
/// again.
#[cfg(feature = "dev")]
fn changed(rapier: &Rapier, linked: &Linked, world: &World) -> Option<Changed> {
    let entity = linked.entity;
    let transform = kept(*world.get::<Transform>(entity)?, linked.transform);
    let scale = transform.scale;
    let box_collider = world.get::<BoxCollider3D>(entity).copied();
    let box_collider = kept_collider(box_collider, linked.box_collider);
    let sphere_collider = world.get::<SphereCollider3D>(entity).copied();
    let sphere_collider = kept_collider(sphere_collider, linked.sphere_collider);
    let capsule_collider = world.get::<CapsuleCollider3D>(entity).copied();
    let capsule_collider = kept_collider(capsule_collider, linked.capsule_collider);
    let mesh_collider = world.get::<MeshCollider3D>(entity).copied();
    let mesh_collider = kept_collider(mesh_collider, linked.mesh_collider);
    let rescaled = scale != linked.transform.scale;
    // Only colliders the last step's no longer hold are made, because a mesh collider costs.
    let remade = |same: bool| !same || rescaled;
    let [boxed, round, capsuled, meshed] = linked.colliders;
    let same = box_collider == linked.box_collider;
    let made = box_collider
        .filter(|_| remade(same))
        .map(|it| it.collider(scale));
    let boxed = (boxed, same, made);
    let same = sphere_collider == linked.sphere_collider;
    let made = sphere_collider
        .filter(|_| remade(same))
        .map(|it| it.collider(scale));
    let round = (round, same, made);
    let same = capsule_collider == linked.capsule_collider;
    let made = capsule_collider
        .filter(|_| remade(same))
        .map(|it| it.collider(scale));
    let capsuled = (capsuled, same, made);
    let same = mesh_collider == linked.mesh_collider;
    let made = mesh_collider.filter(|_| remade(same));
    let made = made.and_then(|it| it.made(world, entity, scale));
    let meshed = (meshed, same, made);
    Changed::of(
        rapier,
        (entity, linked.body),
        (transform, linked.transform),
        [boxed, round, capsuled, meshed],
    )
}

/// `character` as its entity's components are now, if its transform or capsule were set or its
/// capsule taken away since the last step. Like [`changed`].
#[cfg(feature = "dev")]
fn changed_character(rapier: &Rapier, character: &Character, world: &World) -> Option<Changed> {
    let entity = character.entity;
    let transform = kept(*world.get::<Transform>(entity)?, character.transform);
    let capsule = world.get::<CapsuleCollider3D>(entity).copied();
    let capsule = kept_collider(capsule, Some(character.capsule));
    let same = capsule == Some(character.capsule);
    let rescaled = transform.scale != character.transform.scale;
    // A character that lost its capsule has none until the next step takes it out.
    let made = capsule
        .filter(|_| !same || rescaled)
        .map(|it| it.collider(transform.scale));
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
    let Some(physics) = world.resource::<Physics3D>() else {
        return;
    };
    let rapier = &physics.rapier;
    for pair in rapier.narrow_phase.contact_pairs() {
        let entity = body_entity(rapier, pair.collider1);
        for manifold in pair.solver_manifolds() {
            let n = manifold.data.normal;
            let normal = DVec3::new(n.x, n.y, n.z);
            for contact in &manifold.data.solver_contacts {
                let (a, b) = manifold
                    .data
                    .solver_contact_world_points(contact, &rapier.bodies);
                let middle = DVec3::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0, (a.z + b.z) / 2.0);
                each(entity, middle, normal);
            }
        }
    }
    for &(entity, _, at, normal) in &physics.touched {
        let [at, normal] = [at, normal].map(|v| DVec3::new(v.x, v.y, v.z));
        each(Some(entity), at, normal);
    }
}

/// Body user data: how casts and contacts find the entity.
fn user_data(entity: Entity) -> u128 {
    u128::from(entity.to_bits())
}

fn make_body(rapier: &mut Rapier, world: &World, entity: Entity) -> Linked {
    let rigid_body = *world.get::<RigidBody3D>(entity).expect("found with one");
    let transform = *world.get::<Transform>(entity).expect("found with one");
    let at = Pose::from_parts(at(transform.translation), rotation(transform.rotation));
    let mut built = RigidBodyBuilder::new(body_type(rigid_body.body_type))
        .pose(at)
        .linvel(vector(rigid_body.velocity))
        .angvel(vector(rigid_body.angular_velocity))
        .ccd_enabled(rigid_body.continuous_collision)
        .user_data(user_data(entity));
    if rigid_body.fixed_rotation {
        built = built.lock_rotations();
    }
    let body = rapier.bodies.insert(built);
    let box_collider = world.get::<BoxCollider3D>(entity).copied();
    let sphere_collider = world.get::<SphereCollider3D>(entity).copied();
    let capsule_collider = world.get::<CapsuleCollider3D>(entity).copied();
    let mesh_collider = world.get::<MeshCollider3D>(entity).copied();
    // A rebuild charges a mesh before it's made, by its model's triangles.
    let triangles = |_: &MeshCollider3D| {
        let nodes = model_of(world, entity).and_then(|model| world.assets().nodes(model));
        let triangles = nodes.map_or(0, |nodes| nodes.triangle_count());
        rapier.charge(MADE_COLLIDER + triangles.saturating_mul(MADE_TRIANGLE))
    };
    let (meshed, surfaces) = (mesh_collider.filter(triangles)).map_or((None, None), |mesh| {
        mesh.collider(world, entity, transform.scale)
    });
    let mut colliders = [None; 4];
    let made = [
        box_collider.map(|made| made.collider(transform.scale)),
        sphere_collider.map(|made| made.collider(transform.scale)),
        capsule_collider.map(|made| made.collider(transform.scale)),
        meshed,
    ];
    for (handle, made) in colliders.iter_mut().zip(made) {
        replace(rapier, handle, made, body);
    }
    Linked {
        entity,
        body,
        colliders,
        rigid_body,
        transform,
        box_collider,
        sphere_collider,
        capsule_collider,
        mesh_collider,
        surfaces,
    }
}

/// Takes into `linked`'s body what changed in its components since the last step left them.
///
/// It wakes the body. A component that isn't finite is taken as it was ([`Links`] refuses it).
/// Its mesh collider is remade when its model is read again. The exception is a mesh collider
/// restored from a snapshot before its model's surfaces were there. That collider keeps the
/// snapshot's shape and contacts if the surfaces, once they come, make the same shape.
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
    let rigid_body = *world.get::<RigidBody3D>(entity).expect("found with one");
    let rigid_body = kept(rigid_body, linked.rigid_body);
    let transform = *world.get::<Transform>(entity).expect("found with one");
    let transform = kept(transform, linked.transform);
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
        body.set_angvel(vector(rigid_body.angular_velocity), true);
    }
    let moved = transform.translation != linked.transform.translation;
    let turned = transform.rotation != linked.transform.rotation;
    let was_at = *body.position();
    let to = Pose::from_parts(
        if moved {
            at(transform.translation)
        } else {
            was_at.translation
        },
        if turned {
            rotation(transform.rotation)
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
                body.set_translation(at(transform.translation), true);
            }
            if turned {
                body.set_rotation(rotation(transform.rotation), true);
            }
        }
    }
    let box_collider = world.get::<BoxCollider3D>(entity).copied();
    let box_collider = kept_collider(box_collider, linked.box_collider);
    let sphere_collider = world.get::<SphereCollider3D>(entity).copied();
    let sphere_collider = kept_collider(sphere_collider, linked.sphere_collider);
    let capsule_collider = world.get::<CapsuleCollider3D>(entity).copied();
    let capsule_collider = kept_collider(capsule_collider, linked.capsule_collider);
    let mesh_collider = world.get::<MeshCollider3D>(entity).copied();
    let mesh_collider = kept_collider(mesh_collider, linked.mesh_collider);
    let rescaled = transform.scale != linked.transform.scale;
    let [boxed, round, capsuled, meshed] = &mut linked.colliders;
    if box_collider != linked.box_collider || rescaled {
        let made = box_collider.map(|made| made.collider(transform.scale));
        replace(rapier, boxed, made, linked.body);
    }
    if sphere_collider != linked.sphere_collider || rescaled {
        let made = sphere_collider.map(|made| made.collider(transform.scale));
        replace(rapier, round, made, linked.body);
    }
    if capsule_collider != linked.capsule_collider || rescaled {
        let made = capsule_collider.map(|made| made.collider(transform.scale));
        replace(rapier, capsuled, made, linked.body);
    }
    let now = mesh_collider.and_then(|_| surfaces(world, entity));
    let remodeled = match (&now, &linked.surfaces) {
        (Some(now), Some(was)) => !Arc::ptr_eq(now, was),
        // Restored with its shape before its model's surfaces were there. It is kept, with its
        // contacts, if the surfaces would make that shape. It is remade if the model has changed
        // since, as the model's file may.
        (Some(now), None) if meshed.is_some() => {
            let restored = meshed.and_then(|meshed| rapier.colliders.get(meshed));
            let same = restored.is_some_and(|it| made_of(it, world, entity, transform.scale));
            if same {
                linked.surfaces = Some(Arc::clone(now));
            }
            !same
        }
        (now, was) => now.is_some() != was.is_some(),
    };
    if mesh_collider != linked.mesh_collider || rescaled || remodeled {
        let (made, surfaces) = mesh_collider.map_or((None, None), |mesh| {
            mesh.collider(world, entity, transform.scale)
        });
        replace(rapier, meshed, made, linked.body);
        linked.surfaces = surfaces;
    }
    linked.rigid_body = rigid_body;
    linked.transform = transform;
    linked.box_collider = box_collider;
    linked.sphere_collider = sphere_collider;
    linked.capsule_collider = capsule_collider;
    linked.mesh_collider = mesh_collider;
}

impl Finite for RigidBody3D {
    fn finite(&self) -> bool {
        self.velocity.is_finite() && self.angular_velocity.is_finite()
    }
}

impl Finite for BoxCollider3D {
    fn finite(&self) -> bool {
        let numbers = [self.density, self.friction, self.restitution];
        self.offset.is_finite() && self.size.is_finite() && numbers.iter().all(|it| it.is_finite())
    }
}

impl Finite for SphereCollider3D {
    fn finite(&self) -> bool {
        let numbers = [self.radius, self.density, self.friction, self.restitution];
        self.offset.is_finite() && numbers.iter().all(|it| it.is_finite())
    }
}

impl Finite for CapsuleCollider3D {
    fn finite(&self) -> bool {
        let numbers = [
            self.height,
            self.radius,
            self.density,
            self.friction,
            self.restitution,
        ];
        self.offset.is_finite() && numbers.iter().all(|it| it.is_finite())
    }
}

impl Finite for MeshCollider3D {
    fn finite(&self) -> bool {
        self.friction.is_finite() && self.restitution.is_finite()
    }
}

/// A kinematic body a transform's change drives this step: its handle, where the change put it,
/// and its velocities to go at again after the step.
type Driven = (RigidBodyHandle, Pose, Vector, Vector);

/// The velocities that take a kinematic `body` to `to` in a step, if a step can.
///
/// A game or edit that sets a kinematic body's transform, such as a tween, moves it this way. What
/// it carries and pushes, characters included, sees it move rather than appear there. It can't
/// once it would go faster than `cap`, the speed cap, or turn more than an eighth of a turn,
/// rapier's limit in a step. The step after, it goes at its own velocities again.
fn drive(body: &RigidBody, to: Pose, cap: f64) -> Option<(Vector, Vector)> {
    let step = Tick::DT.as_secs_f64();
    let poses = RigidBodyPosition {
        position: *body.position(),
        next_position: to,
    };
    let velocities = poses.interpolate_velocity(1.0 / step, body.local_center_of_mass());
    let (linvel, angvel) = (velocities.linvel, velocities.angvel);
    let reached = linvel.length() <= cap && angvel.length() * step <= FRAC_PI_4;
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

/// Gives `each` the outline and entity ID of each [`BoxCollider3D`], [`SphereCollider3D`] and
/// [`CapsuleCollider3D`] on an entity with a [`Transform`], by table, then row.
///
/// An outline sits where the entity draws this frame per `drawn_transforms`: between ticks, carried
/// by ancestors. It is shaped like physics shapes the collider. A collider is outlined whether or
/// not physics moves the entity (no [`RigidBody3D`], or under a parent), so what's being made
/// shows.
pub(super) fn outlines(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    each: &mut impl FnMut(Outline, u64),
) {
    let (Some(transform), boxed, round, capsuled) = (
        world.component::<Transform>(),
        world.component::<BoxCollider3D>(),
        world.component::<SphereCollider3D>(),
        world.component::<CapsuleCollider3D>(),
    ) else {
        return;
    };
    for (index, table) in world.tables().iter().enumerate() {
        let boxes = boxed.and_then(|id| table.column::<BoxCollider3D>(id));
        let spheres = round.and_then(|id| table.column::<SphereCollider3D>(id));
        let capsules = capsuled.and_then(|id| table.column::<CapsuleCollider3D>(id));
        if boxes.is_none() && spheres.is_none() && capsules.is_none() || !table.has(transform) {
            continue;
        }
        for (row, &entity) in table.entities().iter().enumerate() {
            let matrix = drawn_transforms.matrix(index, row);
            let id = world.id(entity).expect("a table's rows are alive").get();
            if let Some(boxes) = boxes {
                let BoxCollider3D { offset, size, .. } = boxes[row];
                let placed = matrix * Mat4::from_translation(offset) * Mat4::from_scale(size);
                each(Outline::Cuboid(placed), id);
            }
            let (scales, rotation, _) = matrix.to_scale_rotation_translation();
            if let Some(spheres) = spheres {
                let SphereCollider3D { offset, radius, .. } = spheres[row];
                let middle = matrix.transform_point3(offset);
                let radius = radius * scales.abs().max_element();
                let placed =
                    Mat4::from_scale_rotation_translation(Vec3::splat(radius), rotation, middle);
                each(Outline::Sphere(placed), id);
            }
            if let Some(capsules) = capsules {
                let capsule = capsules[row];
                let middle = matrix.transform_point3(capsule.offset);
                let (radius, half) = capsule.shape(scales);
                let placed = Mat4::from_rotation_translation(rotation, middle);
                each(
                    Outline::Capsule {
                        placed,
                        radius,
                        half,
                    },
                    id,
                );
            }
        }
    }
}

/// `rotation` as rapier's, normalized so its shapes keep their sizes. No turn if it has no length.
fn rotation(rotation: Quat) -> Rotation {
    let unit = Vec4::from(rotation).try_normalize();
    unit.map_or(Rotation::IDENTITY, |unit| {
        Rotation::from_array(unit.as_dvec4().to_array())
    })
}

/// `v` as rapier's vector of `f64`s. rapier's vector comes from another glam.
fn vector(v: Vec3) -> Vector {
    Vector::from_array(v.as_dvec3().to_array())
}

pub(super) fn at(v: DVec3) -> Vector {
    Vector::from_array(v.to_array())
}

#[cfg(test)]
mod tests {
    use rapier3d::prelude::FixedJointBuilder;

    use super::super::tests::edited;
    use super::*;
    use crate::interpolation::Past;
    use crate::placed::Placed;

    /// A floor 10 units across and deep and a unit tall, its top at y 0.5, static.
    pub(super) fn floor(world: &mut World) -> Entity {
        let at = Transform {
            scale: Vec3::new(10.0, 1.0, 10.0),
            ..Transform::IDENTITY
        };
        let body = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        world.spawn((at, body, BoxCollider3D::default()))
    }

    /// A dynamic unit box at `at`, turned by `rotation`.
    pub(super) fn crate_at(world: &mut World, at: Vec3, rotation: Quat) -> Entity {
        let at = Transform {
            translation: at.as_dvec3(),
            rotation,
            ..Transform::IDENTITY
        };
        world.spawn((at, RigidBody3D::default(), BoxCollider3D::default()))
    }

    pub(super) use super::super::tests::{step, transform};

    /// Whether `a` turns as `b` does, within about a tenth of a degree.
    fn turned_as(a: Quat, b: Quat) -> bool {
        a.angle_between(b) < 2e-3
    }

    /// A dropped box falls, lands and rests on a floor where it fell, unturned, its scale
    /// unchanged. The static floor stays as it was.
    #[test]
    fn a_box_falls_onto_a_floor_and_rests_on_it() {
        let mut world = World::default();
        let floor = floor(&mut world);
        let dropped = crate_at(&mut world, Vec3::new(0.5, 3.0, -0.25), Quat::IDENTITY);
        step(&mut world, 16);
        let falling = transform(&world, dropped);
        assert!(falling.translation.y < 3.0, "{falling:?}");
        let body = *world.get::<RigidBody3D>(dropped).expect("alive");
        assert!(body.velocity.y < -1.0, "{body:?}");
        step(&mut world, 240);
        let rested = transform(&world, dropped);
        let on_top = Vec3::new(0.5, 1.0, -0.25);
        assert!(
            rested.translation.abs_diff_eq(on_top.as_dvec3(), 0.02),
            "on the floor's top: {rested:?}"
        );
        assert!(turned_as(rested.rotation, Quat::IDENTITY), "{rested:?}");
        assert_eq!(rested.scale, Vec3::ONE);
        let body = *world.get::<RigidBody3D>(dropped).expect("alive");
        assert!(body.velocity.length() < 0.01, "at rest: {body:?}");
        assert_eq!(
            transform(&world, floor),
            Transform {
                scale: Vec3::new(10.0, 1.0, 10.0),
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
            let turned = Quat::from_rotation_x(0.3) * Quat::from_rotation_z(0.2);
            let dropped = crate_at(&mut world, Vec3::new(0.5, 3.0, -0.25), turned);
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
        let far = DVec3::new(1.0e6, -1.0e6, 1.0e6);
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

    /// A sleeping body leaves its entity's components unchanged, so change followers (the
    /// renderer's scene) have nothing to do for it.
    #[test]
    fn bodies_at_rest_change_nothing() {
        let mut world = World::default();
        floor(&mut world);
        let dropped = crate_at(&mut world, Vec3::new(0.0, 1.2, 0.0), Quat::IDENTITY);
        step(&mut world, 480);
        let physics = world.resource::<Physics3D>().expect("stepped");
        let linked = physics.links.linked.iter().find(|it| it.entity == dropped);
        let body = linked.expect("linked").body;
        assert!(physics.rapier.bodies[body].is_sleeping());
        world.advance();
        let tick = world.change_tick();
        step(&mut world, 8);
        let mut tables = world.tables().iter();
        let table = tables.find(|table| table.entities().contains(&dropped));
        let table = table.expect("in a table");
        let row = table
            .entities()
            .iter()
            .position(|&entity| entity == dropped);
        let row = row.expect("a row");
        for id in [
            world.component::<Transform>(),
            world.component::<RigidBody3D>(),
        ] {
            let changed = table.changed(id.expect("registered")).expect("a column");
            assert!(changed.row(row) < tick, "{} {tick}", changed.row(row));
        }
    }

    /// A NaN or infinity in a component is refused, and warned of once while it stays
    /// (`physics.not_finite`).
    ///
    /// It never reaches rapier, where it would spread through contacts.
    ///
    /// - A resting body with such a transform stays put through 30 steps, and its neighbor stays
    ///   finite. A character does likewise.
    /// - A falling body keeps falling from its last finite transform. That transform is written
    ///   over the refused value at the next step.
    /// - A velocity or box size keeps its last finite value.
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
        let resting = crate_at(&mut world, Vec3::new(0.0, 1.0, 0.0), Quat::IDENTITY);
        let touching = crate_at(&mut world, Vec3::new(1.0, 1.0, 0.0), Quat::IDENTITY);
        let walker = super::character::tests::character(&mut world, Vec3::new(-3.0, 1.52, 0.0));
        step(&mut world, 240);
        let body_of = |world: &World, entity| {
            let physics = world.resource::<Physics3D>().expect("stepped");
            physics.links.get(entity).expect("linked").body
        };
        let held = transform(&world, resting);
        let stood = transform(&world, walker);
        let nan = Quat::from_xyzw(0.0, f32::NAN, 0.0, 1.0);
        world.get_mut::<Transform>(resting).expect("alive").rotation = nan;
        world
            .get_mut::<Transform>(walker)
            .expect("alive")
            .translation
            .y = f64::from(f32::INFINITY);
        step(&mut world, 30);
        assert_eq!(warned(), 2, "once each, though they stepped 30 times");
        assert!(
            transform(&world, resting).rotation.is_nan(),
            "left to the game"
        );
        let physics = world.resource::<Physics3D>().expect("stepped");
        let body = &physics.rapier.bodies[body_of(&world, resting)];
        let at = DVec3::from_array(body.translation().to_array());
        assert!(
            body.is_sleeping() && body.rotation().is_finite(),
            "where it was"
        );
        assert!(at.abs_diff_eq(held.translation, 1e-4), "{at}");
        let character = physics.characters.get(walker).expect("linked");
        let stands = physics.rapier.bodies[character.body].translation();
        assert!(DVec3::from_array(stands.to_array()).abs_diff_eq(stood.translation, 1e-3));
        assert!(transform(&world, touching).translation.is_finite());
        world.get_mut::<Transform>(resting).expect("alive").rotation = Quat::IDENTITY;
        world
            .get_mut::<Transform>(resting)
            .expect("alive")
            .translation = DVec3::new(-1.0, 1.0, 2.0);
        step(&mut world, 1);
        let taken = transform(&world, resting).translation;
        assert!(
            taken.abs_diff_eq(DVec3::new(-1.0, 1.0, 2.0), 0.05),
            "{taken}"
        );
        // Falling, the body's position is written over the refused value.
        let falling = crate_at(&mut world, Vec3::new(3.0, 6.0, 0.0), Quat::IDENTITY);
        step(&mut world, 8);
        world
            .get_mut::<Transform>(falling)
            .expect("alive")
            .translation
            .y = f64::from(f32::NAN);
        step(&mut world, 1);
        assert_eq!(warned(), 1);
        let fell = transform(&world, falling).translation;
        assert!(fell.is_finite() && fell.y < 6.0 && fell.y > 4.0, "{fell}");
        // A velocity and a box's size keep their last values.
        let rigid_body = world.get_mut::<RigidBody3D>(touching).expect("alive");
        rigid_body.velocity = Vec3::new(f32::NAN, 0.0, 0.0);
        world
            .get_mut::<BoxCollider3D>(touching)
            .expect("alive")
            .size
            .x = f32::INFINITY;
        step(&mut world, 30);
        assert_eq!(warned(), 1, "once for both");
        let physics = world.resource::<Physics3D>().expect("stepped");
        let body = &physics.rapier.bodies[body_of(&world, touching)];
        assert!(body.linvel().is_finite() && body.translation().is_finite());
        let collider = body.colliders()[0];
        let aabb = physics.rapier.colliders[collider].compute_aabb();
        assert!(aabb.maxs.is_finite() && aabb.mins.is_finite(), "{aabb:?}");
        let spawned = Transform {
            translation: DVec3::new(f64::from(f32::NAN), 3.0, 0.0),
            ..Transform::IDENTITY
        };
        let unmade = world.spawn((spawned, RigidBody3D::default(), BoxCollider3D::default()));
        step(&mut world, 4);
        let physics = world.resource::<Physics3D>().expect("stepped");
        assert!(physics.links.get(unmade).is_none(), "not made");
        assert_eq!(warned(), 1);
        world
            .get_mut::<Transform>(unmade)
            .expect("alive")
            .translation
            .x = 3.0;
        step(&mut world, 1);
        let physics = world.resource::<Physics3D>().expect("stepped");
        assert!(physics.links.get(unmade).is_some(), "made once it's finite");
    }

    /// Boxes, spheres and capsules in turn, turned and overlapping, over a floor.
    fn pile(world: &mut World) -> Vec<Entity> {
        floor(world);
        let mut bodies = Vec::new();
        for i in 0..18u8 {
            let i = f32::from(i);
            let at = Vec3::new((i % 3.0) * 0.8 - 0.8, 1.5 + i * 0.7, (i % 2.0) * 0.8 - 0.4);
            let turned = Quat::from_rotation_x(i * 0.3) * Quat::from_rotation_z(i * 0.2);
            let body = crate_at(world, at, turned);
            if i % 3.0 != 0.0 {
                world.remove::<BoxCollider3D>(body).expect("alive");
                let added = if i % 3.0 == 1.0 {
                    world.insert(body, SphereCollider3D::default())
                } else {
                    let capsule = CapsuleCollider3D {
                        height: 1.2,
                        radius: 0.3,
                        ..CapsuleCollider3D::default()
                    };
                    world.insert(body, capsule)
                };
                added.expect("alive");
            }
            bodies.push(body);
        }
        bodies
    }

    /// A snapshot of moving, touching bodies, restored or copied, steps like its source did, bit
    /// for bit. The world holds all that physics carries between steps.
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
        remade.remove_resource::<Physics3D>();
        step(&mut remade, 60);
        assert_ne!(remade.hash(), went, "its bodies made again");
    }

    /// A world of moving, touching bodies, saved whole to text and loaded into another world,
    /// steps like the saved one did, bit for bit.
    ///
    /// An edit since the last step is taken by the next step.
    #[test]
    #[cfg(feature = "dev")]
    fn a_world_saved_whole_steps_as_it_did() {
        let mut world = World::seeded(7);
        world.register_saved::<Physics3D>().expect("saved");
        let bodies = pile(&mut world);
        step(&mut world, 40);
        // An edit since the last step.
        let pushed = world.get_mut::<RigidBody3D>(bodies[5]).expect("a body");
        pushed.velocity = Vec3::new(3.0, 1.0, -2.0);
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        assert!(text.contains("\nresource Physics3D "), "{text}");
        let mut loaded = World::seeded(1);
        for registered in [
            loaded.register::<Transform>(),
            loaded.register::<RigidBody3D>(),
            loaded.register::<BoxCollider3D>(),
            loaded.register::<SphereCollider3D>(),
            loaded.register::<CapsuleCollider3D>(),
            loaded.register_saved::<Physics3D>(),
        ] {
            registered.expect("registered");
        }
        let lines = (1..).zip(text.lines());
        let changes = loaded.load_whole(lines, true).expect("loaded");
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(loaded.hash(), world.hash(), "loaded");
        step(&mut world, 60);
        step(&mut loaded, 60);
        assert_eq!(loaded.hash(), world.hash(), "stepped on");
    }

    /// `world` with its physics made again from its components, unbounded, as a host does as it
    /// sends its world.
    fn rebuilt(world: &World) -> World {
        let mut copy = world.clone();
        let unbounded = Budget::default();
        crate::physics::rebuild(&mut copy, &unbounded, None).expect("unbounded");
        copy
    }

    /// Physics sent to another run holds only gravity, the speed cap and contacts. A client's
    /// world reads it and makes the rest from the entities it sees, and steps as the server's world
    /// without the hidden ones does once made again.
    ///
    /// The near crate and floor stay. A crate tied to another and a character are hidden, and so
    /// is a chain's far link, whose joint reached the near link's island.
    #[test]
    fn physics_sent_is_made_again_from_what_a_client_sees() {
        let mut world = World::seeded(3);
        let gravity = Vec3::new(0.5, -12.0, 0.0);
        world.insert_resource(Physics3D {
            gravity,
            ..Physics3D::default()
        });
        floor(&mut world);
        let near = crate_at(&mut world, Vec3::new(0.0, 3.0, 0.0), Quat::IDENTITY);
        let hidden = crate_at(&mut world, Vec3::new(4.0, 2.0, 0.0), Quat::IDENTITY);
        let tied = crate_at(&mut world, Vec3::new(4.0, 2.0, 1.5), Quat::IDENTITY);
        let walker = Transform {
            translation: DVec3::new(-3.0, 2.0, 0.0),
            ..Transform::IDENTITY
        };
        let controller = CharacterController3D::default();
        let walker = world.spawn((walker, controller, CapsuleCollider3D::default()));
        let link = crate_at(&mut world, Vec3::new(0.0, 1.0, -3.0), Quat::IDENTITY);
        let far = crate_at(&mut world, Vec3::new(1.5, 1.0, -3.0), Quat::IDENTITY);
        let mut tie = |a, b, anchor: Vec3| {
            let tie = Joint3D {
                body_a: Some(a),
                body_b: Some(b),
                anchor_a: anchor * 0.75,
                anchor_b: anchor * -0.75,
                ..Joint3D::default()
            };
            world.spawn(tie)
        };
        let ties = [tie(hidden, tied, Vec3::Z), tie(link, far, Vec3::X)];
        step(&mut world, 30);
        let gone = [hidden, tied, walker, far, ties[0], ties[1]];
        let hides = |entity: Entity| gone.contains(&entity);
        let physics = world.resource::<Physics3D>().expect("stepped");
        assert_eq!(physics.characters.linked.len(), 1);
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
        client.remove_resource::<Physics3D>();
        let read = Physics3D::load_sent(&sent, &client).expect("read");
        assert_eq!(read.gravity, gravity);
        client.insert_resource(read);
        let mut client = rebuilt(&client);
        let physics = client.resource::<Physics3D>().expect("made again");
        let held = (physics.rapier.bodies.len(), physics.characters.linked.len());
        assert_eq!(
            (held, physics.joints.linked.len()),
            ((3, 0), 0),
            "the floor's, the near crate's and the link's"
        );
        step(&mut client, 60);
        step(&mut server, 60);
        assert_eq!(client.hash(), server.hash());
        assert!(transform(&client, near).translation.y < 2.0, "it fell");
    }

    /// A rebuild charges at least the bytes it allocates, and less than four times them: for
    /// boxes, spheres and capsules, joints, characters, and copies of a model's mesh of 20,000
    /// triangles.
    #[test]
    fn rebuilt_physics_is_charged_for_what_it_makes() {
        let grid = {
            let side = 101u32;
            let height = |x: u32, z: u32| ((x * 7 + z * 13) % 5) as f32 * 0.1;
            let corners = (0..side * side).map(|at| {
                let (x, z) = (at % side, at / side);
                [x as f32, height(x, z), z as f32]
            });
            let squares = (0..side - 1).flat_map(|z| (0..side - 1).map(move |x| z * side + x));
            let indices =
                squares.flat_map(|at| [at, at + side, at + 1, at + 1, at + side, at + side + 1]);
            let surface = crate::model::tests::surface(
                corners.collect(),
                indices.collect(),
                Transform::IDENTITY,
            );
            let mut cx = crate::Context::seeded(7);
            let (model, _) = crate::model::tests::added(&mut cx, "grid", surface);
            (cx, model)
        };
        // The context holds the model's assets, which the world shares.
        let (cx, model) = grid;
        let mut meshes = cx.world().clone();
        for i in 0..4u8 {
            let at = Transform {
                translation: DVec3::new(f64::from(i) * 200.0, 0.0, 0.0),
                ..Transform::IDENTITY
            };
            let root = model.spawn(&mut meshes, at);
            let body = RigidBody3D {
                body_type: BodyType::Static,
                ..RigidBody3D::default()
            };
            meshes.insert(root, body).expect("alive");
            meshes
                .insert(root, MeshCollider3D::default())
                .expect("alive");
        }
        let mut bodies = World::seeded(3);
        for i in 0..333u16 {
            let at = Vec3::new(f32::from(i) * 2.0, 1.0, 0.0);
            crate_at(&mut bodies, at, Quat::IDENTITY);
            let round = crate_at(&mut bodies, at + Vec3::Z * 3.0, Quat::IDENTITY);
            bodies.remove::<BoxCollider3D>(round).expect("alive");
            bodies
                .insert(round, SphereCollider3D::default())
                .expect("alive");
            let long = crate_at(&mut bodies, at + Vec3::Z * 6.0, Quat::IDENTITY);
            bodies.remove::<BoxCollider3D>(long).expect("alive");
            bodies
                .insert(long, CapsuleCollider3D::default())
                .expect("alive");
        }
        let mut joints = World::seeded(3);
        for i in 0..500u16 {
            let at = |x| Vec3::new(f32::from(i) * 4.0 + x, 1.0, 0.0);
            let [a, b] = [0.0, 1.5].map(|x| crate_at(&mut joints, at(x), Quat::IDENTITY));
            let tie = Joint3D {
                body_a: Some(a),
                body_b: Some(b),
                ..Joint3D::default()
            };
            joints.spawn(tie);
        }
        let mut characters = World::seeded(3);
        for i in 0..1_000u16 {
            let at = Transform {
                translation: DVec3::new(f64::from(i) * 2.0, 1.0, 0.0),
                ..Transform::IDENTITY
            };
            let controller = CharacterController3D::default();
            characters.spawn((at, controller, CapsuleCollider3D::default()));
        }
        let kinds = [
            ("bodies", bodies),
            ("joints", joints),
            ("characters", characters),
            ("meshes", meshes),
        ];
        for (kind, mut world) in kinds {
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

    /// Casts find the colliders of physics made again from the components, as a joiner's is,
    /// before its first step: a resting crate, and the floor beside it.
    #[test]
    fn casts_find_colliders_in_physics_made_again_before_a_step() {
        let mut world = World::seeded(3);
        let ground = floor(&mut world);
        let dropped = crate_at(&mut world, Vec3::new(0.0, 3.0, 0.0), Quat::IDENTITY);
        step(&mut world, 120);
        let hits = |world: &World| {
            let down = |x| Ray::new(DVec3::new(x, 5.0, 0.0), Vec3::NEG_Y).within(10.0);
            let hit = |x| world.cast_ray(down(x)).map(|hit| hit.entity);
            (hit(0.0), hit(3.0))
        };
        assert_eq!(hits(&world), (Some(dropped), Some(ground)));
        assert_eq!(hits(&rebuilt(&world)), hits(&world));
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
        let physics = world.resource::<Physics3D>().expect("stepped");
        let text = physics.save(&world).expect("saved");
        Physics3D::load(&text, &world).expect("its own text loads");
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
            let refused = Physics3D::load(&changed, &world)
                .err()
                .map(|error| error.code());
            assert_eq!(refused, Some("physics.load"), "change {i}");
        }
    }

    /// Text whose rapier state holds more than its bodies, characters and joints name, or what
    /// the engine never makes, is refused (`physics.load`) for its reason, so it never steps.
    ///
    /// - Changes through rapier: a joint naming a missing body, a body listing another body's
    ///   collider, a collider and a body that nothing names, a joint no `Joint3D` names, a joint
    ///   moved to other bodies, multibody joints, gravity that isn't finite, and a body asking for
    ///   more solver iterations of either kind.
    /// - Changes to the text: rapier's bodies counting fewer than they hold, their free list
    ///   starting at a body, a body or a collider of a soft body, soft bodies' set changed, and two
    ///   joints' handles each reaching the other's joint.
    /// - Both: a joint joining bodies rapier lacks, as its `Joint3D` names them too.
    ///
    /// A load sets rapier's integration parameters to the engine's.
    #[test]
    fn rapier_state_beyond_what_physics_names_is_refused() {
        let mut world = World::seeded(7);
        let bodies = pile(&mut world);
        for [a, b] in [[0, 1], [2, 3]] {
            let joint = Joint3D {
                body_a: Some(bodies[a]),
                body_b: Some(bodies[b]),
                ..Joint3D::default()
            };
            world.spawn(joint);
        }
        step(&mut world, 4);
        let physics = world.resource::<Physics3D>().expect("stepped");
        let text = physics.save(&world).expect("saved");
        Physics3D::load(&text, &world).expect("its own text loads");
        let refused = |text: &str, says: &str| {
            let refused = Physics3D::load(text, &world).err();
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
                "holds 20 colliders, and its bodies name 19",
            ),
            (
                |saved| {
                    saved.rapier.bodies.insert(RigidBodyBuilder::dynamic());
                },
                "holds 20 rigid bodies, and its bodies name 19",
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
            ("free_list_head:", "len:", "1", "count 1 and hold 19"),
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
        let loaded = Physics3D::load(&changed, &world).expect("loaded");
        let written = |it: &IntegrationParameters| ron::to_string(it).expect("written");
        let engine = written(&physics.rapier.parameters);
        assert_eq!(written(&loaded.rapier.parameters), engine, "the engine's");
    }

    /// A world from another run whose physics holds rapier's state, such as an older host's, is
    /// never stepped from that state. Here its island manager names an awake island it lacks,
    /// which rapier's step would index past its islands. Its physics is refused and noted
    /// (`physics.load`), and made again from its components.
    #[test]
    fn rapier_state_from_another_run_is_never_stepped() {
        let mut world = World::seeded(7);
        world.register_saved::<Physics3D>().expect("saved");
        pile(&mut world);
        step(&mut world, 30);
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        let physics = world.resource::<Physics3D>().expect("stepped");
        let own = physics.save(&world).expect("saved");
        let broken = edited(&own, "islands:(", "awake_island:", "Some(4096)");
        assert_ne!(broken, own);
        let text = text.replacen(&format!(" {own}\n"), &format!(" {broken}\n"), 1);
        assert!(text.contains(&broken));
        let mut loaded = World::seeded(1);
        for registered in [
            loaded.register::<Transform>(),
            loaded.register::<RigidBody3D>(),
            loaded.register::<BoxCollider3D>(),
            loaded.register::<SphereCollider3D>(),
            loaded.register::<CapsuleCollider3D>(),
            loaded.register_saved::<Physics3D>(),
        ] {
            registered.expect("registered");
        }
        let lines = (1..).zip(text.lines());
        let budget = Budget::another_run();
        let changes = loaded.load_whole_within(lines, true, &budget);
        let changes = changes.expect("loaded");
        let noted = |change: &str| change.contains("Physics3D") && change.contains("`rapier`");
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
        assert_eq!(content, 0xc7bb_d25c_50b2_cc7d, "{content:#018x}");
    }

    /// Changes between steps to a body's position, turn, velocity, type and collider reach it.
    #[test]
    fn changes_between_steps_reach_the_bodies() {
        let mut world = World::default();
        floor(&mut world);
        let moved = crate_at(&mut world, Vec3::new(0.0, 1.0, 0.0), Quat::IDENTITY);
        step(&mut world, 4);
        let placed = Vec3::new(3.0, 1.0, -2.0);
        world
            .get_mut::<Transform>(moved)
            .expect("alive")
            .translation = placed.as_dvec3();
        step(&mut world, 1);
        let at = transform(&world, moved).translation;
        assert!(at.abs_diff_eq(placed.as_dvec3(), 1e-3), "{at}");
        world.get_mut::<RigidBody3D>(moved).expect("alive").velocity = Vec3::new(0.0, 8.0, 0.0);
        step(&mut world, 1);
        assert!(transform(&world, moved).translation.y > 1.1);
        let rigid_body = world.get_mut::<RigidBody3D>(moved).expect("alive");
        rigid_body.body_type = BodyType::Static;
        let held = transform(&world, moved);
        step(&mut world, 30);
        assert_eq!(transform(&world, moved), held, "static: where it was put");
        let rigid_body = world.get_mut::<RigidBody3D>(moved).expect("alive");
        rigid_body.body_type = BodyType::Dynamic;
        rigid_body.velocity = Vec3::ZERO;
        let collider = world.get_mut::<BoxCollider3D>(moved).expect("alive");
        collider.size = Vec3::new(1.0, 3.0, 1.0);
        step(&mut world, 240);
        let rested = transform(&world, moved);
        assert!(
            (rested.translation.y - 2.0).abs() < 0.02,
            "on the floor, 3 tall: {rested:?}"
        );
        let turned = Quat::from_rotation_y(0.5);
        world.get_mut::<Transform>(moved).expect("alive").rotation = turned;
        step(&mut world, 1);
        let rotation = transform(&world, moved).rotation;
        assert!(turned_as(rotation, turned), "{rotation:?}");
    }

    /// A small ball fast enough to cross a thin kinematic wall in one step passes through it.
    ///
    /// - A ball with continuous collision stops at it.
    /// - A ball given continuous collision between steps also stops at it, from the next step.
    /// - A ball without continuous collision stops at a thin static wall, because every fast body
    ///   is swept against static ones.
    #[test]
    fn continuous_collision_stops_what_a_step_would_carry_through_a_thin_wall() {
        let mut world = World::default();
        let wall = |world: &mut World, z: f32, body_type| {
            let wall = Transform {
                translation: DVec3::new(5.0, 0.0, f64::from(z)),
                scale: Vec3::new(0.05, 4.0, 3.0),
                ..Transform::IDENTITY
            };
            let body = RigidBody3D {
                body_type,
                ..RigidBody3D::default()
            };
            world.spawn((wall, body, BoxCollider3D::default()));
        };
        wall(&mut world, -2.0, BodyType::Kinematic);
        wall(&mut world, 2.0, BodyType::Static);
        // 0.9375 units a step: from x 0, at 4.6875, short of the walls, then at 5.625, past them.
        let fired = |world: &mut World, z: f32, continuous_collision: bool| {
            let at = Transform {
                translation: DVec3::new(0.0, 0.0, f64::from(z)),
                ..Transform::IDENTITY
            };
            let body = RigidBody3D {
                continuous_collision,
                velocity: Vec3::new(60.0, 0.0, 0.0),
                ..RigidBody3D::default()
            };
            let ball = SphereCollider3D {
                radius: 0.1,
                ..SphereCollider3D::default()
            };
            world.spawn((at, body, ball))
        };
        let through = fired(&mut world, -3.0, false);
        let stopped = fired(&mut world, -2.0, true);
        let late = fired(&mut world, -1.0, false);
        let swept = fired(&mut world, 2.0, false);
        step(&mut world, 1);
        world
            .get_mut::<RigidBody3D>(late)
            .expect("alive")
            .continuous_collision = true;
        step(&mut world, 15);
        let x = |entity| transform(&world, entity).translation.x;
        assert!(x(through) > 5.5, "through the wall: {}", x(through));
        for ball in [stopped, late, swept] {
            assert!(x(ball) < 4.975, "stopped this side: {}", x(ball));
        }
    }

    /// A sphere's size is its radius times the largest scale.
    ///
    /// A capsule's height scales along Y, and its radius by the larger of X and Z. A capsule no
    /// taller than twice its radius is a sphere.
    #[test]
    fn shapes_are_as_large_as_their_scales() {
        let mut world = World::default();
        floor(&mut world);
        let dropped = |world: &mut World, x: f32, scale: Vec3| {
            let at = Transform {
                translation: DVec3::new(f64::from(x), 4.0, 0.0),
                scale,
                ..Transform::IDENTITY
            };
            let upright = RigidBody3D {
                fixed_rotation: true,
                ..RigidBody3D::default()
            };
            world.spawn((at, upright))
        };
        let sphere = dropped(&mut world, -3.0, Vec3::new(1.0, 2.0, 3.0));
        world
            .insert(sphere, SphereCollider3D::default())
            .expect("alive");
        let tall = dropped(&mut world, 0.0, Vec3::new(2.0, 1.5, 1.0));
        world
            .insert(tall, CapsuleCollider3D::default())
            .expect("alive");
        let short = dropped(&mut world, 3.0, Vec3::ONE);
        let short_capsule = CapsuleCollider3D {
            height: 0.5,
            ..CapsuleCollider3D::default()
        };
        world.insert(short, short_capsule).expect("alive");
        step(&mut world, 240);
        // Floor top plus each one's half height.
        for (entity, middle) in [(sphere, 2.0), (tall, 2.0), (short, 1.0)] {
            let y = transform(&world, entity).translation.y;
            assert!((y - middle).abs() < 0.02, "{y}, not {middle}");
        }
    }

    /// A body collides as each of its colliders, and as each changes. An upright box with a
    /// sphere under it rests on the sphere, then on its box once the sphere's removed.
    #[test]
    fn a_body_collides_as_each_of_its_colliders() {
        let mut world = World::default();
        floor(&mut world);
        let at = Transform {
            translation: DVec3::new(0.0, 4.0, 0.0),
            ..Transform::IDENTITY
        };
        let upright = RigidBody3D {
            fixed_rotation: true,
            ..RigidBody3D::default()
        };
        let foot = SphereCollider3D {
            offset: Vec3::new(0.0, -1.0, 0.0),
            ..SphereCollider3D::default()
        };
        let body = world.spawn((at, upright, BoxCollider3D::default(), foot));
        step(&mut world, 240);
        // Floor top, sphere radius, offset.
        let on_foot = transform(&world, body).translation.y;
        assert!((on_foot - 2.0).abs() < 0.02, "on its foot: {on_foot}");
        world.remove::<SphereCollider3D>(body).expect("alive");
        step(&mut world, 240);
        let on_box = transform(&world, body).translation.y;
        assert!((on_box - 1.0).abs() < 0.02, "on its box: {on_box}");
    }

    /// A body set faster than [`Physics3D::max_speed`] moves at the cap, and its velocity reads
    /// it. The default cap is 400 units a second. A cap of 2,000 lets 1,000 through. Kinematic
    /// bodies are capped alike.
    #[test]
    fn bodies_move_no_faster_than_the_speed_cap() {
        let dt = Tick::DT.as_secs_f64();
        for body_type in [BodyType::Dynamic, BodyType::Kinematic] {
            for (max_speed, speed) in [(None, 400.0), (Some(2000.0), 1000.0)] {
                let mut world = World::default();
                let mut physics = Physics3D {
                    gravity: Vec3::ZERO,
                    ..Physics3D::default()
                };
                physics.max_speed = max_speed.unwrap_or(physics.max_speed);
                world.insert_resource(physics);
                let rigid_body = RigidBody3D {
                    body_type,
                    velocity: Vec3::new(1000.0, 0.0, 0.0),
                    ..RigidBody3D::default()
                };
                let body = world.spawn((Transform::IDENTITY, rigid_body, BoxCollider3D::default()));
                step(&mut world, 1);
                let went = world.get::<RigidBody3D>(body).expect("alive").velocity;
                let at = transform(&world, body).translation;
                let why = format!("{body_type:?} under a cap of {max_speed:?}");
                assert!((f64::from(went.x) - speed).abs() < 1e-3, "{why}: {went}");
                assert!((at.x - speed * dt).abs() < 1e-3, "{why}: at {at}");
            }
        }
    }

    /// A kinematic body moves only by its velocity, pushing a dynamic box in its way, and turns
    /// by its angular velocity. A dynamic box with fixed rotation doesn't tip off the floor's
    /// edge, and one without does.
    #[test]
    fn kinematic_bodies_push_and_turn_and_fixed_rotations_stay() {
        let mut world = World::default();
        floor(&mut world);
        let kinematic = |velocity, angular_velocity| RigidBody3D {
            body_type: BodyType::Kinematic,
            velocity,
            angular_velocity,
            ..RigidBody3D::default()
        };
        let at = |translation| Transform {
            translation,
            ..Transform::IDENTITY
        };
        let pusher = world.spawn((
            at(DVec3::new(-3.0, 1.0, 0.0)),
            kinematic(Vec3::new(2.0, 0.0, 0.0), Vec3::ZERO),
            BoxCollider3D::default(),
        ));
        let spinner = world.spawn((
            at(DVec3::new(0.0, 1.0, 3.0)),
            kinematic(Vec3::ZERO, Vec3::new(0.0, 1.0, 0.0)),
            BoxCollider3D::default(),
        ));
        let pushed = crate_at(&mut world, Vec3::new(-1.0, 1.0, 0.0), Quat::IDENTITY);
        step(&mut world, 64);
        let pushing = transform(&world, pusher).translation;
        assert!(
            pushing.abs_diff_eq(DVec3::new(-1.0, 1.0, 0.0), 1e-4),
            "{pushing}"
        );
        // A unit ahead of the pusher: half each, touching.
        let ahead = transform(&world, pushed).translation.x;
        assert!((ahead - pushing.x - 1.0).abs() < 0.02, "{ahead}");
        let spun = transform(&world, spinner);
        assert!(
            turned_as(spun.rotation, Quat::from_rotation_y(1.0)),
            "{spun:?}"
        );
        assert_eq!(spun.translation, DVec3::new(0.0, 1.0, 3.0));
        let mut world = World::default();
        floor(&mut world);
        let tipping = crate_at(&mut world, Vec3::new(5.2, 1.0, 0.0), Quat::IDENTITY);
        let upright = crate_at(&mut world, Vec3::new(-5.2, 1.0, 0.0), Quat::IDENTITY);
        world
            .get_mut::<RigidBody3D>(upright)
            .expect("alive")
            .fixed_rotation = true;
        step(&mut world, 120);
        let tipped = transform(&world, tipping).rotation;
        assert!(tipped.angle_between(Quat::IDENTITY) > 0.3, "{tipped:?}");
        assert_eq!(transform(&world, upright).rotation, Quat::IDENTITY);
    }

    /// A body goes with its entity, or when its entity loses its `RigidBody3D`. That entity stays
    /// as it was. A body under a parent isn't moved, and is warned of once.
    #[test]
    fn bodies_go_with_their_entities_and_stay_under_parents() {
        let mut world = World::default();
        let floor = floor(&mut world);
        let dropped = crate_at(&mut world, Vec3::new(0.0, 1.0, 0.0), Quat::IDENTITY);
        let stripped = crate_at(&mut world, Vec3::new(3.0, 1.0, 0.0), Quat::IDENTITY);
        let parent = world.spawn(Transform::IDENTITY);
        let child = crate_at(&mut world, Vec3::new(-3.0, 3.0, 0.0), Quat::IDENTITY);
        world.set_parent(child, Some(parent)).expect("no cycle");
        step(&mut world, 30);
        let resting = transform(&world, dropped).translation.y;
        world.despawn(floor).expect("alive");
        world.remove::<RigidBody3D>(stripped).expect("alive");
        let held = transform(&world, stripped);
        step(&mut world, 30);
        assert!(transform(&world, dropped).translation.y < resting - 0.5);
        assert_eq!(transform(&world, stripped), held);
        assert_eq!(transform(&world, child).translation.y, 3.0);
        let physics = world.resource::<Physics3D>().expect("stepped");
        assert_eq!(physics.links.linked.len(), 1);
        assert_eq!(physics.rapier.bodies.len(), 1);
        assert_eq!(physics.links.children, [child], "warned once");
    }

    /// Outlines go where their entity draws, with its ID.
    ///
    /// - A box is sized and offset by the scale.
    /// - A sphere is around its scaled offset, with its radius times the largest scale.
    /// - A capsule is around its scaled offset, turned with the entity. Its height scales along Y,
    ///   and its radius by the larger of X and Z.
    /// - An entity with all three gets all three, in that order.
    #[test]
    fn colliders_outline_where_their_entities_draw() {
        let mut world = World::default();
        let turned = Quat::from_rotation_x(0.4) * Quat::from_rotation_y(0.7);
        let stretched = Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: turned,
            scale: Vec3::new(2.0, 0.5, 1.5),
        };
        let boxed = BoxCollider3D {
            offset: Vec3::new(0.25, -0.5, 0.5),
            size: Vec3::new(1.5, 2.0, 0.5),
            ..BoxCollider3D::default()
        };
        let round = SphereCollider3D {
            offset: Vec3::new(0.5, 1.0, -1.0),
            radius: 0.75,
            ..SphereCollider3D::default()
        };
        let capsuled = CapsuleCollider3D {
            offset: Vec3::new(0.0, 1.0, 0.0),
            height: 6.0,
            radius: 0.5,
            ..CapsuleCollider3D::default()
        };
        let all = world.spawn((stretched, boxed, round, capsuled));
        world.spawn(boxed);
        let past = Past::default();
        let placed = Placed::of(&world, &past, 1.0);
        let drawn_transforms =
            DrawnTransforms::new(&world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
        let mut found = Vec::new();
        outlines(&world, &drawn_transforms, &mut |outline, id| {
            found.push((outline, id))
        });
        let id = world.id(all).expect("alive").get();
        let [
            (Outline::Cuboid(cube), first),
            (Outline::Sphere(sphere), second),
            (
                Outline::Capsule {
                    placed: capsule,
                    radius,
                    half,
                },
                third,
            ),
        ] = found[..]
        else {
            panic!("{found:?}");
        };
        assert_eq!([first, second, third], [id; 3]);
        let near = |a: Vec3, b: Vec3| a.abs_diff_eq(b, 1e-5);
        let entitys = stretched.matrix();
        // The box's corner: offset plus half its size, in the entity's space.
        let corner = cube.transform_point3(Vec3::splat(0.5));
        let want = entitys.transform_point3(DVec3::new(1.0, 0.5, 0.75));
        assert!(near(corner, want.as_vec3()), "{corner} {want}");
        // The sphere's middle, and its surface 0.75 times 2 from it.
        let middle = sphere.transform_point3(Vec3::ZERO);
        assert!(near(
            middle,
            entitys.transform_point3(round.offset.as_dvec3()).as_vec3()
        ));
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            let reach = sphere.transform_point3(axis).distance(middle);
            assert!((reach - 1.5).abs() < 1e-5, "{reach}");
        }
        // The capsule's middle, its radius 0.5 times 2, and its segment along its entity's Y, as
        // far each way as half of 6 times 0.5, less its radius.
        let middle = capsule.transform_point3(Vec3::ZERO);
        assert!(near(
            middle,
            entitys
                .transform_point3(capsuled.offset.as_dvec3())
                .as_vec3()
        ));
        assert!((radius - 1.0).abs() < 1e-6 && (half - 0.5).abs() < 1e-6);
        let along = capsule.transform_vector3(Vec3::Y);
        assert!(near(along, turned * Vec3::Y), "{along}");
    }

    /// A context with the level's model, a floor at y 0, and a static root of it at `at` with a
    /// `MeshCollider3D`.
    fn level_at(at: Transform) -> (crate::Context, Entity) {
        let mut cx = crate::Context::seeded(7);
        let (model, _) = crate::model::tests::added(&mut cx, "level", crate::model::tests::level());
        let world = cx.world_mut();
        let root = model.spawn(world, at);
        let body = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        world.insert(root, body).expect("alive");
        world
            .insert(root, MeshCollider3D::default())
            .expect("alive");
        (cx, root)
    }

    /// A box dropped onto a model's triangles rests on them, a character walks on them, and a ray
    /// down hits them (giving the model's root). Scaled, the triangles follow the scale.
    #[test]
    fn bodies_and_characters_stand_on_a_models_triangles() {
        let (mut cx, root) = level_at(Transform::IDENTITY);
        let world = cx.world_mut();
        let dropped = crate_at(world, Vec3::new(1.0, 3.0, -2.0), Quat::IDENTITY);
        let walker = super::character::tests::character(world, Vec3::new(-3.0, 3.0, 0.0));
        step(world, 120);
        let rested = transform(world, dropped).translation;
        assert!((rested.y - 0.5).abs() < 0.02, "{rested}");
        let grounded = world
            .get::<CharacterController3D>(walker)
            .expect("alive")
            .grounded;
        assert!(grounded, "standing on the triangles");
        let down = Ray::new(DVec3::new(4.0, 2.0, 4.0), Vec3::NEG_Y);
        let hit = world.cast_ray(down).expect("the floor");
        assert_eq!(hit.entity, root);
        assert!(
            hit.normal.abs_diff_eq(Vec3::Y, 1e-5) && hit.point.y.abs() < 1e-5,
            "{hit:?}"
        );
        let (mut cx, _) = level_at(Transform {
            translation: DVec3::new(0.0, 1.0, 0.0),
            scale: Vec3::new(0.25, 2.0, 0.25),
            ..Transform::IDENTITY
        });
        let world = cx.world_mut();
        step(world, 1);
        let narrow = world.cast_ray(Ray::new(DVec3::new(3.0, 5.0, 0.0), Vec3::NEG_Y));
        assert_eq!(narrow, None, "past its scaled edge, 2.5 from its middle");
        let hit = world.cast_ray(Ray::new(DVec3::new(2.0, 5.0, 0.0), Vec3::NEG_Y));
        assert!((hit.expect("within it").point.y - 1.0).abs() < 1e-5);
    }

    /// A mesh collider without a model collides as nothing, with a warning. A mesh collider whose
    /// model is read again takes its new triangles.
    #[test]
    fn mesh_colliders_follow_their_models() {
        let (mut cx, root) = level_at(Transform::IDENTITY);
        let world = cx.world_mut();
        let body = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        let modelless = world.spawn((Transform::IDENTITY, body, MeshCollider3D::default()));
        step(world, 1);
        let physics = world.resource::<Physics3D>().expect("stepped");
        let collider = |entity| {
            let linked = physics
                .links
                .linked
                .iter()
                .find(|linked| linked.entity == entity);
            linked.expect("linked").colliders[3]
        };
        assert!(collider(root).is_some() && collider(modelless).is_none());
        let dropped = crate_at(world, Vec3::new(30.0, 1.0, 0.0), Quat::IDENTITY);
        world
            .get_mut::<Transform>(modelless)
            .expect("alive")
            .translation
            .x = 30.0;
        step(world, 32);
        assert!(transform(world, dropped).translation.y < 0.0, "through it");
        // The model read again (its floor a unit higher), as when its file changes.
        #[cfg(feature = "dev")]
        {
            let ModelRoot(model) = *world.get::<ModelRoot>(root).expect("a root");
            let raised = crate::model::tests::surface(
                vec![[-10.0, 1.0, -10.0], [-10.0, 1.0, 10.0], [10.0, 1.0, 10.0]],
                vec![0, 1, 2],
                Transform::IDENTITY,
            );
            let mut other = crate::Context::seeded(1);
            let (read, _) = crate::model::tests::added(&mut other, "raised", raised);
            let nodes = other.world().assets().nodes(read).expect("added").clone();
            world.assets_mut().set_nodes(model, nodes);
            step(world, 1);
            let hit = world.cast_ray(Ray::new(DVec3::new(-5.0, 5.0, 5.0), Vec3::NEG_Y));
            assert!(
                (hit.expect("the floor").point.y - 1.0).abs() < 1e-5,
                "{hit:?}"
            );
        }
    }

    /// A world standing on a model's triangles keeps the text's triangles and contacts as the
    /// surfaces come.
    ///
    /// Its physics is saved and loaded before the model's surfaces are there, like a snapshot
    /// restored while its model loads. It steps like its source, bit for bit. A collider remade
    /// from the surfaces would drop its contacts' warm starts.
    #[test]
    fn a_mesh_collider_restored_before_its_model_keeps_its_shape() {
        let (mut cx, root) = level_at(Transform::IDENTITY);
        let world = cx.world_mut();
        for i in 0..4u8 {
            let i = f32::from(i);
            crate_at(
                world,
                Vec3::new(i - 1.5, 1.0 + i, 0.5 * i),
                Quat::from_rotation_x(i),
            );
        }
        step(world, 40);
        let physics = world.resource::<Physics3D>().expect("stepped");
        let text = physics.save(world).expect("saved");
        let mut loaded = Physics3D::load(&text, world).expect("loaded");
        // As a load finds it while its model loads, without surfaces.
        let restored = loaded.links.get_mut(root).expect("linked");
        assert!(restored.surfaces.is_some() && restored.colliders[3].is_some());
        restored.surfaces = None;
        let mut copy = world.clone();
        copy.insert_resource(loaded);
        step(world, 60);
        step(&mut copy, 60);
        assert_eq!(copy.hash(), world.hash());
        let physics = copy.resource::<Physics3D>().expect("stepped");
        assert!(physics.links.get(root).expect("linked").surfaces.is_some());
        // A model changed since the save, as its file may, is remade from its triangles as they
        // are now. Here its floor is a unit higher.
        #[cfg(feature = "dev")]
        {
            let mut loaded = Physics3D::load(&text, world).expect("loaded");
            loaded.links.get_mut(root).expect("linked").surfaces = None;
            let mut copy = world.clone();
            copy.insert_resource(loaded);
            let ModelRoot(model) = *copy.get::<ModelRoot>(root).expect("a root");
            let raised = crate::model::tests::surface(
                vec![[-10.0, 1.0, -10.0], [-10.0, 1.0, 10.0], [10.0, 1.0, 10.0]],
                vec![0, 1, 2],
                Transform::IDENTITY,
            );
            let mut other = crate::Context::seeded(1);
            let (read, _) = crate::model::tests::added(&mut other, "raised", raised);
            let nodes = other.world().assets().nodes(read).expect("added").clone();
            copy.assets_mut().set_nodes(model, nodes);
            step(&mut copy, 1);
            let hit = copy.cast_ray(Ray::new(DVec3::new(-5.0, 5.0, 5.0), Vec3::NEG_Y));
            let hit = hit.expect("the raised floor");
            assert!((hit.point.y - 1.0).abs() < 1e-5, "{hit:?}");
        }
    }

    /// A world on a model's triangles, saved to text (which holds them whole) and loaded, steps
    /// like before, bit for bit.
    #[test]
    fn a_mesh_collider_saved_steps_as_it_did() {
        let (mut cx, _) = level_at(Transform::IDENTITY);
        let world = cx.world_mut();
        for i in 0..4u8 {
            let i = f32::from(i);
            crate_at(
                world,
                Vec3::new(i - 1.5, 1.0 + i, 0.5 * i),
                Quat::from_rotation_x(i),
            );
        }
        super::character::tests::character(world, Vec3::new(-3.0, 1.6, 2.0));
        step(world, 40);
        let physics = world.resource::<Physics3D>().expect("stepped");
        let text = physics.save(world).expect("saved");
        assert!(text.contains("TriMesh"), "the triangles whole");
        let loaded = Physics3D::load(&text, world).expect("loaded");
        let mut copy = world.clone();
        copy.insert_resource(loaded);
        step(world, 60);
        step(&mut copy, 60);
        assert_eq!(copy.hash(), world.hash());
    }

    fn events(world: &mut World, ticks: u32) -> Vec<Vec<ContactEvent>> {
        (0..ticks)
            .map(|_| {
                step(world, 1);
                world.contact_events().collect()
            })
            .collect()
    }

    /// Each step's contact events match the source's, in order, after a snapshot is restored,
    /// copied, or saved and loaded.
    ///
    /// The snapshot is of a pile falling through a sensor, and a character walking into it. A
    /// restore is what a rollback does. A dynamic body falls through the sensor as without it.
    #[test]
    fn contact_events_are_alike_after_a_restore() {
        let mut world = World::seeded(7);
        pile(&mut world);
        let at = Transform {
            translation: DVec3::new(0.0, 4.0, 0.0),
            scale: Vec3::new(4.0, 1.0, 4.0),
            ..Transform::IDENTITY
        };
        let fixed = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        let sensor = BoxCollider3D {
            sensor: true,
            ..BoxCollider3D::default()
        };
        world.spawn((at, fixed, sensor));
        let walker = super::character::tests::character(&mut world, Vec3::new(-4.0, 1.6, 0.0));
        world
            .get_mut::<CharacterController3D>(walker)
            .expect("alive")
            .velocity = Vec3::X;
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
        let physics = snapshot.resource::<Physics3D>().expect("stepped");
        let text = physics.save(&snapshot).expect("saved");
        let mut loaded = snapshot.clone();
        loaded.insert_resource(Physics3D::load(&text, &snapshot).expect("loaded"));
        assert!(loaded.contact_events().eq(snapshot.contact_events()));
        assert_eq!(events(&mut loaded, 90), went, "loaded");
    }
}
