//! Characters: entities that a kinematic character controller moves each step.
//!
//! A character goes at its game's velocity, slides along what it hits, climbs slopes and steps,
//! and keeps to the ground going down. It works like 2D's ([`CharacterController2D`]).
//!
//! [`CharacterController2D`]: crate::CharacterController2D

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use gg_core::math::{DVec3, Quat, Vec3, libm};
use rapier3d::control::{CharacterCollision, KinematicCharacterController};
use rapier3d::geometry::ContactManifold;
use rapier3d::parry::bounding_volume::BoundingVolume;
use rapier3d::parry::query::{
    DefaultQueryDispatcher, PersistentQueryDispatcher, Ray, ShapeCastHit, ShapeCastOptions,
};
use rapier3d::pipeline::{QueryFilterFlags, QueryPipeline};
use rapier3d::prelude::{
    Collider, ColliderHandle, Pose, QueryFilter, RigidBodyBuilder, RigidBodyHandle, RigidBodyType,
    RigidBodyVelocity, Shape, Vector,
};
use tracing::warn;

use super::{
    CapsuleCollider3D, MADE_CHARACTER, Physics3D, Rapier, RigidBody3D, at, groups, remove_body,
    replace, rotation, user_data, vector,
};
use crate::codes;
use crate::ecs::{Hooks, Writable};
use crate::physics::{Link, kept, unfinite};
use crate::{Component, Entity, Reflect, Tick, Transform, World};

/// A character that 3D physics moves through a kinematic character controller.
///
/// It moves in the ticks a layer runs [`step_physics`](crate::step_physics) in. It goes at
/// `velocity`, slides along what it hits, climbs slopes up to `max_slope` and steps up to
/// `step_height`, and keeps to the ground going down as far as `snap`.
///
/// - It moves as its entity's [`CapsuleCollider3D`], its body kinematic. It pushes what's dynamic
///   and stops for everything else, characters included. It passes through sensors, through what
///   a [`Joint3D`](super::Joint3D) joins it to without colliding, and through what its capsule's
///   groups don't meet. A sensor capsule pushes nothing, and nothing pushes it.
/// - A kinematic [`RigidBody3D`] it stands on (a platform, lift or carousel) carries it as the
///   body goes and turns. A kinematic body moving into it pushes it ahead.
/// - Its entity needs no [`RigidBody3D`]. With one, it's moved as a body and the controller does
///   nothing. Without a `CapsuleCollider3D`, the controller does nothing too. Both cases are
///   warned of once (`physics.not_character`). A character under a parent isn't moved
///   (`physics.child_body`).
///
/// Its state is the world's, so replays and peers move it alike. The state is `velocity`, which
/// gravity pulls down off the ground, `grounded` and `crushed`. Its entity's rotation is the game's to set,
/// as the way it faces. Physics moves its translation. Physics turns it only as far as a body it
/// stands on turns about up.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
#[reflect(component)]
pub struct CharacterController3D {
    /// How fast it means to go, in units a second, set by its game, such as from player input.
    ///
    /// Across is to walk, up is to jump. Each step pulls it down by the world's gravity times
    /// `gravity`. Its fall stops as it lands, and its rise stops at a ceiling. The across part
    /// stays as set.
    pub velocity: Vec3,
    /// How much of the world's gravity, [`Physics3D::gravity`], pulls it down: 1 is all of it, and
    /// 0 is none, such as for something that flies.
    #[reflect(default = 1.0)]
    pub gravity: f32,
    /// The steepest slope it climbs, from level, up to a quarter turn. Steeper slopes are walls: it
    /// slides along them, and down one it stands on. Values past a quarter turn count as one.
    #[reflect(degrees, min = 0.0, default = FRAC_PI_4)]
    pub max_slope: f32,
    /// How high a step it climbs onto as it walks into one, in units: none at 0.
    #[reflect(min = 0.0, default = 0.3)]
    pub step_height: f32,
    /// How far the ground below it may fall away as it walks while it still keeps to the ground,
    /// in units: none at 0. The ground falls away such as down a slope or step.
    #[reflect(min = 0.0, default = 0.2)]
    pub snap: f32,
    /// Whether it stood on ground after it last moved: a slope it climbs or the edge of one, or
    /// where slopes wedge it. A game reads it, such as to allow a jump.
    pub grounded: bool,
    /// Whether a kinematic body pressed it against something at its last move, so it went less
    /// than half the way the body carried or pushed it. Examples: a lift carrying it into a
    /// ceiling, or a moving wall pushing it into another.
    ///
    /// Physics leaves the body going and the character wedged. A game reads it to choose, such as
    /// to stop the lift or hurt the character.
    #[reflect(default = false, hashed_when_set)]
    pub crushed: bool,
}

impl Component for CharacterController3D {
    fn kept_bytes() -> u64 {
        crate::physics::RAPIER_3D_BYTES
    }

    fn hooks() -> Option<&'static Hooks> {
        Some(&crate::physics::HOOKS)
    }
}

impl Writable for CharacterController3D {}

impl Default for CharacterController3D {
    fn default() -> Self {
        Self {
            velocity: Vec3::ZERO,
            gravity: 1.0,
            max_slope: FRAC_PI_4,
            step_height: 0.3,
            snap: 0.2,
            grounded: false,
            crushed: false,
        }
    }
}

/// Up, as characters stand.
const UP: Vector = Vector::Y;

/// How far past its gap from the ground a character reaches for the ground: rapier's controller's.
const GROUND_REACH: f64 = 0.05;

/// How far off what it slides along a slide nudges a character: rapier's controller's.
const NUDGE: f64 = 1.0e-4;

/// The room a character needs past a step's edge to step up. rapier's default, half its width,
/// rules out stairs as narrow as a person's.
const STEP_ROOM: f64 = 0.1;

/// The most planes a move keeps out of, as Quake's `MAX_CLIP_PLANES`. Past them it stops.
const PLANES: usize = 5;

/// What moves a character: rapier's kinematic character controller's way, with slides that
/// project onto the planes hit.
///
/// rapier3d's controller keeps a slide's level part as the slope's level tangent, its normal
/// crossed with up. Where the normal rounds to straight up there is none, and it drops a walk (its
/// issue 1019). This one keeps a move out of the planes it hits as Quake's `PM_SlideMove` does:
/// along the crease of two, and stopped by a third. A walk takes a slope too steep to climb for a
/// vertical wall, as Jolt's `CharacterVirtual` does. It casts, steps and snaps like rapier's
/// otherwise, and like 2D's.
///
/// It leaves out rapier's carrying by kinematic bodies. [`move_character`] carries and pushes
/// characters itself, from the bodies' velocities. Its arithmetic is parry's, libm's and plain
/// `f64`s, so every platform moves a character alike.
#[derive(Clone, Copy)]
struct Mover {
    /// The cosine of `max_slope`: a hit whose normal's up part is at most this is a wall, and one
    /// at least this doesn't slide.
    climbs: f64,
    /// How high a step it climbs, if it climbs any.
    step: Option<f64>,
    /// How far down it keeps to the ground, if it does.
    snap: Option<f64>,
}

/// What a move did: how far it went, and whether it ended on the ground.
struct Moved {
    translation: Vector,
    grounded: bool,
}

impl Mover {
    fn new(controller: &CharacterController3D) -> Self {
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

    /// Whether a hit of `normal` is a wall: a slope too steep to climb, neither a ceiling nor
    /// level, which a `max_slope` of 0 would otherwise make one.
    fn wall(self, normal: Vector) -> bool {
        let up = normal.dot(UP);
        up >= 0.0 && up <= self.climbs && level(normal).length() > 1.0e-6
    }

    /// Whether a surface of `normal` is ground: up at all, within 89.94 degrees of up like
    /// rapier's, and a slope it climbs or level.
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
    fn grounded(self, queries: &QueryPipeline<'_>, shape: &dyn Shape, at: &Pose, gap: f64) -> bool {
        let reach = gap + GROUND_REACH;
        let around = shape.compute_aabb(at).loosened(reach);
        let mut manifolds: Vec<ContactManifold> = Vec::new();
        let mut steep = Planes::default();
        for (_, collider) in queries.intersect_aabb_conservative(around) {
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
                let point = collider.position().transform_point(point.local_p2);
                let slant = normal.dot(UP) >= 1.0e-3;
                if self.ground(normal) || slant && self.ledge(collider, point, normal, reach) {
                    return true;
                }
                // Past the most planes, the rest only leave the wedge check.
                steep.add(normal);
            }
        }
        steep.keep_out(-UP).dot(UP) > -1.0e-6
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
        let mut planes = Planes::default();
        let mut remaining = way;
        for _ in 0..20 {
            let Some((toward, length)) = direction(remaining) else {
                break;
            };
            let options = cast(gap, length);
            let Some((handle, hit)) =
                queries.cast_shape(&place(translation), toward, shape, options)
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
                .then(|| self.step_up(queries, shape, &at, gap, handle, &mut remaining))
                .flatten();
            match stepped {
                Some(up) => {
                    translation += up;
                    // Up the step, the planes it hit below are behind it.
                    planes = Planes::default();
                }
                None => remaining = self.slide(hit.normal1, wall, way, remaining, &mut planes),
            }
        }
        if started_grounded
            && let Some(snap) = self.snap
            && translation.dot(UP) <= 0.0
            && let Some((_, hit)) =
                queries.cast_shape(&place(translation), -UP, shape, cast(gap, snap))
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

    /// What's left of `remaining` after a hit of `normal`, as `way` meant it to go. The hit's plane
    /// joins `planes`, those the move hit, and what's left keeps out of them all.
    ///
    /// - It slides along what it hit, nudged off it.
    /// - Into a wall, without meaning to rise, it slides along it level. The wall is a vertical
    ///   plane to it, and its surface keeps it out after, so it still slides down the wall
    ///   falling. That clip never turns it back into the vertical plane.
    /// - Down a slope gentle enough to stand on, without meaning to go down, it goes only as far
    ///   along as its level part takes it.
    /// - Into two planes it slides along their crease, and into three it stops.
    fn slide(
        self,
        normal: Vector,
        wall: bool,
        way: Vector,
        remaining: Vector,
        planes: &mut Planes,
    ) -> Vector {
        let upright = wall && way.dot(UP) <= 0.0;
        let plane = if upright {
            level(normal).normalize()
        } else {
            normal
        };
        let tangent = |v: Vector| v - normal * v.dot(normal);
        let slipping = tangent(remaining).dot(UP) < 0.0;
        let remaining =
            if normal.dot(UP) >= self.climbs && slipping && tangent(level(way)).dot(UP) >= 0.0 {
                level(remaining)
            } else {
                remaining
            };
        if !planes.add(plane) {
            // Past Quake's planes it stops, as Quake does.
            return Vector::ZERO;
        }
        let kept = planes.keep_out(remaining);
        let kept = if upright { clip(kept, normal) } else { kept };
        kept + plane * NUDGE
    }

    /// Steps `shape`, at `at` against a wall it hit, `stair`, up onto it, if it can.
    ///
    /// It can if the step is no higher than `step`, it isn't dynamic, there's room above and
    /// beyond, and what it lands on isn't too steep to climb. Gives how far it went, and takes
    /// that from `remaining`.
    fn step_up(
        self,
        queries: &QueryPipeline<'_>,
        shape: &dyn Shape,
        at: &Pose,
        gap: f64,
        stair: ColliderHandle,
        remaining: &mut Vector,
    ) -> Option<Vector> {
        let step = self.step?;
        let stair = queries.colliders.get(stair)?;
        let dynamic = stair.parent().and_then(|body| queries.bodies.get(body));
        if dynamic.is_some_and(|body| body.is_dynamic()) {
            // It pushes what's dynamic rather than climb it.
            return None;
        }
        let mut queries = *queries;
        queries.filter.flags |= QueryFilterFlags::EXCLUDE_DYNAMIC;
        let (high, room) = (step + gap, STEP_ROOM + gap);
        let (across, _) = direction(level(*remaining))?;
        if queries.cast_shape(at, UP, shape, cast(gap, high)).is_some() {
            return None;
        }
        let raised = Pose::from_parts(at.translation + UP * high, at.rotation);
        if queries
            .cast_shape(&raised, across, shape, cast(gap, room))
            .is_some()
        {
            return None;
        }
        let beyond = Pose::from_parts(raised.translation + across * room, raised.rotation);
        let landing = queries.cast_shape(&beyond, -UP, shape, cast(gap, high));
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

/// The planes a move hit, as unit normals: the first [`PLANES`] of them, each once.
#[derive(Default)]
struct Planes {
    normals: [Vector; PLANES],
    count: usize,
}

impl Planes {
    /// Adds `normal`, in place of one added within about 8 degrees of it, as Quake takes those for
    /// one plane. So a mesh's faces meeting at a shallow fold keep the one last hit.
    ///
    /// Returns false if there's no room for it.
    fn add(&mut self, normal: Vector) -> bool {
        let added = &mut self.normals[..self.count];
        if let Some(alike) = added.iter_mut().find(|it| it.dot(normal) > 0.99) {
            *alike = normal;
        } else if self.count < PLANES {
            self.normals[self.count] = normal;
            self.count += 1;
        } else {
            return false;
        }
        true
    }

    /// `way` kept out of the planes, as Quake's `PM_SlideMove` keeps a move.
    ///
    /// It's clipped by the first plane it goes into, then by each other it goes into after. If a
    /// second clip turns it back into the first plane, it goes along the two planes' crease
    /// instead, as far as `way` goes along it. A third plane it goes into then stops it, and so do
    /// opposite planes.
    fn keep_out(&self, way: Vector) -> Vector {
        let planes = &self.normals[..self.count];
        let Some(first) = planes.iter().position(|&plane| way.dot(plane) < 0.0) else {
            return way;
        };
        let mut kept = clip(way, planes[first]);
        for (second, &plane) in planes.iter().enumerate() {
            if second == first || kept.dot(plane) >= 0.0 {
                continue;
            }
            kept = clip(kept, plane);
            if kept.dot(planes[first]) >= 0.0 {
                continue;
            }
            // Opposite planes, such as a floor and a ceiling, have no crease, and wedge it.
            let Some((crease, _)) = direction(planes[first].cross(plane)) else {
                return Vector::ZERO;
            };
            kept = crease * crease.dot(way);
            let third = (planes.iter().enumerate())
                .any(|(third, &it)| third != first && third != second && kept.dot(it) < 0.0);
            if third {
                return Vector::ZERO;
            }
        }
        kept
    }
}

/// `way` with what goes into the plane of `normal` taken out.
fn clip(way: Vector, normal: Vector) -> Vector {
    // A little more than all, so rounding leaves it out of the plane, as Quake's overclip does.
    way - normal * way.dot(normal).min(0.0) * (1.0 + 1.0e-5)
}

/// The level part of `v`.
fn level(v: Vector) -> Vector {
    v - UP * v.dot(UP)
}

/// The unit direction and length of `way`, unless it's too short to go.
fn direction(way: Vector) -> Option<(Vector, f64)> {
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
            if collider.is_sensor() {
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

/// A character with its entity's components as the last step left or took them.
#[derive(Clone)]
pub(super) struct Character {
    pub(super) entity: Entity,
    pub(super) body: RigidBodyHandle,
    pub(super) collider: ColliderHandle,
    pub(super) controller: CharacterController3D,
    pub(super) transform: Transform,
    pub(super) capsule: CapsuleCollider3D,
}

impl Link for Character {
    fn entity(&self) -> Entity {
        self.entity
    }
}

/// Why `entity` isn't a character, if it isn't. `entity` has a [`CharacterController3D`].
fn unmoved(world: &World, entity: Entity) -> Option<&'static str> {
    if world.get::<RigidBody3D>(entity).is_some() {
        Some("it has a RigidBody3D, which moves it as a body")
    } else if world.get::<CapsuleCollider3D>(entity).is_none() {
        Some("it has no CapsuleCollider3D, which a character moves as")
    } else {
        None
    }
}

impl Physics3D {
    /// Takes out each character whose entity has gone, lost its controller, capsule or
    /// `Transform`, gained a `RigidBody3D`, or come under a parent. The rest keep their order.
    pub(super) fn unlink_gone_characters(&mut self, world: &World) {
        let rapier = &mut self.rapier;
        self.characters.retain(|character| {
            let entity = character.entity;
            let has = world.get::<CharacterController3D>(entity).is_some()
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
    pub(super) fn find_characters(&mut self, world: &World) {
        let rapier = &mut self.rapier;
        let warned = &mut self.unmoved;
        warned.retain(|&entity| {
            let controlled = world.get::<CharacterController3D>(entity).is_some();
            controlled && unmoved(world, entity).is_some()
        });
        let name = "CharacterController3D";
        let refused = |entity| {
            (unfinite::<Transform>(world, entity, "Transform"))
                .or_else(|| unfinite::<CapsuleCollider3D>(world, entity, "CapsuleCollider3D"))
        };
        self.characters.find::<CharacterController3D>(
            world,
            name,
            refused,
            |characters, entity| {
                if let Some(why) = unmoved(world, entity) {
                    if !warned.contains(&entity) {
                        let id = world.id(entity).expect("found alive");
                        warn!(
                            code = codes::PHYSICS_NOT_CHARACTER.as_str(),
                            entity = %id,
                            "Entity {id}'s CharacterController3D doesn't move it: {why}"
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
            },
        );
    }

    /// Moves each character, in order, as far as its controller lets it go this step.
    ///
    /// A character goes toward where its velocity takes it, against the colliders as the last
    /// step left them. It skips the colliders of bodies joined to it without colliding
    /// ([`Joint3D`](super::Joint3D) `bodies_collide`). Its body goes there as rapier steps,
    /// pushing what's dynamic that it hit.
    ///
    /// - A character on a kinematic body goes on as far as the body carries it, against the rest.
    /// - A kinematic body moving into a character pushes it as far as the body would go into it,
    ///   against the rest. So a rising platform lifts it rather than passing through.
    /// - A character carried up or pushed less than half that way is crushed.
    ///
    /// Writes its velocity, `grounded` and `crushed` into its entity's controller, if they
    /// changed.
    pub(super) fn move_characters(&mut self, world: &mut World) {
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
                let other = super::body_entity(&self.rapier, hit.handle);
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

    pub(super) fn write_back_characters(&mut self, world: &mut World) {
        for character in &mut self.characters.linked {
            let body = &self.rapier.bodies[character.body];
            let at = DVec3::from_array(body.translation().to_array());
            if at != character.transform.translation {
                let transform = world.get_mut::<Transform>(character.entity);
                let transform = transform.expect("linked this step: alive, with one");
                transform.translation = at;
                character.transform.translation = at;
            }
        }
    }
}

/// Moves `character` like [`Physics3D::move_characters`] says. `moving` is the kinematic bodies
/// that go by their velocities.
fn move_character(
    rapier: &mut Rapier,
    character: &mut Character,
    moving: &[Moving],
    gravity: Vec3,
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
    // Standing still, it moves by nothing: the controller snaps that to the ground and leaves it
    // unchanged. Gravity would leave it a little higher or lower each step.
    let still = controller.velocity == Vec3::ZERO;
    let mut velocity = controller.velocity;
    if !(still && controller.grounded) {
        velocity += gravity * controller.gravity * dt;
    }
    let mut way = velocity * dt;
    // A non-finite way goes nowhere. It comes from a velocity a game left non-finite.
    if !way.is_finite() {
        way = Vec3::ZERO;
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
    let met = groups(character.capsule.membership, character.capsule.filter);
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
        let under = platform(&queries, &*shape, &at, gap);
        under.and_then(|under| moving.iter().find(|(by, ..)| *by == under))
    } else {
        None
    };
    let speed_at = |&(by, linvel, angvel): &Moving, point: Vector| {
        linvel + angvel.cross(point - bodies[by].center_of_mass())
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
    // turns its facing about up as far as the body turns.
    let mut turned = None;
    if let Some(&(under, linvel, angvel)) = ground {
        let body = &bodies[under];
        let was = *body.position();
        let velocities = RigidBodyVelocity { linvel, angvel };
        let will = velocities.integrate(step, &was, &body.local_center_of_mass());
        let middle = (Pose::from_translation(total) * at).translation;
        let way = will.transform_point(was.inverse_transform_point(middle)) - middle;
        let turn = will.rotation * was.rotation.inverse();
        let yaw = Quat::from_xyzw(0.0, turn.y as f32, 0.0, turn.w as f32);
        turned = (yaw.length() > 0.0)
            .then(|| yaw.normalize())
            .filter(|yaw| yaw.is_finite() && *yaw != Quat::IDENTITY);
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
            let up = Vector::new(0.0, way.y, 0.0);
            crushed |= way.y > 0.0 && blocked(up, went.translation);
        }
    }
    for pusher in moving {
        let by = pusher.0;
        if ground.is_some_and(|(under, ..)| *under == by) {
            continue;
        }
        let from = Pose::from_translation(total) * at;
        let speed = speed_at(pusher, from.translation);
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
        let Some((_, hit)) = queries.cast_shape(&from, -speed, &*shape, toward) else {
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
    if !character.capsule.sensor {
        // rapier's controller pushes what's dynamic that the character hit. It reads only its up
        // and its gap, both as the mover's.
        let pushes = KinematicCharacterController::default();
        let mut pushing = broad_phase.as_query_pipeline_mut(dispatcher, bodies, colliders, alone);
        let hits = &*hits;
        pushes.solve_character_collision_impulses(step, &mut pushing, &*shape, mass, hits);
    }
    let body = &mut bodies[character.body];
    body.set_next_kinematic_translation(body.translation() + total);
    if let Some(yaw) = turned {
        let facing = yaw * character.transform.rotation;
        body.set_next_kinematic_rotation(rotation(facing));
        let transform = world.get_mut::<Transform>(character.entity);
        let transform = transform.expect("linked this step: alive, with one");
        transform.rotation = facing;
        character.transform.rotation = facing;
    }
    let went = Vec3::from_array(moved.translation.to_array().map(|x| x as f32));
    if moved.grounded && velocity.y < 0.0 {
        velocity.y = 0.0;
    } else if way.y > 0.0 && went.y < way.y {
        // Something above it took some of the way up, if not all.
        velocity.y = went.y / dt;
    }
    controller.velocity = velocity;
    controller.grounded = moved.grounded;
    controller.crushed = crushed;
    if controller != character.controller {
        let kept = world.get_mut::<CharacterController3D>(character.entity);
        let kept = kept.expect("linked this step: alive, with one");
        kept.velocity = controller.velocity;
        kept.grounded = controller.grounded;
        kept.crushed = controller.crushed;
        character.controller = *kept;
    }
}

/// Whether a character that a body carried or pushed `way` went less than half of it, `went`.
fn blocked(way: Vector, went: Vector) -> bool {
    let length = way.length_squared();
    length > 0.0 && went.dot(way) < 0.5 * length
}

/// A velocity-driven kinematic body: handle, linear and angular velocity.
pub(super) type Moving = (RigidBodyHandle, Vector, Vector);

/// What a grounded `character` stands on, within its controller's reach for the ground.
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
    let met = groups(character.capsule.membership, character.capsule.filter);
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
        .groups(met)
        .predicate(&apart);
    let queries =
        broad_phase.as_query_pipeline(narrow_phase.query_dispatcher(), bodies, colliders, filter);
    let down = ShapeCastOptions {
        max_time_of_impact: gap(&**shape) + GROUND_REACH,
        target_distance: 0.0,
        stop_at_penetration: false,
        compute_impact_geometry_on_penetration: true,
    };
    let (under, hit) = queries.cast_shape(&at, -Vector::Y, &**shape, down)?;
    Some((super::body_entity(rapier, under), hit.witness1, hit.normal1))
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
) -> Option<RigidBodyHandle> {
    let down = ShapeCastOptions {
        max_time_of_impact: gap + GROUND_REACH,
        target_distance: 0.0,
        stop_at_penetration: false,
        compute_impact_geometry_on_penetration: false,
    };
    let (hit, _) = queries.cast_shape(at, -Vector::Y, shape, down)?;
    let under = queries.colliders.get(hit)?.parent()?;
    let body = queries.bodies.get(under)?;
    (body.body_type() == RigidBodyType::KinematicVelocityBased).then_some(under)
}

impl Character {
    fn make(rapier: &mut Rapier, world: &World, entity: Entity) -> Self {
        let controller = *world
            .get::<CharacterController3D>(entity)
            .expect("found with one");
        let transform = *world.get::<Transform>(entity).expect("found with one");
        let capsule = *world.get::<CapsuleCollider3D>(entity).expect("not unmoved");
        let at = Pose::from_parts(at(transform.translation), rotation(transform.rotation));
        let built = RigidBodyBuilder::kinematic_position_based()
            .pose(at)
            .user_data(user_data(entity));
        let body = rapier.bodies.insert(built);
        let mut collider = None;
        replace(
            rapier,
            &mut collider,
            Some(capsule.collider(transform.scale)),
            body,
        );
        Self {
            entity,
            body,
            collider: collider.expect("put on the body"),
            controller,
            transform,
            capsule,
        }
    }

    /// Takes in what a game or edit changed since the last step: place and turn, capsule,
    /// controller.
    fn take_changes(&mut self, rapier: &mut Rapier, world: &World) {
        let entity = self.entity;
        let controller = *world
            .get::<CharacterController3D>(entity)
            .expect("found with one");
        let transform = *world.get::<Transform>(entity).expect("found with one");
        // A non-finite value is refused and kept as it was. `Links` warns of it.
        let transform = kept(transform, self.transform);
        let capsule = *world.get::<CapsuleCollider3D>(entity).expect("not unmoved");
        let capsule = kept(capsule, self.capsule);
        let body = &mut rapier.bodies[self.body];
        if transform.translation != self.transform.translation {
            body.set_translation(at(transform.translation), true);
        }
        if transform.rotation != self.transform.rotation {
            body.set_rotation(rotation(transform.rotation), true);
        }
        if capsule != self.capsule || transform.scale != self.transform.scale {
            let mut collider = Some(self.collider);
            replace(
                rapier,
                &mut collider,
                Some(capsule.collider(transform.scale)),
                self.body,
            );
            self.collider = collider.expect("put on the body");
        }
        self.controller = controller;
        self.transform = transform;
        self.capsule = capsule;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use gg_core::math::{libm, to_radians};
    use gg_world::WorldInternal;

    use super::super::BoxCollider3D;
    use super::super::tests::{crate_at, floor, step, transform};
    use super::*;
    use crate::{BodyType, WorldPhysics};

    /// A character with the default capsule, 2 units tall and 0.5 in radius, its middle at `at`.
    pub(in super::super) fn character(world: &mut World, at: Vec3) -> Entity {
        let at = Transform {
            translation: at.as_dvec3(),
            ..Transform::IDENTITY
        };
        let moved = (at, CharacterController3D::default());
        world.spawn((moved.0, moved.1, CapsuleCollider3D::default()))
    }

    /// A static box of `size` around `at`, turned by `rotation`.
    pub(in super::super) fn wall(
        world: &mut World,
        at: Vec3,
        size: Vec3,
        rotation: Quat,
    ) -> Entity {
        let at = Transform {
            translation: at.as_dvec3(),
            rotation,
            ..Transform::IDENTITY
        };
        let body = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        let boxed = BoxCollider3D {
            size,
            ..BoxCollider3D::default()
        };
        world.spawn((at, body, boxed))
    }

    fn controller(world: &World, entity: Entity) -> CharacterController3D {
        *world
            .get::<CharacterController3D>(entity)
            .expect("alive, with one")
    }

    fn set_velocity(world: &mut World, entity: Entity, velocity: Vec3) {
        let controller = world
            .get_mut::<CharacterController3D>(entity)
            .expect("alive");
        controller.velocity = velocity;
    }

    /// Where a character's middle rests on the floor's top, at y 0.5: its half height above, plus
    /// the controller's gap, a hundredth of its height.
    const ON_FLOOR: f32 = 0.5 + 1.0 + 0.02;

    /// A character walking on flat ground goes its whole way each step, even where the floor's
    /// normal rounds to straight up.
    ///
    /// Here the cast that walks it hits the floor with the normal (0, 1 - 2^-53, 0). rapier 0.36's
    /// controller takes the step's level part for a slide down a slope too gentle to slide on, and
    /// drops it: the character went 2 mm of its 4.7 cm (rapier's issue 1019). The place and the
    /// velocity are a networked test's steered fox's, whose client then parted from its server.
    #[test]
    fn a_character_walks_its_whole_way_where_the_floor_s_normal_rounds_to_straight_up() {
        let mut world = World::default();
        let at = Transform {
            translation: DVec3::new(0.0, -0.5, 0.0),
            scale: Vec3::new(16.0, 1.0, 16.0),
            ..Transform::IDENTITY
        };
        let body = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        world.spawn((at, body, BoxCollider3D::default()));
        let capsule = CapsuleCollider3D {
            height: 1.0,
            radius: 0.35,
            friction: 0.0,
            ..CapsuleCollider3D::default()
        };
        let start = DVec3::new(0.10435474512204644, 0.510099999999993, 2.036183866424652);
        let standing = CharacterController3D {
            grounded: true,
            ..CharacterController3D::default()
        };
        let at = Transform {
            translation: start,
            ..Transform::IDENTITY
        };
        let walker = world.spawn((at, capsule, standing));
        // A still step first, so rapier's queries hold the floor.
        step(&mut world, 1);
        assert_eq!(transform(&world, walker).translation, start);
        let velocity = Vec3::new(0.10601522, 0.0, 2.998126);
        set_velocity(&mut world, walker, velocity);
        step(&mut world, 1);
        let went = transform(&world, walker).translation - start;
        let way = (velocity * Tick::DT.as_secs_f32()).as_dvec3();
        assert!(went.distance(way) < 1e-6, "{went}, not {way}");
    }

    /// A character falls, lands grounded with its fall stopped, and walks at exactly its velocity.
    /// Stopped, it stays put, its components unchanged from step to step.
    #[test]
    fn a_character_falls_lands_walks_and_stands() {
        let mut world = World::default();
        floor(&mut world);
        let walker = character(&mut world, Vec3::new(0.0, 4.0, 0.0));
        step(&mut world, 16);
        let falling = controller(&world, walker);
        assert!(
            !falling.grounded && falling.velocity.y < -2.0,
            "{falling:?}"
        );
        assert!(transform(&world, walker).translation.y < 4.0);
        step(&mut world, 64);
        let landed = controller(&world, walker);
        assert!(landed.grounded, "{landed:?}");
        assert_eq!(landed.velocity, Vec3::ZERO);
        let at = transform(&world, walker).translation;
        assert!((at.y - f64::from(ON_FLOOR)).abs() < 0.02, "{at}");
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, -1.0));
        step(&mut world, 64);
        let walked = transform(&world, walker).translation;
        let want = DVec3::new(at.x + 2.0, walked.y, at.z - 1.0);
        assert!(walked.distance(want) < 1e-9, "{walked}, not {want}");
        assert!((walked.y - at.y).abs() < 0.005, "{walked}");
        assert!(controller(&world, walker).grounded);
        assert_eq!(
            controller(&world, walker).velocity,
            Vec3::new(2.0, 0.0, -1.0)
        );
        set_velocity(&mut world, walker, Vec3::ZERO);
        step(&mut world, 8);
        world.advance();
        let tick = world.change_tick();
        let stood = transform(&world, walker);
        step(&mut world, 8);
        assert_eq!(transform(&world, walker), stood);
        let mut tables = world.tables().iter();
        let table = tables.find(|table| table.entities().contains(&walker));
        let table = table.expect("in a table");
        let row = table.entities().iter().position(|&it| it == walker);
        let row = row.expect("a row");
        for id in [
            world.component::<Transform>(),
            world.component::<CharacterController3D>(),
        ] {
            let changed = table.changed(id.expect("registered")).expect("a column");
            assert!(changed.row(row) < tick, "{} {tick}", changed.row(row));
        }
    }

    /// A character standing still on the floor touches it, and the floor touches the character.
    ///
    /// The tool API's `touching` tells so, though the character moves by nothing and so hits
    /// nothing. A character in the air touches nothing.
    #[cfg(feature = "dev")]
    #[test]
    fn a_character_standing_still_touches_its_ground() {
        let mut world = World::default();
        let ground = floor(&mut world);
        let stander = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
        let flier = character(&mut world, Vec3::new(4.0, 6.0, 0.0));
        step(&mut world, 4);
        assert!(controller(&world, stander).grounded);
        assert_eq!(controller(&world, stander).velocity, Vec3::ZERO);
        let touching = |entity| crate::physics::touching(&world, entity);
        assert_eq!(touching(stander), [(ground, false)]);
        assert!(touching(ground).contains(&(stander, false)));
        assert_eq!(touching(flier), []);
    }

    /// A character that lost its capsule touches nothing before the next step takes it out, and
    /// asking what touches its ground answers so.
    #[cfg(feature = "dev")]
    #[test]
    fn a_character_without_a_capsule_touches_nothing() {
        let mut world = World::default();
        let ground = floor(&mut world);
        let stander = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
        step(&mut world, 4);
        let touching = |world: &World, entity| crate::physics::touching(world, entity);
        assert_eq!(touching(&world, stander), [(ground, false)]);
        world.remove::<CapsuleCollider3D>(stander).expect("alive");
        assert_eq!(touching(&world, stander), []);
        assert!(!touching(&world, ground).contains(&(stander, false)));
        step(&mut world, 1);
        let physics = world.resource::<Physics3D>().expect("stepped");
        assert_eq!(physics.characters.linked.len(), 0);
    }

    /// `touching` right after a teleport shows what a body or a character touches where it is
    /// now, before the next step. What they touched before reads them no longer.
    #[cfg(feature = "dev")]
    #[test]
    fn touching_follows_teleports_before_the_next_step() {
        let mut world = World::default();
        let ground = floor(&mut world);
        let ledge = wall(
            &mut world,
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(4.0, 1.0, 4.0),
            Quat::IDENTITY,
        );
        let stander = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
        let dropped = crate_at(&mut world, Vec3::new(3.0, 1.0, 0.0), Quat::IDENTITY);
        step(&mut world, 30);
        let touching = |world: &World, entity| crate::physics::touching(world, entity);
        assert_eq!(touching(&world, stander), [(ground, false)]);
        assert_eq!(touching(&world, dropped), [(ground, false)]);
        let teleport = |world: &mut World, entity, at: Vec3| {
            let to = &mut world
                .get_mut::<Transform>(entity)
                .expect("alive")
                .translation;
            *to = at.as_dvec3();
        };
        teleport(&mut world, stander, Vec3::new(9.0, ON_FLOOR, -1.0));
        teleport(&mut world, dropped, Vec3::new(11.0, 1.0, 1.0));
        assert_eq!(touching(&world, stander), [(ledge, false)]);
        assert_eq!(touching(&world, dropped), [(ledge, false)]);
        // In ID order, which an unseeded world draws at random.
        let mut on_ledge = [(stander, false), (dropped, false)];
        on_ledge.sort_by_key(|&(it, _)| world.id(it));
        assert_eq!(touching(&world, ledge), on_ledge);
        assert_eq!(touching(&world, ground), []);
        step(&mut world, 1);
        assert_eq!(touching(&world, stander), [(ledge, false)]);
        assert_eq!(touching(&world, dropped), [(ledge, false)]);
    }

    /// `touching` right after a scale or collider edit shows what a body or a character touches
    /// with its colliders as its components now make them, before the next step.
    #[cfg(feature = "dev")]
    #[test]
    fn touching_follows_resizes_before_the_next_step() {
        let mut world = World::default();
        let ground = floor(&mut world);
        let ceiling = wall(
            &mut world,
            Vec3::new(0.0, 6.0, 0.0),
            Vec3::new(20.0, 1.0, 20.0),
            Quat::IDENTITY,
        );
        let stander = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
        let dropped = crate_at(&mut world, Vec3::new(3.0, 1.0, 0.0), Quat::IDENTITY);
        step(&mut world, 30);
        let touching = |world: &World, entity| crate::physics::touching(world, entity);
        assert_eq!(touching(&world, stander), [(ground, false)]);
        assert_eq!(touching(&world, dropped), [(ground, false)]);
        // Each grown to reach the ceiling: the character by its capsule, the box by its scale.
        world
            .get_mut::<CapsuleCollider3D>(stander)
            .expect("alive")
            .height = 9.0;
        world.get_mut::<Transform>(dropped).expect("alive").scale = Vec3::new(1.0, 10.0, 1.0);
        let mut both = [(ground, false), (ceiling, false)];
        both.sort_by_key(|&(it, _)| world.id(it));
        assert_eq!(touching(&world, stander), both);
        assert_eq!(touching(&world, dropped), both);
        let mut under = [(stander, false), (dropped, false)];
        under.sort_by_key(|&(it, _)| world.id(it));
        assert_eq!(touching(&world, ceiling), under);
        // Each shrunk to hang clear of the floor.
        world
            .get_mut::<CapsuleCollider3D>(stander)
            .expect("alive")
            .height = 0.5;
        world.get_mut::<Transform>(dropped).expect("alive").scale = Vec3::ONE;
        let shrunk = &mut world.get_mut::<BoxCollider3D>(dropped).expect("alive").size;
        *shrunk = Vec3::splat(0.1);
        assert_eq!(touching(&world, stander), []);
        assert_eq!(touching(&world, dropped), []);
        assert_eq!(touching(&world, ground), []);
    }

    /// A character walking into a wall at a slant slides along it by the part of its velocity
    /// along the wall, and no farther into it than its capsule allows.
    #[test]
    fn a_character_slides_along_walls() {
        let mut world = World::default();
        floor(&mut world);
        // Its face at x 1.5.
        wall(
            &mut world,
            Vec3::new(2.0, 2.0, 0.0),
            Vec3::new(1.0, 3.0, 10.0),
            Quat::IDENTITY,
        );
        let walker = character(&mut world, Vec3::new(0.0, ON_FLOOR, -1.5));
        step(&mut world, 4);
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 2.0));
        step(&mut world, 64);
        let at = transform(&world, walker).translation;
        // Against the wall, its radius and the gap from it.
        assert!((at.x - 0.98).abs() < 0.03, "{at}");
        assert!(at.z > 0.0, "slid along: {at}");
    }

    /// A character walking into a corner sharper than square slides into it and stays there,
    /// still, rather than jittering from one wall to the other.
    #[test]
    fn a_character_walking_into_a_corner_stays_still_there() {
        let mut world = World::default();
        floor(&mut world);
        // Two walls 60 degrees apart, their middles meeting at x 3, opening toward -X.
        for degrees in [30.0_f32, -30.0] {
            let turn = Quat::from_rotation_y(to_radians(degrees));
            let middle = Vec3::new(3.0, 2.0, 0.0) - turn * Vec3::new(3.0, 0.0, 0.0);
            wall(&mut world, middle, Vec3::new(6.0, 3.0, 0.5), turn);
        }
        let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR, 0.0));
        step(&mut world, 4);
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.3));
        // Into the corner, at x 1.46, in about 80 ticks.
        step(&mut world, 128);
        let stood = transform(&world, walker).translation;
        assert!(stood.x > 1.3, "in the corner: {stood}");
        for _ in 0..16 {
            step(&mut world, 1);
            let at = transform(&world, walker).translation;
            assert!(at.distance(stood) < 1e-3, "{at}, not {stood}");
        }
    }

    /// A character walking at a slant into a slope too steep to climb slides along its foot,
    /// level, at the part of its velocity along it. It climbs one nearly upright no more.
    #[test]
    fn a_character_slides_level_along_a_slope_too_steep_to_climb() {
        for degrees in [60.0, 85.0] {
            let mut world = World::default();
            floor(&mut world);
            // A ramp rising along +X, its top face's low edge at x 0 on the floor's top.
            let angle = to_radians(degrees);
            let (sin, cos) = libm::sincosf(angle);
            let length = 6.0;
            let middle = Vec3::new(
                length * 0.5 * cos + 0.1 * sin,
                0.5 + length * 0.5 * sin - 0.1 * cos,
                0.0,
            );
            let size = Vec3::new(length, 0.2, 10.0);
            wall(&mut world, middle, size, Quat::from_rotation_z(angle));
            let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR, -3.0));
            step(&mut world, 4);
            set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 2.0));
            // At its foot, at x -0.3 for 60 degrees, in about 22 ticks.
            step(&mut world, 32);
            let reached = transform(&world, walker).translation;
            step(&mut world, 64);
            let went = transform(&world, walker).translation - reached;
            assert!(
                went.abs_diff_eq(DVec3::new(0.0, 0.0, 2.0), 0.005),
                "two units along a {degrees} degree slope, level: {went}"
            );
        }
    }

    /// A character walks through a sensor and through a wall in a group its capsule's filter
    /// leaves out. It stops at a wall it meets. The sensor finds it (overlap starting, stopping).
    /// Casts pass through only the sensor.
    #[test]
    fn a_character_walks_through_sensors_and_what_its_groups_dont_meet() {
        let mut world = World::default();
        floor(&mut world);
        let size = Vec3::new(1.0, 3.0, 4.0);
        let sensor = wall(&mut world, Vec3::new(-2.0, 2.0, 0.0), size, Quat::IDENTITY);
        world
            .get_mut::<BoxCollider3D>(sensor)
            .expect("alive")
            .sensor = true;
        let apart = wall(&mut world, Vec3::new(0.0, 2.0, 0.0), size, Quat::IDENTITY);
        world
            .get_mut::<BoxCollider3D>(apart)
            .expect("alive")
            .membership = 2;
        // Its face at x 2.5.
        wall(&mut world, Vec3::new(3.0, 2.0, 0.0), size, Quat::IDENTITY);
        let walker = character(&mut world, Vec3::new(-4.0, ON_FLOOR, 0.0));
        world
            .get_mut::<CapsuleCollider3D>(walker)
            .expect("alive")
            .filter = !2;
        step(&mut world, 4);
        let ray = crate::Ray::new(DVec3::new(-4.9, 1.5, 0.0), Vec3::X).excluding(walker);
        assert_eq!(world.cast_ray(ray).map(|hit| hit.entity), Some(apart));
        set_velocity(&mut world, walker, Vec3::new(3.0, 0.0, 0.0));
        let mut found = Vec::new();
        for _ in 0..192 {
            step(&mut world, 1);
            found.extend(world.contact_events());
        }
        let at = transform(&world, walker).translation;
        // Against the last wall, its radius and the gap from it.
        assert!((at.x - 1.98).abs() < 0.03, "{at}");
        let overlaps: Vec<_> = found
            .iter()
            .map(|event| {
                (
                    event.contact.other(walker),
                    event.contact.sensor,
                    event.started,
                )
            })
            .collect();
        assert_eq!(
            overlaps,
            [(Some(sensor), true, true), (Some(sensor), true, false)]
        );
    }

    /// A character climbs a slope gentler than its `max_slope`. It doesn't climb a steeper one,
    /// and slides along it at its foot.
    #[test]
    fn a_character_climbs_slopes_up_to_its_limit() {
        let mut world = World::default();
        floor(&mut world);
        // Ramps rising along +X from the floor, at 20 and 60 degrees, in lanes along Z.
        for (z, degrees) in [(-2.5_f32, 20.0_f32), (2.5, 60.0)] {
            let angle = to_radians(degrees);
            let (sin, cos) = libm::sincosf(angle);
            let length = 6.0;
            // Its top face's low edge at x 0 on the floor's top.
            let middle = Vec3::new(
                length * 0.5 * cos + 0.1 * sin,
                0.5 + length * 0.5 * sin - 0.1 * cos,
                z,
            );
            let size = Vec3::new(length, 0.2, 3.0);
            wall(&mut world, middle, size, Quat::from_rotation_z(angle));
        }
        let gentle = character(&mut world, Vec3::new(-1.5, ON_FLOOR, -2.5));
        let steep = character(&mut world, Vec3::new(-1.5, ON_FLOOR, 2.5));
        step(&mut world, 4);
        for walker in [gentle, steep] {
            set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
        }
        step(&mut world, 96);
        let climbed = transform(&world, gentle).translation;
        assert!(
            climbed.y > f64::from(ON_FLOOR + 0.4),
            "up the gentle slope: {climbed}"
        );
        let stopped = transform(&world, steep).translation;
        assert!(
            stopped.y < f64::from(ON_FLOOR + 0.3),
            "at the steep slope's foot: {stopped}"
        );
        assert!(stopped.x < 0.5, "{stopped}");
    }

    /// A static ramp 6 long and 3 wide, rising from x 0 toward `side` at `degrees`, its top face's
    /// low edge on the floor's top.
    fn ramp(world: &mut World, degrees: f32, side: f32) -> Entity {
        let angle = to_radians(degrees);
        let (sin, cos) = libm::sincosf(angle);
        let length = 6.0;
        let middle = Vec3::new(
            (length * 0.5 * cos + 0.1 * sin) * side,
            0.5 + length * 0.5 * sin - 0.1 * cos,
            0.0,
        );
        let size = Vec3::new(length, 0.2, 3.0);
        wall(world, middle, size, Quat::from_rotation_z(angle * side))
    }

    /// A character on a slope too steep to climb slides down it and stands nowhere on it, so it
    /// can't jump from it. It stands again at its foot.
    #[test]
    fn a_character_slides_down_a_slope_too_steep_to_stand_on() {
        let mut world = World::default();
        floor(&mut world);
        ramp(&mut world, 60.0, 1.0);
        // Over the ramp where its face is 2.6 above the floor.
        let slider = character(&mut world, Vec3::new(1.5, 5.0, 0.0));
        let mut stood = 0;
        for _ in 0..128 {
            step(&mut world, 1);
            let on_it = transform(&world, slider).translation.y > f64::from(ON_FLOOR) + 0.1;
            stood += u32::from(on_it && controller(&world, slider).grounded);
        }
        assert_eq!(stood, 0, "ticks standing on the slope");
        let at = transform(&world, slider).translation;
        assert!(controller(&world, slider).grounded, "{at}");
        assert!(
            (at.y - f64::from(ON_FLOOR)).abs() < 0.03 && at.x < 0.0,
            "at its foot: {at}"
        );
    }

    /// A character that stops past a ledge's edge stands on the edge and stays, though it touches
    /// the edge at a slant steeper than it climbs: the top beside the edge is level.
    #[test]
    fn a_character_stands_where_it_stops_past_a_ledge() {
        let mut world = World::default();
        floor(&mut world);
        // A ledge a unit high, its edge at x 0.
        let size = Vec3::new(4.0, 1.0, 3.0);
        wall(&mut world, Vec3::new(-2.0, 1.0, 0.0), size, Quat::IDENTITY);
        let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR + 1.0, 0.0));
        step(&mut world, 4);
        set_velocity(&mut world, walker, Vec3::new(1.0, 0.0, 0.0));
        // Until its middle is 0.4 past the edge, which it then touches 50 degrees from up.
        for _ in 0..128 {
            if transform(&world, walker).translation.x >= 0.4 {
                break;
            }
            step(&mut world, 1);
        }
        set_velocity(&mut world, walker, Vec3::ZERO);
        step(&mut world, 1);
        let at = transform(&world, walker).translation;
        assert!(at.x >= 0.4 && at.y > f64::from(ON_FLOOR) + 0.5, "{at}");
        step(&mut world, 32);
        assert!(controller(&world, walker).grounded);
        assert_eq!(transform(&world, walker).translation, at);
    }

    /// A character falling into a cleft between slopes too steep to climb stands where they wedge
    /// it, still, its fall stopped.
    #[test]
    fn a_character_wedged_in_a_cleft_stands_there() {
        let mut world = World::default();
        floor(&mut world);
        // A cleft 60 degrees wide at x 0, too narrow for the character to reach the floor.
        ramp(&mut world, 60.0, 1.0);
        ramp(&mut world, 60.0, -1.0);
        let wedged = character(&mut world, Vec3::new(0.0, 5.0, 0.0));
        step(&mut world, 96);
        let held = controller(&world, wedged);
        assert!(held.grounded && held.velocity == Vec3::ZERO, "{held:?}");
        let at = transform(&world, wedged).translation;
        // Its lower sphere's middle 1.04 above the cleft's foot, the floor out of reach below.
        assert!(at.y > f64::from(ON_FLOOR) + 0.3, "{at}");
        step(&mut world, 16);
        assert_eq!(transform(&world, wedged).translation, at);
    }

    /// A character that climbs no slope at all, `max_slope` 0, still walks its whole way on flat
    /// ground.
    #[test]
    fn a_character_climbing_no_slope_walks_on_flat_ground() {
        let mut world = World::default();
        floor(&mut world);
        let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR, 0.0));
        let held = world
            .get_mut::<CharacterController3D>(walker)
            .expect("alive");
        held.max_slope = 0.0;
        step(&mut world, 4);
        let at = transform(&world, walker).translation;
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
        step(&mut world, 64);
        let walked = transform(&world, walker).translation;
        let want = DVec3::new(at.x + 2.0, walked.y, at.z);
        assert!(walked.distance(want) < 1e-9, "{walked}, not {want}");
        assert!((walked.y - at.y).abs() < 0.005, "{walked}");
        assert!(controller(&world, walker).grounded);
    }

    /// A character walking from the floor onto a ramp of 5 degrees keeps going each tick, across
    /// the fold where they meet and up the ramp.
    #[test]
    fn a_character_walks_across_a_shallow_fold() {
        let mut world = World::default();
        floor(&mut world);
        // Rising along +X, its top face's low edge at x 0 on the floor's top.
        let angle = to_radians(5.0);
        let (sin, cos) = libm::sincosf(angle);
        let length = 6.0;
        let middle = Vec3::new(
            length * 0.5 * cos + 0.1 * sin,
            0.5 + length * 0.5 * sin - 0.1 * cos,
            0.0,
        );
        let size = Vec3::new(length, 0.2, 3.0);
        wall(&mut world, middle, size, Quat::from_rotation_z(angle));
        let walker = character(&mut world, Vec3::new(-1.5, ON_FLOOR, 0.0));
        step(&mut world, 4);
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
        let mut least = f64::INFINITY;
        for _ in 0..96 {
            let was = transform(&world, walker).translation;
            step(&mut world, 1);
            least = least.min(transform(&world, walker).translation.x - was.x);
        }
        // Up the ramp, the slope and gravity take about 1.5% of a tick's walk across.
        let full = 2.0 * Tick::DT.as_secs_f64();
        assert!(least > 0.95 * full, "{least} of {full} in a tick");
        assert!(transform(&world, walker).translation.y > f64::from(ON_FLOOR) + 0.1);
    }

    /// A character climbs a step within its `step_height`, not a higher one, and walks off its
    /// edge grounded throughout. Down a slope it keeps to the ground within its `snap`; one that
    /// doesn't snap leaves it.
    #[test]
    fn a_character_climbs_steps_and_keeps_to_the_ground() {
        let mut world = World::default();
        floor(&mut world);
        // Steps 0.2 and 0.5 high, from x 1 to 2.5, in lanes along Z.
        wall(
            &mut world,
            Vec3::new(1.75, 0.6, -2.5),
            Vec3::new(1.5, 0.2, 3.0),
            Quat::IDENTITY,
        );
        wall(
            &mut world,
            Vec3::new(1.75, 0.75, 2.5),
            Vec3::new(1.5, 0.5, 3.0),
            Quat::IDENTITY,
        );
        let low = character(&mut world, Vec3::new(-1.0, ON_FLOOR, -2.5));
        let high = character(&mut world, Vec3::new(-1.0, ON_FLOOR, 2.5));
        step(&mut world, 4);
        for walker in [low, high] {
            set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
        }
        step(&mut world, 96);
        let up = transform(&world, low).translation;
        assert!(
            (up.y - f64::from(ON_FLOOR + 0.2)).abs() < 0.03 && up.x > 1.2,
            "on the step: {up}"
        );
        let held = transform(&world, high).translation;
        assert!(
            (held.y - f64::from(ON_FLOOR)).abs() < 0.03 && held.x < 0.6,
            "at its foot: {held}"
        );
        // Off the low step's far edge, at x 2.5, down to the floor: grounded throughout.
        let mut left = 0;
        for _ in 0..64 {
            step(&mut world, 1);
            left += u32::from(!controller(&world, low).grounded);
        }
        let down = transform(&world, low).translation;
        assert!(
            down.x > 3.0 && (down.y - f64::from(ON_FLOOR)).abs() < 0.03,
            "off the step: {down}"
        );
        assert_eq!(left, 0, "kept to the ground");
        // A 30 degree slope falls away faster than gravity takes a character down at first.
        let mut world = World::default();
        floor(&mut world);
        let angle = to_radians(30.0);
        let (sin, cos) = libm::sincosf(angle);
        let length = 6.0;
        let middle = Vec3::new(
            -length * 0.5 * cos - 0.1 * sin,
            0.5 + length * 0.5 * sin - 0.1 * cos,
            0.0,
        );
        let size = Vec3::new(length, 0.2, 4.0);
        wall(&mut world, middle, size, Quat::from_rotation_z(-angle));
        let snapping = character(&mut world, Vec3::new(-4.0, 5.0, -1.0));
        let unsnapped = character(&mut world, Vec3::new(-4.0, 5.0, 1.0));
        let held = world
            .get_mut::<CharacterController3D>(unsnapped)
            .expect("alive");
        held.snap = 0.0;
        step(&mut world, 64);
        let mut left = [0, 0];
        for walker in [snapping, unsnapped] {
            assert!(controller(&world, walker).grounded, "on the slope");
            set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
        }
        for _ in 0..32 {
            step(&mut world, 1);
            for (left, walker) in left.iter_mut().zip([snapping, unsnapped]) {
                *left += u32::from(!controller(&world, walker).grounded);
            }
        }
        assert!(left[0] == 0 && left[1] > 0, "ticks off the slope: {left:?}");
    }

    /// A character that jumps as it walks down a slope leaves with its jump's whole speed: the snap
    /// that keeps it to the slope takes none of the rise.
    #[test]
    fn a_character_jumping_down_a_slope_keeps_its_jump() {
        let mut world = World::default();
        floor(&mut world);
        let angle = to_radians(30.0);
        let (sin, cos) = libm::sincosf(angle);
        let length = 6.0;
        let middle = Vec3::new(
            -length * 0.5 * cos - 0.1 * sin,
            0.5 + length * 0.5 * sin - 0.1 * cos,
            0.0,
        );
        let size = Vec3::new(length, 0.2, 4.0);
        wall(&mut world, middle, size, Quat::from_rotation_z(-angle));
        let jumper = character(&mut world, Vec3::new(-4.0, 5.0, 0.0));
        step(&mut world, 64);
        set_velocity(&mut world, jumper, Vec3::new(2.0, 0.0, 0.0));
        step(&mut world, 8);
        assert!(
            controller(&world, jumper).grounded,
            "walking down the slope"
        );
        set_velocity(&mut world, jumper, Vec3::new(2.0, 6.0, 0.0));
        step(&mut world, 1);
        let rising = controller(&world, jumper);
        // Less only the tick's gravity, 0.15.
        assert!(!rising.grounded && rising.velocity.y > 5.8, "{rising:?}");
    }

    /// A character given an upward velocity leaves the ground, slows, and lands where it left; one
    /// rising into a ceiling stops rising there.
    #[test]
    fn a_character_jumps_and_lands_and_stops_under_ceilings() {
        let mut world = World::default();
        floor(&mut world);
        let jumper = character(&mut world, Vec3::new(-2.0, ON_FLOOR, 0.0));
        // Its bottom face at y 3.5.
        wall(
            &mut world,
            Vec3::new(2.0, 4.0, 0.0),
            Vec3::new(2.0, 1.0, 2.0),
            Quat::IDENTITY,
        );
        let under = character(&mut world, Vec3::new(2.0, ON_FLOOR, 0.0));
        step(&mut world, 4);
        for walker in [jumper, under] {
            set_velocity(&mut world, walker, Vec3::new(0.0, 6.0, 0.0));
        }
        step(&mut world, 8);
        let rising = controller(&world, jumper);
        assert!(!rising.grounded && rising.velocity.y > 4.0 && rising.velocity.y < 6.0);
        assert!(transform(&world, jumper).translation.y > f64::from(ON_FLOOR + 0.4));
        // About 1.2 s up and down at 6 units a second.
        step(&mut world, 96);
        let landed = controller(&world, jumper);
        assert!(
            landed.grounded && landed.velocity == Vec3::ZERO,
            "{landed:?}"
        );
        let at = transform(&world, jumper).translation;
        assert!(
            (at.y - f64::from(ON_FLOOR)).abs() < 0.03 && (at.x + 2.0).abs() < 1e-9,
            "{at}"
        );
        let stopped = transform(&world, under).translation;
        // Its top, a unit above its middle, under the ceiling, the gap from it.
        assert!(stopped.y < 2.5, "{stopped}");
    }

    /// A character that jumps into a ceiling as it walks goes its whole way across while it rises
    /// into the ceiling and slides along it.
    #[test]
    fn a_character_jumping_into_a_ceiling_keeps_its_walk() {
        let mut world = World::default();
        floor(&mut world);
        // Its bottom face 0.3 above the character's head, scaled as the floor is.
        let at = Transform {
            translation: DVec3::new(0.0, f64::from(ON_FLOOR) + 1.8, 0.0),
            scale: Vec3::new(10.0, 1.0, 10.0),
            ..Transform::IDENTITY
        };
        let body = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        world.spawn((at, body, BoxCollider3D::default()));
        let jumper = character(&mut world, Vec3::new(-2.0, ON_FLOOR, 0.0));
        step(&mut world, 4);
        let at = transform(&world, jumper).translation;
        // At the ceiling in about 4 ticks.
        set_velocity(&mut world, jumper, Vec3::new(2.0, 6.0, 0.0));
        let mut highest = 0.0_f64;
        for _ in 0..16 {
            step(&mut world, 1);
            highest = highest.max(transform(&world, jumper).translation.y - at.y);
        }
        assert!(highest > 0.25, "up to the ceiling: {highest}");
        let went = transform(&world, jumper).translation - at;
        assert!(
            went.abs_diff_eq(DVec3::new(0.5, went.y, 0.0), 1e-6),
            "{went}"
        );
    }

    #[test]
    fn a_character_pushes_dynamic_bodies() {
        let mut world = World::default();
        floor(&mut world);
        let pushed = crate_at(&mut world, Vec3::new(1.5, 1.0, 0.0), Quat::IDENTITY);
        let walker = character(&mut world, Vec3::new(-1.0, ON_FLOOR, 0.0));
        step(&mut world, 16);
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
        step(&mut world, 96);
        let moved = transform(&world, pushed).translation;
        assert!(moved.x > 2.0, "pushed: {moved}");
        assert!(transform(&world, walker).translation.x > 1.0);
    }

    /// A kinematic box of `size` around `at`, going at `velocity`.
    fn platform(world: &mut World, at: Vec3, size: Vec3, velocity: Vec3) -> Entity {
        let at = Transform {
            translation: at.as_dvec3(),
            ..Transform::IDENTITY
        };
        let body = RigidBody3D {
            body_type: BodyType::Kinematic,
            velocity,
            ..RigidBody3D::default()
        };
        let boxed = BoxCollider3D {
            size,
            ..BoxCollider3D::default()
        };
        world.spawn((at, body, boxed))
    }

    fn set_platform_velocity(world: &mut World, platform: Entity, velocity: Vec3) {
        let body = world.get_mut::<RigidBody3D>(platform).expect("alive");
        body.velocity = velocity;
    }

    /// A character standing on a kinematic body is carried across, up and down with it, grounded
    /// all the while and where it stood. It walks on it as on the ground, as far again as the
    /// platform takes it.
    #[test]
    fn a_character_rides_what_it_stands_on() {
        let mut world = World::default();
        let carrier = platform(&mut world, Vec3::ZERO, Vec3::new(6.0, 0.5, 6.0), Vec3::ZERO);
        // Its top at y 0.25.
        let rider = character(&mut world, Vec3::new(0.0, ON_FLOOR - 0.25, 0.0));
        step(&mut world, 8);
        assert!(controller(&world, rider).grounded);
        let on = |world: &World| {
            transform(world, rider).translation - transform(world, carrier).translation
        };
        let stood = on(&world);
        for velocity in [
            Vec3::new(1.5, 0.0, -1.0),
            Vec3::new(0.0, 2.0, 0.0),
            Vec3::new(0.0, -2.0, 0.0),
        ] {
            set_platform_velocity(&mut world, carrier, velocity);
            let mut left = 0;
            for _ in 0..64 {
                step(&mut world, 1);
                left += u32::from(!controller(&world, rider).grounded);
            }
            assert_eq!(left, 0, "grounded on it going {velocity}");
            let held = on(&world);
            assert!(
                held.abs_diff_eq(stood, 0.02),
                "{held}, not {stood}, going {velocity}"
            );
        }
        set_platform_velocity(&mut world, carrier, Vec3::new(1.0, 0.0, 0.0));
        set_velocity(&mut world, rider, Vec3::new(0.0, 0.0, 1.0));
        step(&mut world, 64);
        let walked = on(&world) - stood;
        assert!(
            walked.abs_diff_eq(DVec3::new(0.0, 0.0, 1.0), 0.05),
            "a unit along it: {walked}"
        );
    }

    /// A character on a carousel is carried round at its distance from the axis over many turns,
    /// not drifting out along the body's velocity where it stands. It turns as far as the carousel
    /// does and stays grounded.
    #[test]
    fn a_character_rides_a_carousel_round() {
        let mut world = World::default();
        let carousel = platform(
            &mut world,
            Vec3::ZERO,
            Vec3::new(12.0, 0.5, 12.0),
            Vec3::ZERO,
        );
        let rider = character(&mut world, Vec3::new(3.0, ON_FLOOR - 0.25, 0.0));
        step(&mut world, 8);
        let stood = transform(&world, rider).translation;
        let body = world.get_mut::<RigidBody3D>(carousel).expect("alive");
        body.angular_velocity = Vec3::new(0.0, 1.0, 0.0);
        let mut left = 0;
        // Ten seconds, a turn and a half.
        for _ in 0..640 {
            step(&mut world, 1);
            left += u32::from(!controller(&world, rider).grounded);
        }
        assert_eq!(left, 0, "grounded on it");
        let at = transform(&world, rider);
        let radius = DVec3::new(at.translation.x, 0.0, at.translation.z).length();
        assert!((radius - 3.0).abs() < 0.05, "{radius}, not 3");
        assert!((at.translation.y - stood.y).abs() < 0.01, "{at:?}");
        let turned = transform(&world, carousel).rotation;
        assert!(at.rotation.angle_between(turned) < 0.01, "{at:?} {turned}");
        let round = (Quat::from_rotation_y(10.0) * stood.as_vec3()).as_dvec3();
        assert!(
            at.translation.abs_diff_eq(round, 0.05),
            "{at:?}, not {round}"
        );
    }

    #[test]
    fn characters_ride_a_platform_together() {
        let mut world = World::default();
        let carrier = platform(&mut world, Vec3::ZERO, Vec3::new(8.0, 0.5, 4.0), Vec3::ZERO);
        let riders = [-2.0, 2.0].map(|x| character(&mut world, Vec3::new(x, ON_FLOOR - 0.25, 0.0)));
        step(&mut world, 8);
        let on = |world: &World, rider| {
            transform(world, rider).translation - transform(world, carrier).translation
        };
        let stood = riders.map(|rider| on(&world, rider));
        set_platform_velocity(&mut world, carrier, Vec3::new(1.5, 0.0, -1.0));
        step(&mut world, 64);
        for (rider, stood) in riders.into_iter().zip(stood) {
            let held = on(&world, rider);
            assert!(held.abs_diff_eq(stood, 0.02), "{held}, not {stood}");
            assert!(controller(&world, rider).grounded);
        }
    }

    /// A character that a rising platform carries into a ceiling is crushed between them.
    ///
    /// It stays finite, neither carried through the ceiling nor left below the lift's top. This
    /// holds while the lift goes on and once it stops. It's `crushed` only while the lift presses
    /// it into the ceiling.
    #[test]
    fn a_character_a_lift_carries_into_a_ceiling_stops_under_it() {
        let mut world = World::default();
        let lift = platform(&mut world, Vec3::ZERO, Vec3::new(4.0, 0.5, 4.0), Vec3::ZERO);
        // Its bottom face at y 3.5.
        wall(
            &mut world,
            Vec3::new(0.0, 4.0, 0.0),
            Vec3::new(6.0, 1.0, 6.0),
            Quat::IDENTITY,
        );
        let rider = character(&mut world, Vec3::new(0.0, ON_FLOOR - 0.25, 0.0));
        step(&mut world, 8);
        set_platform_velocity(&mut world, lift, Vec3::new(0.0, 2.0, 0.0));
        // The rider's head reaches the ceiling as the lift's top reaches 1.5, some 40 ticks up.
        step(&mut world, 32);
        assert!(!controller(&world, rider).crushed, "carried up freely");
        // The lift goes up 1.5, its top to 1.75. The rider's head, 2 above that, is past the
        // ceiling.
        step(&mut world, 16);
        assert!(
            controller(&world, rider).crushed,
            "pressed into the ceiling"
        );
        let between = |world: &World| {
            let at = transform(world, rider).translation;
            let top = transform(world, lift).translation.y + 0.25;
            assert!(at.is_finite(), "{at}");
            assert!(
                at.y < 3.5 && at.y + 1.0 < 4.5,
                "not through the ceiling: {at}"
            );
            assert!(at.y > top, "not below the lift's top, {top}: {at}");
        };
        between(&world);
        set_platform_velocity(&mut world, lift, Vec3::ZERO);
        step(&mut world, 32);
        between(&world);
        assert!(!controller(&world, rider).crushed, "the lift stopped");
    }

    /// A character walking into an oncoming kinematic wall is pushed back before it, not passed
    /// into.
    #[test]
    fn a_character_walking_into_a_moving_wall_stops_before_it() {
        let mut world = World::default();
        floor(&mut world);
        let oncoming = platform(
            &mut world,
            Vec3::new(3.0, 1.5, 0.0),
            Vec3::new(0.5, 2.0, 2.0),
            Vec3::new(-1.0, 0.0, 0.0),
        );
        let walker = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
        set_velocity(&mut world, walker, Vec3::new(2.0, 0.0, 0.0));
        step(&mut world, 64);
        let face = transform(&world, oncoming).translation.x - 0.25;
        let at = transform(&world, walker).translation;
        assert!(face < 2.0, "the wall came on: {face}");
        assert!(
            at.x + 0.5 < face + 0.01,
            "before the wall: {at}, its face at {face}"
        );
        assert!(
            at.x + 0.5 > face - 0.1,
            "against it: {at}, its face at {face}"
        );
    }

    /// A kinematic body moving into a character pushes it rather than passing through: a wall
    /// pushes one standing in its way along before it, and a platform rising under one in the air
    /// (gravity 0) lifts it on its top.
    #[test]
    fn kinematic_bodies_push_characters() {
        let mut world = World::default();
        floor(&mut world);
        let wall = platform(
            &mut world,
            Vec3::new(-2.0, 1.5, 0.0),
            Vec3::new(0.5, 2.0, 2.0),
            Vec3::new(2.0, 0.0, 0.0),
        );
        let pushed = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
        step(&mut world, 64);
        let face = transform(&world, wall).translation.x + 0.25;
        let at = transform(&world, pushed).translation;
        assert!(face > -0.1, "the wall went on: {face}");
        assert!(
            at.x > face + 0.5 - 0.03,
            "before the wall: {at}, its face at {face}"
        );
        assert!(!controller(&world, pushed).crushed, "pushed freely");
        let mut world = World::default();
        let lift = platform(
            &mut world,
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(4.0, 0.5, 4.0),
            Vec3::new(0.0, 2.0, 0.0),
        );
        let floating = character(&mut world, Vec3::new(0.0, 3.0, 0.0));
        world
            .get_mut::<CharacterController3D>(floating)
            .expect("alive")
            .gravity = 0.0;
        step(&mut world, 96);
        let top = transform(&world, lift).translation.y + 0.25;
        let at = transform(&world, floating).translation;
        assert!(top > 3.0, "the lift went on: {top}");
        assert!(
            at.y - 1.0 > top - 0.03,
            "on its top: {at}, its top at {top}"
        );
        assert!(!controller(&world, floating).crushed, "lifted freely");
    }

    /// A kinematic wall pushing a character into a static wall crushes it between them. Pushed
    /// clear of the static wall, it isn't.
    #[test]
    fn a_wall_pushing_a_character_into_another_crushes_it() {
        let mut world = World::default();
        floor(&mut world);
        let pusher = platform(
            &mut world,
            Vec3::new(-1.0, 1.5, 0.0),
            Vec3::new(0.5, 2.0, 2.0),
            Vec3::new(2.0, 0.0, 0.0),
        );
        // Its face at x 2.
        wall(
            &mut world,
            Vec3::new(2.5, 1.5, 0.0),
            Vec3::new(1.0, 2.0, 4.0),
            Quat::IDENTITY,
        );
        let pushed = character(&mut world, Vec3::new(0.0, ON_FLOOR, 0.0));
        // The pusher reaches it in some 8 ticks, and has pushed it the 1.5 to the wall in 56.
        step(&mut world, 24);
        assert!(
            !controller(&world, pushed).crushed,
            "pushed clear of the wall"
        );
        step(&mut world, 48);
        assert!(controller(&world, pushed).crushed, "pressed into the wall");
        let at = transform(&world, pushed).translation;
        assert!(at.is_finite() && at.x < 2.0, "not through the wall: {at}");
        set_platform_velocity(&mut world, pusher, Vec3::ZERO);
        step(&mut world, 1);
        assert!(!controller(&world, pushed).crushed, "the pusher stopped");
    }

    /// A platform that a game moves and turns by its transform each tick, as a tween does, carries
    /// a character on it like one moved by its velocities: grounded, where it stood, and turned
    /// with it. A crate on it rides along as on a platform its velocities move. The platform's
    /// transform stays exactly as set, and its velocities at 0.
    #[test]
    fn a_character_rides_a_platform_its_transform_moves() {
        // The first world's platform goes by its velocity, the second's by its transform.
        let mut worlds = [World::default(), World::default()];
        let made = worlds.each_mut().map(|world| {
            let size = Vec3::new(8.0, 0.5, 8.0);
            let carrier = platform(world, Vec3::ZERO, size, Vec3::ZERO);
            let rider = character(world, Vec3::new(0.0, ON_FLOOR - 0.25, 0.0));
            let held = crate_at(world, Vec3::new(2.0, 0.75, 2.0), Quat::IDENTITY);
            step(world, 16);
            (carrier, rider, held)
        });
        assert_eq!(made[0], made[1], "the same entities");
        let (carrier, rider, held) = made[0];
        let [by_velocity, world] = &mut worlds;
        let on = |world: &World| {
            transform(world, rider).translation - transform(world, carrier).translation
        };
        let stood = on(world);
        let dt = Tick::DT.as_secs_f64();
        for velocity in [Vec3::new(1.5, 0.0, -1.0), Vec3::new(0.0, 2.0, 0.0)] {
            set_platform_velocity(by_velocity, carrier, velocity);
            for _ in 0..64 {
                let set = world.get_mut::<Transform>(carrier).expect("alive");
                set.translation += velocity.as_dvec3() * dt;
                let want = *set;
                step(by_velocity, 1);
                step(world, 1);
                assert_eq!(transform(world, carrier), want);
                let body = *world.get::<RigidBody3D>(carrier).expect("alive");
                assert_eq!(
                    (body.velocity, body.angular_velocity),
                    (Vec3::ZERO, Vec3::ZERO)
                );
                assert!(controller(world, rider).grounded, "going {velocity}");
            }
            let went = on(world);
            assert!(went.abs_diff_eq(stood, 0.02), "{went}, not {stood}");
            let [a, b] = [&*by_velocity, &*world].map(|world| transform(world, held).translation);
            assert!(a.abs_diff_eq(b, 0.01), "{b}, not {a}, going {velocity}");
        }
        let world = &mut worlds[1];
        // 0.6 of a radian about up, over a second.
        let turn = |tick: u32| Quat::from_rotation_y(0.6 * tick as f32 / 64.0);
        for tick in 1..=64 {
            world.get_mut::<Transform>(carrier).expect("alive").rotation = turn(tick);
            step(world, 1);
        }
        let facing = transform(world, rider).rotation;
        assert!(facing.angle_between(turn(64)) < 0.01, "{facing}");
        assert!(controller(world, rider).grounded);
    }

    /// A kinematic body set further than the speed cap reaches in a step is put there, leaving a
    /// character on it behind.
    #[test]
    fn a_kinematic_body_set_far_is_put_there() {
        let mut world = World::default();
        floor(&mut world);
        let size = Vec3::new(4.0, 0.5, 4.0);
        let carrier = platform(&mut world, Vec3::new(0.0, 3.0, 0.0), size, Vec3::ZERO);
        let rider = character(&mut world, Vec3::new(0.0, ON_FLOOR + 2.75, 0.0));
        step(&mut world, 16);
        let was = transform(&world, rider).translation;
        let set = world.get_mut::<Transform>(carrier).expect("alive");
        set.translation.x = 100.0;
        step(&mut world, 1);
        assert_eq!(transform(&world, carrier).translation.x, 100.0);
        let now = transform(&world, rider).translation;
        assert!((now.x - was.x).abs() < 0.01, "left behind: {now}");
    }

    /// An entity with a controller and a `RigidBody3D`, or without a `CapsuleCollider3D`, isn't a
    /// character, and is warned of once. The first moves as a body, the second not at all. An
    /// entity given a capsule is a character from the next step.
    #[test]
    fn controllers_move_only_characters() {
        let mut world = World::default();
        floor(&mut world);
        let bodied = character(&mut world, Vec3::new(-2.0, 3.0, 0.0));
        world.insert(bodied, RigidBody3D::default()).expect("alive");
        let shapeless = character(&mut world, Vec3::new(2.0, 3.0, 0.0));
        world.remove::<CapsuleCollider3D>(shapeless).expect("alive");
        step(&mut world, 64);
        let physics = world.resource::<Physics3D>().expect("stepped");
        assert_eq!(physics.unmoved, [bodied, shapeless]);
        assert_eq!(physics.characters.linked.len(), 0);
        assert!(
            transform(&world, bodied).translation.y < 2.0,
            "fell as a body"
        );
        assert_eq!(transform(&world, shapeless).translation.y, 3.0);
        assert!(!controller(&world, shapeless).grounded);
        world
            .insert(shapeless, CapsuleCollider3D::default())
            .expect("alive");
        step(&mut world, 64);
        let physics = world.resource::<Physics3D>().expect("stepped");
        assert_eq!(physics.unmoved, [bodied]);
        assert_eq!(physics.characters.linked.len(), 1);
        assert!(controller(&world, shapeless).grounded);
    }

    /// Characters walking among crates over a floor with a ramp and a step, turning as they go.
    /// The exactness tests and the reference hash step this course.
    pub(in super::super) fn course(world: &mut World) -> Vec<Entity> {
        floor(world);
        let angle = to_radians(20.0);
        wall(
            world,
            Vec3::new(2.0, 0.7, 2.0),
            Vec3::new(4.0, 0.2, 2.0),
            Quat::from_rotation_z(angle),
        );
        wall(
            world,
            Vec3::new(-2.0, 0.6, -2.0),
            Vec3::new(2.0, 0.2, 2.0),
            Quat::IDENTITY,
        );
        for i in 0..6u8 {
            let i = f32::from(i);
            crate_at(
                world,
                Vec3::new(i - 2.5, 1.0 + i * 0.4, (i % 2.0) * 1.5 - 0.75),
                Quat::IDENTITY,
            );
        }
        let mut walkers = Vec::new();
        for i in 0..4u8 {
            let i = f32::from(i);
            let walker = character(world, Vec3::new(i * 1.5 - 2.25, 3.0, 3.5 - i));
            let velocity = Vec3::new(1.5 - i, 0.0, i - 1.5) * 1.5;
            let controller = world
                .get_mut::<CharacterController3D>(walker)
                .expect("alive");
            controller.velocity = velocity;
            walkers.push(walker);
        }
        walkers
    }

    /// Steps `ticks` times, steering the walkers like a game's input would.
    ///
    /// Each step turns each walker's velocity a little about Y, and has the first walker jump
    /// whenever it stands.
    pub(in super::super) fn walk(world: &mut World, walkers: &[Entity], ticks: u32) {
        let turn = Quat::from_rotation_y(0.05);
        for _ in 0..ticks {
            for (i, &walker) in walkers.iter().enumerate() {
                let controller = world
                    .get_mut::<CharacterController3D>(walker)
                    .expect("alive");
                let across = turn * Vec3::new(controller.velocity.x, 0.0, controller.velocity.z);
                controller.velocity = Vec3::new(across.x, controller.velocity.y, across.z);
                if i == 0 && controller.grounded {
                    controller.velocity.y = 4.0;
                }
            }
            step(world, 1);
        }
    }

    /// A snapshot of a world of walking characters and crates steps bit for bit like the world it
    /// came from. This holds for the snapshot restored and for a copy of it.
    #[test]
    fn a_snapshot_with_characters_steps_as_its_world_did() {
        let mut world = World::seeded(7);
        let walkers = course(&mut world);
        walk(&mut world, &walkers, 40);
        let snapshot = world.clone();
        walk(&mut world, &walkers, 60);
        let went = world.hash();
        let mut copy = snapshot.clone();
        walk(&mut copy, &walkers, 60);
        assert_eq!(copy.hash(), went, "a copy");
        world.clone_from(&snapshot);
        walk(&mut world, &walkers, 60);
        assert_eq!(world.hash(), went, "restored");
    }

    /// A world whose characters walk and push crates, saved whole to text and loaded into another
    /// process's world, steps as the world it was saved from did, bit for bit.
    #[test]
    #[cfg(feature = "dev")]
    fn a_world_saved_whole_with_characters_steps_as_it_did() {
        use crate::ecs::Saved as _;

        let mut world = World::seeded(7);
        world.register_saved::<Physics3D>().expect("saved");
        let walkers = course(&mut world);
        walk(&mut world, &walkers, 40);
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        let mut loaded = World::seeded(1);
        for registered in [
            loaded.register::<Transform>(),
            loaded.register::<RigidBody3D>(),
            loaded.register::<BoxCollider3D>(),
            loaded.register::<CapsuleCollider3D>(),
            loaded.register::<CharacterController3D>(),
            loaded.register_saved::<Physics3D>(),
        ] {
            registered.expect("registered");
        }
        let lines = (1..).zip(text.lines());
        let changes = loaded.load_whole(lines, true).expect("loaded");
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(loaded.hash(), world.hash(), "loaded");
        let physics = loaded.resource::<Physics3D>().expect("loaded");
        assert_eq!(physics.characters.linked.len(), walkers.len());
        let saved = physics.save(&loaded).expect("saved again");
        assert!(text.contains(&saved), "it saves as it loaded");
        walk(&mut world, &walkers, 60);
        walk(&mut loaded, &walkers, 60);
        assert_eq!(loaded.hash(), world.hash(), "stepped on");
    }

    /// The world's hash after characters walk the course for four seconds. CI checks it on every
    /// platform: a difference on only some platforms is a determinism bug, not a value to change
    /// here.
    #[test]
    fn a_course_hashes_as_its_reference_says() {
        let mut world = World::seeded(7);
        let walkers = course(&mut world);
        walk(&mut world, &walkers, 256);
        let content = world.hash().content;
        assert_eq!(content, 0x8345_8b0e_911f_0912, "{content:#018x}");
    }

    /// A 3D character with a negative capsule radius or height clamps non-negative and steps
    /// cleanly.
    #[test]
    fn a_character_with_negative_capsule_sizes_steps_without_panicking() {
        let mut world = World::default();
        floor(&mut world);
        let negative_radius = world.spawn((
            Transform::from_translation(DVec3::new(0.0, 2.0, 0.0)),
            CharacterController3D::default(),
            CapsuleCollider3D {
                radius: -1.0,
                height: 0.0,
                ..CapsuleCollider3D::default()
            },
        ));
        let negative_height = world.spawn((
            Transform::from_translation(DVec3::new(2.0, 2.0, 0.0)),
            CharacterController3D::default(),
            CapsuleCollider3D {
                radius: 0.5,
                height: -2.0,
                ..CapsuleCollider3D::default()
            },
        ));
        step(&mut world, 16);
        assert!(transform(&world, negative_radius).translation.is_finite());
        assert!(transform(&world, negative_height).translation.is_finite());
    }
}
