//! Joints: [`Joint2D`] components that hold two bodies together in the XY plane, like rapier's
//! impulse joints.
//!
//! What joints do is `common`'s, one source with 3D's (physics/joints.rs). This module names the
//! plane's types and what differs.

use gg_core::math::{Vec2, Vec3};
use rapier2d::prelude as rapier;
use rapier2d::prelude::{JointAxesMask, RigidBodyHandle};

use super::{MADE_JOINT, Physics2D, Rapier, vector};
use crate::ecs::Writable;
use crate::{Component, Entity, Reflect};

/// What a [`Joint2D`] lets its bodies do. Anchors are in each body's space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum JointKind2D {
    /// Nothing: the bodies move as one, turned alike.
    #[default]
    Fixed,
    /// A pin: the bodies only turn about their anchors, held together there. Limits and motor
    /// apply.
    Revolute,
    /// A slider: the bodies only slide along the axis, turned alike. Limits and motor apply.
    Prismatic,
    /// A rope: the bodies may do anything except take their anchors further apart than `length`.
    Rope,
    /// A spring: the bodies may do anything. `stiffness` and `damping` pull the anchors toward
    /// `length` apart.
    Spring,
}

/// Holds two 2D bodies together, like rapier's impulse joints, in the ticks a layer runs
/// [`step_physics`](crate::step_physics) in.
///
/// Each body is an entity that physics moves: a [`RigidBody2D`](super::RigidBody2D)'s or a
/// character's. A body's anchor is in the body's space, and scales with the body like its
/// colliders. The joint sits on an entity of its own or on either body's entity. An entity has
/// only one joint.
///
/// - The axis turns with the body but isn't scaled. So a fixed or prismatic joint holds its bodies
///   turned alike at any scales, mirrored ones too. A revolute joint's angle is 0 where its bodies
///   are turned alike.
/// - A prismatic motor pushes the second body at its anchor. It drives a body anchored at its
///   middle hardest, because rapier's solver gives way to the turn a push from elsewhere makes.
/// - The bodies don't collide with each other unless `bodies_collide`.
///
/// A joint joins nothing if it names an entity that physics doesn't move: one gone, without a
/// `RigidBody2D`, or under a parent. It warns once per reason (`physics.joint_no_body`). A joint
/// naming one body twice also joins nothing (`physics.joint_one_body`). A change, or a body made
/// again, is taken at the next step. rapier's joint goes with the component, its entity or either
/// body. An edit's delete of either body clears the field naming it ([`Component::cleared`]).
///
/// A joint with a NaN or an infinity in a field other than `max_force` keeps the last it took
/// that had none, or isn't made until it has none. It's warned of once while it stays so
/// (`physics.not_finite`).
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Joint2D {
    /// The first body.
    pub body_a: Option<Entity>,
    /// The second body.
    pub body_b: Option<Entity>,
    /// What the joint lets its bodies do.
    pub kind: JointKind2D,
    /// Where the joint holds the first body, in that body's space.
    pub anchor_a: Vec2,
    /// Where the joint holds the second body, in that body's space.
    pub anchor_b: Vec2,
    /// The axis a prismatic joint slides along, in each body's space.
    /// It turns with the body but isn't scaled. It is normalized, and is X if it has no length.
    #[reflect(default = Vec2::X)]
    pub axis: Vec2,
    /// Whether a revolute or prismatic joint keeps within `lower` to `upper`.
    pub limited: bool,
    /// The least a limited revolute joint turns, in radians counterclockwise, or a prismatic one
    /// slides along its axis, in units.
    pub lower: f32,
    /// The most a limited revolute joint turns, or a prismatic one slides.
    pub upper: f32,
    /// How fast a revolute or prismatic motor drives, in radians or units a second, as hard as
    /// `damping` says.
    pub target_velocity: f32,
    /// Where a revolute or prismatic motor drives to, in radians or units, as hard as `stiffness`
    /// says.
    pub target_position: f32,
    /// How hard a motor pulls toward its target position, or a spring toward its length, per
    /// radian or unit away.
    ///
    /// A motor or spring with neither stiffness nor damping, the default, drives or pulls nothing.
    /// A motor's stiffness and damping are accelerations, so it drives a heavy body like a light
    /// one. A spring's are forces, so a heavy body stretches it further.
    #[reflect(min = 0.0)]
    pub stiffness: f32,
    /// How hard a motor holds to its target velocity, or a spring against its anchors' speed
    /// apart, per radian or unit a second off.
    #[reflect(min = 0.0)]
    pub damping: f32,
    /// The most force, or torque, a motor or spring drives with.
    /// Infinity, the default, is unlimited. 0 or below is none.
    #[reflect(default = f32::INFINITY)]
    pub max_force: f32,
    /// How far apart a rope lets its anchors go, or a spring rests, in units.
    #[reflect(min = 0.0, default = 1.0)]
    pub length: f32,
    /// Whether its bodies collide with each other.
    pub bodies_collide: bool,
}

impl Component for Joint2D {
    fn cleared() -> &'static [&'static str] {
        &["body_a", "body_b"]
    }

    fn kept_bytes() -> u64 {
        crate::physics::RAPIER_2D_BYTES
    }
}

impl Writable for Joint2D {}

impl Default for Joint2D {
    fn default() -> Self {
        Self {
            body_a: None,
            body_b: None,
            kind: JointKind2D::Fixed,
            anchor_a: Vec2::ZERO,
            anchor_b: Vec2::ZERO,
            axis: Vec2::X,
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

// The plane's names for what `common` does alike in both dimensions.

/// The joint component `common` handles.
type Joint = Joint2D;
/// Anchors, axes and scales: a body's are across and up.
type Scale = Vec2;
/// A scale as a snapshot file holds it.
type ScaleArray = [f32; 2];
type Physics = Physics2D;
const NAME: &str = "Joint2D";
const BODY: &str = "RigidBody2D";
/// In the plane, a revolute joint turns about Z whatever its axis.
const TURNS_ABOUT_AXIS: bool = false;

fn holds(kind: JointKind2D) -> Holds {
    match kind {
        JointKind2D::Fixed => Holds::Locked(JointAxesMask::LOCKED_FIXED_AXES),
        JointKind2D::Revolute => Holds::Turns,
        JointKind2D::Prismatic => Holds::Slides,
        JointKind2D::Rope => Holds::Rope,
        JointKind2D::Spring => Holds::Spring,
    }
}

/// A point in a body's space, in space: z 0.
fn in_space(at: Vec2) -> Vec3 {
    at.extend(0.0)
}

impl Physics2D {
    /// The body of `entity`, a body's or a character's, and its scale across and up as this step
    /// took it in.
    fn body_and_scale(&self, entity: Entity) -> Option<(RigidBodyHandle, Vec2)> {
        let body = (self.links.get(entity)).map(|linked| (linked.body, linked.transform.scale));
        let body = body.or_else(|| {
            let character = self.characters.get(entity);
            character.map(|character| (character.body, character.transform.scale))
        });
        body.map(|(body, scale)| (body, scale.truncate()))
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
    use super::super::tests::{crate_at, step, transform};

    use super::*;
    use crate::{BodyType, BoxCollider2D, RigidBody2D, Transform, World};

    fn post(world: &mut World, x: f32, y: f32) -> Entity {
        let at = Transform {
            translation: Vec3::new(x, y, 0.0).as_dvec3(),
            ..Transform::IDENTITY
        };
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        world.spawn((at, body, BoxCollider2D::default()))
    }

    /// `joint` between `a` and `b`, on an entity of its own.
    fn join(world: &mut World, a: Entity, b: Entity, joint: Joint2D) -> Entity {
        world.spawn(Joint2D {
            body_a: Some(a),
            body_b: Some(b),
            ..joint
        })
    }

    /// Where `anchor`, in `entity`'s space, is in the world's.
    fn anchored(world: &World, entity: Entity, anchor: Vec2) -> Vec2 {
        let matrix = transform(world, entity).matrix();
        (matrix
            .transform_point3(anchor.extend(0.0).as_dvec3())
            .truncate())
        .as_vec2()
    }

    /// One of each joint kind from a post: a level chain of three boxes, a motor-driven slider, a
    /// rope, a spring, a weld. Gives the chain's links, and the slider and its joint.
    fn rig(world: &mut World) -> ([Entity; 3], (Entity, Entity)) {
        let held = post(world, 0.0, 6.0);
        let mut last = held;
        let chain = [0.0f32, 1.0, 2.0].map(|i| {
            let link = crate_at(world, 1.0 + i, 6.0, 0.0);
            let pin = Joint2D {
                kind: JointKind2D::Revolute,
                anchor_a: Vec2::new(0.5, 0.0),
                anchor_b: Vec2::new(-0.5, 0.0),
                ..Joint2D::default()
            };
            join(world, last, link, pin);
            last = link;
            link
        });
        // Anchored at its middle, where its motor pushes it without turning it.
        let slider = crate_at(world, -2.0, 6.0, 0.0);
        let slide = Joint2D {
            kind: JointKind2D::Prismatic,
            anchor_a: Vec2::new(-2.0, 0.0),
            axis: Vec2::Y,
            limited: true,
            lower: -1.0,
            upper: 1.5,
            target_velocity: 2.0,
            damping: 30.0,
            ..Joint2D::default()
        };
        let slid = join(world, held, slider, slide);
        for (kind, x) in [(JointKind2D::Rope, -5.0), (JointKind2D::Spring, -7.0)] {
            let hung = crate_at(world, x, 5.0, 0.3);
            let line = Joint2D {
                kind,
                anchor_a: Vec2::new(x, 0.0),
                length: 2.0,
                stiffness: 60.0,
                damping: 2.0,
                ..Joint2D::default()
            };
            join(world, held, hung, line);
        }
        let welded = crate_at(world, 0.0, 7.0, 0.0);
        let weld = Joint2D {
            anchor_a: Vec2::new(0.0, 0.5),
            anchor_b: Vec2::new(0.0, -0.5),
            ..Joint2D::default()
        };
        join(world, held, welded, weld);
        (chain, (slider, slid))
    }

    /// A level chain swings down with its pins' anchors together and its links' z unchanged; a
    /// motor-driven slider stops at its upper limit.
    #[test]
    fn joints_hold_their_bodies_and_motors_drive_them() {
        let mut world = World::default();
        let (chain, (slider, _)) = rig(&mut world);
        for _ in 0..128 {
            step(&mut world, 1);
            let mut last = Vec2::new(0.5, 6.0);
            for link in chain {
                let off = anchored(&world, link, Vec2::new(-0.5, 0.0)).distance(last);
                assert!(off < 0.02, "a pin's anchors together: {off}");
                last = anchored(&world, link, Vec2::new(0.5, 0.0));
            }
        }
        let hanging = transform(&world, chain[2]).translation;
        assert!(hanging.y < 4.0, "swung down: {hanging}");
        let slid = transform(&world, slider).translation;
        assert!(
            (slid.y - 7.5).abs() < 0.02 && (slid.x + 2.0).abs() < 0.01,
            "{slid}"
        );
        assert_eq!(hanging.z, 2.0, "its z as it was");
    }

    /// A joint with a NaN or an infinity is refused, and warned of once while it stays so
    /// (`physics.not_finite`). A box pinned by an anchor not finite from the start falls free,
    /// where rapier, given that anchor, held it still in the air. Pinned once the anchor is
    /// finite, it hangs; then an infinite length keeps the pin as it was.
    #[test]
    fn a_joint_not_finite_is_refused() {
        let logged = crate::testing::logged();
        let warned = || {
            let codes = logged.codes.try_iter();
            codes.filter(|code| code == "physics.not_finite").count()
        };
        let mut world = World::default();
        let held = post(&mut world, 0.0, 6.0);
        let hung = crate_at(&mut world, 1.0, 6.0, 0.0);
        let pin = Joint2D {
            kind: JointKind2D::Revolute,
            anchor_a: Vec2::new(f32::NAN, 0.0),
            anchor_b: Vec2::new(-0.5, 0.0),
            ..Joint2D::default()
        };
        let joint = join(&mut world, held, hung, pin);
        step(&mut world, 30);
        let fell = transform(&world, hung).translation;
        assert!(fell.is_finite() && fell.y < 5.5, "fell free: {fell}");
        assert_eq!(warned(), 1, "once, though it stepped 30 times");
        world
            .get_mut::<Transform>(hung)
            .expect("alive")
            .translation
            .y = 6.0;
        world.get_mut::<RigidBody2D>(hung).expect("alive").velocity = Vec2::ZERO;
        world.get_mut::<Joint2D>(joint).expect("alive").anchor_a = Vec2::new(0.5, 0.0);
        step(&mut world, 120);
        let off = |world: &World| {
            let anchor = anchored(world, hung, Vec2::new(-0.5, 0.0));
            anchor.distance(Vec2::new(0.5, 6.0))
        };
        assert!(off(&world) < 0.05, "pinned: {}", off(&world));
        world.get_mut::<Joint2D>(joint).expect("alive").length = f32::INFINITY;
        world.get_mut::<Joint2D>(joint).expect("alive").anchor_a = Vec2::new(4.0, 0.0);
        step(&mut world, 60);
        assert_eq!(warned(), 1, "again, once");
        assert!(off(&world) < 0.05, "pinned as it was: {}", off(&world));
        assert!(transform(&world, hung).translation.is_finite());
    }

    /// A moving world of every joint kind steps bit for bit like its copies. The copies are one
    /// with nothing changed since the last step, one with a joint changed, and one saved and
    /// loaded elsewhere.
    #[test]
    fn a_world_with_joints_restored_steps_as_it_did() {
        let mut world = World::seeded(7);
        let (_, (_, slid)) = rig(&mut world);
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
            .get_mut::<Joint2D>(slid)
            .expect("alive")
            .target_velocity = -2.0;
        let mut copy = world.clone();
        step(&mut copy, 60);
        #[cfg(feature = "dev")]
        let mut loaded = {
            world.register_saved::<Physics2D>().expect("saved");
            let mut text = String::new();
            world.save_whole(&mut text).expect("saved");
            assert!(text.contains("Prismatic"), "{text}");
            let mut loaded = World::seeded(1);
            for registered in [
                loaded.register::<Transform>(),
                loaded.register::<RigidBody2D>(),
                loaded.register::<BoxCollider2D>(),
                loaded.register::<Joint2D>(),
                loaded.register_saved::<Physics2D>(),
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

    /// A world rolled back with `clone_from` steps bit for bit like a copy of the snapshot.
    ///
    /// The snapshot is from before a joint was made or taken out. rapier's workspace keeps the
    /// joints it last solved, and the workspace goes with the world it stepped.
    #[test]
    fn a_world_rolled_back_past_a_joints_making_or_going_steps_as_a_copy() {
        let pin = Joint2D {
            kind: JointKind2D::Revolute,
            anchor_a: Vec2::new(0.5, 0.0),
            anchor_b: Vec2::new(-0.5, 0.0),
            ..Joint2D::default()
        };
        for made in [true, false] {
            // Four boxes hung level from a post swing down.
            let mut world = World::seeded(7);
            let held = post(&mut world, 0.0, 6.0);
            let mut last = held;
            let pins = [1.0f32, 2.0, 3.0, 4.0].map(|x| {
                let link = crate_at(&mut world, x, 6.0, 0.0);
                let joint = join(&mut world, last, link, pin);
                last = link;
                joint
            });
            step(&mut world, 40);
            let snapshot = world.clone();
            step(&mut world, 5);
            if made {
                let hung = crate_at(&mut world, -2.0, 6.0, 0.0);
                let other = Joint2D {
                    anchor_a: Vec2::new(-0.5, 0.0),
                    anchor_b: Vec2::new(1.5, 0.0),
                    ..pin
                };
                join(&mut world, held, hung, other);
            } else {
                world.remove::<Joint2D>(pins[1]).expect("alive");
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

    /// A slider to a box mirrored by a scale of -1 holds the two turned alike.
    ///
    /// The slider's axis frames each body unscaled. The mirrored box starts a little turned, and
    /// turns back rather than on round.
    #[test]
    fn a_slider_holds_a_mirrored_body_turned_as_the_other() {
        let mut world = World::default();
        let held = post(&mut world, 0.0, 4.0);
        let mirrored = crate_at(&mut world, 2.0, 4.0, 0.2);
        world.get_mut::<Transform>(mirrored).expect("alive").scale.x = -1.0;
        let slide = Joint2D {
            kind: JointKind2D::Prismatic,
            ..Joint2D::default()
        };
        join(&mut world, held, mirrored, slide);
        step(&mut world, 30);
        let at = transform(&world, mirrored);
        let across = at.rotation * Vec3::X;
        assert!(across.abs_diff_eq(Vec3::X, 1e-3), "turned: {across}");
        assert!((at.translation.y - 4.0).abs() < 0.01, "{at:?}");
    }

    /// The world's hash after four seconds of the rig over a floor, its motor driving, and a small
    /// fast ball with continuous collision fired at a thin wall.
    ///
    /// CI checks it on every platform. A difference on only some platforms is a determinism bug,
    /// not a value to change here.
    #[test]
    fn joints_hash_as_their_reference_says() {
        let mut world = World::seeded(7);
        let fixed = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        let placed = |x: f32, y: f32, scale: Vec2| Transform {
            translation: Vec3::new(x, y, 0.0).as_dvec3(),
            scale: scale.extend(1.0),
            ..Transform::IDENTITY
        };
        let floor = placed(0.0, 0.0, Vec2::new(24.0, 1.0));
        world.spawn((floor, fixed, BoxCollider2D::default()));
        rig(&mut world);
        let wall = placed(9.0, 1.5, Vec2::new(0.05, 3.0));
        world.spawn((wall, fixed, BoxCollider2D::default()));
        let fired = RigidBody2D {
            continuous_collision: true,
            velocity: Vec2::new(50.0, 0.0),
            ..RigidBody2D::default()
        };
        let ball = crate::CircleCollider2D {
            radius: 0.1,
            ..crate::CircleCollider2D::default()
        };
        world.spawn((placed(-9.0, 1.5, Vec2::ONE), fired, ball));
        step(&mut world, 256);
        let content = world.hash().content;
        assert_eq!(content, 0x5b37_d468_e3d8_98d5, "{content:#018x}");
    }
}
