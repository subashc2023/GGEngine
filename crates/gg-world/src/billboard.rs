//! Billboards: sprites, circles and text that turn to face the view, standing on their origin, as
//! an isometric game's units stand on its ground.

use gg_core::math::{Mat4, Quat, Vec2, Vec3};

use crate::Component;

/// Draws an entity's sprite, circle or text turned to face the view, with its `pivot` on the
/// entity's origin.
///
/// A camera tilted over a 2D world's ground (an isometric view) sees flat sprites lying on the
/// ground. A billboard stands up instead. It draws as the view's own plane, so its pixels show
/// as drawn, and it sorts by its origin's depth: a unit behind another draws first.
///
/// - **Turning.** The view's rotation replaces the entity's own. Its scale stays: a negative X
///   scale still mirrors it.
/// - **Pivot.** The point of its square that stands on the origin, from (-0.5, -0.5) at its
///   bottom left to (0.5, 0.5) at its top right. (0, -0.5), its bottom middle, stands it on its
///   feet. The default, its center, draws a straight-down 2D view's sprite as without one.
/// - Only drawing turns it. Transforms, physics, hashes and snapshots are as without it. Picks
///   find it where it draws. Overlays (colliders, bounds) draw where it is.
/// - A tile map, mesh or emitter ignores it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct Billboard {
    /// The point of its square on the entity's origin, from -0.5 to 0.5 across then up.
    pub pivot: Vec2,
}

impl Billboard {
    /// `matrix` turned by `view`, the rotation the view sees from, with the pivot on its origin.
    ///
    /// The matrix keeps its translation and its axes' lengths. A mirroring matrix (its
    /// determinant below 0) mirrors along X.
    #[doc(hidden)]
    pub fn turn(&self, matrix: Mat4, view: Quat) -> Mat4 {
        let mut scale = Vec3::new(
            matrix.x_axis.truncate().length(),
            matrix.y_axis.truncate().length(),
            matrix.z_axis.truncate().length(),
        );
        if matrix.determinant() < 0.0 {
            scale.x = -scale.x;
        }
        let at = matrix.w_axis.truncate();
        Mat4::from_scale_rotation_translation(scale, view, at)
            * Mat4::from_translation(-self.pivot.extend(0.0))
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_3;

    use gg_core::math::{Vec3, Vec4};

    use super::*;

    /// A billboard faces the view whatever its own rotation, stands its pivot on its origin, and
    /// keeps its size and mirroring.
    #[test]
    fn a_billboard_faces_the_view_on_its_pivot() {
        let view = Quat::from_rotation_z(0.75) * Quat::from_rotation_x(FRAC_PI_3);
        let own = Quat::from_rotation_y(1.0);
        let matrix = Mat4::from_scale_rotation_translation(
            Vec3::new(-2.0, 3.0, 1.0),
            own,
            Vec3::new(4.0, 5.0, 6.0),
        );
        let feet = Billboard {
            pivot: Vec2::new(0.0, -0.5),
        };
        let turned = feet.turn(matrix, view);
        // Its bottom middle is on the origin.
        let bottom = turned * Vec4::new(0.0, -0.5, 0.0, 1.0);
        assert!(
            bottom
                .truncate()
                .abs_diff_eq(Vec3::new(4.0, 5.0, 6.0), 1e-5)
        );
        // Its face points back at the view, and its sides run along the view's, mirrored.
        let face = turned.z_axis.truncate().normalize();
        assert!(face.abs_diff_eq(view * Vec3::Z, 1e-5), "{face}");
        let across = turned.x_axis.truncate();
        assert!(across.abs_diff_eq(view * Vec3::X * -2.0, 1e-5), "{across}");
        let up = turned.y_axis.truncate();
        assert!(up.abs_diff_eq(view * Vec3::Y * 3.0, 1e-5), "{up}");
        // Seen straight down, a centered billboard draws as the plain matrix of its scale.
        let plain = Mat4::from_scale(Vec3::new(2.0, 3.0, 1.0));
        assert_eq!(Billboard::default().turn(plain, Quat::IDENTITY), plain);
    }
}
