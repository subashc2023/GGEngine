//! Lights: the component that lights a world's models, and the lights a frame's shading takes from
//! the world.

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use gg_core::math::{DVec3, Vec3};

use crate::interpolation::DrawnTransforms;
use crate::interpolation::Past;
use crate::placed::Placements;
use crate::{Component, Parent, Reflect, Transform, World};

/// How a [`Light`] shines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum LightKind {
    /// Shines all one way along the entity's -Z, like the sun.
    ///
    /// Its intensity is in lux: what reaches a surface facing it, at any position. Under an image
    /// sky with a sun, it gives way to that sun; see [`Sky::Image`](crate::Sky::Image).
    #[default]
    Directional,
    /// Shines from the entity, every way alike. Its intensity is in candela, falling with the
    /// square of distance.
    Point,
    /// Shines from the entity in a cone round -Z.
    ///
    /// It is full inside the inner angle and fades to nothing at the outer angle. Its intensity is
    /// in candela, like a point light's.
    Spot,
}

/// A KHR_lights_punctual light.
///
/// It lights the world's models from where its entity draws, facing the way the entity faces.
/// Ancestors carry it.
///
/// - Materials shade by every light each frame, following glTF's metallic-roughness model, scaled
///   by the environment's exposure. A frame keeps at most 4,096 lights: past that, the shadows'
///   caster, then directional lights, then those nearest the view.
/// - Without lights, models draw unlit in base colors.
/// - An entity with a light but no [`Transform`] lights nothing.
/// - A model's nodes have the lights its file gives them.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Light {
    /// How it shines: directional, from a point, or as a spot.
    pub kind: LightKind,
    /// Its color, in linear RGB.
    #[reflect(color, default = Vec3::ONE)]
    pub color: Vec3,
    /// Lux for a directional light, candela for the rest.
    ///
    /// The default is 100,000: a sunny day. An [`Environment`]'s default exposure suits that.
    ///
    /// [`Environment`]: crate::Environment
    #[reflect(min = 0.0, default = 100_000.0)]
    pub intensity: f32,
    /// Reach of a point or spot light in world units. Its falloff eases to zero there. `None`
    /// means as far as the falloff goes.
    pub range: Option<f32>,
    /// Angle from -Z within which a spot is at full strength. It is at most the outer cone's
    /// angle: a larger one counts as that.
    #[reflect(degrees, min = 0.0, default = 0.0)]
    pub inner_cone: f32,
    /// Angle from -Z where a spot fades to nothing. It is at most a quarter turn: a larger one
    /// counts as that.
    #[reflect(degrees, min = 0.0, default = FRAC_PI_4)]
    pub outer_cone: f32,
    /// Whether it casts shadows.
    ///
    /// Only a world's brightest directional light does. Point and spot lights cast none yet.
    /// Opaque things between the light and a model shade the model, out to the shadow distance.
    #[reflect(default = true)]
    pub shadows: bool,
    /// Shadow reach ahead of the camera in world units. Shadows fade over its last tenth. A
    /// farther reach is less sharp, because the shadow maps spread wider.
    #[reflect(min = 0.0, default = 100.0)]
    pub shadow_distance: f32,
}

impl Default for Light {
    /// A white directional light as bright as the sun on a sunny day, casting shadows 100 units
    /// ahead of the camera.
    fn default() -> Self {
        Self {
            kind: LightKind::Directional,
            color: Vec3::ONE,
            intensity: 100_000.0,
            range: None,
            inner_cone: 0.0,
            outer_cone: FRAC_PI_4,
            shadows: true,
            shadow_distance: 100.0,
        }
    }
}

impl Light {
    /// Returns the light the renderer shades with, at `position` from the frame's origin, along
    /// `direction`.
    fn lit(&self, position: Vec3, direction: Vec3) -> gg_renderer::RenderLight {
        // KHR_lights_punctual keeps a spot's angles to 0 <= inner < outer <= a quarter turn. The
        // renderer also keeps them apart once inner reaches outer.
        let outer = self.outer_cone.clamp(0.0, FRAC_PI_2);
        let kind = match self.kind {
            LightKind::Directional => gg_renderer::RenderLightKind::Directional,
            LightKind::Point => gg_renderer::RenderLightKind::Point,
            LightKind::Spot => gg_renderer::RenderLightKind::Spot {
                inner: self.inner_cone.clamp(0.0, outer),
                outer,
            },
        };
        gg_renderer::RenderLight {
            kind,
            position,
            direction,
            color: self.color.max(Vec3::ZERO) * self.intensity.max(0.0),
            range: self.range,
            shadow_distance: self.shadows.then_some(self.shadow_distance),
        }
    }
}

/// The world's lights as frames draw them, kept between frames.
///
/// They are found again only when their inputs change, so a frame with unchanged lights costs
/// nothing.
#[derive(Default)]
pub struct Lit {
    lights: Vec<gg_renderer::RenderLight>,
    /// When the lights were last found: the world's serial, its version and change tick then, and
    /// the frame's origin.
    seen: Option<(u64, u64, u64, DVec3)>,
    /// Whether a light was moving between ticks then. If one was, the next frame finds the lights
    /// again.
    moving: bool,
}

impl Lit {
    /// The lights as last found.
    pub fn lights(&self) -> &[gg_renderer::RenderLight] {
        &self.lights
    }

    /// Finds the lights of `world` like `lights`, for `alpha`, `past`, `placed` and `origin`.
    ///
    /// `started` is the latest tick's change tick. It finds the lights again if any of these hold:
    ///
    /// - The world is another one or has changed rows.
    /// - A light, its transform or its parent changed.
    /// - `placed` placed one again.
    /// - One is moving between ticks, or was last frame.
    /// - `origin` moved.
    ///
    /// Otherwise the lights stay. Its checks cost the lights, not what `placed` placed or moved.
    pub fn find(
        &mut self,
        world: &World,
        past: &Past,
        placed: &Placements,
        (alpha, origin): (f32, DVec3),
        started: u64,
    ) {
        let _zone = gg_core::zone!();
        let (serial, version) = world.version();
        let seen = (self.seen).replace((serial, version, world.change_tick(), origin));
        let (Some(light), Some(transform)) =
            (world.component::<Light>(), world.component::<Transform>())
        else {
            self.lights.clear();
            return;
        };
        let parent = world.component::<Parent>();
        // Every entity with a light, with or without a transform.
        let lit = || {
            let tables = world.tables_holding(light);
            tables.flat_map(|table| table.entities().iter().copied())
        };
        let tables = || {
            let held = world.tables_with(light).iter().map(|&index| index as usize);
            let tables = held.map(|index| (index, &world.tables()[index]));
            tables.filter(|(_, table)| table.has(transform))
        };
        let moved = |(index, table): (usize, &crate::ecs::Table)| {
            let marks = table.changed(transform).expect("it has transforms");
            let blends = alpha < 1.0 && past.from(world, index).is_some();
            !past.instead_of(index).is_empty() || blends && marks.since(started.saturating_sub(1))
        };
        let moving = tables().any(moved) || lit().any(|entity| placed.is_moving(entity));
        let same = seen.is_some_and(|(was, then, tick, from)| {
            let changed = |table: &crate::ecs::Table| {
                let ids = [Some(light), Some(transform), parent].into_iter().flatten();
                ids.filter_map(|id| table.changed(id))
                    .any(|marks| marks.since(tick))
            };
            (was, then, from) == (serial, version, origin)
                && !self.moving
                && !moving
                && !tables().any(|(_, table)| changed(table))
                && !lit().any(|entity| placed.placed_again(entity))
        });
        self.moving = moving;
        if !same {
            lights(world, past, placed, (alpha, origin), &mut self.lights);
        }
    }
}

/// Replaces `lit` with the lights of `world` drawn `alpha` of the way on from `past`, placed by
/// `placed`.
///
/// Each light is where its entity draws, from the frame's `origin`. It shines along the entity's
/// -Z as the entity then faces.
pub(crate) fn lights(
    world: &World,
    past: &Past,
    placed: &Placements,
    (alpha, origin): (f32, DVec3),
    lit: &mut Vec<gg_renderer::RenderLight>,
) {
    lit.clear();
    let (Some(light), Some(transform)) =
        (world.component::<Light>(), world.component::<Transform>())
    else {
        return;
    };
    let Some(drawn_transforms) = DrawnTransforms::new(world, past, placed, alpha, origin) else {
        return;
    };
    for (index, table) in world.tables().iter().enumerate() {
        if !table.has(transform) {
            continue;
        }
        let lights = table.column::<Light>(light).unwrap_or_default();
        for (row, light) in lights.iter().enumerate() {
            let (position, rotation) = drawn_transforms.position_rotation(index, row);
            lit.push(light.lit((position - origin).as_vec3(), rotation * Vec3::NEG_Z));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::WorldInternal;
    use gg_core::math::Quat;

    use super::*;
    use crate::Entity;

    /// A light shines along its entity's -Z from where the entity draws, at color times intensity.
    /// Its parent carries it. One without a transform lights nothing. A spot's angles stay within a
    /// quarter turn, inner within outer.
    #[test]
    fn lights_shine_from_where_their_entities_draw() {
        let mut world = World::default();
        world.register::<Transform>().expect("registered");
        world.register::<Light>().expect("described");
        let turned = Transform {
            translation: DVec3::new(1.0, 2.0, 3.0),
            rotation: Quat::from_rotation_y(FRAC_PI_2),
            ..Transform::default()
        };
        let parent = world.spawn(turned);
        let spot = Light {
            kind: LightKind::Spot,
            color: Vec3::new(1.0, 0.5, 0.25),
            intensity: 8.0,
            inner_cone: 2.0,
            outer_cone: 3.0,
            ..Light::default()
        };
        let ahead = Transform {
            translation: DVec3::new(0.0, 0.0, -1.0),
            ..Transform::default()
        };
        let child = world.spawn((ahead, spot));
        world.set_parent(child, Some(parent)).expect("parented");
        world.spawn(Light::default());
        let mut lit = vec![];
        lights(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            &mut lit,
        );
        let [light] = lit[..] else {
            panic!("one light with a transform: {lit:?}");
        };
        // A quarter turn about Y takes -Z to -X.
        assert!(
            light.position.abs_diff_eq(Vec3::new(0.0, 2.0, 3.0), 1e-6),
            "{light:?}"
        );
        assert!(light.direction.abs_diff_eq(Vec3::NEG_X, 1e-6), "{light:?}");
        assert_eq!(light.color, Vec3::new(8.0, 4.0, 2.0));
        let gg_renderer::RenderLightKind::Spot { inner, outer } = light.kind else {
            panic!("a spot: {light:?}");
        };
        assert_eq!((inner, outer), (FRAC_PI_2, FRAC_PI_2));
    }

    /// A light that casts shadows hands the renderer its shadow distance; one that doesn't, none.
    #[test]
    fn a_light_casts_shadows_as_far_as_its_distance_unless_it_casts_none() {
        let sun = Light {
            shadow_distance: 30.0,
            ..Light::default()
        };
        let lit = |light: Light| light.lit(Vec3::ZERO, Vec3::NEG_Z).shadow_distance;
        assert_eq!(lit(sun), Some(30.0));
        let shadowless = Light {
            shadows: false,
            ..sun
        };
        assert_eq!(lit(shadowless), None);
    }

    /// Kept lights equal those found afresh, across frames that do each of these:
    ///
    /// - change nothing,
    /// - move a carrier,
    /// - change a light,
    /// - move one, between ticks and after,
    /// - carry one on its way through frames between ticks,
    /// - remove one.
    #[test]
    fn kept_lights_are_found_again_as_they_change() {
        let mut world = World::default();
        let point = Light {
            kind: LightKind::Point,
            ..Light::default()
        };
        let lone = world.spawn((Transform::default(), point));
        let parent = world.spawn(Transform::default());
        let carried = world.spawn((Transform::default(), point));
        world.set_parent(carried, Some(parent)).expect("no cycle");
        world.spawn(Transform::default());
        let (mut past, mut placed, mut kept) =
            (Past::default(), Placements::default(), Lit::default());
        let mut started = 0;
        type Change = fn(&mut World, [Entity; 3]);
        let frames: [(&str, bool, f32, Change); 11] = [
            ("the first", false, 1.0, |_, _| {}),
            ("nothing", false, 1.0, |_, _| {}),
            ("a carrier moved", false, 1.0, |world, [_, parent, _]| {
                world
                    .get_mut::<Transform>(parent)
                    .expect("alive")
                    .translation
                    .x = 2.0;
            }),
            ("a light changed", false, 1.0, |world, [lone, ..]| {
                world.get_mut::<Light>(lone).expect("alive").intensity = 3.0;
            }),
            // Placing leaves a root carrying nothing out of `placed_again`. Only its table's marks
            // say it moved.
            ("one moved", false, 1.0, |world, [lone, ..]| {
                world
                    .get_mut::<Transform>(lone)
                    .expect("alive")
                    .translation
                    .z = 1.0;
            }),
            ("one moved in a tick", true, 0.5, |world, [lone, ..]| {
                world
                    .get_mut::<Transform>(lone)
                    .expect("alive")
                    .translation
                    .y = 4.0;
            }),
            (
                "the frame after the tick that moved it",
                true,
                0.5,
                |_, _| {},
            ),
            (
                "a carrier moved in a tick",
                true,
                0.5,
                |world, [_, parent, _]| {
                    world
                        .get_mut::<Transform>(parent)
                        .expect("alive")
                        .translation
                        .x = 6.0;
                },
            ),
            ("a frame later in that tick", false, 0.75, |_, _| {}),
            ("a frame later still", false, 0.9, |_, _| {}),
            ("one taken away", false, 1.0, |world, [lone, ..]| {
                world.despawn(lone).expect("alive");
            }),
        ];
        for (what, ticks, alpha, change) in frames {
            if ticks {
                past.capture(&mut world);
                started = world.change_tick();
            }
            change(&mut world, [lone, parent, carried]);
            past.resolve(&world);
            placed.place(&world, None);
            placed.draw(&world, &past, alpha, started, None);
            kept.find(&world, &past, &placed, (alpha, DVec3::ZERO), started);
            let mut fresh = Vec::new();
            lights(&world, &past, &placed, (alpha, DVec3::ZERO), &mut fresh);
            assert_eq!(kept.lights(), fresh, "after {what}");
            world.advance();
        }
    }
}
