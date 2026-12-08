//! Joints: [`Joint3D`] components that hold two bodies together, as rapier's impulse joints do.
//!
//! What joints do is `common`'s, one source with 2D's (physics/joints.rs). This module names
//! space's types and what differs.

use gg_core::math::Vec3;
use rapier3d::prelude as rapier;
use rapier3d::prelude::{JointAxesMask, RigidBodyHandle};

use super::{MADE_JOINT, Physics3D, Rapier, vector};
use crate::ecs::Writable;
use crate::{Component, Entity, Reflect};

/// What a [`Joint3D`] lets its bodies do. Anchors and axis are in each body's space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum JointKind3D {
    /// Nothing: the bodies move as one, turned alike.
    #[default]
    Fixed,
    /// A hinge: they turn only about the axis. Limits and motor apply.
    Revolute,
    /// A slider: they slide only along the axis, turned alike. Limits and motor apply.
    Prismatic,
    /// A ball joint: they turn every way about their anchors, held together there.
    Spherical,
    /// A rope: anything except the anchors going further apart than `length`.
    Rope,
    /// A spring: anything, while `stiffness` and `damping` pull the anchors toward `length` apart.
    Spring,
}

/// Holds two 3D bodies together, like rapier's impulse joints do.
///
/// It holds them in the ticks a layer runs [`step_physics`](crate::step_physics) in. Each body is
/// an entity that physics moves: a [`RigidBody3D`](super::RigidBody3D)'s or a character's. Its
/// anchor is in its space, scaled with it like its colliders are. The joint sits on an entity of
/// its own or on either body's entity. An entity has one joint.
///
/// - The axis turns with the body but isn't scaled. So a fixed or prismatic joint holds its
///   bodies turned alike at any scales, and a revolute's angle is 0 where they're turned alike.
/// - A prismatic motor pushes the second body at its anchor. So it drives a body anchored at its
///   middle hardest, because rapier's solver gives way to the turn a push from elsewhere makes.
/// - The bodies don't collide with each other unless `bodies_collide`. A character's sweep passes
///   through what it's joined to, like their contacts do.
///
/// A joint naming an entity that physics doesn't move (gone, without a `RigidBody3D`, or under a
/// parent) joins nothing. It's warned of once per reason (`physics.joint_no_body`). A joint naming
/// one body twice does the same (`physics.joint_one_body`). A change, or a body made again, is
/// taken at the next step. rapier's joint goes with the component, its entity or either body. An
/// edit's delete of either body clears the field naming it ([`Component::cleared`]).
///
/// A joint with a NaN or an infinity in a field other than `max_force` keeps the last it took
/// that had none, or isn't made until it has none. It's warned of once while it stays so
/// (`physics.not_finite`).
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Joint3D {
    /// The first body.
    pub body_a: Option<Entity>,
    /// The second body.
    pub body_b: Option<Entity>,
    /// What the joint lets its bodies do.
    pub kind: JointKind3D,
    /// Where it holds the first body, in its space.
    pub anchor_a: Vec3,
    /// Where it holds the second body, in its space.
    pub anchor_b: Vec3,
    /// The axis a revolute joint turns about and a prismatic one slides along, in each body's
    /// space. It's turned with the body but not scaled, and normalized: X if it has no length.
    #[reflect(default = Vec3::X)]
    pub axis: Vec3,
    /// Whether a revolute or prismatic joint keeps within `lower` to `upper`.
    pub limited: bool,
    /// The least a limited revolute joint turns, or a prismatic one slides along its axis.
    ///
    /// A turn is in radians, counterclockwise as the axis points at the viewer. A slide is in
    /// units.
    pub lower: f32,
    /// The most a limited revolute joint turns, or a prismatic one slides.
    pub upper: f32,
    /// How fast a revolute or prismatic motor drives, in radians or units a second. `damping` says
    /// how hard.
    pub target_velocity: f32,
    /// Where a revolute or prismatic motor drives to, in radians or units. `stiffness` says how
    /// hard.
    pub target_position: f32,
    /// How hard a motor pulls toward its target position, or a spring toward its length, per
    /// radian or unit away.
    ///
    /// A motor or spring with neither stiffness nor damping (the default) drives or pulls nothing.
    /// A motor's stiffness and damping are accelerations, so it drives a heavy body like a light
    /// one. A spring's are forces, so a heavy body stretches it further.
    #[reflect(min = 0.0)]
    pub stiffness: f32,
    /// How hard a motor holds to its target velocity, or a spring against its anchors' speed
    /// apart, per radian or unit a second off.
    #[reflect(min = 0.0)]
    pub damping: f32,
    /// The most force, or torque, a motor or spring drives with. Infinity (the default) is
    /// unlimited, and 0 or below is none.
    #[reflect(default = f32::INFINITY)]
    pub max_force: f32,
    /// How far apart a rope lets its anchors go, or a spring rests, in units.
    #[reflect(min = 0.0, default = 1.0)]
    pub length: f32,
    /// Whether its bodies collide with each other.
    pub bodies_collide: bool,
}

impl Component for Joint3D {
    fn cleared() -> &'static [&'static str] {
        &["body_a", "body_b"]
    }

    fn kept_bytes() -> u64 {
        crate::physics::RAPIER_3D_BYTES
    }
}

impl Writable for Joint3D {}

impl Default for Joint3D {
    fn default() -> Self {
        Self {
            body_a: None,
            body_b: None,
            kind: JointKind3D::Fixed,
            anchor_a: Vec3::ZERO,
            anchor_b: Vec3::ZERO,
            axis: Vec3::X,
            limited: false,
            lower: 0.0,
            upper: 0.0,
            target_velocity: 0.0,
            target_position: 0.0,
            stiffness: 0.0,
            damping: 0.0,
            max_force: f32::INFINITY,
            length: 1.0,
            bodies_collide: false,
        }
    }
}

// Space's names for what `common` does alike in both dimensions.

/// The joint component `common` handles.
type Joint = Joint3D;
/// Anchors, axes and scales.
type Scale = Vec3;
/// A scale as a snapshot file holds it.
type ScaleArray = [f32; 3];
type Physics = Physics3D;
const NAME: &str = "Joint3D";
const BODY: &str = "RigidBody3D";
/// In space, a revolute joint turns about its axis.
const TURNS_ABOUT_AXIS: bool = true;

fn holds(kind: JointKind3D) -> Holds {
    match kind {
        JointKind3D::Fixed => Holds::Locked(JointAxesMask::LOCKED_FIXED_AXES),
        JointKind3D::Spherical => Holds::Locked(JointAxesMask::LOCKED_SPHERICAL_AXES),
        JointKind3D::Revolute => Holds::Turns,
        JointKind3D::Prismatic => Holds::Slides,
        JointKind3D::Rope => Holds::Rope,
        JointKind3D::Spring => Holds::Spring,
    }
}

/// A point in a body's space, as it is.
fn in_space(at: Vec3) -> Vec3 {
    at
}

impl Physics3D {
    /// The body of `entity`, a body's or a character's, and its scale as this step took it in.
    fn body_and_scale(&self, entity: Entity) -> Option<(RigidBodyHandle, Vec3)> {
        let body = (self.links.get(entity)).map(|linked| (linked.body, linked.transform.scale));
        body.or_else(|| {
            let character = self.characters.get(entity);
            character.map(|character| (character.body, character.transform.scale))
        })
    }
}

#[path = "../joints.rs"]
#[allow(
    clippy::duplicate_mod,
    reason = "one source, compiled for each dimension like rapier's"
)]
mod common;

use common::Holds;
pub(in crate::physics) use common::{Jointed, SavedJoint, joint_lines, load, save};

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Quat, libm};

    use super::super::tests::{crate_at, step, transform};
    use super::*;
    use crate::interpolation::DrawnTransforms;
    use crate::interpolation::Past;
    use crate::placed::Placements;
    use crate::{BodyType, BoxCollider3D, RigidBody3D, Transform, World};

    fn post(world: &mut World, at: Vec3) -> Entity {
        let at = Transform {
            translation: at.as_dvec3(),
            ..Transform::IDENTITY
        };
        let body = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        world.spawn((at, body, BoxCollider3D::default()))
    }

    /// `joint` between `a` and `b`, on an entity of its own.
    fn join(world: &mut World, a: Entity, b: Entity, joint: Joint3D) -> Entity {
        world.spawn(Joint3D {
            body_a: Some(a),
            body_b: Some(b),
            ..joint
        })
    }

    /// Where `anchor`, in `entity`'s space, is in the world's.
    fn anchored(world: &World, entity: Entity, anchor: Vec3) -> Vec3 {
        transform(world, entity)
            .matrix()
            .transform_point3(anchor.as_dvec3())
            .as_vec3()
    }

    /// How far `entity` is turned about Y, counterclockwise as seen from above.
    fn turned_about_y(world: &World, entity: Entity) -> f32 {
        let x = transform(world, entity).rotation * Vec3::X;
        libm::atan2f(-x.z, x.x)
    }

    /// A welded box stays beside its post, turned as it is. A box on a ball joint, pushed aside,
    /// swings about the post's anchor. A box on a rope falls until the rope is taut, no further.
    #[test]
    fn joints_hold_their_bodies_together() {
        let mut world = World::default();
        let held = post(&mut world, Vec3::new(0.0, 4.0, 0.0));
        let welded = crate_at(&mut world, Vec3::new(1.5, 4.0, 0.0), Quat::IDENTITY);
        let weld = Joint3D {
            anchor_a: Vec3::new(1.5, 0.0, 0.0),
            ..Joint3D::default()
        };
        join(&mut world, held, welded, weld);
        let swung = crate_at(&mut world, Vec3::new(0.0, 2.5, 3.0), Quat::IDENTITY);
        world.get_mut::<RigidBody3D>(swung).expect("alive").velocity = Vec3::new(3.0, 0.0, 0.0);
        let ball = Joint3D {
            kind: JointKind3D::Spherical,
            anchor_a: Vec3::new(0.0, 0.0, 3.0),
            anchor_b: Vec3::new(0.0, 1.5, 0.0),
            ..Joint3D::default()
        };
        join(&mut world, held, swung, ball);
        let roped = crate_at(&mut world, Vec3::new(0.0, 3.5, -3.0), Quat::IDENTITY);
        let rope = Joint3D {
            kind: JointKind3D::Rope,
            anchor_a: Vec3::new(0.0, 0.0, -3.0),
            length: 2.0,
            ..Joint3D::default()
        };
        join(&mut world, held, roped, rope);
        let mut furthest = 0.0f32;
        for _ in 0..128 {
            step(&mut world, 1);
            let at = anchored(&world, swung, ball.anchor_b);
            let off = at.distance(Vec3::new(0.0, 4.0, 3.0));
            assert!(off < 0.02, "the ball joint's anchors together: {off}");
            let apart = transform(&world, roped).translation;
            furthest = furthest.max(apart.distance(DVec3::new(0.0, 4.0, -3.0)) as f32);
        }
        let weld_at = transform(&world, welded);
        assert!(
            weld_at
                .translation
                .abs_diff_eq(DVec3::new(1.5, 4.0, 0.0), 0.02),
            "{weld_at:?}"
        );
        assert!(weld_at.rotation.angle_between(Quat::IDENTITY) < 0.01);
        let swinging = transform(&world, swung).translation;
        assert!(swinging.x.abs() > 0.1, "swung aside: {swinging}");
        assert!(
            (furthest - 2.0).abs() < 0.03,
            "taut at its length: {furthest}"
        );
        assert_eq!(
            world
                .resource::<Physics3D>()
                .expect("stepped")
                .rapier
                .impulse_joints
                .len(),
            3
        );
    }

    /// A hinged door turns no further than its limit as its motor drives it at a speed. Given a
    /// target position instead, it turns there and holds. The next step takes the change.
    #[test]
    fn a_revolute_joint_keeps_to_its_limits_and_its_motor_drives_it() {
        let mut world = World::default();
        let hinged = post(&mut world, Vec3::new(0.0, 1.0, 0.0));
        let door = crate_at(&mut world, Vec3::new(1.0, 1.0, 0.0), Quat::IDENTITY);
        let hinge = Joint3D {
            kind: JointKind3D::Revolute,
            anchor_a: Vec3::new(0.5, 0.0, 0.0),
            anchor_b: Vec3::new(-0.5, 0.0, 0.0),
            axis: Vec3::Y,
            limited: true,
            lower: -0.5,
            upper: 1.0,
            target_velocity: 2.0,
            damping: 50.0,
            ..Joint3D::default()
        };
        let joint = join(&mut world, hinged, door, hinge);
        step(&mut world, 128);
        let angle = turned_about_y(&world, door);
        assert!((angle - 1.0).abs() < 0.02, "at its upper limit: {angle}");
        let motor = world.get_mut::<Joint3D>(joint).expect("alive");
        motor.target_velocity = 0.0;
        motor.target_position = 0.3;
        motor.stiffness = 40.0;
        motor.damping = 10.0;
        step(&mut world, 192);
        let angle = turned_about_y(&world, door);
        assert!((angle - 0.3).abs() < 0.01, "at its target: {angle}");
        let hinge_at = anchored(&world, door, hinge.anchor_b);
        assert!(
            hinge_at.abs_diff_eq(Vec3::new(0.5, 1.0, 0.0), 0.01),
            "{hinge_at}"
        );
    }

    /// A joint goes with its component or either body's entity, and the body falls free. A joint
    /// naming an entity gone or not a body, or one body twice, joins nothing until it joins two
    /// bodies again. It's warned of once per reason.
    #[test]
    fn a_joint_goes_with_its_component_and_its_bodies() {
        let logged = crate::testing::logged();
        let warned = || -> Vec<String> {
            let codes = logged.codes.try_iter();
            codes.filter(|code| code.starts_with("physics.")).collect()
        };
        let mut world = World::default();
        let held = post(&mut world, Vec3::new(0.0, 4.0, 0.0));
        let hung = crate_at(&mut world, Vec3::new(0.0, 2.5, 0.0), Quat::IDENTITY);
        let ball = Joint3D {
            kind: JointKind3D::Spherical,
            anchor_b: Vec3::new(0.0, 1.5, 0.0),
            ..Joint3D::default()
        };
        let joint = join(&mut world, held, hung, ball);
        step(&mut world, 16);
        let joints = |world: &World| {
            let physics = world.resource::<Physics3D>().expect("stepped");
            let jointed = physics
                .joints
                .get(joint)
                .map(|it| (it.handle.is_some(), it.warned.is_some()));
            (physics.rapier.impulse_joints.len(), jointed)
        };
        assert_eq!(joints(&world), (1, Some((true, false))));
        world.remove::<Joint3D>(joint).expect("alive");
        step(&mut world, 16);
        assert_eq!(joints(&world), (0, None), "its component taken away");
        assert!(transform(&world, hung).translation.y < 2.4, "falling free");
        assert!(warned().is_empty());
        let given = Joint3D {
            body_a: Some(held),
            body_b: Some(hung),
            ..ball
        };
        world.insert(joint, given).expect("alive");
        let placed = Transform {
            translation: DVec3::new(0.0, 2.5, 0.0),
            ..Transform::IDENTITY
        };
        world.insert(hung, placed).expect("alive");
        step(&mut world, 16);
        assert_eq!(joints(&world), (1, Some((true, false))), "given back");
        world.despawn(held).expect("alive");
        step(&mut world, 16);
        assert_eq!(joints(&world), (0, Some((false, true))), "its body gone");
        assert_eq!(
            warned(),
            ["physics.joint_no_body"],
            "once, though it stepped 16 times"
        );
        let plain = world.spawn(Transform::IDENTITY);
        world.get_mut::<Joint3D>(joint).expect("alive").body_a = Some(plain);
        step(&mut world, 16);
        assert_eq!(joints(&world), (0, Some((false, true))), "not a body");
        assert_eq!(warned(), ["physics.joint_no_body"], "for another reason");
        world.get_mut::<Joint3D>(joint).expect("alive").body_a = Some(hung);
        step(&mut world, 16);
        assert_eq!(joints(&world), (0, Some((false, true))), "one body twice");
        assert_eq!(warned(), ["physics.joint_one_body"]);
        let again = post(&mut world, Vec3::new(5.0, 4.0, 0.0));
        world.get_mut::<Joint3D>(joint).expect("alive").body_a = Some(again);
        step(&mut world, 1);
        assert_eq!(joints(&world), (1, Some((true, false))), "two bodies again");
        world.get_mut::<Joint3D>(joint).expect("alive").body_a = Some(hung);
        step(&mut world, 1);
        assert_eq!(
            warned(),
            ["physics.joint_one_body"],
            "again, having joined two meanwhile"
        );
    }

    /// An edit's delete of a jointed body clears the field of each joint naming it.
    ///
    /// The clears are sets of the same edit, so the scene saves (a name of an entity gone is
    /// refused, `ecs.no_entity`). They cover a joint on its own entity and one on the other
    /// body's, not one the delete takes with it. Undone, the joints name the body again and join
    /// as before. Redone, they're cleared again.
    #[test]
    fn a_delete_of_a_body_clears_the_joints_naming_it() {
        let mut world = World::default();
        let held = post(&mut world, Vec3::new(0.0, 4.0, 0.0));
        let hung = crate_at(&mut world, Vec3::new(0.0, 2.5, 0.0), Quat::IDENTITY);
        let ball = Joint3D {
            kind: JointKind3D::Spherical,
            anchor_b: Vec3::new(0.0, 1.5, 0.0),
            ..Joint3D::default()
        };
        let apart = join(&mut world, held, hung, ball);
        let other = post(&mut world, Vec3::new(3.0, 4.0, 0.0));
        let on_other = Joint3D {
            body_a: Some(hung),
            body_b: Some(other),
            ..ball
        };
        world.insert(other, on_other).expect("alive");
        // A joint under the deleted body, so it goes with the body.
        let under = join(&mut world, held, hung, ball);
        world.set_parent(under, Some(hung)).expect("no cycle");
        step(&mut world, 4);
        let id = world.id(hung).expect("alive");
        let mut log = crate::ecs::Log::default();
        let delete = crate::ecs::Operation::Delete { entity: id };
        log.apply(&mut world, delete.clone()).expect("deleted");
        // As its author gave it, as the Inspector's undo names it.
        assert_eq!(log.undoable(), Some(&[delete][..]));
        let named = |world: &World, joint: Entity| {
            let joint = world.get::<Joint3D>(joint).expect("kept");
            [joint.body_a, joint.body_b]
        };
        assert_eq!(named(&world, apart), [Some(held), None]);
        assert_eq!(named(&world, other), [None, Some(other)]);
        assert!(!world.contains(under), "taken with it");
        let roots: Vec<Entity> = world.roots().collect();
        world
            .save_scene(&roots)
            .expect("nothing names an entity gone");
        step(&mut world, 4);
        let joints = |world: &World| {
            let physics = world.resource::<Physics3D>().expect("stepped");
            physics.rapier.impulse_joints.len()
        };
        assert_eq!(joints(&world), 0);
        log.undo(&mut world).expect("undone");
        assert_eq!(named(&world, apart), [Some(held), Some(hung)]);
        assert_eq!(named(&world, other), [Some(hung), Some(other)]);
        assert!(world.contains(under));
        step(&mut world, 4);
        assert_eq!(joints(&world), 3, "joined again");
        log.redo(&mut world).expect("redone");
        assert_eq!(named(&world, apart), [Some(held), None]);
        assert_eq!(named(&world, other), [None, Some(other)]);
    }

    /// A default spring pulls nothing: a box hung 3 below a post on a spring of length 1 falls like
    /// a box beside it on no joint.
    #[test]
    fn a_spring_without_stiffness_or_damping_pulls_nothing() {
        let mut world = World::default();
        let held = post(&mut world, Vec3::new(0.0, 6.0, 0.0));
        let hung = crate_at(&mut world, Vec3::new(0.0, 3.0, 0.0), Quat::IDENTITY);
        let free = crate_at(&mut world, Vec3::new(10.0, 3.0, 0.0), Quat::IDENTITY);
        let spring = Joint3D {
            kind: JointKind3D::Spring,
            ..Joint3D::default()
        };
        join(&mut world, held, hung, spring);
        step(&mut world, 64);
        let [fell, fell_free] = [hung, free].map(|body| transform(&world, body).translation.y);
        assert!(fell < -1.0, "fell: {fell}");
        assert!((fell - fell_free).abs() < 1e-4, "{fell} {fell_free}");
    }

    /// Two resting boxes welded at runtime by a non-colliding joint lose their contact at once,
    /// though rapier recycles a resting pair's contacts. The contact stays lost until the joint
    /// lets them collide.
    #[test]
    fn a_joint_made_between_touching_bodies_parts_their_contacts() {
        let mut world = World::default();
        super::super::tests::floor(&mut world);
        let lower = crate_at(&mut world, Vec3::new(0.0, 1.0, 0.0), Quat::IDENTITY);
        let upper = crate_at(&mut world, Vec3::new(0.0, 2.0, 0.0), Quat::IDENTITY);
        step(&mut world, 120);
        let touching = |world: &World| {
            let physics = world.resource::<Physics3D>().expect("stepped");
            let collider = |body| physics.links.get(body).expect("linked").colliders[0];
            let (lower, upper) = (collider(lower), collider(upper));
            let pair = physics
                .rapier
                .narrow_phase
                .contact_pair(lower.expect("a box"), upper.expect("a box"));
            pair.is_some_and(|pair| pair.has_any_active_contact())
        };
        assert!(touching(&world), "resting on each other");
        let weld = Joint3D {
            anchor_a: Vec3::new(0.0, 0.5, 0.0),
            anchor_b: Vec3::new(0.0, -0.5, 0.0),
            ..Joint3D::default()
        };
        let joint = join(&mut world, lower, upper, weld);
        for tick in 0..60 {
            step(&mut world, 1);
            assert!(!touching(&world), "touching {tick} steps after the weld");
        }
        world
            .get_mut::<Joint3D>(joint)
            .expect("alive")
            .bodies_collide = true;
        step(&mut world, 2);
        assert!(touching(&world), "colliding again");
    }

    /// A character walks through a wall it's joined to by a non-colliding joint, because its sweep
    /// leaves the wall out. A character not joined to its wall stops at it.
    #[test]
    fn a_character_passes_through_what_its_joined_to_without_colliding() {
        use super::super::CharacterController3D;
        use super::super::character::tests::{character, wall};

        let mut world = World::default();
        super::super::tests::floor(&mut world);
        let walkers = [-2.0, 2.0].map(|z| {
            let walker = character(&mut world, Vec3::new(-3.0, 1.52, z));
            let walled = wall(
                &mut world,
                Vec3::new(0.0, 1.5, z),
                Vec3::new(0.2, 3.0, 2.0),
                Quat::IDENTITY,
            );
            let controller = world.get_mut::<CharacterController3D>(walker);
            controller.expect("a character").velocity = Vec3::new(2.0, 0.0, 0.0);
            (walker, walled)
        });
        let [(through, its_wall), (stopped, _)] = walkers;
        let rope = Joint3D {
            kind: JointKind3D::Rope,
            length: 20.0,
            ..Joint3D::default()
        };
        join(&mut world, through, its_wall, rope);
        step(&mut world, 192);
        let x = |entity| transform(&world, entity).translation.x;
        assert!(x(through) > 1.5, "through its wall: {}", x(through));
        assert!(x(stopped) < -0.5, "stopped at its wall: {}", x(stopped));
    }

    /// One of each joint kind from a post: a chain of four boxes, a motor-turned door, a
    /// motor-driven slider, a ball-joint pendulum, a rope, a spring, a weld. Gives the motorized
    /// joints' entities.
    fn rig(world: &mut World) -> [Entity; 2] {
        let held = post(world, Vec3::new(0.0, 6.0, 0.0));
        let mut last = held;
        for i in 0..4u8 {
            let link = crate_at(
                world,
                Vec3::new(1.0 + f32::from(i), 6.0, 0.0),
                Quat::IDENTITY,
            );
            let hinge = Joint3D {
                kind: JointKind3D::Revolute,
                anchor_a: Vec3::new(0.5, 0.0, 0.0),
                anchor_b: Vec3::new(-0.5, 0.0, 0.0),
                axis: Vec3::Z,
                ..Joint3D::default()
            };
            join(world, last, link, hinge);
            last = link;
        }
        let door = crate_at(world, Vec3::new(-1.0, 6.0, 0.0), Quat::IDENTITY);
        let hinge = Joint3D {
            kind: JointKind3D::Revolute,
            anchor_a: Vec3::new(-0.5, 0.0, 0.0),
            anchor_b: Vec3::new(0.5, 0.0, 0.0),
            axis: Vec3::Y,
            target_velocity: 1.5,
            damping: 20.0,
            ..Joint3D::default()
        };
        let turned = join(world, held, door, hinge);
        // Anchored at its middle, where its motor pushes it without turning it.
        let slider = crate_at(world, Vec3::new(0.0, 6.0, 2.0), Quat::IDENTITY);
        let slide = Joint3D {
            kind: JointKind3D::Prismatic,
            anchor_a: Vec3::new(0.0, 0.0, 2.0),
            axis: Vec3::Y,
            limited: true,
            lower: -1.0,
            upper: 1.0,
            target_velocity: -2.0,
            damping: 30.0,
            max_force: 400.0,
            ..Joint3D::default()
        };
        let slid = join(world, held, slider, slide);
        let pendulum = crate_at(world, Vec3::new(0.0, 4.5, -2.0), Quat::IDENTITY);
        world
            .get_mut::<RigidBody3D>(pendulum)
            .expect("alive")
            .velocity = Vec3::new(2.0, 0.0, 1.0);
        let ball = Joint3D {
            kind: JointKind3D::Spherical,
            anchor_a: Vec3::new(0.0, 0.0, -2.0),
            anchor_b: Vec3::new(0.0, 1.5, 0.0),
            ..Joint3D::default()
        };
        join(world, held, pendulum, ball);
        for (kind, x) in [(JointKind3D::Rope, -3.0), (JointKind3D::Spring, -5.0)] {
            let hung = crate_at(world, Vec3::new(x, 5.0, 0.0), Quat::from_rotation_x(0.3));
            let line = Joint3D {
                kind,
                anchor_a: Vec3::new(x, 0.0, 0.0),
                length: 2.0,
                stiffness: 60.0,
                damping: 2.0,
                ..Joint3D::default()
            };
            join(world, held, hung, line);
        }
        let welded = crate_at(world, Vec3::new(0.0, 7.0, 0.0), Quat::IDENTITY);
        let weld = Joint3D {
            anchor_a: Vec3::new(0.0, 0.5, 0.0),
            anchor_b: Vec3::new(0.0, -0.5, 0.0),
            ..Joint3D::default()
        };
        join(world, held, welded, weld);
        [turned, slid]
    }

    /// A moving world of every joint kind steps bit for bit like its copies. The copies are one
    /// with nothing changed since the last step, one with a joint changed, and one saved and
    /// loaded elsewhere.
    #[test]
    fn a_world_with_joints_restored_steps_as_it_did() {
        let mut world = World::seeded(7);
        let [turned, _] = rig(&mut world);
        step(&mut world, 40);
        let mut plain = world.clone();
        step(&mut plain, 20);
        step(&mut world, 20);
        assert_eq!(
            plain.hash(),
            world.hash(),
            "a copy taken with nothing changed"
        );
        world
            .get_mut::<Joint3D>(turned)
            .expect("alive")
            .target_velocity = -1.0;
        let mut copy = world.clone();
        step(&mut copy, 60);
        #[cfg(feature = "dev")]
        let mut loaded = {
            world.register_saved::<Physics3D>().expect("saved");
            let mut text = String::new();
            world.save_whole(&mut text).expect("saved");
            assert!(text.contains("Revolute"), "{text}");
            let mut loaded = World::seeded(1);
            for registered in [
                loaded.register::<Transform>(),
                loaded.register::<RigidBody3D>(),
                loaded.register::<BoxCollider3D>(),
                loaded.register::<Joint3D>(),
                loaded.register_saved::<Physics3D>(),
            ] {
                registered.expect("registered");
            }
            let lines = (1..).zip(text.lines());
            let changes = loaded.load_whole(lines, true).expect("loaded");
            assert!(changes.is_empty(), "{changes:?}");
            assert_eq!(loaded.hash(), world.hash(), "loaded");
            loaded
        };
        step(&mut world, 60);
        assert_eq!(copy.hash(), world.hash(), "a copy");
        #[cfg(feature = "dev")]
        {
            step(&mut loaded, 60);
            assert_eq!(loaded.hash(), world.hash(), "loaded and stepped on");
        }
    }

    /// A revolute about Z from one unit box's right side to the next's left.
    fn hinge() -> Joint3D {
        Joint3D {
            kind: JointKind3D::Revolute,
            anchor_a: Vec3::new(0.5, 0.0, 0.0),
            anchor_b: Vec3::new(-0.5, 0.0, 0.0),
            axis: Vec3::Z,
            ..Joint3D::default()
        }
    }

    /// Four boxes hung level from a post swing down. Gives the post and the hinges.
    fn chain(world: &mut World) -> (Entity, [Entity; 4]) {
        let held = post(world, Vec3::new(0.0, 6.0, 0.0));
        let mut last = held;
        let hinges = [1.0f32, 2.0, 3.0, 4.0].map(|x| {
            let link = crate_at(world, Vec3::new(x, 6.0, 0.0), Quat::IDENTITY);
            let joint = join(world, last, link, hinge());
            last = link;
            joint
        });
        (held, hinges)
    }

    fn hang_left(world: &mut World, held: Entity) {
        let hung = crate_at(world, Vec3::new(-2.0, 6.0, 0.0), Quat::IDENTITY);
        let other = Joint3D {
            anchor_a: Vec3::new(-0.5, 0.0, 0.0),
            anchor_b: Vec3::new(1.5, 0.0, 0.0),
            ..hinge()
        };
        join(world, held, hung, other);
    }

    /// A world rolled back past a joint's making or going steps bit for bit like a snapshot's copy.
    ///
    /// The world is rolled back with `clone_from` to a snapshot from before a joint was made or
    /// taken out. rapier's workspace keeps the joints it last solved, and the workspace goes with
    /// the world it stepped.
    #[test]
    fn a_world_rolled_back_past_a_joints_making_or_going_steps_as_a_copy() {
        for made in [true, false] {
            let mut world = World::seeded(7);
            let (held, hinges) = chain(&mut world);
            step(&mut world, 40);
            let snapshot = world.clone();
            step(&mut world, 5);
            if made {
                hang_left(&mut world, held);
            } else {
                world.remove::<Joint3D>(hinges[1]).expect("alive");
            }
            step(&mut world, 25);
            world.clone_from(&snapshot);
            let mut copy = snapshot.clone();
            for tick in 0..20 {
                step(&mut world, 1);
                step(&mut copy, 1);
                assert_eq!(
                    world.hash(),
                    copy.hash(),
                    "made: {made}, {tick} steps after"
                );
            }
        }
    }

    /// Physics rolled back past a joint's making steps rapier bit for bit like a copy.
    ///
    /// The test compares at rapier's own steps. rapier keeps the joints it last solved in its
    /// workspace, and the workspace goes with the physics it stepped. A world's step would mask a
    /// difference, because it marks every body changed.
    #[test]
    fn physics_copied_back_past_a_joints_making_steps_rapier_as_a_copy() {
        let mut world = World::seeded(7);
        let (held, _) = chain(&mut world);
        step(&mut world, 40);
        let snapshot = world.resource::<Physics3D>().expect("stepped").clone();
        let mut physics = world.remove_resource::<Physics3D>().expect("stepped");
        for _ in 0..5 {
            physics.step_rapier();
        }
        world.insert_resource(physics);
        hang_left(&mut world, held);
        step(&mut world, 1);
        let mut physics = world.remove_resource::<Physics3D>().expect("stepped");
        for _ in 0..25 {
            physics.step_rapier();
        }
        physics.clone_from(&snapshot);
        let mut copy = snapshot.clone();
        let bits = |physics: &Physics3D| -> Vec<u64> {
            let bodies = physics.rapier.bodies.iter();
            let places = bodies.flat_map(|(_, body)| {
                let (at, turned) = (body.translation(), body.rotation());
                [at.x, at.y, at.z, turned.x, turned.y, turned.z, turned.w]
            });
            places.map(f64::to_bits).collect()
        };
        for tick in 0..20 {
            physics.step_rapier();
            copy.step_rapier();
            assert_eq!(bits(&physics), bits(&copy), "{tick} steps after");
        }
    }

    /// A joint's lines run from its first body to its anchor there, on to its second anchor, and
    /// to its second body, with the joint's entity's ID. A joint naming a body gone has no lines.
    #[test]
    fn a_joints_lines_go_from_its_bodies_to_its_anchors() {
        let mut world = World::default();
        let a = post(&mut world, Vec3::new(0.0, 4.0, 0.0));
        let b = crate_at(
            &mut world,
            Vec3::new(2.0, 1.0, 0.0),
            Quat::from_rotation_z(0.5),
        );
        let joint = Joint3D {
            anchor_a: Vec3::new(0.5, 0.0, 0.0),
            anchor_b: Vec3::new(0.0, 0.5, 0.0),
            ..Joint3D::default()
        };
        let jointed = join(&mut world, a, b, joint);
        let gone = crate_at(&mut world, Vec3::ZERO, Quat::IDENTITY);
        join(&mut world, a, gone, joint);
        world.despawn(gone).expect("alive");
        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let drawn_transforms =
            DrawnTransforms::new(&world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
        let mut found = Vec::new();
        joint_lines(&world, &drawn_transforms, &mut |from, to, id| {
            found.push((from, to, id))
        });
        let id = world.id(jointed).expect("alive").get();
        let points = [
            Vec3::new(0.0, 4.0, 0.0),
            Vec3::new(0.5, 4.0, 0.0),
            anchored(&world, b, joint.anchor_b),
            Vec3::new(2.0, 1.0, 0.0),
        ];
        let want: Vec<_> = points
            .windows(2)
            .map(|pair| (pair[0], pair[1], id))
            .collect();
        assert_eq!(found, want);
    }

    /// The world's hash after four seconds of the rig over a floor, its motors driving, and a
    /// small fast ball with continuous collision fired at a thin wall. CI checks it on every
    /// platform: a difference on only some platforms is a determinism bug, not a value to change
    /// here.
    #[test]
    fn joints_hash_as_their_reference_says() {
        let mut world = World::seeded(7);
        super::super::tests::floor(&mut world);
        rig(&mut world);
        let wall = Transform {
            translation: DVec3::new(0.0, 1.5, 4.0),
            scale: Vec3::new(4.0, 2.0, 0.05),
            ..Transform::IDENTITY
        };
        let fixed = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        world.spawn((wall, fixed, BoxCollider3D::default()));
        let at = Transform {
            translation: DVec3::new(0.0, 1.5, -4.0),
            ..Transform::IDENTITY
        };
        let fired = RigidBody3D {
            continuous_collision: true,
            velocity: Vec3::new(0.0, 0.0, 50.0),
            ..RigidBody3D::default()
        };
        let ball = crate::SphereCollider3D {
            radius: 0.1,
            ..crate::SphereCollider3D::default()
        };
        world.spawn((at, fired, ball));
        step(&mut world, 256);
        let content = world.hash().content;
        assert_eq!(content, 0xa721_426b_9615_ba06, "{content:#018x}");
    }
}
