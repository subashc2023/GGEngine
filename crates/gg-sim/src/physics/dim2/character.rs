//! Characters: entities that a kinematic character controller moves each step, in the XY plane.
//!
//! A character goes at its game's velocity, slides along what it hits, climbs slopes and steps,
//! and keeps to the ground going down. It works like 3D's ([`CharacterController3D`]), and is
//! carried, pushed and crushed alike.
//!
//! [`CharacterController3D`]: crate::CharacterController3D

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use gg_core::math::{Vec2, libm};
use rapier2d::control::{CharacterCollision, KinematicCharacterController};
use rapier2d::geometry::ContactManifold;
use rapier2d::parry::bounding_volume::BoundingVolume;
use rapier2d::parry::query::{
    DefaultQueryDispatcher, PersistentQueryDispatcher, Ray, ShapeCastHit, ShapeCastOptions,
};
use rapier2d::pipeline::{QueryFilterFlags, QueryPipeline};
use rapier2d::prelude::{
    Collider, ColliderHandle, Pose, QueryFilter, RigidBodyBuilder, RigidBodyHandle, RigidBodyType,
    RigidBodyVelocity, Rotation, Shape, Vector,
};
use tracing::warn;

use super::{
    BoxCollider2D, CircleCollider2D, MADE_CHARACTER, Physics2D, Rapier, RigidBody2D, angle, at,
    groups, one_way_up, remove_body, replace, user_data,
};
use crate::codes;
use crate::ecs::{Hooks, Writable};
use crate::physics::{Link, kept, kept_collider, unfinite};
use crate::{Component, Entity, Reflect, Tick, Transform, World};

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

/// Up, as characters stand.
const UP: Vector = Vector::Y;

/// How far past its gap from the ground a character reaches for the ground: rapier's controller's.
const GROUND_REACH: f64 = 0.05;

/// How far off what it slides along a slide nudges a character: rapier's controller's.
const NUDGE: f64 = 1.0e-4;

/// The room a character needs past a step's edge to step up. rapier's default, half its width,
/// rules out stairs as narrow as a person's.
const STEP_ROOM: f64 = 0.1;

/// What moves a character in the plane: rapier's kinematic character controller's way, with
/// slopes measured alike on both sides.
///
/// rapier2d's controller measures a hit's slope with `angle_to`, which is signed. So it takes a
/// wall or slope facing +X for flat ground. A character would climb it at any steepness, step up
/// only going +X, and cling to a wall on its left as it falls. This one compares a slope's cosine
/// with its limit's instead. It casts, slides, steps and snaps like rapier's otherwise.
///
/// It leaves out rapier's carrying by kinematic bodies. [`move_character`] carries and pushes
/// characters itself, from the bodies' velocities, like 3D does. Its arithmetic is rapier's,
/// parry's and libm's, so every platform moves a character alike.
#[derive(Clone, Copy)]
struct Mover {
    /// The cosine of `max_slope`: a hit whose normal's up part is at most this is a wall, and one
    /// at least this doesn't slide.
    climbs: f64,
    /// How high a step it climbs, if it climbs any.
    step: Option<f64>,
    /// How far down it keeps to the ground, if it does.
    snap: Option<f64>,
    /// Whether it passes through every one-way collider.
    drop: bool,
}

/// What a move did: how far it went, and whether it ended on the ground.
struct Moved {
    translation: Vector,
    grounded: bool,
}

impl Mover {
    fn new(controller: &CharacterController2D) -> Self {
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
            drop: controller.drop_through,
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

    /// Whether a hit of `normal` is a wall: a slope too steep to climb, not a ceiling.
    fn wall(self, normal: Vector) -> bool {
        normal.dot(UP) >= 0.0 && normal.dot(UP) <= self.climbs
    }

    /// Whether a surface of `normal` is ground: up at all, within 89.94 degrees of up like
    /// rapier's, and a slope it climbs or level, which a `max_slope` of 0 climbs.
    fn ground(self, normal: Vector) -> bool {
        let up = normal.dot(UP);
        up >= 1.0e-3 && (up > self.climbs || (normal - UP * up).length() <= 1.0e-6)
    }

    /// Whether `collider` is ground beside `point`, where it touches a character at a slant
    /// `normal`: the top of a ledge or step whose edge the character hangs past.
    fn ledge(self, collider: &Collider, point: Vector, normal: Vector, reach: f64) -> bool {
        // Straight down onto the point, from over the side away from the character: onto the top
        // beside an edge, or onto the face of a slope.
        let away = (normal - UP * normal.dot(UP)).normalize_or_zero();
        let ray = Ray::new(point + UP * reach - away * NUDGE, -UP);
        let shape = collider.shape();
        let hit = shape.cast_ray_and_get_normal(collider.position(), &ray, 2.0 * reach, true);
        // A ray from inside, under a face too steep for the nudge, meets no normal.
        hit.is_some_and(|hit| self.ground(hit.normal))
    }

    /// Whether `shape` at `at` stands on ground: within `gap` and the ground reach of a slope it
    /// climbs, of a ledge's edge, or of slopes and walls that wedge it. 3D's mover says why.
    ///
    /// A one-way collider counts only on its top, and only when `shape` isn't inside it and isn't
    /// dropping through.
    fn grounded(self, queries: &QueryPipeline<'_>, shape: &dyn Shape, at: &Pose, gap: f64) -> bool {
        let reach = gap + GROUND_REACH;
        let around = shape.compute_aabb(at).loosened(reach);
        let mut manifolds: Vec<ContactManifold> = Vec::new();
        // The first few slopes and walls it touches, for the wedge check.
        let (mut steep, mut count) = ([Vector::ZERO; 4], 0);
        for (_, collider) in queries.intersect_aabb_conservative(around) {
            let top = one_way_up(collider);
            if top.is_some() && (self.drop || inside(queries, shape, at, collider)) {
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
                if top.is_some_and(|top| normal.dot(top) < ONE_WAY_COS) {
                    continue;
                }
                let point = collider.position().transform_point(point.local_p2);
                let slant = normal.dot(UP) >= 1.0e-3;
                if self.ground(normal) || slant && self.ledge(collider, point, normal, reach) {
                    return true;
                }
                if count < steep.len() {
                    steep[count] = normal;
                    count += 1;
                }
            }
        }
        wedged(&steep[..count])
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
        // The one-way colliders it met other than from above, which it passes through this move.
        let mut passing = Passing::new(self.drop);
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
                    let passing = &mut passing;
                    self.step_up(queries, passing, shape, &at, gap, handle, &mut remaining)
                })
                .flatten();
            match stepped {
                Some(up) => translation += up,
                None => remaining = self.slide(hit.normal1, wall, way, remaining),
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

    /// What's left of `remaining` after a hit of `normal`, as `way` meant it to go.
    ///
    /// - It slides along what it hit, nudged off it.
    /// - Up a wall it walks into without meaning to climb, it goes nowhere along it.
    /// - Down a slope gentle enough to stand on, without meaning to go down, it goes only as far
    ///   along as its level part takes it. rapier's controllers keep that part as the slope's
    ///   level tangent, its normal crossed with up. The plane has none, nor has space where the
    ///   normal rounds to straight up. There rapier drops it, and a character on flat ground walks
    ///   nowhere for a tick.
    fn slide(self, normal: Vector, wall: bool, way: Vector, remaining: Vector) -> Vector {
        let tangent = |v: Vector| v - normal * v.dot(normal);
        let off = normal * remaining.dot(normal).max(0.0);
        let along = tangent(remaining);
        let level = |v: Vector| v - UP * v.dot(UP);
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

    /// Steps `shape`, at `at` against a wall it hit, `stair`, up onto it, if it can.
    ///
    /// It can if the step is no higher than `step`, it isn't dynamic, there's room above and
    /// beyond, and what it lands on isn't too steep to climb. Gives how far it went, and takes
    /// that from `remaining`. It passes through one-way colliders as its move does.
    #[expect(clippy::too_many_arguments, reason = "the move's state, passed down")]
    fn step_up(
        self,
        queries: &QueryPipeline<'_>,
        passing: &mut Passing,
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
        let (across, _) = direction(*remaining - UP * remaining.dot(UP))?;
        if passing
            .cast(&queries, at, UP, shape, cast(gap, high))
            .is_some()
        {
            return None;
        }
        let raised = Pose::from_parts(at.translation + UP * high, at.rotation);
        if (passing.cast(&queries, &raised, across, shape, cast(gap, room))).is_some() {
            return None;
        }
        let beyond = Pose::from_parts(raised.translation + across * room, raised.rotation);
        let landing = passing.cast(&queries, &beyond, -UP, shape, cast(gap, high));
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
            if collider.is_sensor() || one_way_up(collider).is_some() {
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

/// A velocity-driven kinematic body: handle, linear and angular velocity.
pub(super) type Moving = (RigidBodyHandle, Vector, f64);

impl Physics2D {
    /// Takes out each character whose entity has gone, lost its controller, both colliders or
    /// `Transform`, gained a `RigidBody2D`, or come under a parent. The rest keep their order.
    pub(super) fn unlink_gone_characters(&mut self, world: &World) {
        let rapier = &mut self.rapier;
        self.characters.retain(|character| {
            let entity = character.entity;
            let has = world.get::<CharacterController2D>(entity).is_some()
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
            let controlled = world.get::<CharacterController2D>(entity).is_some();
            controlled && unmoved(world, entity).is_some()
        });
        let name = "CharacterController2D";
        let refused = |entity| {
            (unfinite::<Transform>(world, entity, "Transform"))
                .or_else(|| unfinite::<BoxCollider2D>(world, entity, "BoxCollider2D"))
                .or_else(|| unfinite::<CircleCollider2D>(world, entity, "CircleCollider2D"))
        };
        self.characters.find::<CharacterController2D>(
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
                            "Entity {id}'s CharacterController2D doesn't move it: {why}"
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
    /// ([`Joint2D`](super::Joint2D) `bodies_collide`). Its body goes there as rapier steps,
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

/// How fast what goes at `linvel` and `angvel` about `middle` goes at `point`.
fn speed_at(linvel: Vector, angvel: f64, middle: Vector, point: Vector) -> Vector {
    let arm = point - middle;
    linvel + Vector::new(-arm.y, arm.x) * angvel
}

/// Moves `character` like [`Physics2D::move_characters`] says. `moving` is the kinematic bodies
/// that go by their velocities.
fn move_character(
    rapier: &mut Rapier,
    character: &mut Character,
    moving: &[Moving],
    gravity: Vec2,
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
    // Gravity pulls it while walking too, like 3D's. Standing still, it moves by nothing, and its
    // place stays exactly as it was.
    // Dropping through, it falls from standing still too.
    let still = controller.velocity == Vec2::ZERO && !controller.drop_through;
    let mut velocity = controller.velocity;
    if !(still && controller.grounded) {
        velocity += gravity * controller.gravity * dt;
    }
    let mut way = velocity * dt;
    // A non-finite way goes nowhere. It comes from a velocity a game left non-finite.
    if !way.is_finite() {
        way = Vec2::ZERO;
    }
    let way = Vector::new(way.x.into(), way.y.into());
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
    let moved = mover.move_shape(&queries, &*shape, &at, way, hits);
    // Being carried and pushed sweeps against the rest, without the stepping or snapping its own
    // move did.
    let carried = mover.carried();
    let mut total = moved.translation;
    let mut crushed = false;
    // Carries it as the body it stands on goes this step, from the body's position to the one its
    // velocities reach, like rapier moves the body. Its middle goes where that takes the body's
    // point under it. So a turning body carries it round at the same distance from its axis.
    if let Some(&(under, linvel, angvel)) = ground {
        let body = &bodies[under];
        let was = *body.position();
        let velocities = RigidBodyVelocity { linvel, angvel };
        let will = velocities.integrate(step, &was, &body.local_center_of_mass());
        let middle = (Pose::from_translation(total) * at).translation;
        let way = will.transform_point(was.inverse_transform_point(middle)) - middle;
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
            let up = Vector::new(0.0, way.y);
            crushed |= way.y > 0.0 && blocked(up, went.translation);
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
        // A one-way body pushes it only by its top.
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
        // rapier's controller pushes what's dynamic that the character hit. Its arithmetic doesn't
        // measure slopes, so it's the same on both sides.
        let pushes = KinematicCharacterController::default();
        let mut pushing = broad_phase.as_query_pipeline_mut(dispatcher, bodies, colliders, alone);
        let hits = &*hits;
        pushes.solve_character_collision_impulses(step, &mut pushing, &*shape, mass, hits);
    }
    if controller.drop_through {
        // It drops until it's clear of every one-way collider.
        let queries = broad_phase.as_query_pipeline(dispatcher, bodies, colliders, alone);
        let end = Pose::from_translation(total) * at;
        controller.drop_through = near_one_way(&queries, &*shape, &end, gap);
    }
    let body = &mut bodies[character.body];
    body.set_next_kinematic_translation(body.translation() + total);
    let went = Vec2::new(moved.translation.x as f32, moved.translation.y as f32);
    let way = Vec2::new(way.x as f32, way.y as f32);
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
        let kept = world.get_mut::<CharacterController2D>(character.entity);
        let kept = kept.expect("linked this step: alive, with one");
        kept.velocity = controller.velocity;
        kept.grounded = controller.grounded;
        kept.crushed = controller.crushed;
        kept.drop_through = controller.drop_through;
        character.controller = *kept;
    }
}

/// Whether a character that a body carried or pushed `way` went less than half of it, `went`.
fn blocked(way: Vector, went: Vector) -> bool {
    let length = way.length_squared();
    length > 0.0 && went.dot(way) < 0.5 * length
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
    let drop = character.controller.drop_through;
    let (under, hit) = Passing::new(drop).cast(&queries, &at, -UP, &**shape, down)?;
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

impl Character {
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
        let body = &mut rapier.bodies[self.body];
        let moved = transform.translation.truncate();
        if moved != self.transform.translation.truncate() {
            body.set_translation(at(moved), true);
        }
        if transform.rotation != self.transform.rotation {
            body.set_rotation(Rotation::new(angle(transform.rotation)), true);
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

#[cfg(test)]
pub(super) mod tests;
