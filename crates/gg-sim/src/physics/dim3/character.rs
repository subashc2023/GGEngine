//! Characters: entities that a kinematic character controller moves each step.
//!
//! A character goes at its game's velocity, slides along what it hits, climbs slopes and steps,
//! and keeps to the ground going down. It works like 2D's ([`CharacterController2D`]). What
//! characters do alike in both dimensions is `common`'s (physics/characters.rs).
//!
//! [`CharacterController2D`]: crate::CharacterController2D

use std::f32::consts::FRAC_PI_4;

use gg_core::math::{DVec3, Quat, Vec3};
use rapier3d as rapier;
use rapier3d::dynamics::RigidBody;
use rapier3d::parry::query::{ShapeCastHit, ShapeCastOptions};
use rapier3d::pipeline::QueryPipeline;
use rapier3d::prelude::{
    Collider, ColliderHandle, Pose, RigidBodyBuilder, RigidBodyHandle, Rotation, Shape, Vector,
};

use super::{
    CapsuleCollider3D, MADE_CHARACTER, Physics3D, Rapier, RigidBody3D, at, body_entity, groups,
    remove_body, replace, rotation, user_data, vector,
};
use crate::ecs::{Hooks, Writable};
use crate::physics::{Link, kept, unfinite};
use crate::{Component, Entity, Reflect, Transform, World};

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

impl CharacterController3D {
    fn dropping(&self) -> bool {
        false
    }

    fn update_drop(&mut self, _: &QueryPipeline<'_>, _: &dyn Shape, _: &Pose, _: f64) {}

    fn write_drop(&mut self, _: Self) {}
}

// Space's names for what `common` does alike in both dimensions.

type Controller = CharacterController3D;
type Physics = Physics3D;
type Velocity = Vec3;
type Slide = Planes;
/// A velocity-driven kinematic body: handle, linear and angular velocity.
pub(super) type Moving = (RigidBodyHandle, Vector, Vector);
const NAME: &str = "CharacterController3D";

#[path = "../characters.rs"]
#[allow(
    clippy::duplicate_mod,
    reason = "one source, compiled for each dimension like rapier's"
)]
mod common;

use common::{Mover, NUDGE, UP, direction, level};

/// The most planes a move keeps out of, as Quake's `MAX_CLIP_PLANES`. Past them it stops.
const PLANES: usize = 5;

/// 3D has no one-way colliders, so casts go straight to `queries`.
struct Passing;

impl Passing {
    fn new(_drop: bool) -> Self {
        Self
    }

    fn cast(
        &mut self,
        queries: &QueryPipeline<'_>,
        at: &Pose,
        toward: Vector,
        shape: &dyn Shape,
        options: ShapeCastOptions,
    ) -> Option<(ColliderHandle, ShapeCastHit)> {
        queries.cast_shape(at, toward, shape, options)
    }
}

fn one_way_top(_collider: &Collider) -> Option<Vector> {
    None
}

fn skip_one_way(
    _queries: &QueryPipeline<'_>,
    _shape: &dyn Shape,
    _at: &Pose,
    _collider: &Collider,
    _top: Option<Vector>,
    _drop: bool,
) -> bool {
    false
}

fn passes_one_way(_top: Option<Vector>, _normal: Vector) -> bool {
    false
}

/// Steep slopes and walls a character touches, checked against a fall through [`Planes`].
#[derive(Default)]
struct Wedge(Planes);

impl Wedge {
    fn push(&mut self, normal: Vector) {
        // Past the most planes, the rest only leave the wedge check.
        self.0.add(normal);
    }

    fn wedged(&self) -> bool {
        self.0.keep_out(-UP).dot(UP) > -1.0e-6
    }
}

impl Mover {
    /// Whether a hit of `normal` is a wall: a slope too steep to climb, neither a ceiling nor
    /// level, which a `max_slope` of 0 would otherwise make one.
    fn wall(self, normal: Vector) -> bool {
        let up = normal.dot(UP);
        up >= 0.0 && up <= self.climbs && level(normal).length() > 1.0e-6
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
}

/// The planes a move hit, as unit normals: the first [`PLANES`] of them, each once.
#[derive(Default)]
struct Planes {
    normals: [Vector; PLANES],
    count: usize,
}

impl Planes {
    fn new() -> Self {
        Self::default()
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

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

/// How fast what goes at `linvel` and `angvel` about `middle` goes at `point`.
fn speed_at(linvel: Vector, angvel: Vector, middle: Vector, point: Vector) -> Vector {
    linvel + angvel.cross(point - middle)
}

/// The turn about up carried from a body a character stands on, if any.
struct CarriedTurn(Option<Quat>);

impl CarriedTurn {
    fn none() -> Self {
        Self(None)
    }

    fn of(was: Rotation, will: Rotation) -> Self {
        let turn = will * was.inverse();
        let yaw = Quat::from_xyzw(0.0, turn.y as f32, 0.0, turn.w as f32);
        Self(
            (yaw.length() > 0.0)
                .then(|| yaw.normalize())
                .filter(|yaw| yaw.is_finite() && *yaw != Quat::IDENTITY),
        )
    }

    fn apply(self, body: &mut RigidBody, character: &mut Character, world: &mut World) {
        if let Some(yaw) = self.0 {
            let facing = yaw * character.transform.rotation;
            body.set_next_kinematic_rotation(rotation(facing));
            let transform = world.get_mut::<Transform>(character.entity);
            let transform = transform.expect("linked this step: alive, with one");
            transform.rotation = facing;
            character.transform.rotation = facing;
        }
    }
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

impl Character {
    /// Its capsule's sensor flag, membership and filter.
    fn met(&self) -> (bool, u32, u32) {
        (
            self.capsule.sensor,
            self.capsule.membership,
            self.capsule.filter,
        )
    }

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
        let moved = transform.translation != self.transform.translation;
        let turned = transform.rotation != self.transform.rotation;
        if moved || turned {
            let body = &mut rapier.bodies[self.body];
            if moved {
                body.set_translation(at(transform.translation), true);
            }
            if turned {
                body.set_rotation(rotation(transform.rotation), true);
            }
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

fn unfinite_collider(world: &World, entity: Entity) -> Option<&'static str> {
    unfinite::<CapsuleCollider3D>(world, entity, "CapsuleCollider3D")
}

impl Physics3D {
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

#[cfg(test)]
pub(super) mod tests;
