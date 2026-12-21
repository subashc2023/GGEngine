//! Characters: entities that a kinematic character controller moves each step, in the XY plane.
//!
//! A character goes at its game's velocity, slides along what it hits, climbs slopes and steps,
//! and keeps to the ground going down. It works like 3D's ([`CharacterController3D`]), and is
//! carried, pushed and crushed alike. What characters do alike in both dimensions is `common`'s
//! (physics/characters.rs).
//!
//! [`CharacterController3D`]: crate::CharacterController3D

use std::f32::consts::FRAC_PI_4;

use gg_core::math::Vec2;
use rapier2d as rapier;
use rapier2d::dynamics::RigidBody;
use rapier2d::parry::bounding_volume::BoundingVolume;
use rapier2d::parry::query::{ShapeCastHit, ShapeCastOptions};
use rapier2d::pipeline::QueryPipeline;
use rapier2d::prelude::{
    Collider, ColliderHandle, Pose, RigidBodyBuilder, RigidBodyHandle, Rotation, Shape, Vector,
};

use super::{
    BoxCollider2D, CircleCollider2D, MADE_CHARACTER, Physics2D, Rapier, RigidBody2D, angle, at,
    body_entity, groups, one_way_up, remove_body, replace, user_data, vector,
};
#[cfg(test)]
use crate::Tick;
use crate::ecs::{Hooks, Writable};
use crate::physics::{Link, kept, kept_collider, unfinite};
use crate::{Component, Entity, Reflect, Transform, World};

/// A character that 2D physics moves through a kinematic character controller, in the XY plane.
///
/// It moves in the ticks a layer runs [`step_physics`](crate::step_physics) in. It goes at
/// `velocity`, slides along what it hits, climbs slopes up to `max_slope` and steps up to
/// `step_height`, and keeps to the ground going down as far as `snap`. Up is +Y.
///
/// - It moves as its entity's [`BoxCollider2D`], or its [`CircleCollider2D`] if it has no box. Its
///   body is kinematic. It pushes what's dynamic and stops for everything else, characters
///   included. It passes through sensors, through what a [`Joint2D`](super::Joint2D) joins it to
///   without colliding, and through what its collider's groups don't meet. A sensor collider
///   pushes nothing, and nothing pushes it.
/// - A kinematic [`RigidBody2D`] it stands on (a platform, lift or wheel) carries it as the body
///   goes and turns. A kinematic body moving into it pushes it ahead. Both hold for a body a game
///   moves by its transform, such as by a tween.
/// - Its entity needs no `RigidBody2D`. With one, it's moved as a body and the controller does
///   nothing. Without a box or circle collider, the controller does nothing too. Both cases are
///   warned of once (`physics.not_character`). A character under a parent isn't moved
///   (`physics.child_body`).
///
/// Its state is the world's, so replays and peers move it alike. The state is `velocity`, which
/// gravity pulls down off the ground, `grounded` and `crushed`. Its entity's rotation is the
/// game's to set, and its collider turns with it. Physics moves its translation's x and y, and
/// never turns it.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
#[reflect(component)]
pub struct CharacterController2D {
    /// How fast it means to go, in units a second, set by its game, such as from player input.
    ///
    /// Across is to walk, up is to jump. Each step pulls it down by the world's gravity times
    /// `gravity`. Its fall stops as it lands, and its rise stops at a ceiling. The across part
    /// stays as set.
    pub velocity: Vec2,
    /// How much of the world's gravity, [`Physics2D::gravity`], pulls it down: 1 is all of it, and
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
    /// Whether it falls through the one-way colliders it stands on
    /// ([`BoxCollider2D::one_way`](super::BoxCollider2D::one_way)), such as to drop off a ledge.
    ///
    /// A game sets it, such as when down and jump are pressed together. While it's set, the
    /// character passes through every one-way collider. Physics clears it once no one-way
    /// collider is within the character's reach for the ground. So set away from them, it's
    /// cleared at the next step.
    #[reflect(default = false, hashed_when_set)]
    pub drop_through: bool,
}

impl Component for CharacterController2D {
    fn kept_bytes() -> u64 {
        crate::physics::RAPIER_2D_BYTES
    }

    fn hooks() -> Option<&'static Hooks> {
        Some(&crate::physics::HOOKS)
    }
}

impl Writable for CharacterController2D {}

impl Default for CharacterController2D {
    fn default() -> Self {
        Self {
            velocity: Vec2::ZERO,
            gravity: 1.0,
            max_slope: FRAC_PI_4,
            step_height: 0.3,
            snap: 0.2,
            grounded: false,
            crushed: false,
            drop_through: false,
        }
    }
}

impl CharacterController2D {
    fn dropping(&self) -> bool {
        self.drop_through
    }

    fn update_drop(&mut self, queries: &QueryPipeline<'_>, shape: &dyn Shape, at: &Pose, gap: f64) {
        self.drop_through = near_one_way(queries, shape, at, gap);
    }

    fn write_drop(&mut self, from: Self) {
        self.drop_through = from.drop_through;
    }
}

// The plane's names for what `common` does alike in both dimensions.

type Controller = CharacterController2D;
type Physics = Physics2D;
type Velocity = Vec2;
/// A velocity-driven kinematic body: handle, linear and angular velocity.
pub(super) type Moving = (RigidBodyHandle, Vector, f64);
const NAME: &str = "CharacterController2D";

#[path = "../characters.rs"]
#[allow(
    clippy::duplicate_mod,
    reason = "one source, compiled for each dimension like rapier's"
)]
mod common;

use common::{GROUND_REACH, Mover, NUDGE, UP, level};

/// 2D slides carry no plane memory across iterations.
struct Slide;

impl Slide {
    fn new() -> Self {
        Self
    }

    fn reset(&mut self) {}
}

/// The first few steep slopes and walls a character touches, for the 2D wedge check.
#[derive(Default)]
struct Wedge {
    steep: [Vector; 4],
    count: usize,
}

impl Wedge {
    fn push(&mut self, normal: Vector) {
        if self.count < self.steep.len() {
            self.steep[self.count] = normal;
            self.count += 1;
        }
    }

    fn wedged(&self) -> bool {
        wedged(&self.steep[..self.count])
    }
}

impl Mover {
    /// Whether a hit of `normal` is a wall: a slope too steep to climb, not a ceiling.
    fn wall(self, normal: Vector) -> bool {
        normal.dot(UP) >= 0.0 && normal.dot(UP) <= self.climbs
    }

    /// What's left of `remaining` after a hit of `normal`, as `way` meant it to go.
    ///
    /// - It slides along what it hit, nudged off it.
    /// - Up a wall it walks into without meaning to climb, it goes nowhere along it.
    /// - Down a slope gentle enough to stand on, without meaning to go down, it goes only as far
    ///   along as its level part takes it. rapier's controllers keep that part as the slope's
    ///   level tangent, its normal crossed with up. The plane has none, nor has space where the
    ///   normal rounds to straight up. There rapier drops it, and a character on flat ground walks
    ///   nowhere for a tick.
    fn slide(
        self,
        normal: Vector,
        wall: bool,
        way: Vector,
        remaining: Vector,
        _slide: &mut Slide,
    ) -> Vector {
        let tangent = |v: Vector| v - normal * v.dot(normal);
        let off = normal * remaining.dot(normal).max(0.0);
        let along = tangent(remaining);
        let climbing = along.dot(UP) > 0.0;
        let slipping = along.dot(UP) < 0.0;
        let allowed = if wall && climbing && way.dot(UP) <= 0.0 {
            off
        } else if normal.dot(UP) >= self.climbs && slipping && tangent(level(way)).dot(UP) >= 0.0 {
            off + tangent(level(remaining))
        } else {
            off + along
        };
        allowed + normal * NUDGE
    }
}

/// Whether a fall kept out of `normals`, those a character touches, goes no way down: in the
/// plane, slid along the first it goes into, it then goes into another, which stops it.
///
/// A normal within about 8 degrees of the first is the same line, as 3D's planes take it.
fn wedged(normals: &[Vector]) -> bool {
    let down = -UP;
    let Some(first) = normals.iter().position(|normal| down.dot(*normal) < 0.0) else {
        return false;
    };
    let line = normals[first];
    let along = down - line * down.dot(line);
    let mut others = normals.iter().filter(|normal| normal.dot(line) <= 0.99);
    others.any(|normal| along.dot(*normal) < 0.0)
}

/// The cosine of [`ONE_WAY_ANGLE`](super::ONE_WAY_ANGLE). A hit whose normal's part along a
/// one-way collider's top is less than this passes through.
const ONE_WAY_COS: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// The one-way colliders a move passes through: those it met other than on top, or from inside.
///
/// It starts empty for each move. It allocates only once a move meets one of them.
struct Passing {
    /// Whether it passes through every one-way collider, dropping through them.
    drop: bool,
    through: Vec<ColliderHandle>,
}

impl Passing {
    fn new(drop: bool) -> Self {
        Self {
            drop,
            through: Vec::new(),
        }
    }

    /// `queries`' first hit of `shape` cast from `at` toward `toward`, passing through one-way
    /// colliders except on top.
    ///
    /// A one-way collider it meets other than on top, or from inside, joins those it passes
    /// through, and the cast goes on past it.
    fn cast(
        &mut self,
        queries: &QueryPipeline<'_>,
        at: &Pose,
        toward: Vector,
        shape: &dyn Shape,
        options: ShapeCastOptions,
    ) -> Option<(ColliderHandle, ShapeCastHit)> {
        loop {
            let (handle, hit) = {
                let before = queries.filter.predicate;
                let (drop, through) = (self.drop, &self.through);
                let past = |handle: ColliderHandle, collider: &Collider| {
                    let blocks =
                        one_way_up(collider).is_none() || !(drop || through.contains(&handle));
                    blocks && before.is_none_or(|before| before(handle, collider))
                };
                let mut queries = *queries;
                queries.filter.predicate = Some(&past);
                queries.cast_shape(at, toward, shape, options)?
            };
            let collider = &queries.colliders[handle];
            let Some(top) = one_way_up(collider) else {
                return Some((handle, hit));
            };
            if hit.normal1.dot(top) >= ONE_WAY_COS && !inside(queries, shape, at, collider) {
                return Some((handle, hit));
            }
            self.through.push(handle);
        }
    }
}

fn one_way_top(collider: &Collider) -> Option<Vector> {
    one_way_up(collider)
}

fn skip_one_way(
    queries: &QueryPipeline<'_>,
    shape: &dyn Shape,
    at: &Pose,
    collider: &Collider,
    top: Option<Vector>,
    drop: bool,
) -> bool {
    top.is_some() && (drop || inside(queries, shape, at, collider))
}

fn passes_one_way(top: Option<Vector>, normal: Vector) -> bool {
    top.is_some_and(|top| normal.dot(top) < ONE_WAY_COS)
}

/// Whether `shape` at `at` overlaps `collider`, past rounding.
fn inside(queries: &QueryPipeline<'_>, shape: &dyn Shape, at: &Pose, collider: &Collider) -> bool {
    let between = at.inv_mul(collider.position());
    let contact = (queries.dispatcher).contact(&between, shape, collider.shape(), 0.0);
    matches!(contact, Ok(Some(contact)) if contact.dist < -1.0e-5)
}

/// Whether a one-way collider is within `shape`'s reach for the ground at `at`, or overlaps it.
fn near_one_way(queries: &QueryPipeline<'_>, shape: &dyn Shape, at: &Pose, gap: f64) -> bool {
    let reach = gap + GROUND_REACH;
    let around = shape.compute_aabb(at).loosened(reach);
    queries
        .intersect_aabb_conservative(around)
        .any(|(_, collider)| {
            if one_way_up(collider).is_none() {
                return false;
            }
            let between = at.inv_mul(collider.position());
            let contact = (queries.dispatcher).contact(&between, shape, collider.shape(), reach);
            matches!(contact, Ok(Some(_)))
        })
}

/// How fast what goes at `linvel` and `angvel` about `middle` goes at `point`.
fn speed_at(linvel: Vector, angvel: f64, middle: Vector, point: Vector) -> Vector {
    let arm = point - middle;
    linvel + Vector::new(-arm.y, arm.x) * angvel
}

/// 2D characters never turn with the body they stand on.
struct CarriedTurn;

impl CarriedTurn {
    fn none() -> Self {
        Self
    }

    fn of(_was: Rotation, _will: Rotation) -> Self {
        Self
    }

    fn apply(self, _body: &mut RigidBody, _character: &mut Character, _world: &mut World) {}
}

/// A character with its entity's components as the last step left or took them.
#[derive(Clone)]
pub(super) struct Character {
    pub(super) entity: Entity,
    pub(super) body: RigidBodyHandle,
    pub(super) collider: ColliderHandle,
    pub(super) controller: CharacterController2D,
    pub(super) transform: Transform,
    /// The collider it moves as: its box if it has one, and only then.
    pub(super) box_collider: Option<BoxCollider2D>,
    /// Its circle, if it moves as one: only without a box.
    pub(super) circle_collider: Option<CircleCollider2D>,
}

impl Link for Character {
    fn entity(&self) -> Entity {
        self.entity
    }
}

/// The collider a character moves as, from its entity's: its box, else its circle.
fn shaped(
    boxed: Option<BoxCollider2D>,
    round: Option<CircleCollider2D>,
) -> (Option<BoxCollider2D>, Option<CircleCollider2D>) {
    match boxed {
        Some(boxed) => (Some(boxed), None),
        None => (None, round),
    }
}

/// The collider a character that took `was` last moves as now: [`shaped`], from its entity's as
/// [`kept_collider`] takes them.
///
/// It's neither in two cases. If the entity has neither, the next step takes the character out.
/// Else one that isn't finite replaced the other, and `was` is kept, as such a value is.
pub(super) fn taken(
    world: &World,
    entity: Entity,
    (was_box, was_circle): (Option<BoxCollider2D>, Option<CircleCollider2D>),
) -> (Option<BoxCollider2D>, Option<CircleCollider2D>) {
    let boxed = world.get::<BoxCollider2D>(entity).copied();
    let round = world.get::<CircleCollider2D>(entity).copied();
    match shaped(
        kept_collider(boxed, was_box),
        kept_collider(round, was_circle),
    ) {
        (None, None) if boxed.is_some() || round.is_some() => (was_box, was_circle),
        now => now,
    }
}

impl Character {
    /// Its collider as its components make it now.
    fn made(&self) -> Option<Collider> {
        made(self.box_collider, self.circle_collider, self.transform)
    }

    /// Its collider's sensor flag, membership and filter.
    fn met(&self) -> (bool, u32, u32) {
        match (self.box_collider, self.circle_collider) {
            (Some(it), _) => (it.sensor, it.membership, it.filter),
            (None, Some(it)) => (it.sensor, it.membership, it.filter),
            (None, None) => (false, u32::MAX, u32::MAX),
        }
    }

    fn make(rapier: &mut Rapier, world: &World, entity: Entity) -> Self {
        let controller = *world
            .get::<CharacterController2D>(entity)
            .expect("found with one");
        let transform = *world.get::<Transform>(entity).expect("found with one");
        let (box_collider, circle_collider) = shaped(
            world.get::<BoxCollider2D>(entity).copied(),
            world.get::<CircleCollider2D>(entity).copied(),
        );
        let built = RigidBodyBuilder::kinematic_position_based()
            .translation(at(transform.translation.truncate()))
            .rotation(angle(transform.rotation))
            .user_data(user_data(entity));
        let body = rapier.bodies.insert(built);
        let mut collider = None;
        let made = made(box_collider, circle_collider, transform);
        replace(rapier, &mut collider, made, body);
        Self {
            entity,
            body,
            collider: collider.expect("put on the body"),
            controller,
            transform,
            box_collider,
            circle_collider,
        }
    }

    /// Takes in what a game or edit changed since the last step: place and turn, collider,
    /// controller.
    fn take_changes(&mut self, rapier: &mut Rapier, world: &World) {
        let entity = self.entity;
        let controller = *world
            .get::<CharacterController2D>(entity)
            .expect("found with one");
        let transform = *world.get::<Transform>(entity).expect("found with one");
        // A non-finite value is refused and kept as it was. `Links` warns of it.
        let transform = kept(transform, self.transform);
        let (boxed, round) = taken(world, entity, (self.box_collider, self.circle_collider));
        let moved_to = transform.translation.truncate();
        let moved = moved_to != self.transform.translation.truncate();
        let turned = transform.rotation != self.transform.rotation;
        if moved || turned {
            let body = &mut rapier.bodies[self.body];
            if moved {
                body.set_translation(at(moved_to), true);
            }
            if turned {
                body.set_rotation(Rotation::new(angle(transform.rotation)), true);
            }
        }
        let rescaled = transform.scale.truncate() != self.transform.scale.truncate();
        let reshaped = boxed != self.box_collider || round != self.circle_collider;
        self.controller = controller;
        self.transform = transform;
        self.box_collider = boxed;
        self.circle_collider = round;
        // Only a character loaded without a box or circle makes none. It keeps its collider.
        if (reshaped || rescaled)
            && let Some(made) = self.made()
        {
            let mut collider = Some(self.collider);
            replace(rapier, &mut collider, Some(made), self.body);
            self.collider = collider.expect("put on the body");
        }
    }
}

/// A character's collider from its box or circle, at `transform`'s scale. `None` without either,
/// as a character has from losing both until the next step takes it out.
pub(super) fn made(
    boxed: Option<BoxCollider2D>,
    round: Option<CircleCollider2D>,
    transform: Transform,
) -> Option<Collider> {
    match (boxed, round) {
        (Some(boxed), _) => Some(boxed.collider(transform.scale)),
        (None, Some(round)) => Some(round.collider(transform.scale)),
        (None, None) => None,
    }
}

/// Why `entity` isn't a character, if it isn't. `entity` has a [`CharacterController2D`].
fn unmoved(world: &World, entity: Entity) -> Option<&'static str> {
    if world.get::<RigidBody2D>(entity).is_some() {
        Some("it has a RigidBody2D, which moves it as a body")
    } else if world.get::<BoxCollider2D>(entity).is_none()
        && world.get::<CircleCollider2D>(entity).is_none()
    {
        Some("it has no BoxCollider2D or CircleCollider2D, which a character moves as")
    } else {
        None
    }
}

fn unfinite_collider(world: &World, entity: Entity) -> Option<&'static str> {
    unfinite::<BoxCollider2D>(world, entity, "BoxCollider2D")
        .or_else(|| unfinite::<CircleCollider2D>(world, entity, "CircleCollider2D"))
}

impl Physics2D {
    pub(super) fn write_back_characters(&mut self, world: &mut World) {
        for character in &mut self.characters.linked {
            let body = &self.rapier.bodies[character.body];
            let at = body.translation();
            let was = character.transform.translation;
            if at.x.to_bits() != was.x.to_bits() || at.y.to_bits() != was.y.to_bits() {
                let transform = world.get_mut::<Transform>(character.entity);
                let transform = transform.expect("linked this step: alive, with one");
                transform.translation.x = at.x;
                transform.translation.y = at.y;
                character.transform.translation.x = at.x;
                character.transform.translation.y = at.y;
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
