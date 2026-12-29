//! One of a rotation's angles as a set changed it, for the set's undo.

use std::f32::consts::FRAC_PI_2;

use gg_core::math::{Quat, angle_apart, angles_near, angles_of, from_angles, other_angles};

/// One of a rotation's angles ([`angles_of`]) as a set changed it.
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
        if (angles_of(now)[1].abs() - FRAC_PI_2).abs() < 1e-3 {
            // X and Z are one angle there. So the turn since goes on as one about the parent's axes.
            return (now * self.left.inverse() * before).normalize();
        }
        // The angles that go on from those the set left. The angle of the others would leave the
        // entity turned round.
        let mut left = angles_of(self.left);
        let other = other_angles(left);
        if angle_apart(other[axis], self.to) < angle_apart(left[axis], self.to) {
            left = other;
        }
        let mut angles = angles_near(now, left);
        angles[axis] = self.was;
        from_angles(angles)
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
        // `later` may have read the rotation as its other angles, and set one of those.
        let axis = usize::from(self.axis);
        let other = |angle| other_angles([angle; 3])[axis];
        if angle_apart(later.was, other(self.to)) < angle_apart(later.was, self.to) {
            self.was = other(self.was);
        }
        (self.to, self.left) = (later.to, later.left);
    }
}
