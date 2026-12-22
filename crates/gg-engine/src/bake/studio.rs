//! The light a bake paints sprites with, as a sky that paths traced through the models find.
//!
//! Every light is part of the sky, the key and rim as broad glows, so all of them light softly:
//! shadows blur with distance, as a large lamp's do, and metal shows the lamps' round shapes.

use std::f32::consts::{PI, TAU};

use gg_core::math::libm::{cosf, powf, sinf};
use gg_core::math::{Vec3, to_half};

/// The light painted into sprites' colors. Each light is linear RGB; at 1, it alone shows white
/// facing it as white.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Studio {
    /// How much of the light the colors take: 0 for flat base colors, 1 for the models as lit.
    pub amount: f32,
    /// Toward the key light, in the view's axes: x right, y up, z toward the viewer.
    pub toward: Vec3,
    pub key: Vec3,
    /// From all around, above and below the world's level. Between them the light blends.
    pub above: Vec3,
    pub below: Vec3,
    /// From behind, on the side away from the key.
    pub rim: Vec3,
}

/// The sky's image, in texels: its lights are broad, so few hold them.
pub(super) const SKY: [u32; 2] = [128, 64];

/// How tight the key's and the rim's glows are: the power of the cosine from their middles. The
/// key is half as bright 17° out, the rim 21°.
const KEY: f32 = 16.0;
const RIM: f32 = 10.0;

impl Studio {
    /// Whether every number is finite, no light is negative and the amount is 0 to 1.
    pub(super) fn is_sound(&self) -> bool {
        let lights = [self.key, self.above, self.below, self.rim];
        (0.0..=1.0).contains(&self.amount)
            && self.toward.is_finite()
            && self.toward.length() > 1e-3
            && (lights.iter()).all(|light| light.is_finite() && light.min_element() >= 0.0)
    }

    /// The sky's texels, as [`Texels::Hdr`](gg_renderer::Texels::Hdr) takes them, seen from a view
    /// whose axes see the world's up as `up`.
    pub(super) fn sky(&self, up: Vec3) -> Vec<u8> {
        let mut texels = Vec::with_capacity(SKY[0] as usize * SKY[1] as usize * 8);
        for y in 0..SKY[1] {
            let down = (y as f32 + 0.5) / SKY[1] as f32 * PI;
            for x in 0..SKY[0] {
                // As `SkyImage` maps it: the middle column toward +X, three quarters toward +Z.
                let round = ((x as f32 + 0.5) / SKY[0] as f32 - 0.5) * TAU;
                let direction = Vec3::new(
                    sinf(down) * cosf(round),
                    cosf(down),
                    sinf(down) * sinf(round),
                );
                for channel in self.light(direction, up).extend(1.0).to_array() {
                    texels.extend(to_half(channel).to_ne_bytes());
                }
            }
        }
        texels
    }

    /// The light from `direction`, a unit vector.
    fn light(&self, direction: Vec3, up: Vec3) -> Vec3 {
        let level = 0.5 + 0.5 * direction.dot(up);
        let toward = self.toward.normalize();
        let behind = Vec3::new(-toward.x, 0.35 + 0.5 * toward.y.abs(), -0.85).normalize();
        // A glow of the cosine's power n sheds 2π / (n + 2) of its middle on a surface facing it,
        // which white shows as 2 / (n + 2).
        let glow = |middle: Vec3, power: f32| {
            powf(direction.dot(middle).max(0.0), power) * (power + 2.0) / 2.0
        };
        self.below.lerp(self.above, level)
            + self.key * glow(toward, KEY)
            + self.rim * glow(behind, RIM)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key alone shows white facing it as white: its light over the hemisphere, by the cosine,
    /// comes to π.
    #[test]
    fn a_key_of_one_lights_white_to_white() {
        let studio = Studio {
            amount: 1.0,
            toward: Vec3::new(-0.48, 0.7, 0.53).normalize(),
            key: Vec3::ONE,
            above: Vec3::ZERO,
            below: Vec3::ZERO,
            rim: Vec3::ZERO,
        };
        let (rows, columns) = (400, 800);
        let mut sum = 0.0;
        for y in 0..rows {
            let down = (y as f32 + 0.5) / rows as f32 * PI;
            for x in 0..columns {
                let round = (x as f32 + 0.5) / columns as f32 * TAU;
                let direction = Vec3::new(
                    sinf(down) * cosf(round),
                    cosf(down),
                    sinf(down) * sinf(round),
                );
                let area = sinf(down) * (PI / rows as f32) * (TAU / columns as f32);
                sum += studio.light(direction, Vec3::Y).x
                    * direction.dot(studio.toward).max(0.0)
                    * area;
            }
        }
        assert!((sum / PI - 1.0).abs() < 0.01, "{}", sum / PI);
    }
}
