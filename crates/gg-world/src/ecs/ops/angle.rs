//! One of a rotation's Euler angles as a set changed it, for the set's undo.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use gg_core::math::{EulerRot, Quat};

/// One of a rotation's ZYX Euler angles as a set changed it.
///
/// The set's inverse puts back the whole rotation it replaced. This is for where something has
/// turned the entity since, as a tick does: then only the angle goes back, and that turn stays.
#[derive(Clone, Copy)]
pub(super) struct Angle {
    /// 0 for X, 1 for Y, 2 for Z.
    pub(super) axis: u8,
    pub(super) was: f32,
    pub(super) to: f32,
    /// The rotation the set left.
    pub(super) left: Quat,
}

impl Angle {
    /// What undoes the set of a rotation that was `before` and is `now`.
    pub(super) fn back(&self, now: Quat, before: Quat) -> Quat {
        if now == self.left || !now.is_normalized() {
            return before;
        }
        let axis = usize::from(self.axis);
        let [near, far] = triples(now);
        if near[1].abs() > FRAC_PI_2 - 1e-3 {
            // X and Z are one angle there. So the turn since goes on as one about the parent's axes.
            return (now * self.left.inverse() * before).normalize();
        }
        // The triple that goes on from the one the set left. The other's angle would leave the
        // entity turned round.
        let [mut left, other] = triples(self.left);
        if apart(other[axis], self.to) < apart(left[axis], self.to) {
            left = other;
        }
        let off = |angles: &[f32; 3]| (0..3).map(|at| apart(angles[at], left[at])).sum::<f32>();
        let mut angles = if off(&far) < off(&near) { far } else { near };
        angles[axis] = self.was;
        let [x, y, z] = angles;
        Quat::from_euler(EulerRot::ZYX, z, y, x).normalize()
    }

    /// What redoes the set, once undoing it left the rotation `left`.
    pub(super) fn reversed(self, left: Quat) -> Self {
        Self {
            was: self.to,
            to: self.was,
            left,
            ..self
        }
    }

    /// Takes in `later`, the next set of the same angle.
    pub(super) fn join(&mut self, later: &Self) {
        // Past a quarter turn, the angle `later` found is of the other triple, and so is what it set.
        let other = |angle| {
            if self.axis == 1 {
                PI - angle
            } else {
                angle + PI
            }
        };
        if apart(later.was, other(self.to)) < apart(later.was, self.to) {
            self.was = other(self.was);
        }
        (self.to, self.left) = (later.to, later.left);
    }
}

/// The two triples of angles that give `rotation`, each X first.
///
/// The first is the one reads give, with Y within a quarter turn.
fn triples(rotation: Quat) -> [[f32; 3]; 2] {
    let (z, y, x) = rotation.to_euler(EulerRot::ZYX);
    [[x, y, z], [x + PI, PI - y, z + PI]]
}

/// How far one angle is from another, at most half a turn.
fn apart(a: f32, b: f32) -> f32 {
    let off = (a - b).rem_euclid(TAU);
    off.min(TAU - off)
}
