//! What characters do alike in the plane and in space: one source, compiled into each dimension's
//! character module, as joints.rs is.
//!
//! Each character module names its dimension as this module's parent:
//!
//! - Types: `Controller` (its component), `Character` (its linked state), `Physics` (its
//!   resource), `Velocity` (its velocity and gravity vector), `Moving` (a velocity-driven
//!   kinematic body), `Passing` (cast filter for one-way colliders), `Slide` (slide state),
//!   `Wedge` (steep-contact wedge tracker), `CarriedTurn` (facing turn carried from a platform),
//!   and `rapier`, its rapier crate.
//! - What differs: `NAME`, `MADE_CHARACTER`, `Rapier`, `body_entity`, `groups`, `remove_body`,
//!   `vector`, `unmoved`, `unfinite_collider`, `one_way_top`, `skip_one_way`, `passes_one_way`,
//!   `speed_at`, `Mover::{wall, slide}`, `Controller::{dropping, update_drop, write_drop}`, and
//!   `Character::{make, take_changes, met}`.
//!
//! So a fix to character movement, carrying or pushing lands in both dimensions at once.
//! Write-backs, one-way platforms, 3D's slide planes and collider components stay apart.

use std::f32::consts::FRAC_PI_2;

use gg_core::math::libm;
use tracing::warn;

use super::rapier::control::{CharacterCollision, KinematicCharacterController};
use super::rapier::geometry::ContactManifold;
use super::rapier::parry::bounding_volume::BoundingVolume;
use super::rapier::parry::query::{
    DefaultQueryDispatcher, PersistentQueryDispatcher, Ray, ShapeCastHit, ShapeCastOptions,
};
use super::rapier::pipeline::{QueryFilterFlags, QueryPipeline};
use super::rapier::prelude::{
    Collider, ColliderHandle, Pose, QueryFilter, RigidBodyHandle, RigidBodyType, RigidBodyVelocity,
    Shape, Vector,
};
use super::{
    CarriedTurn, Character, Controller, MADE_CHARACTER, Moving, NAME, Passing, Physics, Rapier,
    Slide, Velocity, Wedge, body_entity, groups, one_way_top, passes_one_way, remove_body,
    skip_one_way, speed_at, unfinite_collider, unmoved, vector,
};
#[cfg(feature = "dev")]
use crate::Entity;
use crate::codes;
use crate::physics::unfinite;
use crate::{Tick, Transform, World};

/// Up, as characters stand.
pub(super) const UP: Vector = Vector::Y;

/// How far past its gap from the ground a character reaches for the ground: rapier's controller's.
pub(super) const GROUND_REACH: f64 = 0.05;

/// How far off what it slides along a slide nudges a character: rapier's controller's.
pub(super) const NUDGE: f64 = 1.0e-4;

/// The room a character needs past a step's edge to step up. rapier's default, half its width,
/// rules out stairs as narrow as a person's.
const STEP_ROOM: f64 = 0.1;

/// What moves a character: rapier's kinematic character controller's way, with each dimension's
/// wall check and slide solver.
///
/// It leaves out rapier's carrying by kinematic bodies. [`move_character`] carries and pushes
/// characters itself, from the bodies' velocities. Its arithmetic is parry's, libm's and plain
/// `f64`s, so every platform moves a character alike.
#[derive(Clone, Copy)]
pub(super) struct Mover {
    /// The cosine of `max_slope`: a hit whose normal's up part is at most this is a wall, and one
    /// at least this doesn't slide.
    pub(super) climbs: f64,
    /// How high a step it climbs, if it climbs any.
    step: Option<f64>,
    /// How far down it keeps to the ground, if it does.
    snap: Option<f64>,
    /// Whether it passes through every one-way collider (2D only; always false in 3D).
    drop: bool,
}

/// What a move did: how far it went, and whether it ended on the ground.
struct Moved {
    translation: Vector,
    grounded: bool,
}

/// The move's query state, shape, pose and gap, passed to [`Mover::step_up`].
struct StepCtx<'a, 'q> {
    queries: &'a QueryPipeline<'q>,
    passing: &'a mut Passing,
    shape: &'a dyn Shape,
    at: &'a Pose,
    gap: f64,
}

impl Mover {
    fn new(controller: &Controller) -> Self {
        // Compared rather than `min`ed, so a NaN slope climbs nothing.
        let slope = if controller.max_slope < FRAC_PI_2 {
            controller.max_slope
        } else {
            FRAC_PI_2
        };
        let slope = if slope > 0.0 { slope } else { 0.0 };
        Self {
            climbs: libm::cos(slope.into()),
            step: (controller.step_height > 0.0).then_some(controller.step_height.into()),
            snap: (controller.snap > 0.0).then_some(controller.snap.into()),
            drop: controller.dropping(),
        }
    }

    /// The same, without stepping or snapping: for being carried or pushed.
    fn carried(self) -> Self {
        Self {
            step: None,
            snap: None,
            ..self
        }
    }

    /// Whether a surface of `normal` is ground: up at all, within 89.94 degrees of up like
    /// rapier's, and a slope it climbs or level, which a `max_slope` of 0 climbs.
    fn ground(self, normal: Vector) -> bool {
        let up = normal.dot(UP);
        up >= 1.0e-3 && (up > self.climbs || level(normal).length() <= 1.0e-6)
    }

    /// Whether `collider` is ground beside `point`, where it touches a character at a slant
    /// `normal`: the top of a ledge or step whose edge the character hangs past.
    fn ledge(self, collider: &Collider, point: Vector, normal: Vector, reach: f64) -> bool {
        // Straight down onto the point, from over the side away from the character: onto the top
        // beside an edge, or onto the face of a slope.
        let from = point + UP * reach - level(normal).normalize_or_zero() * NUDGE;
        let ray = Ray::new(from, -UP);
        let shape = collider.shape();
        let hit = shape.cast_ray_and_get_normal(collider.position(), &ray, 2.0 * reach, true);
        // A ray from inside, under a face too steep for the nudge, meets no normal.
        hit.is_some_and(|hit| self.ground(hit.normal))
    }

    /// Whether `shape` at `at` stands on ground: within `gap` and the ground reach of a slope it
    /// climbs, of a ledge's edge, or of slopes and walls that wedge it.
    ///
    /// - It doesn't stand on a slope too steep to climb, so it slides down one and can't jump
    ///   from it.
    /// - Hanging past a ledge or step, it touches the edge at a slant. The edge counts where the
    ///   top beside it does, as Kinematic Character Controller's ledge check counts it. So it keeps
    ///   to ledges, and stays grounded up stairs.
    /// - Where a fall kept out of what it touches goes no way down, such as in a narrow cleft, it
    ///   stands, as Jolt's `CharacterVirtual` does. Else it couldn't jump out, and its fall would
    ///   speed up for good.
    /// - A 2D one-way collider counts only on its top, and only when `shape` isn't inside it and
    ///   isn't dropping through.
    fn grounded(self, queries: &QueryPipeline<'_>, shape: &dyn Shape, at: &Pose, gap: f64) -> bool {
        let reach = gap + GROUND_REACH;
        let around = shape.compute_aabb(at).loosened(reach);
        let mut manifolds: Vec<ContactManifold> = Vec::new();
        let mut steep = Wedge::default();
        for (_, collider) in queries.intersect_aabb_conservative(around) {
            let top = one_way_top(collider);
            if skip_one_way(queries, shape, at, collider, top, self.drop) {
                continue;
            }
            manifolds.clear();
            let between = at.inv_mul(collider.position());
            let found = DefaultQueryDispatcher.contact_manifolds(
                &between,
                shape,
                collider.shape(),
                reach,
                &mut manifolds,
                &mut None,
            );
            if found.is_err() {
                continue;
            }
            for manifold in &manifolds {
                let near = manifold.points.iter().find(|point| point.dist <= reach);
                let Some(point) = near else {
                    continue;
                };
                let normal = -(at.rotation * manifold.local_n1);
                if passes_one_way(top, normal) {
                    continue;
                }
                let point = collider.position().transform_point(point.local_p2);
                let slant = normal.dot(UP) >= 1.0e-3;
                if self.ground(normal) || slant && self.ledge(collider, point, normal, reach) {
                    return true;
                }
                steep.push(normal);
            }
        }
        steep.wedged()
    }

    /// Moves `shape` at `at` by as much of `way` as `queries` lets it, sliding, stepping and
    /// snapping. Each hit goes into `hits`.
    fn move_shape(
        self,
        queries: &QueryPipeline<'_>,
        shape: &dyn Shape,
        at: &Pose,
        way: Vector,
        hits: &mut Vec<CharacterCollision>,
    ) -> Moved {
        let height = shape.compute_local_aabb().extents().y;
        let gap = gap(shape);
        let place = |translation: Vector| Pose::from_translation(translation) * *at;
        let mut translation = Vector::ZERO;
        if direction(way).is_none() {
            // Nothing moves it, so no cast stops what was pushed into it from passing through.
            translation = depenetrate(queries, shape, at, gap, height);
        }
        let started_grounded = self.grounded(queries, shape, &place(translation), gap);
        // The one-way colliders it met other than from above (2D), and the planes hit (3D).
        let mut passing = Passing::new(self.drop);
        let mut slide = Slide::new();
        let mut remaining = way;
        for _ in 0..20 {
            let Some((toward, length)) = direction(remaining) else {
                break;
            };
            let options = cast(gap, length);
            let Some((handle, hit)) =
                passing.cast(queries, &place(translation), toward, shape, options)
            else {
                translation += remaining;
                break;
            };
            let allowed = toward * hit.time_of_impact;
            translation += allowed;
            remaining -= allowed;
            hits.push(CharacterCollision {
                handle,
                character_pos: place(translation),
                translation_applied: translation,
                translation_remaining: remaining,
                hit,
            });
            let wall = self.wall(hit.normal1);
            let at = place(translation);
            let stepped = wall
                .then(|| {
                    let mut ctx = StepCtx {
                        queries,
                        passing: &mut passing,
                        shape,
                        at: &at,
                        gap,
                    };
                    self.step_up(&mut ctx, handle, &mut remaining)
                })
                .flatten();
            match stepped {
                Some(up) => {
                    translation += up;
                    // Up the step, the planes it hit below are behind it.
                    slide.reset();
                }
                None => remaining = self.slide(hit.normal1, wall, way, remaining, &mut slide),
            }
        }
        if started_grounded
            && let Some(snap) = self.snap
            && translation.dot(UP) <= 0.0
            && let Some((_, hit)) =
                passing.cast(queries, &place(translation), -UP, shape, cast(gap, snap))
        {
            translation -= UP * hit.time_of_impact;
        }
        // Snapped onto a slope too steep to climb, it doesn't stand there.
        let grounded = self.grounded(queries, shape, &place(translation), gap);
        Moved {
            translation,
            grounded,
        }
    }

    /// Steps the shape in `ctx`, against a wall it hit, `stair`, up onto it, if it can.
    ///
    /// It can if the step is no higher than `step`, it isn't dynamic, there's room above and
    /// beyond, and what it lands on isn't too steep to climb. Gives how far it went, and takes
    /// that from `remaining`. In 2D it passes through one-way colliders as its move does.
    fn step_up(
        self,
        ctx: &mut StepCtx<'_, '_>,
        stair: ColliderHandle,
        remaining: &mut Vector,
    ) -> Option<Vector> {
        let step = self.step?;
        let StepCtx {
            queries,
            passing,
            shape,
            at,
            gap,
        } = ctx;
        let gap = *gap;
        let stair = queries.colliders.get(stair)?;
        let dynamic = stair.parent().and_then(|body| queries.bodies.get(body));
        if dynamic.is_some_and(|body| body.is_dynamic()) {
            // It pushes what's dynamic rather than climb it.
            return None;
        }
        let mut queries = **queries;
        queries.filter.flags |= QueryFilterFlags::EXCLUDE_DYNAMIC;
        let (high, room) = (step + gap, STEP_ROOM + gap);
        let (across, _) = direction(level(*remaining))?;
        if passing
            .cast(&queries, at, UP, *shape, cast(gap, high))
            .is_some()
        {
            return None;
        }
        let raised = Pose::from_parts(at.translation + UP * high, at.rotation);
        if passing
            .cast(&queries, &raised, across, *shape, cast(gap, room))
            .is_some()
        {
            return None;
        }
        let beyond = Pose::from_parts(raised.translation + across * room, raised.rotation);
        let landing = passing.cast(&queries, &beyond, -UP, *shape, cast(gap, high));
        if let Some((_, hit)) = landing {
            let up = UP * remaining.dot(UP);
            let along = subtract_hit(up, &hit) + subtract_hit(*remaining - up, &hit);
            if along.dot(UP) >= 0.0 && hit.normal1.dot(UP) < self.climbs {
                return None;
            }
        }
        let height = high - landing.map_or(high, |(_, hit)| hit.time_of_impact);
        *remaining -= UP * height;
        let ahead = across * across.dot(*remaining).min(room);
        *remaining -= ahead;
        Some(UP * height + ahead)
    }
}

/// The level part of `v`.
pub(super) fn level(v: Vector) -> Vector {
    v - UP * v.dot(UP)
}

/// The unit direction and length of `way`, unless it's too short to go.
pub(super) fn direction(way: Vector) -> Option<(Vector, f64)> {
    let length = way.length();
    (length > 1.0e-5).then(|| (way / length, length))
}

/// A character's gap from what it moves against: a hundredth of its height, like rapier's.
fn gap(shape: &dyn Shape) -> f64 {
    let gap = 0.01 * shape.compute_local_aabb().extents().y;
    if gap > 0.0 && gap.is_finite() {
        gap
    } else {
        0.0
    }
}

/// A cast up to `length`, stopping `gap` short.
fn cast(gap: f64, length: f64) -> ShapeCastOptions {
    ShapeCastOptions {
        max_time_of_impact: length,
        target_distance: gap,
        stop_at_penetration: false,
        compute_impact_geometry_on_penetration: true,
    }
}

/// `way` with what goes into `hit`'s surface taken out.
fn subtract_hit(way: Vector, hit: &ShapeCastHit) -> Vector {
    // A little more than all, so it doesn't go into the surface by rounding.
    let into = (-way).dot(hit.normal1).max(0.0) * (1.0 + 1.0e-5);
    way + hit.normal1 * into
}

/// Whether a character that a body carried or pushed `way` went less than half of it, `went`.
fn blocked(way: Vector, went: Vector) -> bool {
    let length = way.length_squared();
    length > 0.0 && went.dot(way) < 0.5 * length
}

/// How far to move `shape` at `at` out of what it overlaps, back to `gap` from it.
///
/// It goes at most a quarter of `height` in all, in up to four passes, so being pushed out of one
/// collider doesn't leave it in another.
fn depenetrate(
    queries: &QueryPipeline<'_>,
    shape: &dyn Shape,
    at: &Pose,
    gap: f64,
    height: f64,
) -> Vector {
    let most = height * 0.25;
    let (mut moved, mut applied) = (Vector::ZERO, 0.0);
    for _ in 0..4 {
        let now = Pose::from_translation(moved) * *at;
        let around = shape.compute_aabb(&now).loosened(gap);
        let mut corrected = false;
        for (_, collider) in queries.intersect_aabb_conservative(around) {
            // A one-way collider lets out what's inside it whichever way it goes.
            if collider.is_sensor() || one_way_top(collider).is_some() {
                continue;
            }
            let now = Pose::from_translation(moved) * *at;
            let between = now.inv_mul(collider.position());
            let contact = (queries.dispatcher).contact(&between, shape, collider.shape(), 0.0);
            if let Ok(Some(contact)) = contact
                && contact.dist < -1.0e-5
            {
                let push = (gap - contact.dist).min(most - applied);
                if push <= 0.0 {
                    return moved;
                }
                // The normal points from the character into what it overlaps.
                moved -= (now.rotation * contact.normal1) * push;
                applied += push;
                corrected = true;
            }
        }
        if !corrected {
            break;
        }
    }
    moved
}

/// What a grounded `character` stands on, within its reach for the ground.
///
/// Returns the entity, where it touches and the normal there, in the world's space. A character
/// standing still moves by nothing, so it hits nothing. The tool API's `touching` and the Contacts
/// overlay take its ground from here.
#[cfg(feature = "dev")]
fn ground(rapier: &Rapier, character: &Character) -> Option<(Option<Entity>, Vector, Vector)> {
    if !character.controller.grounded {
        return None;
    }
    let Rapier {
        bodies,
        colliders,
        broad_phase,
        narrow_phase,
        impulse_joints,
        ..
    } = rapier;
    let collider = colliders.get(character.collider)?;
    let on_body = collider.position_wrt_parent().copied();
    // Where its move put it. The step goes there.
    let own = character.body;
    let at = *bodies.get(own)?.next_position() * on_body.unwrap_or(Pose::IDENTITY);
    let shape = collider.shared_shape();
    let (_, membership, filter) = character.met();
    // Leaves out what a joint keeps it from colliding with, like its move does.
    let apart = |_: ColliderHandle, other: &Collider| {
        let joined = other
            .parent()
            .map(|other| impulse_joints.joints_between(own, other));
        !joined.is_some_and(|mut joints| joints.any(|(_, joint)| !joint.data.contacts_enabled))
    };
    let filter = QueryFilter::new()
        .exclude_rigid_body(own)
        .exclude_sensors()
        .groups(groups(membership, filter))
        .predicate(&apart);
    let queries =
        broad_phase.as_query_pipeline(narrow_phase.query_dispatcher(), bodies, colliders, filter);
    let down = ShapeCastOptions {
        max_time_of_impact: gap(&**shape) + GROUND_REACH,
        target_distance: 0.0,
        stop_at_penetration: false,
        compute_impact_geometry_on_penetration: true,
    };
    let drop = character.controller.dropping();
    let (under, hit) = Passing::new(drop).cast(&queries, &at, -UP, &**shape, down)?;
    Some((body_entity(rapier, under), hit.witness1, hit.normal1))
}

/// The velocity-driven kinematic body that `shape`, at `at`, stands on, if any.
///
/// That is what a cast of the shape straight down meets within `gap`, the gap from the ground,
/// plus the reach for the ground.
fn platform(
    queries: &QueryPipeline<'_>,
    shape: &dyn Shape,
    at: &Pose,
    gap: f64,
    drop: bool,
) -> Option<RigidBodyHandle> {
    let down = ShapeCastOptions {
        max_time_of_impact: gap + GROUND_REACH,
        target_distance: 0.0,
        stop_at_penetration: false,
        compute_impact_geometry_on_penetration: false,
    };
    let (hit, _) = Passing::new(drop).cast(queries, at, -UP, shape, down)?;
    let under = queries.colliders.get(hit)?.parent()?;
    let body = queries.bodies.get(under)?;
    (body.body_type() == RigidBodyType::KinematicVelocityBased).then_some(under)
}

impl Physics {
    /// Takes out each character whose entity has gone, lost its controller, collider or
    /// `Transform`, gained a rigid body, or come under a parent. The rest keep their order.
    pub(in super::super) fn unlink_gone_characters(&mut self, world: &World) {
        let rapier = &mut self.rapier;
        self.characters.retain(|character| {
            let entity = character.entity;
            let has = world.get::<Controller>(entity).is_some()
                && world.get::<Transform>(entity).is_some()
                && unmoved(world, entity).is_none();
            if has && matches!(world.parent(entity), Ok(None)) {
                return true;
            }
            remove_body(rapier, character.body);
            false
        });
    }

    /// Makes a character for each entity that has become one, in query order.
    ///
    /// Takes in what changed of each existing character, the same way bodies are found. Warns once
    /// of each entity whose controller doesn't make one.
    pub(in super::super) fn find_characters(&mut self, world: &World) {
        let rapier = &mut self.rapier;
        let warned = &mut self.unmoved;
        warned.retain(|&entity| {
            let controlled = world.get::<Controller>(entity).is_some();
            controlled && unmoved(world, entity).is_some()
        });
        let refused = |entity| {
            unfinite::<Transform>(world, entity, "Transform")
                .or_else(|| unfinite_collider(world, entity))
        };
        self.characters
            .find::<Controller>(world, NAME, refused, |characters, entity| {
                if let Some(why) = unmoved(world, entity) {
                    if !warned.contains(&entity) {
                        let id = world.id(entity).expect("found alive");
                        warn!(
                            code = codes::PHYSICS_NOT_CHARACTER.as_str(),
                            entity = %id,
                            "Entity {id}'s {NAME} doesn't move it: {why}"
                        );
                        warned.push(entity);
                    }
                    return;
                }
                match characters.get_mut(entity) {
                    Some(character) => character.take_changes(rapier, world),
                    None if rapier.charge(MADE_CHARACTER) => {
                        characters.push(Character::make(rapier, world, entity));
                    }
                    None => {}
                }
            });
    }

    /// Moves each character, in order, as far as its controller lets it go this step.
    ///
    /// A character goes toward where its velocity takes it, against the colliders as the last
    /// step left them. It skips the colliders of bodies joined to it without colliding (a joint's
    /// `bodies_collide`). Its body goes there as rapier steps, pushing what's dynamic that it hit.
    ///
    /// - A character on a kinematic body goes on as far as the body carries it, against the rest.
    /// - A kinematic body moving into a character pushes it as far as the body would go into it,
    ///   against the rest. So a rising platform lifts it rather than passing through.
    /// - A character carried up or pushed less than half that way is crushed.
    ///
    /// Writes its velocity, `grounded` and `crushed` into its entity's controller, if they
    /// changed.
    pub(in super::super) fn move_characters(&mut self, world: &mut World) {
        // The kinematic bodies that go by their velocities, as they go this step. Each character
        // moves against them where they are, then is carried and pushed by them.
        self.moving.clear();
        if !self.characters.linked.is_empty() {
            for linked in &self.links.linked {
                let body = &self.rapier.bodies[linked.body];
                if body.body_type() == RigidBodyType::KinematicVelocityBased {
                    self.moving
                        .push((linked.body, body.linvel(), body.angvel()));
                }
            }
        }
        self.touched.clear();
        for character in &mut self.characters.linked {
            move_character(
                &mut self.rapier,
                character,
                &self.moving,
                self.gravity,
                &mut self.hits,
                world,
            );
            // rapier's casts give what was hit's point and normal in the world's space.
            let touched = (self.hits.iter()).map(|hit| {
                let other = body_entity(&self.rapier, hit.handle);
                (character.entity, other, hit.hit.witness1, hit.hit.normal1)
            });
            self.touched.extend(touched);
            // Adds its ground unless its move hit the ground already.
            #[cfg(feature = "dev")]
            if let Some((other, at, normal)) = ground(&self.rapier, character)
                && !(self.touched.iter()).any(|t| t.0 == character.entity && t.1 == other)
            {
                self.touched.push((character.entity, other, at, normal));
            }
        }
    }
}

/// Moves `character` like [`Physics::move_characters`] says. `moving` is the kinematic bodies
/// that go by their velocities.
fn move_character(
    rapier: &mut Rapier,
    character: &mut Character,
    moving: &[Moving],
    gravity: Velocity,
    hits: &mut Vec<CharacterCollision>,
    world: &mut World,
) {
    // The components' `f32`s, and rapier's `f64`s.
    let (dt, step) = (Tick::DT.as_secs_f32(), Tick::DT.as_secs_f64());
    let Rapier {
        bodies,
        colliders,
        broad_phase,
        narrow_phase,
        impulse_joints,
        ..
    } = rapier;
    let mut controller = character.controller;
    // Gravity pulls it while walking too. That keeps the controller's gap from the ground.
    // Without gravity, a character on a large box sinks some centimeters as the snaps miss.
    // Standing still, it moves by nothing: its place stays as it was. Dropping through (2D), it
    // falls from standing still too.
    let still = controller.velocity == Velocity::ZERO && !controller.dropping();
    let mut velocity = controller.velocity;
    if !(still && controller.grounded) {
        velocity += gravity * controller.gravity * dt;
    }
    let mut way = velocity * dt;
    // A non-finite way goes nowhere. It comes from a velocity a game left non-finite.
    if !way.is_finite() {
        way = Velocity::ZERO;
    }
    let body = &bodies[character.body];
    let collider = &colliders[character.collider];
    let shape = collider.shared_shape().clone();
    let on_body = collider.position_wrt_parent().copied();
    // Uses its body's position, which a move this tick changed, not where the last step left the
    // collider.
    let at = *body.position() * on_body.unwrap_or(Pose::IDENTITY);
    let mass = collider.mass();
    let mover = Mover::new(&controller);
    let own = character.body;
    // Leaves out what a joint keeps it from colliding with. rapier's contacts leave that out, but
    // its queries don't. Only a character joined to something asks, so the rest sweep as before.
    let joined = impulse_joints.attached_joints(own).next().is_some();
    let apart = |_: ColliderHandle, other: &Collider| {
        let joined = other
            .parent()
            .map(|other| impulse_joints.joints_between(own, other));
        !joined.is_some_and(|mut joints| joints.any(|(_, joint)| !joint.data.contacts_enabled))
    };
    let (sensor, membership, filter) = character.met();
    let met = groups(membership, filter);
    let mut alone = QueryFilter::new()
        .exclude_rigid_body(own)
        .exclude_sensors()
        .groups(met);
    if joined {
        alone = alone.predicate(&apart);
    }
    let dispatcher = narrow_phase.query_dispatcher();
    let queries = broad_phase.as_query_pipeline(dispatcher, bodies, colliders, alone);
    let gap = gap(&*shape);
    let ground = if controller.grounded {
        let under = platform(&queries, &*shape, &at, gap, mover.drop);
        under.and_then(|under| moving.iter().find(|(by, ..)| *by == under))
    } else {
        None
    };
    hits.clear();
    let moved = mover.move_shape(&queries, &*shape, &at, vector(way), hits);
    // Being carried and pushed sweeps against the rest, without the stepping or snapping its own
    // move did.
    let carried = mover.carried();
    let mut total = moved.translation;
    let mut crushed = false;
    // Carries it as the body it stands on goes this step, from the body's position to the one its
    // velocities reach, like rapier moves the body. Its middle goes where that takes the body's
    // point under it. So a turning body carries it round at the same distance from its axis, and
    // in 3D turns its facing about up as far as the body turns.
    let mut turned = CarriedTurn::none();
    if let Some(&(under, linvel, angvel)) = ground {
        let body = &bodies[under];
        let was = *body.position();
        let velocities = RigidBodyVelocity { linvel, angvel };
        let will = velocities.integrate(step, &was, &body.local_center_of_mass());
        let middle = (Pose::from_translation(total) * at).translation;
        let way = will.transform_point(was.inverse_transform_point(middle)) - middle;
        turned = CarriedTurn::of(was.rotation, will.rotation);
        if way != Vector::ZERO && way.is_finite() {
            let beside = |handle: ColliderHandle, other: &Collider| {
                other.parent() != Some(under) && (!joined || apart(handle, other))
            };
            let filter = QueryFilter::new()
                .exclude_rigid_body(own)
                .exclude_sensors()
                .groups(met)
                .predicate(&beside);
            let queries = broad_phase.as_query_pipeline(dispatcher, bodies, colliders, filter);
            let from = Pose::from_translation(total) * at;
            let went = carried.move_shape(&queries, &*shape, &from, way, hits);
            total += went.translation;
            // Only a lift crushes what it carries. Across, the body slides on under it.
            crushed |= way.y > 0.0 && blocked(UP * way.y, went.translation);
        }
    }
    for &(by, linvel, angvel) in moving {
        if ground.is_some_and(|(under, ..)| *under == by) {
            continue;
        }
        let from = Pose::from_translation(total) * at;
        let middle = bodies[by].center_of_mass();
        let speed = speed_at(linvel, angvel, middle, from.translation);
        if speed == Vector::ZERO || !speed.is_finite() {
            continue;
        }
        // Only a body near enough to reach it this step, by their boxes, is cast.
        let reach = shape
            .compute_aabb(&from)
            .loosened(speed.length() * step + gap);
        let near = bodies[by].colliders().iter().any(|&collider| {
            let collider = colliders.get(collider);
            collider.is_some_and(|it| it.compute_aabb().intersects(&reach))
        });
        if !near {
            continue;
        }
        // How soon it reaches the character, in the character's frame.
        let on_it = |handle: ColliderHandle, other: &Collider| {
            other.parent() == Some(by) && (!joined || apart(handle, other))
        };
        let filter = QueryFilter::new()
            .exclude_sensors()
            .groups(met)
            .predicate(&on_it);
        let queries = broad_phase.as_query_pipeline(dispatcher, bodies, colliders, filter);
        let toward = ShapeCastOptions {
            max_time_of_impact: step,
            target_distance: gap,
            stop_at_penetration: false,
            compute_impact_geometry_on_penetration: true,
        };
        // A one-way body (2D) pushes it only by its top.
        let Some((_, hit)) = Passing::new(false).cast(&queries, &from, -speed, &*shape, toward)
        else {
            continue;
        };
        let beside = |handle: ColliderHandle, other: &Collider| {
            other.parent() != Some(by) && (!joined || apart(handle, other))
        };
        let filter = QueryFilter::new()
            .exclude_rigid_body(own)
            .exclude_sensors()
            .groups(met)
            .predicate(&beside);
        let queries = broad_phase.as_query_pipeline(dispatcher, bodies, colliders, filter);
        let push = speed * (step - hit.time_of_impact);
        let went = carried.move_shape(&queries, &*shape, &from, push, hits);
        total += went.translation;
        crushed |= blocked(push, went.translation);
    }
    if !sensor {
        // rapier's controller pushes what's dynamic that the character hit. It reads only its up
        // and its gap, both as the mover's, and doesn't measure slopes.
        let pushes = KinematicCharacterController::default();
        let mut pushing = broad_phase.as_query_pipeline_mut(dispatcher, bodies, colliders, alone);
        let hits = &*hits;
        pushes.solve_character_collision_impulses(step, &mut pushing, &*shape, mass, hits);
    }
    if controller.dropping() {
        // It drops until it's clear of every one-way collider.
        let queries = broad_phase.as_query_pipeline(dispatcher, bodies, colliders, alone);
        let end = Pose::from_translation(total) * at;
        controller.update_drop(&queries, &*shape, &end, gap);
    }
    let body = &mut bodies[character.body];
    body.set_next_kinematic_translation(body.translation() + total);
    turned.apply(body, character, world);
    let went_y = moved.translation.y as f32;
    if moved.grounded && velocity.y < 0.0 {
        velocity.y = 0.0;
    } else if way.y > 0.0 && went_y < way.y {
        // Something above it took some of the way up, if not all.
        velocity.y = went_y / dt;
    }
    controller.velocity = velocity;
    controller.grounded = moved.grounded;
    controller.crushed = crushed;
    if controller != character.controller {
        let kept = world.get_mut::<Controller>(character.entity);
        let kept = kept.expect("linked this step: alive, with one");
        kept.velocity = controller.velocity;
        kept.grounded = controller.grounded;
        kept.crushed = controller.crushed;
        kept.write_drop(controller);
        character.controller = *kept;
    }
}
