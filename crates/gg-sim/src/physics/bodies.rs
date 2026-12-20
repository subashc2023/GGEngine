//! What bodies do alike in the plane and in space: one source, compiled into each dimension's
//! module, as checks.rs is.
//!
//! - rapier's state, [`Rapier`], and what a rebuild charges as it makes it.
//! - The resource's life: a step adds it, and a rebuild makes it again.
//! - rapier's step, and what comes just before and after it.
//! - Colliders' groups, bodies' and colliders' removal, and contacts' entities.
//! - In development builds, what an entity touches now and the last step's contact points.
//!
//! Each dimension's module names, as this module's parent:
//!
//! - Types: `Physics` (its resource), `Body` (its body component), and `rapier`, its rapier's
//!   prelude.
//! - What differs: `HOOKS` (rapier's hooks for a step) and `needs_physics`. Development builds
//!   also need `changed`, `changed_character`, `spatial` and `Changed::of`.
//!
//! So a fix to bodies lands in both dimensions at once. Colliders' shapes, characters and
//! write-backs stay apart.

#[cfg(feature = "dev")]
use gg_core::math::DVec3;

#[cfg(feature = "dev")]
use super::rapier::Pose;
use serde::{Deserialize, Serialize};

use super::rapier::{
    ActiveCollisionTypes, BroadPhaseBvh, CCDSolver, Collider, ColliderBuilder, ColliderHandle,
    ColliderSet, Group, ImpulseJointSet, IntegrationParameters, InteractionGroups,
    InteractionTestMode, IslandManager, MultibodyJointSet, NarrowPhase, RigidBodyHandle,
    RigidBodySet, RigidBodyType, SoftBodySet,
};
use super::{Body, HOOKS, Physics, checks, needs_physics, vector};
#[cfg(feature = "dev")]
use super::{changed, changed_character, spatial};
use crate::ecs::Budget;
use crate::physics::{BodyType, MADE_PHYSICS, MAX_SPEED, normalized_speed};
use crate::{Entity, Result, Transform, World};

/// Fixed 64-bit per-entry bytes for rapier's dynamic state counted by [`Physics::state_bytes`].
const CONTACT_PAIR_BYTES: u64 = 128;
const CONTACT_MANIFOLD_BYTES: u64 = 512;
const INTERSECTION_PAIR_BYTES: u64 = 64;
const ACTIVE_BODY_BYTES: u64 = 64;

/// What rapier keeps from one step to the next.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Rapier {
    pub(super) bodies: RigidBodySet,
    pub(super) colliders: ColliderSet,
    pub(super) islands: IslandManager,
    pub(super) broad_phase: BroadPhaseBvh,
    pub(super) narrow_phase: NarrowPhase,
    pub(super) impulse_joints: ImpulseJointSet,
    pub(super) multibody_joints: MultibodyJointSet,
    pub(super) soft_bodies: SoftBodySet,
    pub(super) ccd: CCDSolver,
    pub(super) parameters: IntegrationParameters,
    /// What a rebuild charges before it makes each part ([`rebuild`]): unbounded otherwise.
    #[serde(skip)]
    pub(super) charged: Budget,
    /// Whether this physics state is currently being rebuilt from components ([`rebuild`]).
    #[serde(skip)]
    #[allow(dead_code)] // read in 2D tile-world streaming; compiled in both 2D and 3D
    pub(super) rebuilding: bool,
}

impl Default for Rapier {
    fn default() -> Self {
        Self {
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
            rebuilding: false,
        }
    }
}

impl Rapier {
    /// Charges `bytes` for what a rebuild makes next, and says whether they fit its budget.
    ///
    /// Once one doesn't fit, none does, and the rebuild fails: what it makes after is dropped.
    pub(super) fn charge(&self, bytes: usize) -> bool {
        crate::physics::charge(&self.charged, bytes)
    }
}

/// `shape` with a collider's sensor flag and groups.
///
/// A sensor finds kinematic and static bodies too, characters among them, while rapier's default
/// finds only dynamic ones. A static sensor doesn't find static bodies.
pub(super) fn met(
    shape: ColliderBuilder,
    sensor: bool,
    membership: u32,
    filter: u32,
) -> ColliderBuilder {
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

pub(super) fn groups(membership: u32, filter: u32) -> InteractionGroups {
    InteractionGroups::new(
        Group::from_bits_retain(membership),
        Group::from_bits_retain(filter),
        InteractionTestMode::And,
    )
}

/// Steps `world`'s physics of this dimension a tick ([`step_physics`](crate::step_physics)),
/// adding its resource first if a step needs one ([`needs_physics`]).
pub(in crate::physics) fn step(world: &mut World) {
    if world.resource::<Physics>().is_none() {
        if !needs_physics(world) {
            return;
        }
        world.insert_resource(Physics::default());
    }
    world.resource_scope(|world, physics: &mut Physics| physics.step(world));
}

/// Makes `world`'s physics of this dimension again from its components
/// ([`rebuild`](crate::physics::rebuild)), where it has the resource or a step would give it one.
///
/// What `warned` warned of isn't warned of again, or else what the physics it had warned of.
///
/// Fails with `snapshot.too_large` past `budget`, putting the physics it had back.
pub(in crate::physics) fn rebuild(
    world: &mut World,
    budget: &Budget,
    warned: Option<&Physics>,
) -> Result<()> {
    let (mut had, kept) = match world.remove_resource::<Physics>() {
        Some(had) => (had, true),
        None if needs_physics(world) => (Physics::default(), false),
        None => return Ok(()),
    };
    let mut made = Physics {
        gravity: had.gravity,
        max_speed: had.max_speed,
        contacts: std::mem::take(&mut had.contacts),
        ..Physics::default()
    };
    made.rapier.charged = budget.clone();
    made.rapier.rebuilding = true;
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
    made.rapier.rebuilding = false;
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

impl Physics {
    /// Deterministic bytes held by dynamic physics state not covered by per-component measures:
    /// contacts, narrow-phase pairs and manifolds, sensor overlaps, and active island bodies.
    #[doc(hidden)]
    pub fn state_bytes(&self) -> u64 {
        let contacts = self.contacts.measured_bytes();
        let narrow = &self.rapier.narrow_phase;
        let mut pairs = 0u64;
        let mut manifolds = 0u64;
        for pair in narrow.contact_pairs() {
            pairs = pairs.saturating_add(1);
            manifolds = manifolds.saturating_add(pair.manifolds().len() as u64);
        }
        let overlaps = narrow.intersection_pairs().count() as u64;
        let active = self.rapier.islands.num_active_bodies() as u64;
        contacts
            .saturating_add(pairs.saturating_mul(CONTACT_PAIR_BYTES))
            .saturating_add(manifolds.saturating_mul(CONTACT_MANIFOLD_BYTES))
            .saturating_add(overlaps.saturating_mul(INTERSECTION_PAIR_BYTES))
            .saturating_add(active.saturating_mul(ACTIVE_BODY_BYTES))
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

    pub(super) fn step_rapier(&mut self) {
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
            rebuilding: _,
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
            HOOKS,
            &(),
        );
    }

    /// Puts each body a transform's change drove this step exactly where the change put it, going
    /// at its own velocities again ([`drive`](super::drive)).
    pub(super) fn release_driven(&mut self) {
        for &(by, to, linvel, angvel) in &self.driven {
            let body = &mut self.rapier.bodies[by];
            body.set_linvel(linvel, false);
            body.set_angvel(angvel, false);
            body.set_position(to, false);
        }
    }

    /// Takes out each body whose entity is gone, lost its [`Body`] or `Transform`, or came under a
    /// parent. The rest keep their order.
    pub(super) fn unlink_gone(&mut self, world: &World) {
        let rapier = &mut self.rapier;
        self.links.retain(|linked| {
            let entity = linked.entity;
            let has =
                world.get::<Body>(entity).is_some() && world.get::<Transform>(entity).is_some();
            if has && matches!(world.parent(entity), Ok(None)) {
                return true;
            }
            remove_body(rapier, linked.body);
            false
        });
    }

    /// The body of `entity`, a body's or a character's.
    pub(super) fn body_of(&self, entity: Entity) -> Option<RigidBodyHandle> {
        let body = self.links.get(entity).map(|linked| linked.body);
        body.or_else(|| self.characters.get(entity).map(|character| character.body))
    }

    /// Each character and what it hit as it moved in the last step, one pair per hit.
    #[cfg(feature = "dev")]
    fn character_hits(&self) -> impl Iterator<Item = (Entity, Entity)> + '_ {
        (self.touched.iter()).filter_map(|&(character, hit, ..)| Some((character, hit?)))
    }
}

/// Body user data: how queries and contacts find the entity.
pub(super) fn user_data(entity: Entity) -> u128 {
    u128::from(entity.to_bits())
}

/// rapier's kind of body. A kinematic body moves by velocity, like Box2D's.
pub(super) fn body_type(body_type: BodyType) -> RigidBodyType {
    match body_type {
        BodyType::Dynamic => RigidBodyType::Dynamic,
        BodyType::Kinematic => RigidBodyType::KinematicVelocityBased,
        BodyType::Static => RigidBodyType::Fixed,
    }
}

pub(super) fn remove_body(rapier: &mut Rapier, body: RigidBodyHandle) {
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

pub(super) fn replace(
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

/// Each touching pair of colliders, or overlapping pair with a sensor, in rapier's order.
/// Each pair is given as its bodies' entities and whether it is a sensor's.
pub(super) fn touching(rapier: &Rapier) -> impl Iterator<Item = (Entity, Entity, bool)> + '_ {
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
pub(super) fn body_entity(rapier: &Rapier, collider: ColliderHandle) -> Option<Entity> {
    let body = rapier
        .bodies
        .get(rapier.colliders.get(collider)?.parent()?)?;
    Entity::from_bits(u64::try_from(body.user_data).ok()?)
}

/// Adds what `entity` touches by this dimension's physics to `out`, each with whether it's a
/// sensor's touch. See [`touching`](crate::physics::touching).
///
/// The last step's contacts and characters' hits hold between bodies that haven't changed since. A
/// body or character whose transform or colliders were set since is tested where it is now,
/// against every other collider. Its colliders are made afresh from its components where they or
/// its scale changed.
#[cfg(feature = "dev")]
pub(in crate::physics) fn touching_now(
    world: &World,
    entity: Entity,
    out: &mut Vec<(Entity, bool)>,
) {
    let Some(physics) = world.resource::<Physics>() else {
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
    if own_colliders.is_empty() {
        return;
    }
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
/// components are now. Each dimension's module makes it (`Changed::of`).
#[cfg(feature = "dev")]
pub(super) struct Changed {
    pub(super) entity: Entity,
    /// Where its transform puts it.
    pub(super) at: Pose,
    /// The last step's colliders that still hold: those whose components and scale are unchanged.
    pub(super) held: Vec<ColliderHandle>,
    /// Its other colliders, made afresh from its components.
    pub(super) made: Vec<Collider>,
}

#[cfg(feature = "dev")]
impl Changed {
    /// A body or character that lost its transform, body/controller component, or root status
    /// since the last step, so it has no colliders now.
    pub(super) fn gone(entity: Entity) -> Self {
        Self {
            entity,
            at: Pose::IDENTITY,
            held: Vec::new(),
            made: Vec::new(),
        }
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

/// Gives `each` the contacts of the last step. See
/// [`contact_points`](crate::physics::contact_points).
#[cfg(feature = "dev")]
pub(in crate::physics) fn contact_points(
    world: &World,
    each: &mut impl FnMut(Option<Entity>, DVec3, DVec3),
) {
    let Some(physics) = world.resource::<Physics>() else {
        return;
    };
    let rapier = &physics.rapier;
    for pair in rapier.narrow_phase.contact_pairs() {
        let entity = body_entity(rapier, pair.collider1);
        for manifold in pair.solver_manifolds() {
            let normal = spatial(manifold.data.normal);
            for contact in &manifold.data.solver_contacts {
                let (a, b) = manifold
                    .data
                    .solver_contact_world_points(contact, &rapier.bodies);
                each(entity, spatial((a + b) / 2.0), normal);
            }
        }
    }
    for &(entity, _, at, normal) in &physics.touched {
        each(Some(entity), spatial(at), spatial(normal));
    }
}
