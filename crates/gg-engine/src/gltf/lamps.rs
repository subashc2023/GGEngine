//! Lamps' sizes: how far the bulb round each of a model's lights reaches.
//!
//! glTF's lights are points, which artists put inside their lamps' bulbs. Nothing within a light's
//! [`radius`](crate::Light::radius) shades it, so each point or spot light that glowing surfaces shut
//! in takes the radius that holds them:
//!
//! 1. [`WAYS`] rays leave the light, spread evenly. Each meets the first triangle within [`REACH`],
//!    of any part no skin moves, from either side and whatever its material.
//! 2. The bulb is the nearest glowing surfaces they meet, up to the first gap past which the next is
//!    over half as far again. A surface glows if its emissive factor is above 0 or it's unlit. So a
//!    glowing shade round the bulb isn't part of it.
//! 3. The bulb shuts the light in where over half the rays first meet it, and it ends within
//!    [`WIDEST`]. Anything flat or convex that a light stands outside of, as a sign, takes up less
//!    than half its ways. Walls of a material that glows can take up more, near a room's edge or
//!    corner, but they run on past [`WIDEST`]. So neither gives a radius.
//! 4. The radius holds 19 in 20 of the bulb's meetings, and a tenth over, which holds a bulb's tip
//!    but not the neck it's fed through. It's [`LEAST`] at least, for a light within a thin panel.
//!
//! So a shade, a lantern's frame and its glass round a bulb still shade the light, by their own
//! materials. It's as the model stands in its file, before its clips move it. A light that no glowing
//! surface shuts in keeps a radius of 0.

use std::f32::consts::PI;

use gg_core::math::{DAffine3, DVec3, Vec3, libm};

use super::{Part, Primitive};
use crate::LightKind;

/// How many rays leave each light.
const WAYS: usize = 512;

/// The farthest a light's own bulb goes from it, in the model's units, glTF's meters.
const WIDEST: f32 = 0.5;

/// How far rays go: as far as shows that a bulb of [`WIDEST`] ends there.
const REACH: f32 = WIDEST * GAP;

/// The least radius given: a lamp's in a panel that's a fraction of a millimeter thick.
const LEAST: f32 = 0.005;

/// How many times as far as the one before the next meeting is, past the bulb.
const GAP: f32 = 1.5;

/// A light, and what its rays have met so far.
struct Lamp {
    part: usize,
    /// Where it is in the model.
    at: DVec3,
    /// How far each ray went, [`REACH`] where it met nothing, and whether what it met glows.
    met: Vec<(f32, bool)>,
}

/// Gives each point or spot light of `parts` the radius of its own bulb, as the module says.
pub(super) fn size(parts: &mut [Part], primitives: &[Primitive]) {
    let shines = |part: &Part| {
        (part.light.as_ref()).is_some_and(|light| light.kind != LightKind::Directional)
    };
    if !parts.iter().any(shines) || !primitives.iter().any(Primitive::glows) {
        return;
    }
    let _zone = gg_core::zone!();
    let mut placed: Vec<DAffine3> = Vec::with_capacity(parts.len());
    for part in parts.iter() {
        let own = part.transform.matrix();
        placed.push(part.parent.map_or(own, |parent| placed[parent] * own));
    }
    let boxes: Vec<[Vec3; 2]> = primitives.iter().map(bounds).collect();
    let drawn: Vec<(usize, usize)> = (parts.iter().enumerate())
        .filter(|(_, part)| part.skin.is_none())
        .filter_map(|(i, part)| Some((i, part.primitive?)))
        .collect();
    let near = |&(part, primitive): &(usize, usize), at: DVec3| {
        away(placed[part], boxes[primitive], at) < REACH
    };
    // Most lights of most models have nothing that glows about them.
    let mut lamps: Vec<Lamp> = (parts.iter().enumerate())
        .filter(|(_, part)| shines(part))
        .map(|(part, _)| (part, placed[part].translation))
        .filter(|&(_, at)| (drawn.iter()).any(|draw| primitives[draw.1].glows() && near(draw, at)))
        .map(|(part, at)| Lamp {
            part,
            at,
            met: vec![(REACH, false); WAYS],
        })
        .collect();
    if lamps.is_empty() {
        return;
    }
    let ways = ways();
    for draw in &drawn {
        for lamp in lamps.iter_mut().filter(|lamp| near(draw, lamp.at)) {
            lamp.meet(&ways, placed[draw.0], &primitives[draw.1]);
        }
    }
    for lamp in lamps {
        if let Some(light) = &mut parts[lamp.part].light {
            light.radius = lamp.radius();
        }
    }
}

impl Lamp {
    /// Meets the triangles of `primitive`, placed by `placed`.
    fn meet(&mut self, ways: &[Vec3], placed: DAffine3, primitive: &Primitive) {
        let glows = primitive.glows();
        // From the light, where an `f32` holds.
        let from_light = DAffine3 {
            translation: placed.translation - self.at,
            ..placed
        }
        .as_affine3a();
        // The box about [`REACH`] round the light, in the primitive's own space, which culls most of a
        // large mesh's triangles before they're placed.
        let own = from_light.inverse();
        let turned = own.matrix3.transpose();
        let half = Vec3::new(
            turned.x_axis.length(),
            turned.y_axis.length(),
            turned.z_axis.length(),
        ) * REACH;
        let [low, high] = [-half, half].map(|corner| Vec3::from(own.translation) + corner);
        for corners in primitive.indices.as_chunks::<3>().0 {
            let [a, b, c] = corners.map(|i| Vec3::from_array(primitive.positions[i as usize]));
            // A flattened part's box is a NaN's, past nothing.
            if (a.min(b).min(c).cmpgt(high) | a.max(b).max(c).cmplt(low)).any() {
                continue;
            }
            let [a, b, c] = [a, b, c].map(|corner| from_light.transform_point3(corner));
            let past = (a.min(b).min(c)).max(-a.max(b).max(c)).max(Vec3::ZERO);
            if past.length_squared() >= REACH * REACH {
                continue;
            }
            // Thrice the volume a way's ray cuts off with each edge, all of one sign inside.
            let (bc, ca, ab) = (b.cross(c), c.cross(a), a.cross(b));
            let height = a.dot(bc);
            for i in toward(ways.len(), [a, b, c]) {
                let way = ways[i];
                let (u, v, w) = (bc.dot(way), ca.dot(way), ab.dot(way));
                let inside =
                    (u >= 0.0 && v >= 0.0 && w >= 0.0) || (u <= 0.0 && v <= 0.0 && w <= 0.0);
                let distance = height / (u + v + w);
                // Not where the light is in the triangle's own plane, 0 away along every ray, nor
                // where the ray runs along it, which is a NaN or infinite.
                if inside && distance > 0.0 && distance < self.met[i].0 {
                    self.met[i] = (distance, glows);
                }
            }
        }
    }

    /// The radius of what glows round it, 0 where that doesn't shut it in.
    fn radius(&self) -> f32 {
        let mut glowing: Vec<f32> = (self.met.iter())
            .filter(|(_, glows)| *glows)
            .map(|&(distance, _)| distance)
            .collect();
        glowing.sort_unstable_by(f32::total_cmp);
        let gap = (glowing.windows(2)).position(|pair| pair[1] > (pair[0] * GAP).max(LEAST));
        let bulb = &glowing[..gap.map_or(glowing.len(), |last| last + 1)];
        let ends = bulb.last().is_some_and(|&last| last <= WIDEST);
        if !ends || bulb.len() * 2 <= self.met.len() {
            return 0.0;
        }
        (bulb[bulb.len() * 19 / 20] * 1.1).max(LEAST)
    }
}

impl Primitive {
    /// Whether it gives off light, by its material's factors alone: its maps aren't read.
    fn glows(&self) -> bool {
        self.material.unlit || self.material.emissive.iter().any(|&channel| channel > 0.0)
    }
}

/// `primitive`'s box: its least and most corners.
fn bounds(primitive: &Primitive) -> [Vec3; 2] {
    let nothing = [Vec3::INFINITY, Vec3::NEG_INFINITY];
    (primitive.positions.iter()).fold(nothing, |[low, high], &position| {
        let position = Vec3::from_array(position);
        [low.min(position), high.max(position)]
    })
}

/// At least how far `at` is from a box of corners `low` and `high`, placed by `placed`: infinite from
/// an empty one.
fn away(placed: DAffine3, [low, high]: [Vec3; 2], at: DVec3) -> f32 {
    if low.cmpgt(high).any() {
        return f32::INFINITY;
    }
    let half = ((high - low) * 0.5).as_dvec3();
    let middle = placed.transform_point3(((low + high) * 0.5).as_dvec3());
    let m = placed.matrix3;
    let half = m.x_axis.abs() * half.x + m.y_axis.abs() * half.y + m.z_axis.abs() * half.z;
    ((at - middle).abs() - half).max(DVec3::ZERO).length() as f32
}

/// [`WAYS`] unit vectors spread evenly over the sphere, along a spiral down Z: the `i`th's Z is
/// 1 - (2i + 1) / [`WAYS`], which [`toward`] counts on.
fn ways() -> Vec<Vec3> {
    // Each turns by the golden angle from the one before.
    let turn = PI * (3.0 - 5.0_f32.sqrt());
    (0..WAYS)
        .map(|i| {
            let z = 1.0 - (2 * i + 1) as f32 / WAYS as f32;
            let r = (1.0 - z * z).sqrt();
            let angle = i as f32 * turn;
            Vec3::new(r * libm::cosf(angle), r * libm::sinf(angle), z)
        })
        .collect()
}

/// Those of `count` [`ways`] that may meet the triangle of `corners`: those whose Z is within the
/// cone about it.
fn toward(count: usize, corners: [Vec3; 3]) -> std::ops::Range<usize> {
    let [a, b, c] = corners.map(Vec3::normalize_or_zero);
    let axis = (a + b + c).normalize_or_zero();
    let cos = axis.dot(a).min(axis.dot(b)).min(axis.dot(c));
    // A cone of under a quarter turn round its axis holds the arcs between its corners too.
    if cos < 0.1 {
        return 0..count;
    }
    let sin = (1.0 - cos * cos).max(0.0).sqrt();
    let across = (1.0 - axis.z * axis.z).max(0.0).sqrt();
    // The cone's highest and lowest Z, a pole's where it holds one.
    let high = if axis.z >= cos {
        1.0
    } else {
        axis.z * cos + across * sin
    };
    let low = if -axis.z >= cos {
        -1.0
    } else {
        axis.z * cos - across * sin
    };
    let at = |z: f32| ((1.0 - z) * count as f32 - 1.0) * 0.5;
    // A way more on each side, past rounding.
    let first = (at(high) - 1.0).max(0.0) as usize;
    let last = (at(low) + 2.0).max(0.0) as usize;
    first.min(count)..last.min(count)
}

#[cfg(test)]
mod tests {
    use std::array;

    use gg_core::math::{Quat, Vec3};

    use super::*;
    use crate::gltf::Material;
    use crate::{Light, Transform};

    /// A part at `at`, turned and scaled, that draws `primitive` or holds a point light.
    fn part(at: Vec3, primitive: Option<usize>, parent: Option<usize>) -> Part {
        Part {
            name: None,
            transform: Transform {
                translation: at.as_dvec3(),
                ..Transform::IDENTITY
            },
            parent,
            primitive,
            light: primitive.is_none().then(|| Light {
                kind: LightKind::Point,
                ..Light::default()
            }),
            skin: None,
        }
    }

    /// A sphere of `radius` round the origin, down to a cosine of `down_to`: open below it, as a
    /// shade. It glows if `glows`.
    fn dome(radius: f32, down_to: f32, glows: bool) -> Primitive {
        let (across, down) = (24_usize, 16_usize);
        let mut positions = Vec::new();
        for row in 0..=down {
            let angle = libm::acosf(down_to) * row as f32 / down as f32;
            for column in 0..=across {
                let turn = 2.0 * PI * column as f32 / across as f32;
                let r = radius * libm::sinf(angle);
                positions.push([
                    r * libm::cosf(turn),
                    radius * libm::cosf(angle),
                    r * libm::sinf(turn),
                ]);
            }
        }
        let mut indices = Vec::new();
        for row in 0..down {
            for column in 0..across {
                let at = |r: usize, c: usize| ((row + r) * (across + 1) + column + c) as u32;
                indices.extend([at(0, 0), at(0, 1), at(1, 1), at(0, 0), at(1, 1), at(1, 0)]);
            }
        }
        shape(positions, indices, glows)
    }

    /// A square of half side `half` facing +Z.
    fn card(half: f32, glows: bool) -> Primitive {
        let positions = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
            .map(|[x, y]| [x * half, y * half, 0.0]);
        shape(positions.to_vec(), vec![0, 1, 2, 0, 2, 3], glows)
    }

    /// The six faces of a box of sides `sides` round the origin, which glow.
    fn closed_box(sides: Vec3) -> Primitive {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        for axis in 0..3 {
            for side in [-1.0, 1.0] {
                let first = positions.len() as u32;
                for [u, v] in [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]] {
                    let mut corner = [0.0; 3];
                    corner[axis] = side;
                    corner[(axis + 1) % 3] = u;
                    corner[(axis + 2) % 3] = v;
                    positions.push((Vec3::from_array(corner) * sides * 0.5).to_array());
                }
                indices.extend([0, 1, 2, 0, 2, 3].map(|corner| first + corner));
            }
        }
        shape(positions, indices, true)
    }

    fn shape(positions: Vec<[f32; 3]>, indices: Vec<u32>, glows: bool) -> Primitive {
        let count = positions.len();
        Primitive {
            name: String::new(),
            uvs: vec![[0.0; 2]; count],
            colors: vec![[1.0; 4]; count],
            normals: vec![[0.0, 0.0, 1.0]; count],
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; count],
            positions,
            joints: Vec::new(),
            weights: Vec::new(),
            reach: None,
            indices,
            mesh: None,
            material: Material {
                emissive: [if glows { 4.0 } else { 0.0 }; 3],
                ..Material::default()
            },
        }
    }

    /// The radius a light `at` takes among `primitives` round the origin, and the same with them all
    /// under a part that moves, turns and scales them by `scale`.
    fn radius(at: Vec3, primitives: &[Primitive], scale: f32) -> f32 {
        let mut parts: Vec<Part> = vec![part(Vec3::new(40.0, -3.0, 7.0), None, None)];
        parts[0].light = None;
        parts[0].transform.rotation = Quat::from_rotation_x(0.7) * Quat::from_rotation_y(2.0);
        parts[0].transform.scale = Vec3::splat(scale);
        for i in 0..primitives.len() {
            parts.push(part(Vec3::ZERO, Some(i), Some(0)));
        }
        parts.push(part(at, None, Some(0)));
        size(&mut parts, primitives);
        let light = parts.last().and_then(|part| part.light.as_ref());
        light.expect("a light").radius
    }

    #[test]
    fn a_light_takes_the_radius_of_the_bulb_round_it() {
        let bulb = dome(0.04, -1.0, true);
        let held = radius(Vec3::ZERO, std::slice::from_ref(&bulb), 1.0);
        assert!((0.04..0.045).contains(&held), "{held}");
        // Off its middle, it still holds the bulb but for its far tip.
        let held = radius(Vec3::X * 0.02, std::slice::from_ref(&bulb), 1.0);
        assert!((0.056..0.066).contains(&held), "{held}");
        // The model's transforms scale the bulb, and the radius with it.
        let held = radius(Vec3::ZERO, &[bulb], 2.0);
        assert!((0.08..0.09).contains(&held), "{held}");
        // As wide as a bulb may be.
        let held = radius(Vec3::ZERO, &[dome(0.45, -1.0, true)], 1.0);
        assert!((0.45..0.5).contains(&held), "{held}");
        // Its socket, open here, takes a third of the ways.
        let held = radius(Vec3::ZERO, &[dome(0.04, -1.0 / 3.0, true)], 1.0);
        assert!((0.04..0.045).contains(&held), "{held}");
    }

    #[test]
    fn a_shade_or_a_lantern_round_a_bulb_is_no_part_of_it() {
        // A bulb in a glass lantern: its glass, which doesn't glow, still shades it.
        let lantern = [dome(0.03, -0.8, true), dome(0.12, -1.0, false)];
        let held = radius(Vec3::ZERO, &lantern, 1.0);
        assert!((0.03..0.034).contains(&held), "{held}");
        // A shade that glows itself, seen past the bulb's open neck.
        let shade = [dome(0.03, -0.8, true), dome(0.12, -1.0, true)];
        let held = radius(Vec3::ZERO, &shade, 1.0);
        assert!((0.03..0.034).contains(&held), "{held}");
        // The light beside the bulb, both in the lantern: the glass is what shuts it in.
        let held = radius(Vec3::X * 0.06, &lantern, 1.0);
        assert_eq!(held, 0.0);
    }

    #[test]
    fn a_light_in_the_open_or_beside_a_sign_takes_none() {
        for wide in [0.55, 0.8] {
            assert_eq!(radius(Vec3::ZERO, &[dome(wide, -1.0, true)], 1.0), 0.0);
        }
        assert_eq!(radius(Vec3::ZERO, &[dome(0.04, -1.0, false)], 1.0), 0.0);
        for away in [0.0, 0.001, 0.05, 0.3] {
            let sign = [card(0.4, true)];
            assert_eq!(radius(Vec3::Z * away, &sign, 1.0), 0.0, "{away} before it");
            assert_eq!(radius(Vec3::Z * -away, &sign, 1.0), 0.0, "{away} behind it");
        }
        let corner = Vec3::new(0.4, 0.4, 0.0);
        assert_eq!(
            radius(corner, &[card(0.4, true)], 1.0),
            0.0,
            "at its corner"
        );
    }

    /// A room's walls, floor and ceiling can share a material that glows a little, or be baked and
    /// unlit. Near its edges and corners they take up most of a light's ways.
    #[test]
    fn a_light_in_a_room_that_glows_takes_none() {
        let room = [closed_box(Vec3::new(4.0, 3.0, 4.0))];
        // How far under the ceiling, off one wall and off the next.
        for (under, off, next) in [
            (1.5, 2.0, 2.0),
            (0.1, 2.0, 2.0),
            (0.1, 0.15, 2.0),
            (0.2, 0.2, 2.0),
            (0.2, 0.2, 0.2),
            (0.25, 0.25, 0.25),
            (0.4, 0.4, 0.4),
            (0.02, 0.02, 0.02),
        ] {
            let at = Vec3::new(2.0 - off, 1.5 - under, 2.0 - next);
            let held = radius(at, &room, 1.0);
            assert_eq!(held, 0.0, "{under} under the ceiling, {off} and {next} off");
        }
        // A lamp shut in by a small glowing box takes its corners: the room's rule is by its size.
        let held = radius(Vec3::ZERO, &[closed_box(Vec3::splat(0.4))], 1.0);
        assert!((0.3..0.36).contains(&held), "{held}");
    }

    /// A light between a panel's two faces, a fifth of a millimeter from each.
    #[test]
    fn a_light_within_a_thin_panel_takes_the_least_radius() {
        let mut parts = vec![
            part(Vec3::Z * 2e-4, Some(0), None),
            part(Vec3::Z * -2e-4, Some(0), None),
            part(Vec3::ZERO, None, None),
        ];
        size(&mut parts, &[card(0.05, true)]);
        assert_eq!(
            parts[2].light.as_ref().map(|light| light.radius),
            Some(LEAST)
        );
    }

    /// Rays meet what a test of every ray against every triangle finds.
    #[test]
    fn the_ways_toward_a_triangle_are_all_that_meet_it() {
        let ways = ways();
        let mut state = 1_u32;
        let mut next = || {
            state = state.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
            (state >> 8) as f32 / 8_388_608.0 - 1.0
        };
        let mut met = 0;
        for size in [2.0, 0.3, 0.05] {
            for _ in 0..2_000 {
                let middle = Vec3::from_array(array::from_fn(|_| next()));
                let corners: [Vec3; 3] = array::from_fn(|_| {
                    middle + Vec3::from_array(array::from_fn(|_| next())) * size
                });
                let [a, b, c] = corners;
                let near = toward(ways.len(), corners);
                for (i, &way) in ways.iter().enumerate() {
                    let sides = [b.cross(c), c.cross(a), a.cross(b)].map(|side| side.dot(way));
                    let along = a.dot(b.cross(c)) / sides.iter().sum::<f32>();
                    let inside = sides.iter().all(|&s| s > 0.0) || sides.iter().all(|&s| s < 0.0);
                    if inside && along > 0.0 {
                        met += 1;
                        assert!(
                            near.contains(&i),
                            "way {i} meets {corners:?}, past {near:?}"
                        );
                    }
                }
            }
        }
        assert!(met > 10_000, "{met} meetings");
    }
}
