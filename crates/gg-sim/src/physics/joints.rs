//! What joints do alike in the plane and in space: one source, compiled into each dimension's joint
//! module, as rapier compiles one source into rapier2d and rapier3d.
//!
//! Each joint module names its dimension as this module's parent:
//!
//! - Types: `Joint` (its component), `Scale` (its vector of floats), `ScaleArray` (that vector as
//!   a snapshot file holds it) and `Physics` (its resource), and `rapier`, its rapier's prelude.
//! - What differs: `NAME` and `BODY` (its joint's and body's component names), `holds` (what each
//!   kind of joint locks), `TURNS_ABOUT_AXIS`, `in_space`, `MADE_JOINT` (what a rebuild charges
//!   for a joint), and `Physics::body_and_scale`.
//!
//! So a fix to joints lands in both dimensions at once. Bodies and colliders stay apart.

use std::collections::HashSet;

use gg_core::math::Vec3;
use gg_diag::About;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::rapier::{
    ColliderSet, GenericJoint, GenericJointBuilder, ImpulseJointHandle, ImpulseJointSet,
    JointAxesMask, JointAxis, MotorModel, RigidBodyHandle, RigidBodySet,
};
use super::{
    BODY, Joint, MADE_JOINT, NAME, Physics, Rapier, Scale, ScaleArray, TURNS_ABOUT_AXIS, holds,
    in_space, vector,
};
use crate::codes;
use crate::interpolation::DrawnTransforms;
use crate::physics::{Finite, Link, Links, joined, lines_between, warn_unjoined};
use crate::{Entity, Error, Reflect, Result, World};

/// What a kind of joint locks and frees. Each dimension's `holds` names one per kind.
pub(super) enum Holds {
    /// The axes it locks, with none free to limit or drive: a weld, or in space a ball joint.
    Locked(JointAxesMask),
    /// Only a turn, about the axis in space and about Z in the plane: a revolute joint.
    Turns,
    /// Only a slide along the axis: a prismatic joint.
    Slides,
    /// Anything but the anchors going further apart than the length.
    Rope,
    /// Anything, while stiffness and damping pull the anchors toward the length apart.
    Spring,
}

impl Joint {
    /// rapier's joint for bodies whose entities have `scales`. The scales scale the anchors.
    fn generic(&self, scales: [Scale; 2]) -> GenericJoint {
        let holds = holds(self.kind);
        let locked = match holds {
            Holds::Locked(locked) => locked,
            Holds::Turns => JointAxesMask::LOCKED_REVOLUTE_AXES,
            Holds::Slides => JointAxesMask::LOCKED_PRISMATIC_AXES,
            Holds::Rope | Holds::Spring => JointAxesMask::empty(),
        };
        let mut built = GenericJointBuilder::new(locked)
            .local_anchor1(vector(self.anchor_a * scales[0]))
            .local_anchor2(vector(self.anchor_b * scales[1]))
            .contacts_enabled(self.bodies_collide);
        // Compared, so a NaN `max_force` drives with no force.
        let max_force = if self.max_force > 0.0 {
            f64::from(self.max_force)
        } else {
            0.0
        };
        let free = match holds {
            Holds::Turns => Some(JointAxis::AngX),
            Holds::Slides => Some(JointAxis::LinX),
            _ => None,
        };
        if let Some(free) = free {
            // A turn in the plane is about Z, whatever the axis, so only a slide takes it there.
            if matches!(holds, Holds::Slides) || TURNS_ABOUT_AXIS {
                // The axis is unscaled. Scaled, it would frame a mirrored or stretched body's turn
                // unlike the other body's, and the joint would turn the body there.
                let axis = vector(self.axis.try_normalize().unwrap_or(Scale::X));
                built = built.local_axis1(axis).local_axis2(axis);
            }
            if self.limited {
                built = built.limits(free, [self.lower.into(), self.upper.into()]);
            }
            // rapier's motor with neither stiffness nor damping drives as hard as it can toward
            // nothing.
            if self.stiffness > 0.0 || self.damping > 0.0 {
                built = built
                    .set_motor(
                        free,
                        self.target_position.into(),
                        self.target_velocity.into(),
                        self.stiffness.into(),
                        self.damping.into(),
                    )
                    .motor_max_force(free, max_force);
            }
        }
        // A rope limits the distance between the anchors to the length. A spring drives the
        // distance toward the length with a force motor. With neither stiffness nor damping, that
        // motor would hold the anchors rigidly apart.
        match holds {
            Holds::Rope => {
                built = built
                    .coupled_axes(JointAxesMask::LIN_AXES)
                    .limits(JointAxis::LinX, [0.0, self.length.into()]);
            }
            Holds::Spring => {
                built = built.coupled_axes(JointAxesMask::LIN_AXES);
                if self.stiffness > 0.0 || self.damping > 0.0 {
                    let (length, stiffness) = (self.length.into(), self.stiffness.into());
                    built = built
                        .motor_position(JointAxis::LinX, length, stiffness, self.damping.into())
                        .motor_model(JointAxis::LinX, MotorModel::ForceBased)
                        .motor_max_force(JointAxis::LinX, max_force);
                }
            }
            _ => {}
        }
        built.build()
    }
}

/// Whether every float of a joint that reaches rapier is finite. `max_force` may be infinite,
/// its default, and a NaN there drives with no force ([`Joint::generic`]).
impl Finite for Joint {
    fn finite(&self) -> bool {
        let numbers = [
            self.lower,
            self.upper,
            self.target_velocity,
            self.target_position,
            self.stiffness,
            self.damping,
            self.length,
        ];
        let points = [self.anchor_a, self.anchor_b, self.axis];
        points.iter().all(|it| it.is_finite()) && numbers.iter().all(|it| it.is_finite())
    }
}

/// A joint as the last step left it. A change since then is a game's or an edit's.
#[derive(Clone)]
pub(in crate::physics) struct Jointed {
    pub(in crate::physics) entity: Entity,
    /// rapier's joint, while it joins two bodies.
    pub(in crate::physics) handle: Option<ImpulseJointHandle>,
    /// The bodies rapier's joint joins, and their entities' scales, which scale its anchors.
    pub(in crate::physics) bodies: [RigidBodyHandle; 2],
    pub(in crate::physics) scales: [Scale; 2],
    /// The component as last taken, finite unless it never was.
    pub(in crate::physics) joint: Joint,
    /// Why the joint joins nothing, as last warned. Set only while it joins nothing.
    pub(in crate::physics) warned: Option<String>,
    /// Whether the component was last found not finite, and so warned of.
    pub(in crate::physics) unfinite: bool,
}

impl Link for Jointed {
    fn entity(&self) -> Entity {
        self.entity
    }
}

/// A joint in a snapshot file, like a body: its entity's ID (none if gone), handles, its entity's
/// scale as an array, and the component and warning as text. The format is the snapshot files'.
#[derive(Serialize, Deserialize)]
pub(in crate::physics) struct SavedJoint {
    entity: Option<u64>,
    handle: Option<ImpulseJointHandle>,
    bodies: [RigidBodyHandle; 2],
    scales: [ScaleArray; 2],
    joint: String,
    warned: Option<String>,
}

/// `joints` as a snapshot file holds them. `id` gives an entity's ID, and `value` a component's
/// text.
pub(in crate::physics) fn save(
    joints: &Links<Jointed>,
    id: impl Fn(Entity) -> Option<u64>,
    value: impl Fn(&dyn Reflect) -> String,
) -> Vec<SavedJoint> {
    let saved = joints.linked.iter().map(|jointed| SavedJoint {
        entity: id(jointed.entity),
        handle: jointed.handle,
        bodies: jointed.bodies,
        scales: jointed.scales.map(|scale| scale.to_array()),
        joint: value(&jointed.joint),
        warned: jointed.warned.clone(),
    });
    saved.collect()
}

/// Joints from a snapshot file, each entity found by `entity` from its ID.
///
/// # Errors
///
/// - `physics.load`, if a joint's handle isn't in `held`, rapier's joints, or is another joint's.
/// - `physics.load`, if an entity has two joints.
/// - A component's text that doesn't read.
pub(in crate::physics) fn load(
    saved: Vec<SavedJoint>,
    held: &ImpulseJointSet,
    world: &World,
    entity: impl Fn(Option<u64>) -> Entity,
) -> Result<Links<Jointed>> {
    let refused = |entity: Entity, what: &str| {
        let id = world.id(entity);
        let who = id.map_or_else(|| "an entity gone".to_owned(), |id| format!("entity {id}"));
        let about = id.map_or_else(About::default, |id| About::default().entity(id.get()));
        Error::new(codes::PHYSICS_LOAD, format!("{who}'s joint {what}")).with_about(about)
    };
    let mut joints = Vec::with_capacity(saved.len());
    let mut handles = HashSet::with_capacity(saved.len());
    for joint in saved {
        let entity = entity(joint.entity);
        if let Some(handle) = joint.handle
            && (!held.contains(handle) || !handles.insert(handle))
        {
            let what = "names no joint of rapier's, or another joint's";
            return Err(refused(entity, what));
        }
        joints.push(Jointed {
            entity,
            handle: joint.handle,
            bodies: joint.bodies,
            scales: joint.scales.map(Scale::from_array),
            joint: world.component_from_text(&joint.joint)?,
            warned: joint.warned,
            unfinite: false,
        });
    }
    Links::new(joints, Vec::new()).map_err(|twice| refused(twice, "is its second"))
}

impl Physics {
    /// Links each joint of `world` in query order, joining nothing yet, for a rebuild: each with
    /// what `warned` last warned of its entity, if it did.
    ///
    /// So the joints stay in query order, which a lockstep joiner's and its host's worlds share,
    /// and their solver order with it. [`join`](Self::join) joins them, and warns only of what
    /// `warned` didn't. Past the rebuild's budget it links no more ([`Rapier::charge`]).
    pub(in crate::physics) fn link_joints(&mut self, world: &World, warned: &Links<Jointed>) {
        for (entity, &joint) in world.query::<(Entity, &Joint)>() {
            if !self.rapier.charge(2 * size_of::<Jointed>()) {
                return;
            }
            let was = warned.get(entity);
            self.joints.push(Jointed {
                entity,
                handle: None,
                bodies: [RigidBodyHandle::invalid(); 2],
                scales: [Scale::ONE; 2],
                joint,
                warned: was.and_then(|it| it.warned.clone()),
                unfinite: was.is_some_and(|it| it.unfinite),
            });
        }
    }

    /// Takes out each joint whose entity has gone or lost its joint component.
    ///
    /// Then, for each entity with one, in query order, it makes the joint or takes in what
    /// changed. Where the joint joins nothing, it takes the joint out and warns once per reason.
    /// A joint that isn't finite keeps the last it took that was, or isn't made until it is, and is
    /// warned of once while it stays so (`physics.not_finite`). Runs after the bodies and
    /// characters are found. A rebuild makes no joint past its budget.
    pub(in crate::physics) fn join(&mut self, world: &World) {
        let joints = &mut self.rapier.impulse_joints;
        self.joints.retain(|jointed| {
            let kept = world.get::<Joint>(jointed.entity).is_some();
            if let (false, Some(handle)) = (kept, jointed.handle) {
                joints.remove(handle, true);
            }
            kept
        });
        for (entity, &now) in world.query::<(Entity, &Joint)>() {
            let finite = now.finite();
            let last = self.joints.get(entity).map(|jointed| jointed.joint);
            let joint = last.filter(|_| !finite).unwrap_or(now);
            let bodies = [joint.body_a, joint.body_b];
            let joined = joined(world, bodies, BODY, |body| self.body_and_scale(body));
            if last.is_none() {
                self.joints.push(Jointed {
                    entity,
                    handle: None,
                    bodies: [RigidBodyHandle::invalid(); 2],
                    scales: [Scale::ONE; 2],
                    joint,
                    warned: None,
                    unfinite: false,
                });
            }
            let jointed = self.joints.get_mut(entity).expect("linked");
            if !finite && !jointed.unfinite {
                let id = world.id(entity).expect("found alive");
                warn!(
                    code = codes::PHYSICS_NOT_FINITE.as_str(),
                    entity = %id,
                    component = NAME,
                    "Entity {id}'s {NAME} isn't finite, holding a NaN or an infinity: its joint \
                     keeps the last it took that was, or isn't made, until it is"
                );
            }
            jointed.unfinite = !finite;
            // Never taken finite: a link made now, or in a rebuild.
            if !joint.finite() {
                continue;
            }
            if jointed.handle.is_none() && !self.rapier.charge(MADE_JOINT) {
                continue;
            }
            let Rapier {
                bodies: rigid,
                colliders,
                impulse_joints: joints,
                ..
            } = &mut self.rapier;
            let [(a, scale_a), (b, scale_b)] = match joined {
                Ok(joined) => joined,
                Err(unjoined) => {
                    if let Some(handle) = jointed.handle.take() {
                        joints.remove(handle, true);
                    }
                    warn_unjoined(world, entity, NAME, unjoined, &mut jointed.warned);
                    jointed.joint = joint;
                    continue;
                }
            };
            let (bodies, scales) = ([a, b], [scale_a, scale_b]);
            // rapier's joint, if it still joins these bodies. A body taken out takes its joints
            // with it, and a body made again is another body.
            let held = jointed.handle.filter(|&handle| {
                let held = joints.get(handle);
                held.is_some_and(|held| [held.body1(), held.body2()] == bodies)
            });
            let collide_anew = match held {
                Some(_) if (jointed.joint, jointed.scales) == (joint, scales) => false,
                Some(handle) => {
                    let held = joints.get_mut(handle, true).expect("held");
                    held.data = joint.generic(scales);
                    joint.bodies_collide != jointed.joint.bodies_collide
                }
                None => {
                    if let Some(handle) = jointed.handle {
                        joints.remove(handle, true);
                    }
                    let made = joints.insert(a, b, joint.generic(scales), true);
                    jointed.handle = Some(made);
                    true
                }
            };
            if collide_anew {
                recollide(rigid, colliders, bodies);
            }
            jointed.bodies = bodies;
            jointed.scales = scales;
            jointed.joint = joint;
            jointed.warned = None;
        }
    }
}

/// Has rapier find the contacts of `bodies`' colliders afresh at the next step.
///
/// Call it when a joint between the bodies is made or starts letting them collide. rapier recycles
/// a touching pair's contacts while the pair barely moves, and skips its joint check. It doesn't
/// recycle them if a collider changed other than by moving. A collider put back where it is has
/// changed that way.
fn recollide(rigid: &RigidBodySet, colliders: &mut ColliderSet, bodies: [RigidBodyHandle; 2]) {
    for body in bodies {
        for &collider in rigid[body].colliders() {
            if let Some(collider) = colliders.get_mut(collider)
                && let Some(&at) = collider.position_wrt_parent()
            {
                collider.set_position_wrt_parent(at);
            }
        }
    }
}

/// Gives `each` the [`lines_between`] of each joint in `world`, with its entity's ID, in query
/// order.
pub(in crate::physics) fn joint_lines(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    each: &mut impl FnMut(Vec3, Vec3, u64),
) {
    for (entity, joint) in world.query::<(Entity, &Joint)>() {
        let id = world.id(entity).expect("found alive").get();
        let bodies = [joint.body_a, joint.body_b];
        let anchors = [in_space(joint.anchor_a), in_space(joint.anchor_b)];
        lines_between(world, drawn_transforms, bodies, anchors, id, each);
    }
}
