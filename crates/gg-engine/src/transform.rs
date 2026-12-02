//! Where entities are in the world.

use gg_core::math::{DAffine3, DVec3, Mat3, Mat4, Quat, Vec2, Vec3};

use crate::Component;

/// Where an entity is, how it's turned and how big it is: translation, rotation and scale.
///
/// They are in its [`Parent`](crate::Parent)'s space, or the world's without one, like glTF's
/// nodes. [`matrix`](Self::matrix) applies scale, then rotation, then translation.
///
/// Translation is `f64`, so an entity 1,000 km from the origin is as precise as one at it (about a
/// tenth of a nanometer). Rotation and scale are `f32`. A child is placed in the world by its own
/// transform, then by each ancestor's in turn.
///
/// Draw order is in [`Context::world`](crate::Context::world): opaque meshes, then the rest back to
/// front by world z. Ties go in entity-ID order, so overlapping entities keep their order as others
/// come and go. Frames draw each entity between where a tick found it and where the tick left it. A
/// tick that makes an entity jump, like a teleport, calls
/// [`World::reset_interpolation`](crate::World::reset_interpolation) for it.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Transform {
    /// Where its origin is, from its parent's origin, or the world's.
    pub translation: DVec3,
    /// As a unit quaternion.
    pub rotation: Quat,
    /// How big it is along each of its own axes, as a multiple of its own size.
    #[reflect(default = Vec3::ONE)]
    pub scale: Vec3,
}

impl Transform {
    /// At the origin, unturned, at its own size.
    pub const IDENTITY: Self = Self {
        translation: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// At `translation`, unturned, at its own size.
    pub const fn from_translation(translation: DVec3) -> Self {
        Self {
            translation,
            ..Self::IDENTITY
        }
    }

    /// At `(x, y, z)`, unturned, at its own size.
    pub const fn from_xyz(x: f64, y: f64, z: f64) -> Self {
        Self::from_translation(DVec3::new(x, y, z))
    }

    /// At `(x, y)` on the 2D plane, z 0, unturned, at its own size.
    pub const fn from_xy(x: f64, y: f64) -> Self {
        Self::from_xyz(x, y, 0.0)
    }

    /// This transform turned by `rotation` in place of its own.
    #[must_use]
    pub const fn with_rotation(self, rotation: Quat) -> Self {
        Self { rotation, ..self }
    }

    /// This transform at `scale` in place of its own.
    #[must_use]
    pub const fn with_scale(self, scale: Vec3) -> Self {
        Self { scale, ..self }
    }

    /// Where it is on the 2D plane: its translation's x and y, in `f32`, as sprites are drawn.
    pub fn xy(&self) -> Vec2 {
        self.translation.truncate().as_vec2()
    }

    /// Which way it faces: its -Z, turned by its rotation, as a unit vector.
    ///
    /// A [`Camera`](crate::Camera) looks this way.
    pub fn forward(&self) -> Vec3 {
        self.rotation * Vec3::NEG_Z
    }

    /// Its right: its +X, turned by its rotation.
    pub fn right(&self) -> Vec3 {
        self.rotation * Vec3::X
    }

    /// Its up: its +Y, turned by its rotation.
    pub fn up(&self) -> Vec3 {
        self.rotation * Vec3::Y
    }

    /// This transform turned so it faces `target`, with its up as near `up` as facing allows.
    ///
    /// `target` is in the same space as its translation. It keeps its rotation if `target` is
    /// where it is. Facing along `up` itself, it takes any up square to the facing.
    #[must_use]
    pub fn looking_at(self, target: DVec3, up: Vec3) -> Self {
        let forward = (target - self.translation).as_vec3().normalize_or_zero();
        if forward == Vec3::ZERO {
            return self;
        }
        let right = forward.cross(up).normalize_or_zero();
        let right = match right == Vec3::ZERO {
            true => forward.any_orthonormal_vector(),
            false => right,
        };
        let up = right.cross(forward);
        let rotation = Quat::from_mat3(&Mat3::from_cols(right, up, -forward)).normalize();
        self.with_rotation(rotation)
    }

    /// The matrix from the entity's space to its parent's (the world's without one), in `f64`.
    pub fn matrix(&self) -> DAffine3 {
        DAffine3::from_scale_rotation_translation(
            self.scale.as_dvec3(),
            self.rotation.as_dquat(),
            self.translation,
        )
    }

    /// [`matrix`](Self::matrix) in `f32`, with its translation relative to `origin`, as frames
    /// draw.
    pub(crate) fn matrix_from(&self, origin: DVec3) -> Mat4 {
        let translation = (self.translation - origin).as_vec3();
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, translation)
    }
}

/// A world `matrix` in `f32`, relative to `origin`, as frames draw.
pub(crate) fn from_origin(matrix: DAffine3, origin: DVec3) -> Mat4 {
    let mut relative = matrix;
    relative.translation -= origin;
    Mat4::from(relative.as_affine3a())
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Vec3, b: Vec3) -> bool {
        a.abs_diff_eq(b, 1e-6)
    }

    /// The constructors set what they name and keep the rest of the identity.
    #[test]
    fn constructors_set_what_they_name() {
        let at = Transform::from_xyz(1.0, 2.0, 3.0);
        assert_eq!(at.translation, DVec3::new(1.0, 2.0, 3.0));
        assert_eq!((at.rotation, at.scale), (Quat::IDENTITY, Vec3::ONE));
        let flat = Transform::from_xy(4.5, -1.0).with_scale(Vec3::splat(2.0));
        assert_eq!(flat.translation, DVec3::new(4.5, -1.0, 0.0));
        assert_eq!(flat.scale, Vec3::splat(2.0));
        assert_eq!(flat.xy(), Vec2::new(4.5, -1.0));
        let turned = Transform::IDENTITY.with_rotation(Quat::from_rotation_y(1.0));
        assert_eq!(turned.rotation, Quat::from_rotation_y(1.0));
    }

    /// An unturned transform faces -Z with +X right and +Y up, and its axes turn with it.
    #[test]
    fn axes_turn_with_the_rotation() {
        let still = Transform::IDENTITY;
        assert_eq!(still.forward(), Vec3::NEG_Z);
        assert_eq!(still.right(), Vec3::X);
        assert_eq!(still.up(), Vec3::Y);
        let left = still.with_rotation(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2));
        assert!(near(left.forward(), Vec3::NEG_X), "{}", left.forward());
        assert!(near(left.right(), Vec3::NEG_Z), "{}", left.right());
    }

    /// `looking_at` faces the target with up kept, keeps its rotation at the target, and finds an
    /// up when facing straight along the one given.
    #[test]
    fn looking_at_faces_the_target() {
        let eye = Transform::from_xyz(0.0, 0.0, 5.0);
        let at = eye.looking_at(DVec3::new(5.0, 0.0, 5.0), Vec3::Y);
        assert!(near(at.forward(), Vec3::X), "{}", at.forward());
        assert!(near(at.up(), Vec3::Y), "{}", at.up());
        assert_eq!(at.translation, eye.translation);
        let down = eye.looking_at(DVec3::new(0.0, -3.0, 5.0), Vec3::Y);
        assert!(near(down.forward(), Vec3::NEG_Y), "{}", down.forward());
        assert!(
            down.up().dot(Vec3::NEG_Y).abs() < 1e-6,
            "its up is square to its facing"
        );
        let turned = eye.with_rotation(Quat::from_rotation_x(0.5));
        assert_eq!(turned.looking_at(eye.translation, Vec3::Y), turned);
    }
}
