//! The fog's cover: what hides the sky from the air in the fog's volume, drawn straight down round
//! the eye each frame.

use std::mem::offset_of;

use bytemuck::NoUninit;
use gg_core::math::{DVec3, Mat4, Vec2, Vec3, Vec4};

/// Texels across and down the fog's cover.
const SIZE: u32 = 1024;

/// How far round a point the fog looks for what hides the sky from it, in world units: `MARCH` in
/// `shaders/fog_volume.slang`.
const MARCH: f32 = 16.0;

/// What covers the fog in its volume: the height of the highest opaque surface over each texel of
/// a square round the eye, drawn straight down.
///
/// The square reaches the volume's reach and [`MARCH`] more each side of the eye, and a texel more
/// for its center's snap. Depth runs from 0 at the eye's height less the reach to 1 at its height
/// plus the reach; what's higher draws at 1. Its center is on whole texels of the world, so texels
/// stay put as the eye and the origin move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cover {
    /// Its center in the frame's space, X and Z on the world's texels.
    center: Vec3,
    /// Half its side, and the volume's reach: half its height.
    half: f32,
    reach: f32,
}

impl Cover {
    /// The cover of a volume reaching `reach`, positive and finite, from `eye`, in the frame's
    /// space of a frame whose origin is `origin`.
    pub(crate) fn fit(eye: DVec3, origin: DVec3, reach: f32) -> Self {
        // In f64, so the world's texels stay put at any distance from the world's origin.
        let texel = 2.0 * f64::from(reach + MARCH) / f64::from(SIZE - 2);
        let world = origin + eye;
        let [x, z] = [world.x, world.z].map(|at| (at / texel).round() * texel);
        Self {
            center: DVec3::new(x - origin.x, eye.y, z - origin.z).as_vec3(),
            half: (texel * f64::from(SIZE / 2)) as f32,
            reach,
        }
    }

    /// The world-to-clip matrix it's drawn with: orthographic, looking down -Y.
    ///
    /// Clip X follows world X and clip Y world Z, so its texels run as [`CoverData`] says. As a
    /// cascade's of a light straight above, which this is, it mirrors.
    pub(crate) fn clip_from_world(&self) -> Mat4 {
        let (center, across, deep) = (self.center, 1.0 / self.half, 0.5 / self.reach);
        Mat4::from_cols(
            Vec4::new(across, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, deep, 0.0),
            Vec4::new(0.0, across, 0.0, 0.0),
            Vec4::new(
                -center.x * across,
                -center.z * across,
                0.5 - center.y * deep,
                1.0,
            ),
        )
    }

    /// Its texels across and down.
    pub(crate) fn size(&self) -> [u32; 2] {
        [SIZE; 2]
    }

    /// Its GPU form, with its depth at texture slot `texture`.
    pub(super) fn data(&self, texture: u32) -> CoverData {
        CoverData {
            corner: Vec2::new(self.center.x, self.center.z) - self.half,
            per_unit: SIZE as f32 / (2.0 * self.half),
            bottom: self.center.y - self.reach,
            rise: 2.0 * self.reach,
            size: SIZE,
            texture,
            unused: 0,
        }
    }
}

/// `Cover` in `shaders/fog_volume.slang`, field for field. The default hides no sky.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(super) struct CoverData {
    /// The frame's X and Z of its first texel's corner, and its texels per world unit. Texel
    /// `[i, j]` spans X from `corner.x + i / per_unit`, and Z likewise by `j`.
    corner: Vec2,
    per_unit: f32,
    /// The height at depth 0, and what a depth of 1 adds.
    bottom: f32,
    rise: f32,
    /// Its texels across and down.
    size: u32,
    /// Its depth's texture slot; 0 for none.
    texture: u32,
    unused: u32,
}

const _: () = {
    assert!(offset_of!(CoverData, corner) == 0);
    assert!(offset_of!(CoverData, per_unit) == 8);
    assert!(offset_of!(CoverData, bottom) == 12);
    assert!(offset_of!(CoverData, rise) == 16);
    assert!(offset_of!(CoverData, size) == 20);
    assert!(offset_of!(CoverData, texture) == 24);
    assert!(offset_of!(CoverData, unused) == 28);
    assert!(size_of::<CoverData>() == 32);
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Every point the volume lights, and every place its march looks, lies inside, for eyes near
    /// and far from the world's origin. The texels stay on the world's, whatever the origin. The
    /// matrix and the GPU form agree on each point's texel, and depth spans the reach's heights.
    #[test]
    fn a_cover_holds_its_volume_and_stays_on_the_worlds_texels() {
        // The far scene's of `a_far_scene_draws_as_at_the_origin_through_its_origins_move`.
        let far = DVec3::new(1.0e6 + 0.3, 1025.0, -1.0e6 + 3.3);
        let first = DVec3::new(1_000_448.0, 1024.0, -1_000_448.0);
        let moved = first + DVec3::new(1024.0, 0.0, 0.0);
        let near = DVec3::new(3.3, -2.0, 7.9);
        let cases = [
            (near, DVec3::ZERO),
            (near, DVec3::new(-7.0, 0.0, 2.5)),
            (far, first),
            (far, moved),
        ];
        for reach in [10.0, 64.0, 500.0] {
            let mut corners = Vec::new();
            for (world, origin) in cases {
                let eye = world - origin;
                let cover = Cover::fit(eye, origin, reach);
                let data = cover.data(1);
                let clip = cover.clip_from_world();
                // In f64, as a million units from the world's origin need.
                let texel = 2.0 * f64::from(reach + MARCH) / f64::from(SIZE - 2);
                assert!((texel * f64::from(data.per_unit) - 1.0).abs() < 1e-6);
                // The world's X and Z of its center are whole texels, within the frame's rounding.
                let center = origin + cover.center.as_dvec3();
                for at in [center.x, center.z] {
                    let off = (at - (at / texel).round() * texel).abs();
                    assert!(
                        off < 1e-3,
                        "{world} from {origin}: the center is {off} off a texel"
                    );
                }
                corners.push(DVec3::new(
                    origin.x + f64::from(data.corner.x),
                    0.0,
                    origin.z + f64::from(data.corner.y),
                ));
                let reaches = reach + MARCH;
                let eye = eye.as_vec3();
                for (x, z, y) in [
                    (-reaches, -reaches, -reach),
                    (reaches, -reaches, reach),
                    (-reaches, reaches, 0.0),
                    (reaches, reaches, -reach),
                    (0.0, 0.0, 0.0),
                ] {
                    let point = eye + Vec3::new(x, y, z);
                    let at = (Vec2::new(point.x, point.z) - data.corner) * data.per_unit;
                    assert!(
                        at.cmpge(Vec2::ZERO).all() && at.cmplt(Vec2::splat(SIZE as f32)).all(),
                        "{world} from {origin}, reach {reach}: {point} is at texel {at}"
                    );
                    let depth = clip.project_point3(point).z;
                    let height = data.bottom + depth * data.rise;
                    assert!(
                        (-1e-4..=1.0 + 1e-4).contains(&depth) && (height - point.y).abs() < 1e-3,
                        "{world} from {origin}, reach {reach}: {point} is at depth {depth}"
                    );
                }
                assert!((clip.project_point3(eye + Vec3::Y * reach).z - 1.0).abs() < 1e-5);
                assert!(clip.project_point3(eye - Vec3::Y * reach).z.abs() < 1e-5);
                // A texel's middle, by the matrix's pixels and by the GPU form's texels.
                for texel in [[0, 0], [1023, 5], [511, 512], [700, 1023]] {
                    let [i, j] = texel.map(|side| side as f32 + 0.5);
                    let middle = data.corner + Vec2::new(i, j) / data.per_unit;
                    let point = Vec3::new(middle.x, eye.y, middle.y);
                    let pixel = (clip.project_point3(point).truncate() * 0.5 + 0.5) * SIZE as f32;
                    let pixel = pixel.floor().as_uvec2().to_array();
                    assert_eq!(pixel, texel, "{world} from {origin}, reach {reach}");
                }
            }
            // One world eye from two origins: one corner, to within the frame's rounding.
            for pair in [&corners[0..2], &corners[2..4]] {
                let apart = (pair[0] - pair[1]).length();
                assert!(apart < 1e-3, "reach {reach}: corners {apart} apart");
            }
        }
    }
}
