//! Shadows: a directional light's cascades of shadow maps, fitted to the view and steadied against
//! its moves, and their GPU form.
//!
//! The view's depth, from its near plane to the shadows' reach, splits into [`CASCADES`] slices.
//! The nearest slice is the shortest. The split follows the practical split scheme (Zhang, Sun, Xu
//! and Lo, "Parallel-Split Shadow Maps on Programmable GPUs", GPU Gems 3, ch. 10).
//!
//! Each cascade is the light-space box round the smallest sphere holding its slice, like in
//! Valient's stable cascades ("Stable Rendering of Cascaded Shadow Maps", ShaderX6). The sphere's
//! size depends only on the projection, not on the view's heading. Its center moves in whole texels
//! in the light's space. So texels stay put in the world as the view moves, and edges don't
//! shimmer. Casters between the light and a box's near plane still cast, with their depth clamped
//! there.
//!
//! A box holds much the view doesn't see: past the shadows' reach, beside the view, behind it. So a
//! cascade draws only casters whose shadows can fall on what the view sees within the reach. Those
//! casters are inside the outline of that part of the view, seen from the light, grown by
//! [`MARGIN`] texels.

use bytemuck::NoUninit;
use gg_core::math::camera::rh::view;
use gg_core::math::{Mat4, Vec2, Vec3, Vec4, libm};

use crate::{Projection, RenderLight, RenderLightKind, Viewpoint};

/// Cascades per light, each its own shadow map.
pub(crate) const CASCADES: usize = 4;

/// The most sides of the view's outline seen from the light. A hexahedron's outline has at most 6.
pub(crate) const OUTLINE: usize = 6;

/// How finely the light that casts shadows casts them.
///
/// Most of shadows' cost is drawing what casts them, once for each of the four maps that it's in.
/// So `Low` leaves out what's too small to see cast, and the maps' size matters mostly to their
/// memory. Every quality reaches as far as the light says ([`RenderLight::shadow_distance`]),
/// because a camera far from what it shows would lose all its shadows with the reach.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShadowQuality {
    /// In maps of 1,024 texels a side, which take 16 MiB. What reaches fewer than 4 of a map's
    /// texels from its middle casts no shadow there, such as a bottle far off.
    Low,
    /// In maps of 2,048 texels a side, which take 64 MiB.
    #[default]
    High,
    /// In maps of 4,096 texels a side, so edges are twice as sharp. They take 256 MiB.
    VeryHigh,
}

impl ShadowQuality {
    /// Each map's texels across and down.
    fn map_size(self) -> u32 {
        match self {
            Self::Low => 1024,
            Self::High => 2048,
            Self::VeryHigh => 4096,
        }
    }

    /// The least radius of what casts, in a map's texels. 0 for all.
    fn least(self) -> f32 {
        match self {
            Self::Low => LEAST,
            Self::High | Self::VeryHigh => 0.0,
        }
    }
}

/// [`ShadowQuality::least`] of `Low`. The filter, 3 texels each way, already fades what's smaller.
const LEAST: f32 = 4.0;

/// How far a map's depths sit behind their casters, in multiples of the caster's depth slope per
/// texel, as [`GraphicsDesc::depth_bias`] says. A texel of slope beyond the receivers' normal
/// offset covers surfaces that curve between interpolated normals.
///
/// [`GraphicsDesc::depth_bias`]: gg_gpu::GraphicsDesc::depth_bias
pub(crate) const DEPTH_BIAS: f32 = 1.0;

/// The practical split scheme's lambda: the logarithmic share of each split, the rest uniform. A
/// fully logarithmic split gives each slice the same texels per pixel, but its nearest slices are
/// so short that the far ones run out of texels.
const LOGARITHMIC: f32 = 0.75;

/// The texels inside its map's edges where each cascade keeps the points it shadows.
///
/// These texels grow the cascade's sphere. They're the filter's reach, 3, the normal offset, at
/// most 3, and 2 to spare. Equals `MARGIN` in `shaders/model.slang`.
const MARGIN: f32 = 8.0;

/// The share of their reach after which the shadows fade, so they end without an edge.
const FADE_FROM: f32 = 0.9;

/// The brightest shadow caster among `lights`: its index, its unit direction and its shadow
/// distance.
///
/// The first among equals wins. A caster is directional, has some light, shines some way, and has a
/// finite, positive shadow distance.
pub(crate) fn caster(lights: &[RenderLight]) -> Option<(usize, Vec3, f32)> {
    let luminance = |light: &RenderLight| light.color.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    (lights.iter().enumerate())
        .filter_map(|(i, light)| {
            let distance = light.shadow_distance?;
            let direction = light.direction.try_normalize()?;
            let casts = light.kind == RenderLightKind::Directional
                && light.color.cmpgt(Vec3::ZERO).any()
                && distance > 0.0
                && distance.is_finite();
            casts.then_some((i, direction, distance))
        })
        .reduce(|best, next| {
            if luminance(&lights[next.0]) > luminance(&lights[best.0]) {
                next
            } else {
                best
            }
        })
}

/// A light's shadow cascades, fitted to the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cascades {
    /// The light's index as shaders read the lights.
    light: u32,
    /// Turns only with the light. Its -Z is the way the light shines.
    light_from_world: Mat4,
    /// Each cascade's sphere, nearest first: its center in the light's space, X and Y in whole
    /// texels, and its radius.
    spheres: [Vec4; CASCADES],
    /// The sides of the outline of the view within the reach, in the light's space's XY: a point
    /// is inside where its dot product with XY, plus Z, is at least 0. XY is a unit normal.
    /// [`Vec3::Z`] for a side it lacks.
    outline: [Vec3; OUTLINE],
    /// A point's distance ahead of the view: its dot product with XYZ, plus W.
    view_depth: Vec4,
    /// Distances ahead of the view where the shadows start to fade, and end.
    fade_from: f32,
    reach: f32,
    /// Each map's texels across and down.
    map_size: u32,
    /// The least radius of what casts, in texels.
    least: f32,
}

impl Cascades {
    /// The cascades of a light that casts, fitted to `viewpoint` at `aspect` (width over height).
    /// `None` if the view sees nothing within the distance.
    ///
    /// The light is [`caster`]'s, given as its index as shaders read the lights, its unit
    /// direction and its shadow distance.
    pub(crate) fn fit(
        (light, direction, distance): (u32, Vec3, f32),
        viewpoint: &Viewpoint,
        aspect: f32,
        quality: ShadowQuality,
    ) -> Option<Self> {
        let map_size = quality.map_size();
        // Any up but one along the light.
        let up = if direction.y.abs() > 0.99 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let light_from_world = view::look_to_mat4(Vec3::ZERO, direction, up);
        // How far the view sees, and how far it reaches off its axis at a distance. The reach is in
        // proportion to the distance under perspective, and the same everywhere without.
        let diagonal = (1.0 + aspect * aspect).sqrt();
        if !(aspect > 0.0 && diagonal.is_finite()) {
            return None;
        }
        let (near, far, across, logarithmic) = match viewpoint.projection {
            Projection::Perspective { fov, near } => {
                if !(near > 0.0 && near.is_finite() && fov > 0.0 && fov < std::f32::consts::PI) {
                    return None;
                }
                let tan = libm::tanf(fov / 2.0) * diagonal;
                if !(tan > 0.0 && tan.is_finite()) {
                    return None;
                }
                (near, distance, Across::Perspective(tan), LOGARITHMIC)
            }
            Projection::Orthographic { height, near, far } => {
                if !(near.is_finite() && far.is_finite()) {
                    return None;
                }
                let (near, far) = (near.min(far), near.max(far));
                let half = height / 2.0 * diagonal;
                if !(half > 0.0 && half.is_finite()) {
                    return None;
                }
                // Without perspective, every split gives each slice the same texels per pixel.
                (
                    near,
                    far.min(near + distance),
                    Across::Orthographic(half),
                    0.0,
                )
            }
        };
        if !(far > near && far.is_finite()) {
            return None;
        }
        let splits = splits(near, far, logarithmic);
        let forward = viewpoint.rotation * Vec3::NEG_Z;
        let (right, up) = (viewpoint.rotation * Vec3::X, viewpoint.rotation * Vec3::Y);
        let eye = viewpoint.position.as_vec3();
        // The view's corners at its near side and at the reach, seen from the light.
        let corners: [Vec2; 8] = std::array::from_fn(|i| {
            let ahead = if i < 4 { near } else { far };
            let high = across.off_axis(ahead) / diagonal;
            let x = if i & 1 == 0 { -aspect } else { aspect };
            let y = if i & 2 == 0 { -1.0 } else { 1.0 };
            let corner = eye + forward * ahead + (right * x + up * y) * high;
            light_from_world.transform_point3(corner).truncate()
        });
        if !corners.iter().all(|corner| corner.is_finite()) {
            return None;
        }
        let mut spheres = [Vec4::ZERO; CASCADES];
        for (i, out) in spheres.iter_mut().enumerate() {
            let (from, to) = (splits[i], splits[i + 1]);
            let (center, radius) = across.sphere(from, to);
            // Grown so the slice keeps MARGIN texels inside its map's edges.
            let radius = radius / (1.0 - 2.0 * MARGIN / map_size as f32);
            let center = light_from_world.transform_point3(eye + forward * center);
            let texel = 2.0 * radius / map_size as f32;
            if !(texel > 0.0 && texel.is_finite()) {
                return None;
            }
            let snapped = (center.truncate() / texel).round() * texel;
            let scale = 1.0 / radius;
            let sphere = snapped.extend(center.z).extend(radius);
            if !(sphere.is_finite() && scale.is_finite() && (sphere.truncate() * scale).is_finite())
            {
                return None;
            }
            *out = sphere;
        }
        let view_depth = forward.extend(-forward.dot(eye));
        let fade_from = far - (far - near) * (1.0 - FADE_FROM);
        if !(view_depth.is_finite() && fade_from.is_finite() && light_from_world.is_finite()) {
            return None;
        }
        Some(Self {
            light,
            light_from_world,
            spheres,
            outline: outline(corners),
            view_depth,
            fade_from,
            reach: far,
            map_size,
            least: quality.least(),
        })
    }

    /// Each map's size in texels.
    pub(crate) fn map_size(&self) -> [u32; 2] {
        [self.map_size; 2]
    }

    /// The least radius of what casts, in a map's texels: what's smaller is left out of it.
    pub(crate) fn least(&self) -> f32 {
        self.least
    }

    /// The world to Vulkan clip space matrix cascade `i` is drawn with.
    ///
    /// It maps the cascade's box, seen from the light, onto clip space. Depth runs from 1 at the
    /// light's side to 0 at the far side, like the renderer's cameras project.
    pub(crate) fn clip_from_world(&self, i: usize) -> Mat4 {
        let sphere = self.spheres[i];
        let (center, scale) = (sphere.truncate(), 1.0 / sphere.w);
        // A light-space point `p` is at `n = (p - center) * scale` in the box, -1 to 1 each way.
        // Clip space's X is n's X, its Y (pointing down) is n's -Y, and its depth is
        // n's Z / 2 + 1/2.
        let into_box = Mat4::from_cols(
            Vec4::new(scale, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -scale, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 0.5 * scale, 0.0),
            Vec4::new(
                -center.x * scale,
                center.y * scale,
                0.5 - 0.5 * center.z * scale,
                1.0,
            ),
        );
        into_box * self.light_from_world
    }

    /// The world planes that cascade `i`'s casters reach inside, besides its box's.
    ///
    /// They're the sides of the view's outline, along the light, grown by [`MARGIN`] of the
    /// cascade's texels. A point is inside where its dot product with XYZ, plus W, is at least 0.
    /// [`Vec4::W`] holds all points.
    pub(crate) fn casters(&self, i: usize) -> [Vec4; OUTLINE] {
        let grow = MARGIN * 2.0 * self.spheres[i].w / self.map_size as f32;
        let (x, y) = (self.light_from_world.row(0), self.light_from_world.row(1));
        self.outline.map(|side| {
            if side == Vec3::Z {
                Vec4::W
            } else {
                x * side.x + y * side.y + Vec4::W * (side.z + grow)
            }
        })
    }

    /// The shadows' GPU form, with the maps at slots `maps` of the bindless set.
    pub(crate) fn data(&self, maps: [u32; CASCADES]) -> ShadowData {
        ShadowData {
            light_from_world: self.light_from_world,
            cascades: self
                .spheres
                .map(|sphere| sphere.truncate().extend(1.0 / sphere.w)),
            maps,
            view_depth: self.view_depth,
            light: self.light,
            fade_from: self.fade_from,
            reach: self.reach,
            map_size: self.map_size as f32,
        }
    }
}

/// The cascades' split distances from `near` to `far`. Each is a `logarithmic` blend of the same
/// ratio from the one before and the same distance from it.
fn splits(near: f32, far: f32, logarithmic: f32) -> [f32; CASCADES + 1] {
    std::array::from_fn(|i| {
        let t = i as f32 / CASCADES as f32;
        let uniform = near + (far - near) * t;
        if logarithmic == 0.0 {
            return uniform;
        }
        let log = near * libm::powf(far / near, t);
        logarithmic * log + (1.0 - logarithmic) * uniform
    })
}

/// The sides of `points`' convex hull, like [`Cascades::outline`] has them, by Andrew's monotone
/// chain. Sides past [`OUTLINE`] are left out, so the outline holds more.
fn outline(mut points: [Vec2; 8]) -> [Vec3; OUTLINE] {
    points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    // Turning left from `o` to `a` to `b`.
    let left = |o: Vec2, a: Vec2, b: Vec2| (a - o).perp_dot(b - o) > 0.0;
    let mut hull = [Vec2::ZERO; 16];
    let mut len = 0;
    // Adds `p` to the chain past `hull[..start]`, dropping points it doesn't turn left at.
    let mut add = |p: Vec2, start: usize, len: &mut usize| {
        while *len >= start + 2 && !left(hull[*len - 2], hull[*len - 1], p) {
            *len -= 1;
        }
        hull[*len] = p;
        *len += 1;
    };
    // The lower chain left to right, then the upper chain right to left from the lower's end. Both
    // run anticlockwise.
    for &p in &points {
        add(p, 0, &mut len);
    }
    let lower = len - 1;
    for &p in points.iter().rev().skip(1) {
        add(p, lower, &mut len);
    }
    // The upper chain ends where the lower began.
    let hull = &hull[..len - 1];
    let mut sides = [Vec3::Z; OUTLINE];
    let edges = (0..hull.len()).map(|i| (hull[i], hull[(i + 1) % hull.len()]));
    // Anticlockwise, the inside is to each side's left.
    let normals = edges.filter_map(|(a, b)| Some(((b - a).perp().try_normalize()?, a)));
    for (side, (normal, a)) in sides.iter_mut().zip(normals) {
        *side = normal.extend(-normal.dot(a));
    }
    sides
}

/// How far the view reaches off its axis, to its corners, at a distance ahead.
#[derive(Clone, Copy)]
enum Across {
    /// This share of the distance.
    Perspective(f32),
    /// This much at any distance.
    Orthographic(f32),
}

impl Across {
    /// How far off its axis the view reaches to a corner, `ahead` of it.
    fn off_axis(self, ahead: f32) -> f32 {
        match self {
            Self::Perspective(tan) => ahead * tan,
            Self::Orthographic(half) => half,
        }
    }

    /// The smallest sphere holding the view's slice from `from` to `to` ahead: its center's
    /// distance ahead on the axis, and its radius.
    ///
    /// The slice's corners are `from` or `to` ahead, and `a` or `b` off the axis. A sphere centered
    /// `c` ahead holds the near ones within `(c - from)² + a²` and the far ones within `(to - c)² +
    /// b²`. These are equal at `c = (from + to) / 2 + (b² - a²) / (2 (to - from))`, where the
    /// sphere is smallest. If that's past the slice's end, the center is the end, where only the
    /// far corners reach it.
    fn sphere(self, from: f32, to: f32) -> (f32, f32) {
        let (a, b) = (self.off_axis(from), self.off_axis(to));
        if to <= from {
            return (from, a.max(b));
        }
        let center = (from + to) / 2.0 + (b * b - a * a) / (2.0 * (to - from));
        if center.is_nan() {
            return (from, f32::INFINITY);
        }
        let center = center.clamp(from, to);
        let (ahead, behind) = (center - from, to - center);
        let near = ahead * ahead + a * a;
        let far = behind * behind + b * b;
        (center, near.max(far).sqrt())
    }
}

/// `Shadows` in `shaders/mesh.slang`, field for field. Fields shared with [`Cascades`] mean the
/// same.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, NoUninit)]
pub(crate) struct ShadowData {
    light_from_world: Mat4,
    /// Each cascade's light-space center and 1 over its radius, nearest first. A point `p` is at
    /// `(p - center) / radius` in its box, -1 to 1 each way.
    cascades: [Vec4; CASCADES],
    /// Each map's slot in the bindless set.
    maps: [u32; CASCADES],
    view_depth: Vec4,
    /// Like [`Cascades::light`]. `u32::MAX` for none.
    light: u32,
    fade_from: f32,
    reach: f32,
    /// Each map's texels across and down.
    map_size: f32,
}

impl Default for ShadowData {
    /// No light's shadows.
    fn default() -> Self {
        Self {
            light_from_world: Mat4::IDENTITY,
            cascades: [Vec4::ZERO; CASCADES],
            maps: [0; CASCADES],
            view_depth: Vec4::ZERO,
            light: u32::MAX,
            fade_from: 0.0,
            reach: 0.0,
            map_size: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_3;

    use gg_core::math::Quat;

    use super::*;

    /// A directional light along `direction`, `brightness` times white, casting shadows to
    /// `distance`.
    fn sun(direction: Vec3, distance: Option<f32>, brightness: f32) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction,
            color: Vec3::splat(brightness),
            range: None,
            shadow_distance: distance,
        }
    }

    /// The cascades of [`caster`]'s light among `lights`, all of which shaders read, fitted to
    /// `viewpoint` at `aspect`.
    fn fitted(lights: &[RenderLight], viewpoint: &Viewpoint, aspect: f32) -> Option<Cascades> {
        let (i, direction, distance) = caster(lights)?;
        let light = crate::light::shader_index(lights, i);
        let caster = (light, direction, distance);
        Cascades::fit(caster, viewpoint, aspect, ShadowQuality::High)
    }

    /// Every quality reaches as far. Low ones' texels are twice as wide, and very high ones' half.
    #[test]
    fn qualities_trade_sharpness_for_cost() {
        let viewpoint = looking(Vec3::ZERO, Quat::IDENTITY);
        let fit = |quality| {
            let caster = (0, Vec3::NEG_Y, 80.0);
            Cascades::fit(caster, &viewpoint, 16.0 / 9.0, quality).expect("it sees them")
        };
        let [low, high, highest] = [
            ShadowQuality::Low,
            ShadowQuality::High,
            ShadowQuality::VeryHigh,
        ]
        .map(fit);
        let reaches = [&low, &high, &highest].map(|cascades| cascades.reach);
        assert_eq!(reaches, [80.0; 3]);
        let sizes = [&low, &high, &highest].map(|cascades| cascades.map_size());
        assert_eq!(sizes, [[1024; 2], [2048; 2], [4096; 2]]);
        let texel =
            |cascades: &Cascades, i: usize| 2.0 * cascades.spheres[i].w / cascades.map_size as f32;
        for i in 0..CASCADES {
            for (coarse, fine) in [(&low, &high), (&high, &highest)] {
                let finer = texel(coarse, i) / texel(fine, i);
                assert!((finer - 2.0).abs() < 0.04, "{finer}");
            }
        }
    }

    /// With perspective, seeing a third of a turn from bottom to top, from 0.1 ahead.
    fn looking(position: Vec3, rotation: Quat) -> Viewpoint {
        Viewpoint {
            position: position.as_dvec3(),
            rotation,
            projection: Projection::Perspective {
                fov: FRAC_PI_3,
                near: 0.1,
            },
        }
    }

    /// The first among equals casts. These don't: point lights, and directional lights without a
    /// distance, with a distance of 0 or infinity, shining no way, or of no light.
    #[test]
    fn the_brightest_directional_light_with_a_distance_casts() {
        let view = looking(Vec3::ZERO, Quat::IDENTITY);
        let down = Vec3::NEG_Y;
        let lights = [
            RenderLight {
                kind: RenderLightKind::Point,
                ..sun(down, Some(50.0), 9.0)
            },
            sun(down, None, 8.0),
            sun(down, Some(0.0), 7.0),
            sun(down, Some(f32::INFINITY), 7.0),
            sun(Vec3::ZERO, Some(50.0), 6.0),
            sun(down, Some(50.0), 1.0),
            sun(down, Some(50.0), 2.0),
            sun(down, Some(50.0), 2.0),
        ];
        let fit = |lights| fitted(lights, &view, 1.5).map(|cascades| cascades.light);
        assert_eq!(
            fit(&lights),
            Some(6),
            "past the brighter one that shines no way"
        );
        assert_eq!(fit(&lights[..5]), None);
        assert_eq!(fit(&[sun(down, Some(50.0), 0.0)]), None, "one of no light");
    }

    /// Every corner is inside the box by `MARGIN` texels, except the half texel the center snaps
    /// by. The size is the same wherever the view is and however it turns. The matrix takes the
    /// center to the middle of clip space.
    #[test]
    fn cascades_hold_their_slices_keep_their_size_and_stay_on_their_texels() {
        let lights = [sun(Vec3::new(0.3, -1.0, 0.2).normalize(), Some(80.0), 1.0)];
        let aspect = 16.0 / 9.0;
        let tan = libm::tanf(FRAC_PI_3 / 2.0);
        let splits = splits(0.1, 80.0, LOGARITHMIC);
        let inside = 1.0 - 2.0 * (MARGIN - 0.5) / 2048.0;
        let mut sizes = None;
        let turns = [
            Quat::IDENTITY,
            Quat::from_rotation_y(1.0) * Quat::from_rotation_x(-0.4),
            Quat::from_rotation_y(-2.5) * Quat::from_rotation_x(0.9) * Quat::from_rotation_z(0.3),
        ];
        for rotation in turns {
            for position in [
                Vec3::ZERO,
                Vec3::new(10.3, 2.0, -7.7),
                Vec3::new(-0.01, 0.0, 0.0),
            ] {
                let view = looking(position, rotation);
                let cascades = fitted(&lights, &view, aspect).expect("a light casts");
                let radii = cascades.spheres.map(|sphere| sphere.w);
                assert_eq!(
                    *sizes.get_or_insert(radii),
                    radii,
                    "{rotation} at {position}"
                );
                for (i, sphere) in cascades.spheres.iter().enumerate() {
                    let texel = 2.0 * sphere.w / 2048.0;
                    let texels = sphere.truncate().truncate() / texel;
                    let off = (texels - texels.round()).abs().max_element();
                    assert!(off < 1e-3, "cascade {i}'s center is {off} off its texels");
                    let clip = cascades.clip_from_world(i);
                    let center =
                        cascades.light_from_world.inverse() * sphere.truncate().extend(1.0);
                    let middle = clip.project_point3(center.truncate());
                    assert!(
                        middle.abs_diff_eq(Vec3::new(0.0, 0.0, 0.5), 1e-4),
                        "{middle}"
                    );
                    for ahead in [splits[i], splits[i + 1]] {
                        for [x, y] in [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]] {
                            let corner = Vec3::new(x * tan * aspect, y * tan, -1.0) * ahead;
                            let world = position + rotation * corner;
                            let at = clip.project_point3(world);
                            let reach = at.x.abs().max(at.y.abs()).max((2.0 * at.z - 1.0).abs());
                            assert!(reach <= inside, "cascade {i}'s corner at {at}");
                        }
                    }
                }
            }
        }
    }

    /// The outline of a square's corners and points inside it is the square, anticlockwise.
    #[test]
    fn an_outline_leaves_out_points_inside() {
        let points = [
            Vec2::new(1.0, 1.0),
            Vec2::new(0.5, 0.2),
            Vec2::new(-1.0, 1.0),
            Vec2::new(0.0, 0.0),
            Vec2::new(-1.0, -1.0),
            Vec2::new(1.0, 0.0),
            Vec2::new(1.0, -1.0),
            Vec2::new(-0.3, 0.9),
        ];
        let sides = outline(points);
        let inside = |p: Vec2| {
            sides
                .iter()
                .all(|side| side.truncate().dot(p) + side.z >= -1e-6)
        };
        assert_eq!(sides[4..], [Vec3::Z; 2], "{sides:?}");
        for side in &sides[..4] {
            assert!(
                (side.truncate().length() - 1.0).abs() < 1e-6 && side.z == 1.0,
                "{side}"
            );
        }
        assert!(points.iter().all(|&p| inside(p)));
        assert!(!inside(Vec2::new(1.1, 0.0)) && !inside(Vec2::new(0.0, -1.1)));
    }

    /// Under a sun straight down, the far cascade's box reaches past the shadows' reach and behind
    /// the view, but its casters don't. At any light, every point the view sees within the reach is
    /// inside each cascade's casters by `MARGIN` texels, except a little for rounding.
    #[test]
    fn cascades_cast_from_over_what_the_view_sees() {
        let rotation = Quat::from_rotation_y(0.6) * Quat::from_rotation_x(-0.2);
        let view = looking(Vec3::new(4.0, 2.0, -3.0), rotation);
        let forward = rotation * Vec3::NEG_Z;
        let aspect = 16.0 / 9.0;
        let reaches = |planes: &[Vec4], p: Vec3, by: f32| {
            planes
                .iter()
                .all(|plane| plane.truncate().dot(p) + plane.w >= by)
        };
        let down = [sun(Vec3::NEG_Y, Some(50.0), 1.0)];
        let cascades = fitted(&down, &view, aspect).expect("a light casts");
        let last = CASCADES - 1;
        let in_box = |p: Vec3| {
            let at = cascades.clip_from_world(last).project_point3(p);
            at.x.abs() <= 1.0 && at.y.abs() <= 1.0
        };
        let casters = cascades.casters(last);
        for p in [
            Vec3::new(4.0, 2.0, -3.0) + forward * 70.0,
            Vec3::new(4.0, 2.0, -3.0) - forward * 5.0,
        ] {
            assert!(in_box(p), "{p} is outside the box");
            assert!(!reaches(&casters, p, 0.0), "{p} casts");
        }
        let tan = libm::tanf(FRAC_PI_3 / 2.0);
        for direction in [
            Vec3::NEG_Y,
            Vec3::new(0.3, -1.0, 0.2),
            Vec3::new(-1.0, -0.1, 0.4),
        ] {
            let lights = [sun(direction.normalize(), Some(50.0), 1.0)];
            let cascades = fitted(&lights, &view, aspect).expect("a light casts");
            for i in 0..CASCADES {
                let texel = 2.0 * cascades.spheres[i].w / 2048.0;
                let casters = cascades.casters(i);
                for ahead in [0.1, 20.0, 50.0] {
                    for [x, y] in [
                        [-1.0, -1.0],
                        [1.0, -1.0],
                        [-1.0, 1.0],
                        [1.0, 1.0],
                        [0.0, 0.0],
                    ] {
                        let corner = Vec3::new(x * tan * aspect, y * tan, -1.0) * ahead;
                        let world = Vec3::new(4.0, 2.0, -3.0) + rotation * corner;
                        let by = (MARGIN - 0.01) * texel;
                        assert!(reaches(&casters, world, by), "cascade {i}, {world}");
                    }
                }
            }
        }
    }

    /// With perspective, shadows reach their distance in ever longer slices. Without, they reach as
    /// far as the view sees if that's nearer, in even slices. They fade out over the last tenth.
    #[test]
    fn shadows_reach_their_distance_or_the_end_of_the_view() {
        let near = splits(0.1, 80.0, LOGARITHMIC);
        let lengths: Vec<f32> = near.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert!(lengths.is_sorted(), "{near:?}");
        assert_eq!(near[0], 0.1);
        assert!((near[CASCADES] - 80.0).abs() < 1e-3, "{near:?}");
        let lights = [sun(Vec3::NEG_Y, Some(100.0), 1.0)];
        let flat = |near, far| Viewpoint {
            projection: Projection::Orthographic {
                height: 8.0,
                near,
                far,
            },
            ..looking(Vec3::ZERO, Quat::IDENTITY)
        };
        let reach = |view| {
            let cascades = fitted(&lights, &view, 1.0).expect("a light casts");
            (cascades.fade_from, cascades.reach)
        };
        for (view, expected) in [
            (flat(21.0, 1.0), (19.0, 21.0)),
            (flat(-10.0, 500.0), (80.0, 90.0)),
            (looking(Vec3::ZERO, Quat::IDENTITY), (90.01, 100.0)),
        ] {
            let (fade_from, reach) = reach(view);
            assert!(
                (fade_from - expected.0).abs() < 1e-4 && reach == expected.1,
                "{view:?}: from {fade_from} to {reach}"
            );
        }
        assert_eq!(splits(-10.0, 30.0, 0.0), [-10.0, 0.0, 10.0, 20.0, 30.0]);
    }

    /// Equal rounded splits (a shadow distance one ULP wide) and degenerate or subnormal views
    /// never put `NaN` or infinity into a cascade's matrices or GPU data.
    #[test]
    fn degenerate_or_single_ulp_views_never_produce_non_finite_cascades() {
        let finite = |cascades: &Cascades| {
            let data = cascades.data([0, 1, 2, 3]);
            data.light_from_world.is_finite()
                && data.cascades.iter().all(|c| c.is_finite())
                && data.view_depth.is_finite()
                && data.fade_from.is_finite()
                && data.reach.is_finite()
                && (0..CASCADES).all(|i| {
                    cascades.clip_from_world(i).is_finite()
                        && cascades.casters(i).iter().all(|plane| plane.is_finite())
                })
        };
        let tiny = [sun(Vec3::NEG_Y, Some(1.0e-6), 1.0)];
        let ortho = Viewpoint {
            projection: Projection::Orthographic {
                height: 8.0,
                near: 10.0,
                far: 100.0,
            },
            ..looking(Vec3::ZERO, Quat::IDENTITY)
        };
        let cascades = fitted(&tiny, &ortho, 1.0).expect("orthographic 1-ULP slice fits");
        assert!(finite(&cascades), "{cascades:?}");

        let persp_ulp = [sun(Vec3::NEG_Y, Some(10.000_001), 1.0)];
        let persp = Viewpoint {
            projection: Projection::Perspective {
                fov: FRAC_PI_3,
                near: 10.0,
            },
            ..looking(Vec3::ZERO, Quat::IDENTITY)
        };
        let cascades = fitted(&persp_ulp, &persp, 16.0 / 9.0).expect("perspective 1-ULP fits");
        assert!(finite(&cascades), "{cascades:?}");

        for (distance, projection) in [
            (
                2.0e-45,
                Projection::Perspective {
                    fov: FRAC_PI_3,
                    near: 1.0e-45,
                },
            ),
            (
                50.0,
                Projection::Perspective {
                    fov: FRAC_PI_3,
                    near: 0.0,
                },
            ),
            (
                50.0,
                Projection::Perspective {
                    fov: FRAC_PI_3,
                    near: -1.0,
                },
            ),
            (
                50.0,
                Projection::Orthographic {
                    height: 0.0,
                    near: 0.1,
                    far: 100.0,
                },
            ),
        ] {
            let lights = [sun(Vec3::NEG_Y, Some(distance), 1.0)];
            let view = Viewpoint {
                projection,
                ..looking(Vec3::ZERO, Quat::IDENTITY)
            };
            assert!(
                fitted(&lights, &view, 1.0).is_none_or(|c| finite(&c)),
                "{projection:?} at {distance}"
            );
        }
    }
}
