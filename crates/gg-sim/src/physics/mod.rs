//! Physics through rapier: bodies moved at the world's ticks, and joints that hold them together.
//!
//! - Bodies, characters and joints work in the XY plane (`dim2`) or in space (`dim3`). Bodies
//!   move as their components describe them. Joints, and what bodies do alike, are one source for
//!   both (joints.rs, bodies.rs).
//! - `contacts`.
//! - The resources that hold rapier's state. Snapshots copy it, and snapshot files hold it. A world
//!   sent to another run holds none of it: that run makes it again ([`rebuild`]), through the
//!   `HOOKS` its types bring.
//!
//! rapier's builds are its `f64` ones, `rapier2d-f64` and `rapier3d-f64`. The manifests name them
//! `rapier2d` and `rapier3d`. Bodies' positions go into rapier and come back whole, as `f64`s.
//! Velocities, sizes, offsets and gravity stay their components' `f32`s.

use gg_core::Result;
#[cfg(feature = "dev")]
use gg_core::math::DVec3;
use gg_core::math::{DVec2, Quat, Vec3};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::codes;
use crate::ecs::{Budget, Hooks};
use crate::sealed::Sealed;
use crate::{Component, Entity, Reflect, Transform, World};

mod contacts;
mod dim2;
mod dim3;

pub use contacts::{Contact, ContactEvent};
pub use dim2::{
    BoxCollider2D, Bullet2D, BulletEmitter2D, BulletHit, CastShape2D, CharacterController2D,
    CircleCollider2D, Fired, Hit2D, Joint2D, JointKind2D, MotorEvent, Physics2D, PlatformerMotor,
    Ray2D, RigidBody2D,
};
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub use dim3::Physics3DInternal;
pub use dim3::{
    BoxCollider3D, CapsuleCollider3D, CastShape, CharacterController3D, Hit3D, Joint3D,
    JointKind3D, MeshCollider3D, Physics3D, Ray, RigidBody3D, SphereCollider3D,
};

/// What physics adds to [`World`]: casts through its colliders, and the contacts its last step
/// left.
///
/// It's implemented only for `World`. The prelude brings it in scope.
pub trait WorldPhysics: Sealed {
    /// What `ray` hits first of the world's 3D colliders.
    ///
    /// It looks within `ray.max_distance`, skipping sensors, the colliders of `ray.exclude` and
    /// those of entities gone. It finds nothing for a world that has never stepped 3D physics, a
    /// zero direction, or a distance that isn't 0 or more. It sees the colliders as the last step
    /// left them, none made since. A ray that starts inside a collider hits it there.
    fn cast_ray(&self, ray: Ray) -> Option<Hit3D>;

    /// Like [`cast_ray`](Self::cast_ray), but passes through the colliders `ray.origin` is inside,
    /// such as a first-person camera inside its player's.
    ///
    /// It's public for the tool API, which sits above the simulation.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    fn cast_ray_from_outside(&self, ray: Ray) -> Option<Hit3D>;

    /// What `shape`, turned by `rotation` and swept along `ray`, hits first.
    ///
    /// It works like [`cast_ray`](Self::cast_ray). `point` is where the shape's surface first
    /// touches the collider's, with the shape at `distance` along the way. A shape that starts
    /// inside a collider hits it there.
    fn cast_shape(&self, shape: CastShape, rotation: Quat, ray: Ray) -> Option<Hit3D>;

    /// What `ray` hits first of what's solid in 2D, in the XY plane: a shot, a line of sight, or the
    /// ground under a character's feet.
    ///
    /// It works like [`cast_ray`](Self::cast_ray), on 2D colliders: the last step's, but sensors,
    /// those of `ray.exclude` and those of entities gone. A ray that starts inside a collider hits it
    /// there. It finds nothing for a world that has never stepped 2D physics.
    ///
    /// - A [`TileMap`](crate::TileMap)'s and a [`Sand`](crate::Sand) grid's solid tiles are
    ///   colliders.
    /// - A [`TileWorld`](crate::TileWorld)'s solid tiles stop it wherever it goes, near what moves or
    ///   not. They're read as they are now, 1,024 tiles from the start at most, because the world has
    ///   no edge.
    /// - A one-way box stops it from every side, as it stops a bullet. `normal` tells its top.
    /// - Of hits as far as each other, it returns the entity of the lowest ID.
    /// - A [`Horde2D`](crate::Horde2D)'s swarmers have no colliders, so it passes them.
    fn cast_ray_2d(&self, ray: Ray2D) -> Option<Hit2D>;

    /// What `shape`, turned about Z by `rotation` and swept along `ray`, hits first in 2D.
    ///
    /// It works like [`cast_ray_2d`](Self::cast_ray_2d). `point` is where the shape's surface first
    /// touches the collider's, with the shape at `distance` along the way. A shape that starts
    /// inside a collider hits it there. Of a [`TileWorld`](crate::TileWorld)'s tiles it meets those
    /// within 64 of its middle.
    ///
    /// A shape that only touches a collider hits it if it goes into it. So a box is swept along a
    /// corridor as wide as it is. Physics rests a body about 0.0001 units into its floor, which is
    /// inside: to sweep a body's own shape from where it rests, make it 0.01 smaller.
    fn cast_shape_2d(&self, shape: CastShape2D, rotation: Quat, ray: Ray2D) -> Option<Hit2D>;

    /// The entity whose 2D collider holds `point`, in the XY plane 2D physics lies in.
    ///
    /// This is what's under a 2D game's cursor, where `Context::ray` meets
    /// z = 0 ([`Ray::meets_plane`]).
    ///
    /// It skips sensors, `exclude`'s colliders and the colliders of entities gone. Of several
    /// entities, it returns the one of the lowest ID. It returns nothing for a world that has never
    /// stepped 2D physics. It sees the colliders as the last step left them, and none made since. A
    /// [`TileWorld`](crate::TileWorld)'s solid tiles hold it wherever it is, as they are now.
    fn collider_at_2d(&self, point: DVec2, exclude: Option<Entity>) -> Option<Entity>;

    /// The contacts the last step of physics left.
    ///
    /// Each is two entities whose colliders touch, or overlap where either is a sensor. 2D's
    /// contacts come first, then 3D's, each sorted by entity IDs. Contacts are rapier's, between a
    /// dynamic body and another. A sensor finds kinematic bodies and characters too. A sensor
    /// finds static bodies only when it is a static body's sensor. A world that never stepped
    /// physics has none.
    fn contacts(&self) -> impl Iterator<Item = Contact> + '_;

    /// The contacts that started and stopped at the last step of physics.
    ///
    /// They are ordered like [`contacts`](Self::contacts). They are for a system after
    /// [`step_physics`] or a script at the next tick. A restored world, for example by rollback,
    /// has the events of the step its snapshot was taken after. A changed collider is made again,
    /// but its contacts go on.
    fn contact_events(&self) -> impl Iterator<Item = ContactEvent> + '_;

    /// The [`contacts`](Self::contacts) of `entity`, in their order.
    ///
    /// It finds them by binary search, without a look at every contact. So a system or script
    /// asking for each of many entities costs each entity's contacts, not the world's.
    fn contacts_of(&self, entity: Entity) -> impl Iterator<Item = Contact> + '_;

    /// The [`contact_events`](Self::contact_events) of `entity`, in their order, found like
    /// [`contacts_of`](Self::contacts_of) finds its contacts.
    ///
    /// An entity gone since the step is in the events of its contacts stopping.
    fn contact_events_of(&self, entity: Entity) -> impl Iterator<Item = ContactEvent> + '_;
}

/// Whether `world` has bodies or characters in 2D, and in 3D: those that casts of each kind hit.
///
/// It asks for rows, which are alike on every peer. The physics resources aren't: a run keeps one
/// once its last body is gone, and a run that joins it then has none.
#[doc(hidden)]
pub fn solid(world: &World) -> [bool; 2] {
    fn any<T: Component>(world: &World) -> bool {
        (world.component::<T>()).is_some_and(|id| world.rows_of(id) > 0)
    }
    [
        any::<RigidBody2D>(world) || any::<CharacterController2D>(world),
        any::<RigidBody3D>(world) || any::<CharacterController3D>(world),
    ]
}

/// [`World::cast_shape_2d`](WorldPhysics::cast_shape_2d) of `shape` and its turn, or
/// [`World::cast_ray_2d`](WorldPhysics::cast_ray_2d) without one, and how many tiles of tile worlds
/// it read: a script's call pays for them.
#[doc(hidden)]
pub fn cast_2d(
    world: &World,
    shape: Option<(CastShape2D, Quat)>,
    ray: Ray2D,
) -> (Option<Hit2D>, u64) {
    dim2::cast(world, shape, ray)
}

impl WorldPhysics for World {
    fn cast_ray(&self, ray: Ray) -> Option<Hit3D> {
        dim3::cast_ray(self, ray, false)
    }

    #[cfg(feature = "dev")]
    fn cast_ray_from_outside(&self, ray: Ray) -> Option<Hit3D> {
        dim3::cast_ray(self, ray, true)
    }

    fn cast_shape(&self, shape: CastShape, rotation: Quat, ray: Ray) -> Option<Hit3D> {
        dim3::cast_shape(self, shape, rotation, ray)
    }

    fn cast_ray_2d(&self, ray: Ray2D) -> Option<Hit2D> {
        dim2::cast(self, None, ray).0
    }

    fn cast_shape_2d(&self, shape: CastShape2D, rotation: Quat, ray: Ray2D) -> Option<Hit2D> {
        dim2::cast(self, Some((shape, rotation)), ray).0
    }

    fn collider_at_2d(&self, point: DVec2, exclude: Option<Entity>) -> Option<Entity> {
        dim2::collider_at_2d(self, point, exclude)
    }

    fn contacts(&self) -> impl Iterator<Item = Contact> + '_ {
        contacts::contacts(self)
    }

    fn contact_events(&self) -> impl Iterator<Item = ContactEvent> + '_ {
        contacts::contact_events(self)
    }

    fn contacts_of(&self, entity: Entity) -> impl Iterator<Item = Contact> + '_ {
        contacts::contacts_of(self, entity)
    }

    fn contact_events_of(&self, entity: Entity) -> impl Iterator<Item = ContactEvent> + '_ {
        contacts::contact_events_of(self, entity)
    }
}

/// How a [`RigidBody2D`] or a [`RigidBody3D`] moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum BodyType {
    /// By its velocity, which gravity and what it hits change.
    #[default]
    Dynamic,
    /// Only by its velocity, which nothing it hits changes. It pushes what's dynamic aside, like a
    /// moving platform.
    ///
    /// A game or edit that sets its transform, such as a tween, moves it there in the next step as
    /// a velocity would. So what it carries and pushes, characters included, goes with it. A move
    /// faster than the speed cap, or a turn of more than an eighth of a turn in a step, puts it
    /// there instead.
    Kinematic,
    /// Not at all: it stays where its transform puts it, like a floor or wall.
    Static,
}

/// Steps `world`'s physics a tick, [`Tick::DT`](crate::Tick::DT): 2D, then 3D.
///
/// It's a system for a layer's tick, after what sets bodies' velocities, such as scripts.
///
/// First it runs each [`PlatformerMotor`]'s tick, which sets its character's velocity.
///
/// Each dimension then takes in what changed since its last step:
///
/// - Bodies. A body is made, in query order, for each entity that has come to have a
///   [`RigidBody2D`] or [`RigidBody3D`] and a [`Transform`]. It's taken out where either is gone.
/// - A game's or an edit's change to a body's components (place, velocity, how it moves, its
///   colliders) that the last step didn't make. A kinematic body goes to its new place
///   ([`BodyType::Kinematic`]).
/// - Characters, from each [`CharacterController2D`] and [`CharacterController3D`].
/// - Joints, from each [`Joint2D`] and [`Joint3D`].
///
/// Then it moves the characters and bodies, and writes where each went and how fast into its
/// components. A 2D
/// body's translation is x and y, its z as it was. Its rotation is turned about Z as far as the
/// body turned, so what turns it otherwise stays. A 3D body's translation and rotation are
/// whole. A world gets a [`Physics2D`] or [`Physics3D`] the first time it steps with a body of
/// its kind and has no such resource.
///
/// Last, it resolves [`Hitboxes`](crate::Hitboxes) into hits, where entities and their flipbooks'
/// cells are as the tick leaves them.
///
/// A horde steps around those ([`Swarmer2D`](crate::Swarmer2D)). Its spawners spawn, its
/// swarmers move and its strikes strike first, so bullets hit swarmers where they moved to. Its
/// swarmers left without health die after hitboxes resolve, and then its pickups fly.
///
/// A world that holds bodies, characters, bullets or hitboxes that no layer steps warns
/// `physics.unstepped`, once.
pub fn step_physics(world: &mut World) {
    let _zone = gg_core::zone!();
    if world.resource::<Stepped>().is_none() {
        world.insert_resource(Stepped);
    }
    dim2::step_motors(world);
    crate::horde::step(world);
    dim2::step(world);
    dim3::step(world);
    crate::hitboxes::step(world);
    crate::horde::settle(world);
}

/// Marks a world whose physics a layer has stepped, so the engine warns of bodies where none does
/// ([`unstepped`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stepped;

/// What in `world` only physics moves, while no layer has stepped its physics: a component's
/// name, or `None` once a layer has, or while the world holds none.
///
/// Casts and contacts find nothing in such a world either.
pub fn unstepped(world: &World) -> Option<&'static str> {
    if world.resource::<Stepped>().is_some() {
        return None;
    }
    if world.query::<&RigidBody2D>().next().is_some() {
        Some("RigidBody2D")
    } else if world.query::<&CharacterController2D>().next().is_some() {
        Some("CharacterController2D")
    } else if world.query::<&Bullet2D>().next().is_some() {
        Some("Bullet2D")
    } else if world.query::<&BulletEmitter2D>().next().is_some() {
        Some("BulletEmitter2D")
    } else if world.query::<&RigidBody3D>().next().is_some() {
        Some("RigidBody3D")
    } else if world.query::<&CharacterController3D>().next().is_some() {
        Some("CharacterController3D")
    } else if world.query::<&crate::Hitboxes>().next().is_some() {
        Some("Hitboxes")
    } else if world.query::<&crate::Swarmer2D>().next().is_some() {
        Some("Swarmer2D")
    } else {
        None
    }
}

/// Makes `world`'s physics again from its components alone, for a world that came from another
/// run, or goes to one.
///
/// A load of a world from another run does it, as `HOOKS` has it: a lockstep joiner's of its
/// host's world, and a server's client's of each state ([`World::load_whole_within`]). So rapier's
/// state from another run, which nothing could check, is never stepped. A lockstep host does it as
/// it sends its world (`Edit::Renew`), so host and joiner step alike
/// from there.
///
/// - Each dimension's resource is made afresh where the world has one or its next step would. It
///   keeps its gravity, speed cap and contacts.
/// - Bodies, characters, joints and tile worlds' chunks near what moves are made as a step makes
///   them, each kind in query order. Lockstep's layout hash keeps that order alike on both peers,
///   and rapier's solver order with it.
/// - Each collider goes into rapier's broad phase where it is. So characters, motors and casts
///   find it before the first step, as they would after a step.
/// - What the physics of `before` warned of, such as a body under a parent, isn't warned of again
///   for the entity of that handle. Without `before`, what the world's own physics warned of. So a
///   client, whose `before` is its last state, warns once, not at each state. A joiner's `before`
///   is its own world from before the join, so it may miss a warning of an entity that took a
///   handle warned of there. Only logs differ.
///
/// What rapier carried between steps is gone: contacts' warm starts, sleep, and the state of swept
/// bodies and one-way colliders' pairs. Mesh colliders are made of the run's own models.
///
/// `budget` is charged before each part is made: the resource, and each body, character, joint and
/// collider. A chunk's collider is charged by its boxes and a mesh's by its triangles. A tile
/// map's chunk grid is charged by its slots, with the copy of the map its body keeps, a sand
/// grid's chunks by their cells, and a tile world's footprints by the tiles they block.
///
/// # Errors
///
/// - `snapshot.too_large`, past `budget`. A load then drops the world.
pub fn rebuild(world: &mut World, budget: &Budget, before: Option<&World>) -> Result<()> {
    let _zone = gg_core::zone!();
    let warned2 = before.and_then(World::resource::<Physics2D>);
    dim2::rebuild(world, budget, warned2)?;
    let warned3 = before.and_then(World::resource::<Physics3D>);
    dim3::rebuild(world, budget, warned3)
}

/// What physics does beside the ECS: a load of another run's world makes its physics again
/// ([`rebuild`]).
///
/// The types that give a world physics bring it: bodies, characters, bullets and emitters, and the
/// resources. A world without any has no physics to make, so it needs none.
static HOOKS: Hooks = Hooks {
    name: "physics",
    saved: None,
    tells_of: None,
    rebuild: Some(rebuild),
    refits: None,
    cleared: None,
};

/// Bytes rapier keeps for each 2D body, collider, character controller or joint beside its row: its
/// sets' entries, and its islands', broad phase's and graphs' parts of it
/// ([`Component::kept_bytes`]).
const RAPIER_2D_BYTES: u64 = 1024;

/// Bytes rapier keeps for each 3D body, collider, character controller or joint beside its row, as
/// [`RAPIER_2D_BYTES`] counts them in 2D.
const RAPIER_3D_BYTES: u64 = 2048;

/// What a rebuild charges for a dimension's resource as it's made, before its parts, in bytes:
/// rapier's pipeline, sets and trees ([`rebuild`]). A debug build made 34 KB of a 2D one, and 39 KB
/// of a 3D one. The charge is over three times that, because no size here measures rapier's
/// pipeline, which an upgrade of rapier's may grow.
const MADE_PHYSICS: usize = 128 << 10;

/// Charges `budget` `bytes` for what a rebuild makes next, and says whether they fit
/// ([`rebuild`]).
fn charge(budget: &Budget, bytes: usize) -> bool {
    let place = || "physics made again from the world's components".to_owned();
    budget.charge(bytes as u64, place).is_ok()
}

/// What a world sent to another run holds of [`Physics2D`] or [`Physics3D`]: gravity (`G`, its
/// components), the speed cap and contacts. That run makes the rest again ([`rebuild`]).
///
/// A load refuses any other field, such as rapier's state, at its name, never reading its value.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sent<G> {
    gravity: G,
    max_speed: f32,
    contacts: contacts::SavedContacts,
}

/// rapier's speed cap, in units per second: [`Physics2D::max_speed`]'s and
/// [`Physics3D::max_speed`]'s default.
const MAX_SPEED: f32 = 400.0;

/// The speed cap of a snapshot file saved without one.
fn max_speed() -> f32 {
    MAX_SPEED
}

/// `max_speed` as rapier takes it, in its length units a second. Below 0 and NaN read as 0.
fn normalized_speed(max_speed: f32, length_unit: f64) -> f64 {
    f64::from(max_speed.max(0.0)) / length_unit
}

/// No link, in [`Links::by_slot`].
const NONE: u32 = u32::MAX;

/// Which of a world's entities a physics resource has bodies for, in 2D and 3D alike.
///
/// There's a link per entity with a body's component and a [`Transform`]. Entities under a parent
/// (their transforms are in its space) are warned of once and left where they are.
///
/// A non-finite component (NaN or infinity) in a transform, velocity or collider size is
/// refused, so it doesn't spread through contacts. It's warned of once while it stays so. Its body
/// keeps the last finite value, and an entity without a body gets none until it's finite.
struct Links<L> {
    /// In the order their entities came.
    linked: Vec<L>,
    /// Each link's index in `linked`, by its entity's slot; `NONE` for none.
    by_slot: Vec<u32>,
    /// A step's entities with bodies; the memory is kept between steps.
    found: Vec<Entity>,
    /// The bodies under a parent, warned of.
    children: Vec<Entity>,
    /// The entities with non-finite transforms, warned of.
    refused: Vec<Entity>,
}

trait Link {
    fn entity(&self) -> Entity;
}

impl<L> Default for Links<L> {
    fn default() -> Self {
        Self {
            linked: Vec::new(),
            by_slot: Vec::new(),
            found: Vec::new(),
            children: Vec::new(),
            refused: Vec::new(),
        }
    }
}

impl<L: Clone> Clone for Links<L> {
    /// Leaves out `found`: no step carries anything in it over.
    fn clone(&self) -> Self {
        Self {
            linked: self.linked.clone(),
            by_slot: self.by_slot.clone(),
            found: Vec::new(),
            children: self.children.clone(),
            refused: self.refused.clone(),
        }
    }

    /// Keeps this one's own `found`.
    fn clone_from(&mut self, source: &Self) {
        self.linked.clone_from(&source.linked);
        self.by_slot.clone_from(&source.by_slot);
        self.children.clone_from(&source.children);
        self.refused.clone_from(&source.refused);
    }
}

impl<L: Link> Links<L> {
    /// Links from a snapshot file: `linked` (an entity gone since its last step is
    /// [`Entity::DEAD`]) and `children`, the bodies warned of. Refused transforms are warned of
    /// again. Fails if an entity is linked twice.
    fn new(linked: Vec<L>, children: Vec<Entity>) -> Result<Self, Entity> {
        let mut by_slot = Vec::new();
        for (index, link) in (0..).zip(&linked) {
            let entity = link.entity();
            if entity == Entity::DEAD {
                continue;
            }
            if by_slot.len() <= entity.slot() {
                by_slot.resize(entity.slot() + 1, NONE);
            }
            if by_slot[entity.slot()] != NONE {
                return Err(entity);
            }
            by_slot[entity.slot()] = index;
        }
        Ok(Self {
            linked,
            by_slot,
            found: Vec::new(),
            children,
            refused: Vec::new(),
        })
    }

    fn retain(&mut self, keep: impl FnMut(&L) -> bool) {
        let before = self.linked.len();
        self.linked.retain(keep);
        if self.linked.len() != before {
            self.by_slot.fill(NONE);
            for (index, link) in (0..).zip(&self.linked) {
                self.by_slot[link.entity().slot()] = index;
            }
        }
    }

    /// Gives `link` each entity with a `B` and a [`Transform`], in query order, to make its body
    /// or take in what changed.
    ///
    /// It skips entities under a parent, and warns of each once, naming `B` as `name`. Entities
    /// with a non-finite component, per `unfinite`, are warned of once while they stay so
    /// (`physics.not_finite`). `link` gets those with a body, to take in the rest. No body is made
    /// for those without one.
    fn find<B: Component>(
        &mut self,
        world: &World,
        name: &str,
        unfinite: impl Fn(Entity) -> Option<&'static str>,
        mut link: impl FnMut(&mut Self, Entity),
    ) {
        let mut found = std::mem::take(&mut self.found);
        found.clear();
        let bodies = world.query::<(Entity, &B, &Transform)>();
        found.extend(bodies.map(|(entity, ..)| entity));
        self.children.retain(|&child| {
            let body = world.get::<B>(child).is_some();
            body && matches!(world.parent(child), Ok(Some(_)))
        });
        self.refused.retain(|&entity| {
            let found =
                world.get::<B>(entity).is_some() && world.get::<Transform>(entity).is_some();
            found && unfinite(entity).is_some()
        });
        for &entity in &found {
            if matches!(world.parent(entity), Ok(Some(_))) {
                if !self.children.contains(&entity) {
                    let id = world.id(entity).expect("found alive");
                    warn!(
                        code = codes::PHYSICS_CHILD_BODY.as_str(),
                        entity = %id,
                        "Entity {id}'s {name} isn't moved: it's under a parent, whose space its \
                         transform is in"
                    );
                    self.children.push(entity);
                }
                continue;
            }
            if let Some(what) = unfinite(entity) {
                if !self.refused.contains(&entity) {
                    let id = world.id(entity).expect("found alive");
                    warn!(
                        code = codes::PHYSICS_NOT_FINITE.as_str(),
                        entity = %id,
                        component = what,
                        "Entity {id}'s {what} isn't finite, holding a NaN or an infinity: its \
                         {name}'s body keeps the last it took that was, or isn't made, until it is"
                    );
                    self.refused.push(entity);
                }
                if self.get(entity).is_none() {
                    continue;
                }
            }
            link(self, entity);
        }
        self.found = found;
    }

    fn get(&self, entity: Entity) -> Option<&L> {
        let index = self.by_slot.get(entity.slot()).copied().unwrap_or(NONE);
        let link = self.linked.get(index as usize);
        link.filter(|link| link.entity() == entity)
    }

    fn get_mut(&mut self, entity: Entity) -> Option<&mut L> {
        let index = self.by_slot.get(entity.slot()).copied().unwrap_or(NONE);
        let link = self.linked.get_mut(index as usize);
        link.filter(|link| link.entity() == entity)
    }

    /// Adds `link`. Its entity has no link yet.
    fn push(&mut self, link: L) {
        let index = u32::try_from(self.linked.len()).expect("fewer than 2^32 bodies");
        let slot = link.entity().slot();
        if self.by_slot.len() <= slot {
            self.by_slot.resize(slot + 1, NONE);
        }
        self.by_slot[slot] = index;
        self.linked.push(link);
    }
}

/// A component physics takes only while finite. [`Links`] refuses it otherwise.
trait Finite: Copy {
    fn finite(&self) -> bool;
}

impl Finite for Transform {
    fn finite(&self) -> bool {
        let Transform {
            translation,
            rotation,
            scale,
        } = self;
        translation.is_finite() && rotation.is_finite() && scale.is_finite()
    }
}

/// `name`, if `entity`'s `C` isn't finite.
fn unfinite<C: Finite + Component>(
    world: &World,
    entity: Entity,
    name: &'static str,
) -> Option<&'static str> {
    world
        .get::<C>(entity)
        .is_some_and(|it| !it.finite())
        .then_some(name)
}

/// `now` if it's finite, else `was`, the value taken last. [`Links`] refuses a non-finite `now`.
fn kept<C: Finite>(now: C, was: C) -> C {
    if now.finite() { now } else { was }
}

/// [`kept`], for a collider an entity may lack: a non-finite one is taken as it was, or as none.
fn kept_collider<C: Finite>(now: Option<C>, was: Option<C>) -> Option<C> {
    match now {
        Some(now) if !now.finite() => was,
        now => now,
    }
}

/// Why a joint joins nothing: its warning code, and why.
type Unjoined = (&'static str, String);

/// The bodies a joint's `body_a` and `body_b` (`named`) name, as `body_of` finds them.
///
/// Each is a handle and what goes with it. Else gives why the joint joins nothing. A body may be
/// not named, gone, or not moved by physics (no `body` component, or under a parent:
/// `physics.joint_no_body`). Or one body may be named twice, which only the handles tell
/// (`physics.joint_one_body`).
fn joined<H: Copy + PartialEq, S: Copy>(
    world: &World,
    named: [Option<Entity>; 2],
    body: &str,
    body_of: impl Fn(Entity) -> Option<(H, S)>,
) -> Result<[(H, S); 2], Unjoined> {
    let mut found = [None; 2];
    for ((field, named), found) in ["body_a", "body_b"].into_iter().zip(named).zip(&mut found) {
        let no_body = |why: String| (codes::PHYSICS_JOINT_NO_BODY.as_str(), why);
        let Some(entity) = named else {
            return Err(no_body(format!("its {field} names no entity")));
        };
        let Some(id) = world.id(entity) else {
            return Err(no_body(format!("its {field}'s entity is gone")));
        };
        *found = body_of(entity);
        if found.is_none() {
            return Err(no_body(format!(
                "its {field}, entity {id}, isn't a body that physics moves: it has no {body}, or \
                 it's under a parent"
            )));
        }
    }
    match found {
        [Some(a), Some(b)] if a.0 != b.0 => Ok([a, b]),
        _ => {
            let id = named[0].and_then(|entity| world.id(entity));
            let id = id.expect("found alive");
            let why = format!("its body_a and body_b are one body, entity {id}'s");
            Err((codes::PHYSICS_JOINT_ONE_BODY.as_str(), why))
        }
    }
}

/// Warns that `entity`'s joint `name` joins nothing, for the reason `unjoined` gives.
///
/// It warns once per reason: not if `warned` (why it was last warned of) already says so.
fn warn_unjoined(
    world: &World,
    entity: Entity,
    name: &str,
    (code, why): Unjoined,
    warned: &mut Option<String>,
) {
    if warned.as_deref() == Some(why.as_str()) {
        return;
    }
    let id = world.id(entity).expect("found alive");
    warn!(
        code,
        entity = %id,
        "Entity {id}'s {name} joins nothing: {why}"
    );
    *warned = Some(why);
}

/// `capsule`'s radius for `scale`, and how far its segment reaches each way from its middle.
#[doc(hidden)]
pub fn capsule_shape(capsule: &CapsuleCollider3D, scale: Vec3) -> (f32, f32) {
    capsule.shape(scale)
}

/// The entities `entity` touches, alive and each once by ID. The tool API's `entity` answers them.
///
/// - Each comes with whether the touch is a sensor's.
/// - They are its [contacts](WorldPhysics::contacts), then what a character hit as it moved, or
///   what hit it. rapier's contacts leave those hits out.
/// - They are as the last step of physics left them, except for bodies whose transforms or
///   colliders were set since, as by a teleport or a resize. Those are tested where they are now,
///   with colliders made afresh from their components where those or their scales changed.
#[cfg(feature = "dev")]
pub fn touching(world: &World, entity: Entity) -> Vec<(Entity, bool)> {
    let mut touching = Vec::new();
    dim2::touching_now(world, entity, &mut touching);
    dim3::touching_now(world, entity, &mut touching);
    touching.retain(|&(other, _)| world.contains(other));
    touching.sort_by_key(|&(other, sensor)| (world.id(other), sensor));
    touching.dedup();
    touching
}

/// Gives `each` where the colliders touching after the last step of physics push.
///
/// It gives 2D's contacts, then 3D's. Each comes with the first collider's body's entity, if any;
/// the point halfway between the colliders' surfaces; and the unit normal, from the first collider
/// toward the second. Points are the world's, in `f64`. A 2D contact's Z is 0.
#[cfg(feature = "dev")]
pub fn contact_points(world: &World, each: &mut impl FnMut(Option<Entity>, DVec3, DVec3)) {
    dim2::contact_points(world, each);
    dim3::contact_points(world, each);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Steps `world`'s physics `ticks` times.
    pub(super) fn step(world: &mut World, ticks: u32) {
        for _ in 0..ticks {
            crate::step_physics(world);
        }
    }

    /// `world` with its physics made again from its components, unbounded, as a host does as it
    /// sends its world.
    pub(super) fn rebuilt(world: &World) -> World {
        let mut copy = world.clone();
        let unbounded = Budget::default();
        rebuild(&mut copy, &unbounded, None).expect("unbounded");
        copy
    }

    /// What physics' bodies, colliders, characters and joints measure, pinned, with what rapier
    /// keeps for each beside its row.
    #[test]
    fn physics_measures_as_pinned() {
        let mut world = World::seeded(1);
        world.spawn((RigidBody2D::default(), BoxCollider2D::default()));
        world.spawn((RigidBody2D::default(), CircleCollider2D::default()));
        world.spawn(CharacterController2D::default());
        world.spawn(Joint2D::default());
        world.spawn((RigidBody3D::default(), BoxCollider3D::default()));
        world.spawn((RigidBody3D::default(), SphereCollider3D::default()));
        world.spawn((RigidBody3D::default(), CapsuleCollider3D::default()));
        world.spawn((RigidBody3D::default(), MeshCollider3D::default()));
        world.spawn(CharacterController3D::default());
        world.spawn(Joint3D::default());
        world.spawn(Transform::IDENTITY);
        let measured = world.measure(&mut crate::ecs::Measured::default());
        assert_eq!(measured, 34728);
    }

    /// A world that registered only physics' component types, as a test's or a tool's does, makes
    /// its physics again as it loads another run's world, in each dimension.
    #[test]
    fn a_load_from_another_run_makes_physics_again_by_its_types() {
        for dim3 in [false, true] {
            let mut world = World::seeded(1);
            for at in 0..3 {
                let at = gg_core::math::DVec3::new(f64::from(at) * 2.0, 4.0, 0.0);
                let at = Transform::from_translation(at);
                match dim3 {
                    false => world.spawn((at, RigidBody2D::default(), BoxCollider2D::default())),
                    true => world.spawn((at, RigidBody3D::default(), BoxCollider3D::default())),
                };
            }
            step(&mut world, 5);
            let mut text = String::new();
            world.save_seen(&mut text, None, true).expect("saved");
            let mut loaded = World::seeded(2);
            for registered in [
                loaded.register::<Transform>(),
                loaded.register::<RigidBody2D>(),
                loaded.register::<BoxCollider2D>(),
                loaded.register::<RigidBody3D>(),
                loaded.register::<BoxCollider3D>(),
            ] {
                registered.expect("registered");
            }
            let lines = (1..).zip(text.lines());
            let budget = Budget::another_run();
            loaded
                .load_whole_within(lines, true, &budget)
                .expect("loaded");
            let made = [
                loaded.resource::<Physics2D>().is_some(),
                loaded.resource::<Physics3D>().is_some(),
            ];
            assert_eq!(made, [!dim3, dim3]);
            let mut rebuilt = world.clone();
            rebuild(&mut rebuilt, &Budget::default(), None).expect("unbounded");
            step(&mut loaded, 30);
            step(&mut rebuilt, 30);
            assert_eq!(loaded.hash(), rebuilt.hash(), "3D: {dim3}");
        }
    }

    /// `entity`'s transform.
    pub(super) fn transform(world: &World, entity: Entity) -> Transform {
        *world.get::<Transform>(entity).expect("alive, with one")
    }

    /// RON `text` with `value` in place of the first `field`'s value after the first `marker`.
    ///
    /// A field is its name and a colon, such as `len:`. Its value runs to the next comma, or to
    /// the bracket that closes what holds it.
    pub(super) fn edited(text: &str, marker: &str, field: &str, value: &str) -> String {
        let at = text.find(marker).expect("marked");
        let start = at + text[at..].find(field).expect("a field after the marker") + field.len();
        let mut depth = 0u32;
        let ends = |c: char| match c {
            '(' | '[' => {
                depth += 1;
                false
            }
            ')' | ']' if depth == 0 => true,
            ')' | ']' => {
                depth -= 1;
                false
            }
            ',' => depth == 0,
            _ => false,
        };
        let end = start + text[start..].find(ends).expect("an end");
        format!("{}{value}{}", &text[..start], &text[end..])
    }

    /// A joint naming one body twice joins nothing (`physics.joint_one_body`). It's found only by
    /// the handle. What goes with the handle can't make one body two, such as a NaN scale, which
    /// equals nothing.
    #[test]
    fn a_joint_naming_one_body_twice_joins_nothing_whatever_its_scale() {
        let mut world = World::default();
        let body = world.spawn(Transform::IDENTITY);
        let other = world.spawn(Transform::IDENTITY);
        let found = |entity| Some((u32::from(entity == other), f32::NAN));
        let once = joined(&world, [Some(body), Some(body)], "RigidBody3D", found);
        assert_eq!(
            once.map_err(|(code, _)| code),
            Err("physics.joint_one_body")
        );
        let twice = joined(&world, [Some(body), Some(other)], "RigidBody3D", found);
        assert!(twice.is_ok());
    }

    /// A world gets each kind's resource the first time it steps with a body of that kind.
    #[test]
    fn worlds_get_physics_of_the_kinds_of_bodies_they_have() {
        let mut world = World::default();
        step_physics(&mut world);
        assert!(world.resource::<Physics2D>().is_none());
        assert!(world.resource::<Physics3D>().is_none());
        world.spawn((Transform::IDENTITY, RigidBody3D::default()));
        step_physics(&mut world);
        assert!(world.resource::<Physics2D>().is_none());
        assert!(world.resource::<Physics3D>().is_some());
        world.spawn((Transform::IDENTITY, RigidBody2D::default()));
        step_physics(&mut world);
        assert!(world.resource::<Physics2D>().is_some());
    }
}
