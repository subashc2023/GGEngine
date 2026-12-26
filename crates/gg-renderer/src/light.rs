//! Lights, handed to the renderer each frame as plain data, after KHR_lights_punctual, and their
//! GPU form.

use std::mem::offset_of;

use bytemuck::NoUninit;
use gg_core::math::{Vec3, libm};

/// Rec. 709 luminance weights for linear RGB, used to pick the brightest directional light.
pub(crate) const LUMINANCE: Vec3 = Vec3::new(0.2126, 0.7152, 0.0722);

/// A shining directional light selected by [`LightSummary::scan`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DirectionalSun {
    pub(crate) index: usize,
    /// Unit direction the light shines along.
    pub(crate) direction: Vec3,
    pub(crate) color: Vec3,
    pub(crate) luminance: f32,
}

/// Single-pass summary of a frame's lights for the atmosphere, sky, fog, and shadows.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LightSummary {
    pub(crate) total_count: usize,
    pub(crate) shining_directional_count: usize,
    /// Brightest shining directional light (first wins on tie).
    pub(crate) brightest_directional: Option<DirectionalSun>,
    /// Brightest directional light with positive luminance, and its runner-up, for fog.
    pub(crate) fog_sun: Option<(usize, RenderLight)>,
    pub(crate) fog_sun_second: Option<(usize, RenderLight)>,
    fog_sun_lum: f32,
    fog_sun_second_lum: f32,
    /// Brightest directional shadow caster and its runner-up (index, unit direction, distance).
    pub(crate) shadow_caster: Option<(usize, Vec3, f32)>,
    pub(crate) shadow_caster_second: Option<(usize, Vec3, f32)>,
    shadow_caster_lum: f32,
    shadow_caster_second_lum: f32,
}

impl LightSummary {
    /// Summarizes `lights` in a single pass.
    pub(crate) fn scan(lights: &[RenderLight]) -> Self {
        let mut summary = Self {
            total_count: lights.len(),
            ..Self::default()
        };
        for (index, &light) in lights.iter().enumerate() {
            if light.kind != RenderLightKind::Directional {
                continue;
            }
            let Some(direction) = light.direction.try_normalize() else {
                continue;
            };
            let luminance = light.color.dot(LUMINANCE);
            if light.color.cmpgt(Vec3::ZERO).any() {
                summary.shining_directional_count += 1;
                if summary
                    .brightest_directional
                    .is_none_or(|best| luminance > best.luminance)
                {
                    summary.brightest_directional = Some(DirectionalSun {
                        index,
                        direction,
                        color: light.color,
                        luminance,
                    });
                }
                if let Some(distance) = light.shadow_distance
                    && distance > 0.0
                    && distance.is_finite()
                {
                    let candidate = (index, direction, distance);
                    if summary.shadow_caster.is_none() {
                        summary.shadow_caster = Some(candidate);
                        summary.shadow_caster_lum = luminance;
                    } else if luminance > summary.shadow_caster_lum {
                        summary.shadow_caster_second = summary.shadow_caster;
                        summary.shadow_caster_second_lum = summary.shadow_caster_lum;
                        summary.shadow_caster = Some(candidate);
                        summary.shadow_caster_lum = luminance;
                    } else if summary.shadow_caster_second.is_none()
                        || luminance > summary.shadow_caster_second_lum
                    {
                        summary.shadow_caster_second = Some(candidate);
                        summary.shadow_caster_second_lum = luminance;
                    }
                }
            }
            if luminance > 0.0 {
                let candidate = (index, light);
                if summary.fog_sun.is_none() {
                    summary.fog_sun = Some(candidate);
                    summary.fog_sun_lum = luminance;
                } else if luminance > summary.fog_sun_lum {
                    summary.fog_sun_second = summary.fog_sun;
                    summary.fog_sun_second_lum = summary.fog_sun_lum;
                    summary.fog_sun = Some(candidate);
                    summary.fog_sun_lum = luminance;
                } else if summary.fog_sun_second.is_none() || luminance > summary.fog_sun_second_lum
                {
                    summary.fog_sun_second = Some(candidate);
                    summary.fog_sun_second_lum = luminance;
                }
            }
        }
        summary
    }

    /// Brightest shadow caster excluding `excluded` (used when an atmosphere's sun has set).
    pub(crate) fn shadow_caster_without(&self, excluded: usize) -> Option<(usize, Vec3, f32)> {
        match self.shadow_caster {
            Some((index, _, _)) if index == excluded => self.shadow_caster_second,
            other => other,
        }
    }

    /// Brightest fog sun after multiplying light `sun_index` by `scale`.
    pub(crate) fn fog_sun_dimmed(&self, sun_index: usize, scale: Vec3) -> Option<RenderLight> {
        let (index, light) = self.fog_sun?;
        if index != sun_index {
            return Some(light);
        }
        let dimmed = RenderLight {
            color: light.color * scale,
            ..light
        };
        let dimmed_lum = dimmed.color.dot(LUMINANCE);
        if dimmed_lum > 0.0 {
            match self.fog_sun_second {
                Some((second_index, second_light))
                    if self.fog_sun_second_lum > dimmed_lum
                        || (self.fog_sun_second_lum == dimmed_lum && second_index < index) =>
                {
                    Some(second_light)
                }
                _ => Some(dimmed),
            }
        } else {
            self.fog_sun_second.map(|(_, second)| second)
        }
    }
}

/// How a frame's sky or atmosphere alters its lights without copying the input slice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SunOverride {
    /// Use the frame's lights unchanged.
    None,
    /// Multiply light `index`'s color by `scale` (atmosphere transmittance).
    Dim { index: usize, scale: Vec3 },
    /// Replace all directional lights with this light at shader index 0 (image sky's sun).
    ReplaceDirectionals(RenderLight),
}

/// Effective frame lighting resolved in O(1) from a [`LightSummary`], atmosphere, and image sun.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EffectiveLights {
    pub(crate) sun_override: SunOverride,
    pub(crate) caster: Option<(usize, Vec3, f32)>,
    pub(crate) fog_sun: Option<RenderLight>,
    pub(crate) has_lights: bool,
}

/// Resolves a frame's light override, shadow caster, fog sun, and non-emptiness in O(1).
pub(crate) fn effective_lights(
    summary: &LightSummary,
    atmosphere: Option<&crate::atmosphere::Seen>,
    image_sun: Option<RenderLight>,
) -> EffectiveLights {
    match (atmosphere, image_sun) {
        (Some(seen), _) if seen.dims() => {
            let index = seen.sun_index().expect("a dimming atmosphere has a sun");
            let scale = seen.sunlight();
            // Shadows come from the undimmed lights while the sun is up, so it casts however dim
            // it is; once set (sunlight == 0), it stops casting.
            let caster = if seen.set() {
                summary.shadow_caster_without(index)
            } else {
                summary.shadow_caster
            };
            let fog_sun = summary.fog_sun_dimmed(index, scale);
            EffectiveLights {
                sun_override: SunOverride::Dim { index, scale },
                caster,
                fog_sun,
                has_lights: summary.total_count > 0,
            }
        }
        (_, Some(sun)) => {
            let caster = sun
                .shadow_distance
                .filter(|&distance| distance > 0.0 && distance.is_finite())
                .and_then(|distance| {
                    let direction = sun.direction.try_normalize()?;
                    sun.color
                        .cmpgt(Vec3::ZERO)
                        .any()
                        .then_some((0, direction, distance))
                });
            let fog_sun = (sun.color.dot(LUMINANCE) > 0.0
                && sun.direction.try_normalize().is_some())
            .then_some(sun);
            EffectiveLights {
                sun_override: SunOverride::ReplaceDirectionals(sun),
                caster,
                fog_sun,
                has_lights: true,
            }
        }
        _ => EffectiveLights {
            sun_override: SunOverride::None,
            caster: summary.shadow_caster,
            fog_sun: summary.fog_sun.map(|(_, light)| light),
            has_lights: summary.total_count > 0,
        },
    }
}

/// How a light shines.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RenderLightKind {
    /// From far away, all one way, like the sun. Intensity in lux, as it reaches a surface facing
    /// it.
    Directional,
    /// From a point, every way alike. Intensity in candela, falling off with the distance squared.
    Point,
    /// From a point, in a cone round its direction. Fully lit within `inner`, fading to nothing at
    /// `outer`. Both are angles from the direction in radians, and `outer` is the larger. Intensity
    /// in candela.
    Spot { inner: f32, outer: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderLight {
    pub kind: RenderLightKind,
    /// In the world. Ignored for a directional light.
    pub position: Vec3,
    /// A unit vector in the world. Ignored for a point light.
    pub direction: Vec3,
    /// Linear RGB times intensity, in lux or candela as the kind says.
    pub color: Vec3,
    /// How far the light reaches. Its falloff eases to 0 there, as KHR_lights_punctual recommends.
    /// `None` reaches as far as the falloff takes it. Ignored for a directional light.
    pub range: Option<f32>,
    /// How far ahead of the view the light casts shadows, in world units. `None` casts
    /// none.
    ///
    /// Only the frame's brightest such light casts them (the first, among equals). The shadows are
    /// in cascades fitted to the view. Past them, to ten times as far, only what holds still casts,
    /// and coarsely.
    ///
    /// A point or spot light casts them while what it lights is nearer than this to the view,
    /// fading over the last tenth. Those that light the view most have maps, as many as fit
    /// ([`ShadowQuality`](crate::ShadowQuality)).
    pub shadow_distance: Option<f32>,
    /// Radius of the sphere a point or spot light shines from, in world units, or half the angle a
    /// directional light's disk spans, in radians. 0 or more, and 0 for a light of no size.
    pub size: f32,
}

impl RenderLight {
    /// Whether the light lights everywhere, so no cluster bins it. That's a directional light, or
    /// one whose range isn't a finite number above 0.
    pub(crate) fn everywhere(&self) -> bool {
        self.kind == RenderLightKind::Directional
            || !self
                .range
                .is_some_and(|range| range > 0.0 && range.is_finite())
    }
}

/// The index of `lights[i]` as shaders read them, if a frame keeps all of `lights`: those
/// [`RenderLight::everywhere`] first, then the rest, each in order.
///
/// # Panics
///
/// - `i` is past the lights.
/// - There are 2^32 lights or more.
#[cfg(test)]
pub(crate) fn shader_index(lights: &[RenderLight], i: usize) -> u32 {
    let everywhere = lights[i].everywhere();
    let alike = (lights[..i].iter())
        .filter(|light| light.everywhere() == everywhere)
        .count();
    let before = if everywhere {
        0
    } else {
        lights.iter().filter(|light| light.everywhere()).count()
    };
    u32::try_from(before + alike).expect("fewer than 2^32 lights")
}

/// `Light` in `shaders/mesh.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, NoUninit)]
pub(crate) struct GpuLight {
    position: Vec3,
    /// 0 for directional, 1 for point, 2 for spot.
    kind: u32,
    direction: Vec3,
    /// 1 over the range, or 0 for none.
    inverse_range: f32,
    color: Vec3,
    /// A spot's cosine from its direction is scaled, then offset, then clamped to 0..1 and squared,
    /// like KHR_lights_punctual's reference. 0 and 1 for other kinds.
    angle_scale: f32,
    angle_offset: f32,
    /// [`RenderLight::size`], or 0 below [`LEAST_SIZE`].
    size: f32,
    /// Where its shadow's tiles are among a frame's ([`crate::lamps`]), or [`lamps::NONE`]. Until
    /// a frame's lamps are planned, the bits of a point or spot light's shadow distance, 0 for one
    /// that casts none.
    ///
    /// [`lamps::NONE`]: crate::lamps::NONE
    shadow: u32,
}

/// The least size a light is traced with, in world units or radians: a smaller one is a point's. It
/// keeps its light and the chance of a way toward it within an `f32`.
const LEAST_SIZE: f32 = 1e-5;

const _: () = {
    assert!(offset_of!(GpuLight, position) == 0);
    assert!(offset_of!(GpuLight, kind) == 12);
    assert!(offset_of!(GpuLight, direction) == 16);
    assert!(offset_of!(GpuLight, inverse_range) == 28);
    assert!(offset_of!(GpuLight, color) == 32);
    assert!(offset_of!(GpuLight, angle_scale) == 44);
    assert!(offset_of!(GpuLight, angle_offset) == 48);
    assert!(offset_of!(GpuLight, size) == 52);
    assert!(offset_of!(GpuLight, shadow) == 56);
    assert!(size_of::<GpuLight>() == 60);
};

/// The lights as bounce light's probes take them: a lamp that wavers, by the mean of its light over half
/// a second.
///
/// Probes follow a change by what one update's few rays find of it, whose noise each change adds. A torch
/// that flickers would leave its room's light 5% uneven.
#[derive(Debug, Default)]
pub(crate) struct HeldLights {
    lamps: Vec<HeldLamp>,
    /// Those of the frame before.
    before: Vec<HeldLamp>,
    taken: Vec<GpuLight>,
    /// `taken` of the frame before.
    gave: Vec<GpuLight>,
    /// Whether one came, went or was switched in the last frame.
    switched: bool,
    /// Whether they light the world otherwise than in the frame before.
    changed: bool,
    /// Whether the frame's origin has moved since.
    rebased: bool,
}

/// A lamp of [`HeldLights`].
#[derive(Clone, Copy, Debug)]
struct HeldLamp {
    /// As the last frame had it, and for how many frames before that it gave as much light.
    last: GpuLight,
    still: u32,
    mean: Vec3,
    /// The light probes take.
    taken: Vec3,
}

impl HeldLamp {
    /// The frames over which its light averages.
    const FRAMES: f32 = 30.0;
    /// Those after which one that no longer changes gives what it gives.
    const STILL: u32 = 15;
    /// The share by which its light must be off what probes take for it to have been switched. It then
    /// gives what it gives: at once where it held still and brightens, as a flash does, else after
    /// `BLINKS` frames, for one that's back by then.
    const SWITCHES: f32 = 0.4;
    const BLINKS: u32 = 4;
    /// The share by which its mean must be off what probes take for them to follow it.
    const LEAST: f32 = 0.05;
    /// The world units within which a lamp of the same shape is the same one, moved.
    const MOVES: f32 = 1.0;
    /// The world units by which rounding may put one off where it was as the frame's origin moves.
    const BARELY: f32 = 1.0 / 512.0;
    /// Among how many lamps of the last frame it's looked for, as others come and go.
    const AMONG: usize = 8;

    fn new(light: GpuLight) -> Self {
        Self {
            last: light,
            still: Self::STILL,
            mean: light.color,
            taken: light.color,
        }
    }

    fn is(&self, light: &GpuLight) -> bool {
        let shape = |light: &GpuLight| {
            let GpuLight {
                kind,
                inverse_range,
                angle_scale,
                angle_offset,
                size,
                ..
            } = *light;
            (kind, [inverse_range, angle_scale, angle_offset, size])
        };
        shape(&self.last) == shape(light) && self.last.place().distance(light.place()) < Self::MOVES
    }

    /// Takes the frame's `light`, and says whether it was switched.
    fn step(&mut self, light: GpuLight) -> bool {
        let now = light.color;
        // How far apart two lights are, as a share of the brighter.
        let apart = |a: Vec3, b: Vec3| {
            let brighter = a.abs().max(b.abs()).max_element();
            (a - b).abs().max_element() / brighter.max(f32::MIN_POSITIVE)
        };
        let rested = self.still >= Self::STILL;
        let changes = self.last.color != now;
        self.still = match changes {
            true => 0,
            false => self.still.saturating_add(1),
        };
        self.last = light;
        self.mean += (now - self.mean) / Self::FRAMES;
        let far = apart(now, self.taken) > Self::SWITCHES;
        let flashes = far && rested && now.max_element() > self.taken.max_element();
        let holds = far && self.still == Self::BLINKS;
        if holds || self.still >= Self::STILL {
            (self.mean, self.taken) = (now, now);
        } else if flashes {
            self.taken = now;
        } else if changes && apart(self.mean, self.taken) > Self::LEAST {
            self.taken = self.mean;
        }
        flashes || holds
    }
}

impl HeldLights {
    /// Moves them into the space of a frame whose origin is `by` past the last frame's, so that they're
    /// the same lamps there.
    pub(crate) fn moved(&mut self, by: Vec3) {
        for light in &mut self.taken {
            light.position -= by;
        }
        for lamp in &mut self.lamps {
            lamp.last.position -= by;
        }
        self.rebased = true;
    }

    /// Takes a frame's `lights`, and gives them as probes take them.
    pub(crate) fn step(&mut self, lights: &[GpuLight]) -> &[GpuLight] {
        std::mem::swap(&mut self.lamps, &mut self.before);
        std::mem::swap(&mut self.taken, &mut self.gave);
        self.lamps.clear();
        self.taken.clear();
        self.switched = false;
        let mut before = self.before.as_slice();
        for &light in lights {
            let mut among = before.iter().take(HeldLamp::AMONG);
            let mut lamp = match among.position(|lamp| lamp.is(&light)) {
                Some(gone) => {
                    self.switched |= gone > 0;
                    let lamp = before[gone];
                    before = &before[gone + 1..];
                    lamp
                }
                None => {
                    self.switched = true;
                    HeldLamp::new(light)
                }
            };
            // A sun that comes, goes or turns is looked for by new rays.
            let color = match light.kind {
                0 => light.color,
                _ => {
                    self.switched |= lamp.step(light);
                    lamp.taken
                }
            };
            self.lamps.push(lamp);
            self.taken.push(GpuLight { color, ..light });
        }
        self.switched |= !before.is_empty();
        let barely = match std::mem::take(&mut self.rebased) {
            true => HeldLamp::BARELY,
            false => 0.0,
        };
        self.changed = self.taken.len() != self.gave.len()
            || (self.taken.iter().zip(&self.gave)).any(|(now, before)| {
                let there = GpuLight {
                    position: before.position,
                    ..*now
                };
                now.place().distance(before.place()) > barely || there.given() != before.given()
            });
        &self.taken
    }

    /// Whether at least half of them are among `lights`, wherever they shine as brightly or not.
    pub(crate) fn hold_most(&self, lights: &[GpuLight]) -> bool {
        let mut left = self.lamps.as_slice();
        let mut held = 0;
        for light in lights {
            let mut among = left.iter().take(HeldLamp::AMONG);
            if let Some(gone) = among.position(|lamp| lamp.is(light)) {
                left = &left[gone + 1..];
                held += 1;
            }
        }
        2 * held >= lights.len().max(self.lamps.len())
    }

    /// Whether one came, went or was switched in the last frame.
    pub(crate) fn switched(&self) -> bool {
        self.switched
    }

    /// Them as [`step`](Self::step) last gave them.
    pub(crate) fn taken(&self) -> &[GpuLight] {
        &self.taken
    }

    /// Whether they give off or stand otherwise than in the frame before, as probes take them.
    pub(crate) fn changed(&self) -> bool {
        self.changed
    }

    /// The most bytes of them that a frame of as many `lights` uploads.
    pub(crate) fn upload_bytes(lights: &[GpuLight]) -> u64 {
        (size_of_val(lights) as u64).next_multiple_of(16)
    }
}

impl GpuLight {
    /// Its bytes before [`shadow`](Self::shadow): what it gives off, its color rounded to within 0.4%.
    ///
    /// An atmosphere dims the sun by the viewer's height, some 0.001% for each half meter climbed.
    pub(crate) fn given(&self) -> [u8; offset_of!(Self, shadow)] {
        let rounded = |part: f32| f32::from_bits(part.to_bits().wrapping_add(1 << 15) & !0xFFFF);
        let given = Self {
            color: Vec3::from_array(self.color.to_array().map(rounded)),
            ..*self
        };
        let mut bytes = [0; offset_of!(Self, shadow)];
        bytes.copy_from_slice(&bytemuck::bytes_of(&given)[..offset_of!(Self, shadow)]);
        bytes
    }

    /// The luminance a directional light gives a surface that faces it, along its way. 0 for a lamp.
    pub(crate) fn sunlight(&self) -> Vec3 {
        match self.kind {
            0 => self.direction * self.color.dot(Vec3::new(0.2126, 0.7152, 0.0722)),
            _ => Vec3::ZERO,
        }
    }

    pub(crate) fn new(light: &RenderLight) -> Self {
        let (kind, angle_scale, angle_offset) = match light.kind {
            RenderLightKind::Directional => (0, 0.0, 1.0),
            RenderLightKind::Point => (1, 0.0, 1.0),
            RenderLightKind::Spot { inner, outer } => {
                let (inner, outer) = (libm::cosf(inner), libm::cosf(outer));
                // Kept off 0 where the cone's edges meet, like the reference.
                let scale = 1.0 / (inner - outer).max(0.001);
                (2, scale, -outer * scale)
            }
        };
        // An infinite range gives 0, the same as no range.
        let inverse_range = light
            .range
            .filter(|&range| range > 0.0)
            .map_or(0.0, |range| 1.0 / range);
        Self {
            position: light.position,
            kind,
            direction: light.direction,
            inverse_range,
            color: light.color,
            angle_scale,
            angle_offset,
            size: if light.size >= LEAST_SIZE {
                light.size
            } else {
                0.0
            },
            shadow: match light.kind {
                RenderLightKind::Directional => 0,
                _ => light.shadow_distance.unwrap_or(0.0).to_bits(),
            },
        }
    }

    /// Whether it has a size, so that traced paths may meet it.
    pub(crate) fn sized(&self) -> bool {
        self.size > 0.0
    }

    /// Where it shines from, or 0 for a directional light, which shines from nowhere.
    fn place(&self) -> Vec3 {
        match self.kind {
            0 => Vec3::ZERO,
            _ => self.position,
        }
    }

    pub(crate) fn position(&self) -> Vec3 {
        self.position
    }

    pub(crate) fn color(&self) -> Vec3 {
        self.color
    }

    pub(crate) fn size(&self) -> f32 {
        self.size
    }

    /// How far it reaches. `None` for as far as its falloff takes it.
    pub(crate) fn range(&self) -> Option<f32> {
        (self.inverse_range > 0.0).then(|| 1.0 / self.inverse_range)
    }

    /// A spot's outer angle's cosine, and the way it shines.
    pub(crate) fn cone(&self) -> Option<(f32, Vec3)> {
        (self.kind == 2).then(|| (-self.angle_offset / self.angle_scale, self.direction))
    }

    /// Takes the shadow distance of a point or spot light that casts, leaving it without a shadow
    /// until [`GpuLight::set_shadow`].
    pub(crate) fn take_shadow_distance(&mut self) -> Option<f32> {
        let distance = f32::from_bits(std::mem::replace(&mut self.shadow, crate::lamps::NONE));
        (self.kind != 0 && distance > 0.0 && distance.is_finite()).then_some(distance)
    }

    pub(crate) fn set_shadow(&mut self, shadow: u32) {
        self.shadow = shadow;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lamps that dim, move or go out leave a world lit as it was, until half of them have gone or as many
    /// others came.
    #[test]
    fn most_lamps_are_held_until_half_have_gone() {
        let lamp = |x: f32, color: f32| {
            GpuLight::new(&RenderLight {
                kind: RenderLightKind::Point,
                position: Vec3::new(x, 1.0, 0.0),
                direction: Vec3::NEG_Y,
                color: Vec3::splat(color),
                range: Some(8.0),
                shadow_distance: None,
                size: 0.0,
            })
        };
        let mut held = HeldLights::default();
        assert!(held.hold_most(&[]) && !held.hold_most(&[lamp(0.0, 1.0)]));
        held.step(&[lamp(0.0, 1.0), lamp(4.0, 1.0), lamp(8.0, 1.0)]);
        for (lights, holds) in [
            (&[lamp(0.5, 0.0), lamp(4.0, 3.0), lamp(8.0, 1.0)][..], true),
            (&[lamp(0.0, 1.0), lamp(8.0, 1.0)], true),
            (&[lamp(4.0, 1.0)], false),
            (&[lamp(20.0, 1.0), lamp(24.0, 1.0), lamp(28.0, 1.0)], false),
            (&[], false),
        ] {
            assert_eq!(held.hold_most(lights), holds, "{lights:?}");
        }
    }

    /// Probes take a torch that flickers by its mean, though it's carried, and lamps that come, switch or
    /// dim beside it as they are.
    #[test]
    fn a_lamp_that_flickers_is_held_by_its_mean() {
        let lamp = |x: f32, color: f32| {
            GpuLight::new(&RenderLight {
                kind: RenderLightKind::Point,
                position: Vec3::new(x, 1.0, 0.0),
                direction: Vec3::NEG_Y,
                color: Vec3::splat(color),
                range: Some(8.0),
                shadow_distance: None,
                size: 0.0,
            })
        };
        let mut held = HeldLights::default();
        let mut step = |lights: &[GpuLight]| -> Vec<(f32, f32)> {
            let taken = held.step(lights);
            (taken.iter())
                .map(|light| (light.position.x, light.color.x))
                .collect()
        };
        assert_eq!(step(&[lamp(0.0, 4.0)]), [(0.0, 4.0)]);
        let torch = |frame: u32| {
            let sign = if frame.is_multiple_of(2) { 1.0 } else { -1.0 };
            lamp(0.01 * frame as f32, 4.0 + 0.6 * sign)
        };
        for frame in 0..200 {
            let lights = [lamp(9.0, 2.0), torch(frame), lamp(5.0, 1.0)];
            let taken = match frame {
                0..100 => step(&lights[1..2]),
                // Two others come, one of them before it.
                _ => step(&lights),
            };
            let at = usize::from(taken.len() > 1);
            assert_eq!(taken[at], (lights[1].position.x, 4.0), "on frame {frame}");
            if at == 1 {
                assert_eq!([taken[0], taken[2]], [(9.0, 2.0), (5.0, 1.0)]);
            }
        }
        // One goes, one dims by a third, and the last is switched on.
        let lights = |on: f32| [torch(200), lamp(5.0, 0.67), lamp(7.0, on)];
        step(&lights(0.0));
        let dims = (0..HeldLamp::STILL).map(|_| step(&lights(3.0))[1].1);
        let dims = dims.collect::<Vec<_>>();
        assert!(
            dims.is_sorted_by(|a, b| a >= b) && dims[0] == 1.0,
            "{dims:?}"
        );
        assert_eq!(step(&lights(3.0))[1..], [(5.0, 0.67), (7.0, 3.0)]);
        // One that goes dark for a few frames at a time gives as much as it does on average, and nothing
        // soon after it goes out.
        let blinks = (0..600).map(|frame| if frame % 11 < 8 { 3.0 } else { 0.0 });
        let given = blinks.clone().sum::<f32>();
        let taken = blinks.map(|on| step(&[lamp(0.0, on)])[0].1).sum::<f32>();
        let share = taken / given;
        assert!((0.9..1.1).contains(&share), "{share} of a blinking lamp's");
        let goes = (0..=HeldLamp::BLINKS).map(|_| step(&[lamp(0.0, 0.0)])[0].1);
        assert_eq!(goes.last(), Some(0.0));
        // No lights are none.
        assert_eq!(step(&[]), []);
    }

    /// Lamps that hold still stay as they are where the frame's origin moves, though their places round
    /// otherwise from the new one, and one that moves doesn't.
    #[test]
    fn lamps_are_held_where_the_origin_moves() {
        let lights = |origin: f64, moved: f64| {
            let light = |kind, x: f64| {
                GpuLight::new(&RenderLight {
                    kind,
                    position: Vec3::new((x - origin) as f32, 1.0, 0.0),
                    direction: Vec3::NEG_Y,
                    color: Vec3::ONE,
                    range: Some(8.0),
                    shadow_distance: None,
                    size: 0.0,
                })
            };
            let lamps = [900.1, 1000.7 + moved].map(|x| light(RenderLightKind::Point, x));
            [
                light(RenderLightKind::Directional, origin),
                lamps[0],
                lamps[1],
            ]
        };
        let mut held = HeldLights::default();
        held.step(&lights(0.0, 0.0));
        assert!(held.changed() && held.switched());
        held.step(&lights(0.0, 0.0));
        assert!(!held.changed() && !held.switched());
        held.moved(1024.0 * Vec3::X);
        held.step(&lights(1024.0, 0.0));
        assert!(!held.changed() && !held.switched());
        held.step(&lights(1024.0, 1e-3));
        assert!(held.changed() && !held.switched());
    }

    /// Per KHR_lights_punctual's reference. A light without a range reaches as far as its falloff.
    #[test]
    fn a_spots_cone_fades_between_its_angles() {
        let spot = RenderLight {
            kind: RenderLightKind::Spot {
                inner: 0.2,
                outer: 0.5,
            },
            position: Vec3::ZERO,
            direction: Vec3::NEG_Z,
            color: Vec3::ONE,
            range: Some(4.0),
            shadow_distance: None,
            size: 0.0,
        };
        let gpu = GpuLight::new(&spot);
        let fade =
            |angle: f32| (libm::cosf(angle) * gpu.angle_scale + gpu.angle_offset).clamp(0.0, 1.0);
        assert!((fade(0.2) - 1.0).abs() < 1e-5, "{}", fade(0.2));
        assert!(fade(0.5).abs() < 1e-5, "{}", fade(0.5));
        assert!(fade(0.35) > 0.0 && fade(0.35) < 1.0);
        assert_eq!((gpu.kind, gpu.inverse_range), (2, 0.25));
        let point = GpuLight::new(&RenderLight {
            kind: RenderLightKind::Point,
            range: None,
            ..spot
        });
        assert_eq!(
            (
                point.kind,
                point.inverse_range,
                point.angle_scale,
                point.angle_offset
            ),
            (1, 0.0, 0.0, 1.0)
        );
    }

    /// First come the lights that are directional, or have a range of `None`, 0 or infinity. Then
    /// the rest, each in order.
    #[test]
    fn lights_that_light_everywhere_come_first() {
        let point = |range| RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::ZERO,
            direction: Vec3::NEG_Z,
            color: Vec3::ONE,
            range,
            shadow_distance: None,
            size: 0.0,
        };
        let lights = [
            point(Some(2.0)),
            RenderLight {
                kind: RenderLightKind::Directional,
                ..point(Some(2.0))
            },
            point(Some(3.0)),
            point(None),
            point(Some(0.0)),
            point(Some(f32::INFINITY)),
            RenderLight {
                kind: RenderLightKind::Spot {
                    inner: 0.1,
                    outer: 0.2,
                },
                ..point(Some(1.0))
            },
        ];
        let order: Vec<u32> = (0..lights.len())
            .map(|i| shader_index(&lights, i))
            .collect();
        assert_eq!(order, [4, 0, 5, 1, 2, 3, 6]);
    }

    /// Single-pass `LightSummary` and `effective_lights` match scanning each consumer's lights
    /// across normal frames, risen/dimmed atmospheres, set atmospheres, and image-sky suns.
    #[test]
    fn light_summary_matches_individual_scanners_including_atmosphere_set_and_image_sun() {
        use gg_core::math::{DVec3, Quat};

        use crate::atmosphere::{Atmosphere, Seen};
        use crate::{Projection, Viewpoint, fog, shadow};

        let dir = |direction: Vec3, color: Vec3, shadow_distance: Option<f32>| RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction,
            color,
            range: None,
            shadow_distance,
            size: 0.0,
        };
        let point = RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::new(1.0, 2.0, 3.0),
            direction: Vec3::NEG_Z,
            color: Vec3::splat(999.0),
            range: Some(5.0),
            shadow_distance: Some(100.0),
            size: 0.0,
        };
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 2.0, 0.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
        };

        // Independent reference scanners mirroring the original multi-pass code.
        let ref_shadow_caster = |slice: &[RenderLight]| -> Option<(usize, Vec3, f32)> {
            slice
                .iter()
                .enumerate()
                .filter_map(|(i, l)| {
                    let dist = l.shadow_distance?;
                    let dir = l.direction.try_normalize()?;
                    (l.kind == RenderLightKind::Directional
                        && l.color.cmpgt(Vec3::ZERO).any()
                        && dist > 0.0
                        && dist.is_finite())
                    .then_some((i, dir, dist))
                })
                .reduce(|best, next| {
                    if slice[next.0].color.dot(LUMINANCE) > slice[best.0].color.dot(LUMINANCE) {
                        next
                    } else {
                        best
                    }
                })
        };
        let ref_fog_sun = |slice: &[RenderLight]| -> Option<RenderLight> {
            slice
                .iter()
                .copied()
                .filter(|l| {
                    l.kind == RenderLightKind::Directional
                        && l.color.dot(LUMINANCE) > 0.0
                        && l.direction.try_normalize().is_some()
                })
                .reduce(|best, next| {
                    if next.color.dot(LUMINANCE) > best.color.dot(LUMINANCE) {
                        next
                    } else {
                        best
                    }
                })
        };

        // Case 1: Mixed lights with ties, invalid directionals, and distinct runner-ups.
        let lights = [
            point,
            dir(Vec3::ZERO, Vec3::splat(500.0), Some(80.0)),
            dir(Vec3::NEG_Y, Vec3::ZERO, Some(80.0)),
            dir(Vec3::NEG_Y, Vec3::splat(10.0), Some(f32::INFINITY)),
            dir(Vec3::new(0.0, -1.0, 0.0), Vec3::splat(20.0), Some(40.0)),
            dir(Vec3::new(0.0, -0.5, -0.5), Vec3::splat(100.0), Some(60.0)),
            dir(Vec3::new(0.0, -1.0, 0.0), Vec3::splat(20.0), Some(30.0)),
        ];
        let summary = LightSummary::scan(&lights);
        assert_eq!(summary.total_count, lights.len());
        assert_eq!(summary.shining_directional_count, 4);
        assert_eq!(summary.brightest_directional.map(|s| s.index), Some(5));
        assert_eq!(summary.shadow_caster, ref_shadow_caster(&lights));
        assert_eq!(summary.shadow_caster, shadow::caster(&lights));
        assert_eq!(summary.fog_sun.map(|(_, l)| l), ref_fog_sun(&lights));
        assert_eq!(summary.fog_sun.map(|(_, l)| l), fog::sun_light(&lights));
        assert_eq!(summary.shadow_caster.map(|(i, ..)| i), Some(5));
        assert_eq!(summary.shadow_caster_second.map(|(i, ..)| i), Some(4));

        // Case 2: Risen atmosphere — sun stays caster even if dimmed, fog picks brightest dimmed.
        let low_lights = [
            point,
            // Runner-up: brightness 50, casts at 35.
            dir(Vec3::NEG_Y, Vec3::splat(50.0), Some(35.0)),
            // Sun: brightness 60, very near horizon so transmittance dims it well below 50.
            dir(Vec3::new(-1.0, -0.005, 0.0), Vec3::splat(60.0), Some(90.0)),
        ];
        let low_summary = LightSummary::scan(&low_lights);
        let seen = Seen::new(Atmosphere::EARTH, &low_summary, &viewpoint);
        assert!(seen.dims() && !seen.set());
        let EffectiveLights {
            sun_override: override_kind,
            caster,
            fog_sun,
            has_lights,
        } = effective_lights(&low_summary, Some(&seen), None);
        assert!(has_lights);
        assert_eq!(
            override_kind,
            SunOverride::Dim {
                index: 2,
                scale: seen.sunlight(),
            }
        );
        // Undimmed lights decide shadows while the sun is up.
        assert_eq!(caster, ref_shadow_caster(&low_lights));
        let mut dimmed = low_lights.to_vec();
        dimmed[2].color *= seen.sunlight();
        assert_eq!(fog_sun, ref_fog_sun(&dimmed));
        assert_eq!(
            fog_sun,
            Some(low_lights[1]),
            "dimmed horizon sun yields fog to brighter runner-up"
        );

        // Exact tie after dimming preserves earlier index order.
        let tie_before = [
            dir(Vec3::NEG_Y, Vec3::splat(40.0), None),
            dir(Vec3::NEG_X, Vec3::splat(20.0), None),
        ];
        let tie_before_summary = LightSummary::scan(&tie_before);
        let mut tie_dimmed = tie_before.to_vec();
        tie_dimmed[0].color *= Vec3::splat(0.5);
        assert_eq!(
            tie_before_summary.fog_sun_dimmed(0, Vec3::splat(0.5)),
            ref_fog_sun(&tie_dimmed)
        );
        let tie_after = [
            dir(Vec3::NEG_X, Vec3::splat(20.0), None),
            dir(Vec3::NEG_Y, Vec3::splat(40.0), None),
        ];
        let tie_after_summary = LightSummary::scan(&tie_after);
        let mut tie_after_dimmed = tie_after.to_vec();
        tie_after_dimmed[1].color *= Vec3::splat(0.5);
        assert_eq!(
            tie_after_summary.fog_sun_dimmed(1, Vec3::splat(0.5)),
            ref_fog_sun(&tie_after_dimmed)
        );

        // Case 3: Set atmosphere — sun drops out of both shadows and fog, runner-up takes over.
        let night_lights = [
            dir(Vec3::NEG_Y, Vec3::splat(15.0), Some(25.0)),
            // Below horizon (+Y > 0 means -direction.y < 0).
            dir(Vec3::new(1.0, 0.2, 0.0), Vec3::splat(100.0), Some(80.0)),
            dir(Vec3::NEG_Y, Vec3::splat(15.0), Some(10.0)),
        ];
        let night_summary = LightSummary::scan(&night_lights);
        let night = Seen::new(Atmosphere::EARTH, &night_summary, &viewpoint);
        assert!(night.dims() && night.set());
        let EffectiveLights {
            sun_override: override_kind,
            caster,
            fog_sun,
            has_lights,
        } = effective_lights(&night_summary, Some(&night), None);
        assert!(has_lights);
        assert_eq!(
            override_kind,
            SunOverride::Dim {
                index: 1,
                scale: Vec3::ZERO,
            }
        );
        let mut dimmed_night = night_lights.to_vec();
        dimmed_night[1].color = Vec3::ZERO;
        assert_eq!(caster, ref_shadow_caster(&dimmed_night));
        assert_eq!(caster.map(|(i, ..)| i), Some(0), "first runner-up wins tie");
        assert_eq!(fog_sun, ref_fog_sun(&dimmed_night));
        assert_eq!(fog_sun, Some(night_lights[0]));

        // Case 4: Set atmosphere where brightest sun didn't cast shadows — existing caster stays.
        let non_casting_sun = [
            dir(Vec3::NEG_Y, Vec3::splat(15.0), Some(25.0)),
            dir(Vec3::new(1.0, 0.2, 0.0), Vec3::splat(100.0), None),
        ];
        let nc_summary = LightSummary::scan(&non_casting_sun);
        let nc_night = Seen::new(Atmosphere::EARTH, &nc_summary, &viewpoint);
        assert!(nc_night.set());
        let EffectiveLights {
            caster, fog_sun, ..
        } = effective_lights(&nc_summary, Some(&nc_night), None);
        assert_eq!(caster.map(|(i, ..)| i), Some(0));
        assert_eq!(fog_sun, Some(non_casting_sun[0]));

        // Case 5: Image sky sun replaces all directional lights at index 0.
        let sky_sun = dir(Vec3::new(0.0, -2.0, 0.0), Vec3::splat(42.0), Some(55.0));
        let mut replaced = vec![sky_sun];
        replaced.extend(
            lights
                .iter()
                .copied()
                .filter(|l| l.kind != RenderLightKind::Directional),
        );
        let EffectiveLights {
            sun_override: override_kind,
            caster,
            fog_sun,
            has_lights,
        } = effective_lights(&summary, None, Some(sky_sun));
        assert_eq!(override_kind, SunOverride::ReplaceDirectionals(sky_sun));
        assert_eq!(caster, ref_shadow_caster(&replaced));
        assert_eq!(caster, Some((0, Vec3::NEG_Y, 55.0)));
        assert_eq!(fog_sun, ref_fog_sun(&replaced));
        assert_eq!(fog_sun, Some(sky_sun));
        assert!(has_lights);

        // Non-casting dark image sky sun gives no caster and no fog sun, still non-empty.
        let dark_sun = dir(Vec3::NEG_Y, Vec3::ZERO, Some(55.0));
        let EffectiveLights {
            caster,
            fog_sun,
            has_lights,
            ..
        } = effective_lights(&summary, None, Some(dark_sun));
        assert_eq!(caster, None);
        assert_eq!(fog_sun, None);
        assert!(has_lights);
    }
}
