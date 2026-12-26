//! Environments: the component that says how the game's view shows its world's light and sky.
//!
//! An environment applies from any viewpoint the view sees from. The module also picks which of a
//! world's environments the view renders with, a camera's own first, and mirrors `gg-renderer`'s
//! auto exposure for reflection.

use gg_renderer::{
    AmbientOcclusion, Antialiasing, Atmosphere, AutoExposure, BounceLight, ColorGrading,
    DepthOfField, Fog, Lens, MotionBlur, Reflections, Tonemapper,
};
use tracing::warn;

use crate::codes;
use crate::{Component, Entity, EntityId, Reflect, Sky, World};

/// How the game's view shows its world's light, from any viewpoint.
///
/// A world has one on an entity of its own. A camera may have one too, which applies only while the
/// view sees through that camera, such as a cutscene's grade. The editor's and the tool API's
/// viewports use the one the game's view uses. If a world has several of its own, the view uses
/// the lowest ID and warns (`environment.tie`).
///
/// Without one, a world isn't tonemapped, antialiased, bloomed or graded. So in-range content like
/// 2D sprites shows as drawn, each pixel what's at its center. Lit shading then exposes like the
/// default environment does.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Environment {
    /// Exposure value at ISO 100 (EV100).
    ///
    /// Lit shading scales light (lux, candela) by 1 / (1.2 × 2^EV100), so each step up halves what
    /// shows. 15 (default) suits a sunny day, about 12 an overcast one, and about 7 a lit room.
    /// Unlit content (sprites, text, unlit materials) is unaffected.
    #[reflect(default = 15.0)]
    pub exposure: f32,
    /// Candela per square meter that an emission of 1 gives off: glowing materials' and
    /// [`Emissive`](crate::Emissive)'s.
    ///
    /// Emission is light, exposed as the lights' is. `None` (default) is what shows as 1, white, at
    /// `exposure`: 1.2 × 2^EV100. Give it to change `exposure` without changing how brightly
    /// emitters light beside the lights, or as 1 for emission in candela per square meter, as glTF
    /// has it.
    pub emission_luminance: Option<f32>,
    /// How exposure adapts to the view's light, like eyes do ([`AutoExposure`]).
    ///
    /// The view uses `exposure` until first metered, then moves toward the meter. `None` (default)
    /// keeps `exposure`.
    pub auto_exposure: Option<AutoExposure>,
    /// Maps the view's HDR colors into the shown range. Khronos PBR Neutral by default, which suits
    /// flat art and products. [`Tonemapper::Photographic`] suits worlds lit like real places.
    ///
    /// It maps the world's sprites and text too. A game's canvas shows its colors as given, over
    /// what the tonemapper shows.
    pub tonemapper: Tonemapper,
    /// How the view antialiases.
    ///
    /// - Temporal (default): each frame is drawn a fraction of a pixel off and resolved against
    ///   earlier ones, before tonemapping. A game's canvas is drawn after.
    /// - SMAA: each frame on its own, sharper, with no ghosts.
    /// - None.
    pub antialiasing: Antialiasing,
    /// What shows behind the world in place of the clear color, and lights models from all around
    /// ([`Sky`]). Default: none. An image sky with a non-finite `sky_luminance` or `sky_rotation`
    /// is drawn as none, with a warning (`sky.not_finite`).
    pub sky: Sky,
    /// Candela per square meter that 1 in an image sky's texels stands for.
    ///
    /// Colors are scaled by it before exposure, like light is. 30,000 by default, Filament's
    /// default, which suits a sunny day's exposure. An atmosphere uses its sun's.
    #[reflect(default = 30_000.0)]
    pub sky_luminance: f32,
    /// How far an image sky is turned about +Y, in radians, counterclockwise seen from above.
    ///
    /// What shows behind the world, its light and its sun turn together, so this aims the sun. 0
    /// by default.
    #[reflect(degrees)]
    pub sky_rotation: f32,
    /// Bloom, from 0 for none to 1.
    ///
    /// Before tonemapping and a game's canvas, colors are lerped by this toward a weighted mean of
    /// progressively blurrier copies. Light spreads, and none is added. 0.04 (default) is a subtle
    /// glow round what's far brighter than white.
    #[reflect(min = 0.0, max = 1.0, default = 0.04)]
    pub bloom: f32,
    /// Grading before tonemapping: white balance, contrast, saturation, ASC CDL slope, offset and
    /// power.
    ///
    /// A game's canvas isn't graded. The default, identity, changes nothing.
    pub color_grading: ColorGrading,
    /// How nearby geometry darkens the light from all around (never the lights') at each point:
    /// the sky's, or bounce light's.
    ///
    /// It uses XeGTAO's ambient occlusion from the view's depth. On by default, at XeGTAO's radius
    /// of half a unit. `None` for none. Only perspective views with a sky or bounce light use it.
    #[reflect(default = Some(AmbientOcclusion::default()))]
    pub ambient_occlusion: Option<AmbientOcclusion>,
    /// Light bounced off models into shade, and the sky's light kept off what they cover
    /// ([`BounceLight`]).
    ///
    /// Probes round what the view shows nearest trace the world's models and hold the light
    /// reaching them from every way, which lit shading takes in place of the sky's. `None`
    /// (default) for none. Only perspective views use it, lit by the sky, lights or emitters
    /// alone. It settles over a few seconds, and follows lights and what moves about a second
    /// behind.
    pub bounce_light: Option<BounceLight>,
    /// Height fog, densest low and thinning upward ([`Fog`]).
    ///
    /// The sky lights it (without a sky, its own luminance does), and so does the sun, the
    /// brightest directional light, whose shadows it takes within its volume. Within it too, bounce
    /// light brings the sky's light and the world's as they reach the air. Without it, the sky
    /// lights only air that sees the sky past what's opaque. `None` (default) for none. Fog with a
    /// non-finite number is drawn as none, with a warning (`fog.not_finite`).
    pub fog: Option<Fog>,
    /// Opaque surfaces reflect the view ([`Reflections`]).
    ///
    /// A ray traced through the depth replaces the sky's specular light where it hits, blurred by
    /// roughness. Only perspective views that a sky, bounce light or a light lights use it. `None`
    /// (default) for none, because it costs a trace per pixel and two view-sized images. The cost is
    /// worth it for glossy surfaces.
    pub reflections: Option<Reflections>,
    /// Blur by distance from a focus, before a game's canvas ([`DepthOfField`]). `None`
    /// (default) for none.
    pub depth_of_field: Option<DepthOfField>,
    /// Blur along motion while the shutter's open, before a game's canvas ([`MotionBlur`]).
    /// `None` (default) for none.
    pub motion_blur: Option<MotionBlur>,
    /// Lens and film effects, before a game's canvas: vignette, chromatic aberration, film grain.
    /// None by default.
    pub lens: Lens,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            exposure: 15.0,
            emission_luminance: None,
            auto_exposure: None,
            tonemapper: Tonemapper::default(),
            antialiasing: Antialiasing::default(),
            sky: Sky::ClearColor,
            sky_luminance: 30_000.0,
            sky_rotation: 0.0,
            bloom: 0.04,
            color_grading: ColorGrading::IDENTITY,
            ambient_occlusion: Some(AmbientOcclusion::default()),
            bounce_light: None,
            fog: None,
            reflections: None,
            depth_of_field: None,
            motion_blur: None,
            lens: Lens::NONE,
        }
    }
}

impl Environment {
    /// What lit shading multiplies light by at its exposure, per [`gg_renderer::light_scale`]:
    /// 1 / (1.2 × 2^EV100). An adapting exposure starts from it.
    pub fn light_scale(&self) -> f32 {
        gg_renderer::light_scale(self.exposure)
    }

    /// The image sky the view shows, as the renderer takes it, if it has one.
    #[doc(hidden)]
    pub fn sky(&self) -> Option<gg_renderer::SkyImage> {
        match self.sky {
            Sky::Image(texture) => Some(gg_renderer::SkyImage {
                texture,
                luminance: self.sky_luminance,
                rotation: self.sky_rotation,
            }),
            Sky::ClearColor | Sky::Atmosphere(_) => None,
        }
    }

    /// The atmosphere the view shows, if it has one.
    #[doc(hidden)]
    pub fn atmosphere(&self) -> Option<Atmosphere> {
        match self.sky {
            Sky::Atmosphere(atmosphere) => Some(atmosphere),
            Sky::ClearColor | Sky::Image(_) => None,
        }
    }
}

/// How an [`Environment`]'s exposure adapts to what the view sees, as eyes do between sunlight and
/// shade.
///
/// Each frame meters the view's light from a luminance histogram, before bloom and a game's
/// canvas, like Unreal's histogram exposure does. The meter reads the mean log2 luminance of
/// pixels between two percentiles. The histogram spans 2^-12 (darker than starlight) to 2^20
/// candela per square meter, in eighths of a stop. Darker pixels, like a black sky, are left out.
///
/// The exposure moves toward log2(luminance × 100 / 12.5), a reflected-light meter's reading at
/// ISO 100, less the compensation, kept between the bounds. It moves at its own speeds by the
/// simulation's time, so a paused game's exposure holds.
///
/// Until a metering returns, two frames later, frames shade at `exposure`. That first metering is
/// taken at once, and so is each after it until the view's bounced light has settled. A cut to
/// another place does the same. A change to the bounds, compensation or speeds shows in the frame
/// it's made, so a script can ease the compensation each tick. A change to the percentiles waits
/// for a metering by them, which is taken at once. The tool API's viewport adapts apart from the
/// game's view. So looking round a dark room exposes neither the view nor a capture of it for the
/// room.
///
/// What isn't lit (sprites, text, unlit materials) shows its colors at any exposure, and isn't
/// metered. Emission is light, so it's exposed and metered like the rest.
#[derive(Reflect)]
#[reflect(remote = AutoExposure)]
struct AutoExposureMirror {
    /// The lowest exposure value, EV100, it adapts to. A scene calling for lower shows darker.
    ///
    /// It is 0, about a street at night, so a moonlit world shows as dark as it is.
    #[reflect(default = AutoExposure::default().min)]
    min: f32,
    /// The highest exposure value it adapts to. A scene calling for higher shows brighter.
    ///
    /// It is 18, past snow in sunlight.
    #[reflect(default = AutoExposure::default().max)]
    max: f32,
    /// How many stops brighter than the meter calls for the view is exposed.
    ///
    /// It works like a camera's exposure compensation: 1 doubles the brightness, -1 halves it.
    compensation: f32,
    /// How fast the exposure rises toward a brighter view's, in stops a second. It is 3, like
    /// Unreal's.
    #[reflect(min = 0.0, default = AutoExposure::default().speed_up)]
    speed_up: f32,
    /// How fast the exposure falls toward a darker view's, in stops a second. It is 1, slower,
    /// like eyes adapting to the dark.
    #[reflect(min = 0.0, default = AutoExposure::default().speed_down)]
    speed_down: f32,
    /// The luminance percentile, as a fraction, below which pixels aren't metered. It is 0.1,
    /// leaving out the darkest tenth.
    #[reflect(min = 0.0, max = 1.0, default = AutoExposure::default().low_percentile)]
    low_percentile: f32,
    /// The percentile above which pixels aren't metered. It is 0.9, leaving out the brightest
    /// tenth.
    #[reflect(min = 0.0, max = 1.0, default = AutoExposure::default().high_percentile)]
    high_percentile: f32,
}

/// Several entities' environments: the lowest ID, which the view renders with, and how many there
/// are.
pub type Tie = (EntityId, usize);

/// The environment the view renders `world` with, seen through `camera`.
///
/// - `camera`'s own [`Environment`], if its entity has one.
/// - Otherwise the lowest ID's of the entities that `is_camera` says aren't cameras. It's a
///   function because this crate can't name gg-engine's `Camera`. Several of those warn
///   (`environment.tie`) when they arise and when they change, not every frame. `warned` tracks
///   the tie.
///
/// Other cameras' environments don't apply.
pub fn seen(
    world: &World,
    camera: Option<Entity>,
    is_camera: impl Fn(Entity) -> bool,
    warned: &mut Option<Tie>,
) -> Option<Environment> {
    if let Some(own) = camera.and_then(|camera| world.get::<Environment>(camera)) {
        return Some(*own);
    }
    let mut lowest: Option<(EntityId, Environment)> = None;
    let mut count = 0;
    for (entity, &environment) in world.query::<(Entity, &Environment)>() {
        if is_camera(entity) {
            continue;
        }
        let id = world.id(entity).expect("a query's entities are alive");
        count += 1;
        if lowest.is_none_or(|(low, _)| id < low) {
            lowest = Some((id, environment));
        }
    }
    let tie = lowest.filter(|_| count > 1).map(|(seen, _)| (seen, count));
    if let Some((seen, count)) = tie
        && tie != *warned
    {
        warn!(
            code = codes::ENVIRONMENT_TIE.as_str(),
            seen = %seen,
            count,
            "{count} entities have an Environment: the view renders with the one of the lowest \
             ID, {seen}"
        );
    }
    *warned = tie;
    lowest.map(|(_, environment)| environment)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_step_of_exposure_halves_the_light_that_shows() {
        let at = |exposure| Environment {
            exposure,
            ..Environment::default()
        };
        assert_eq!(at(0.0).light_scale(), 1.0 / 1.2);
        assert_eq!(at(15.0).light_scale() * 2.0, at(14.0).light_scale());
        // The sun's 100,000 lux on a white surface, reflecting 1/π of it per steradian, comes to
        // about 0.8 at a sunny day's exposure.
        let white = 100_000.0 / std::f32::consts::PI * at(15.0).light_scale();
        assert!((0.8..0.82).contains(&white), "{white}");
    }

    /// `T` as its description's default value makes it.
    fn described_default<T: crate::reflect::Reflect>() -> T {
        use crate::reflect::{Meta, Types};

        let mut types = Types::default();
        let described = T::describe(&mut types).expect("described");
        let default = types.default_value(&described, &Meta::default());
        T::from_value(&default.expect("a default")).expect("made")
    }

    /// Fog reflects whole.
    ///
    /// Its description's default is the default fog, which switching an environment's fog on
    /// takes. A foggy environment round-trips through its value, every fog field included.
    #[test]
    fn fog_reflects_whole() {
        use gg_core::math::Vec3;

        use crate::reflect::Reflect;

        assert_eq!(described_default::<Fog>(), Fog::default());
        let foggy = Environment {
            fog: Some(Fog {
                density: 0.3,
                falloff: 0.9,
                height: 1.5,
                start: 2.0,
                opacity: 0.8,
                color: Vec3::new(0.9, 0.95, 1.0),
                luminance: 500.0,
                sun: 0.4,
                anisotropy: 0.7,
                volume: 30.0,
            }),
            ..Environment::default()
        };
        let made = Environment::from_value(&foggy.to_value());
        assert_eq!(made.expect("made"), foggy);
        let clear = Environment::from_value(&Environment::default().to_value());
        assert_eq!(clear.expect("made").fog, None);
    }

    /// Bounce light reflects whole.
    ///
    /// Its description's default is the default bounce light, which switching an environment's
    /// bounce light on takes. An environment with bounce light round-trips through its value,
    /// while the default environment keeps it `None`.
    #[test]
    fn bounce_light_reflects_whole() {
        use crate::reflect::Reflect;

        assert_eq!(described_default::<BounceLight>(), BounceLight::default());
        assert_eq!(
            described_default::<Environment>().bounce_light,
            None,
            "opt-in per scene"
        );
        let bounced = Environment {
            bounce_light: Some(BounceLight { spacing: 2.5 }),
            ..Environment::default()
        };
        let made = Environment::from_value(&bounced.to_value());
        assert_eq!(made.expect("made"), bounced);
        let plain = Environment::from_value(&Environment::default().to_value());
        assert_eq!(plain.expect("made").bounce_light, None);
    }

    /// Reflections reflect whole and keep the digest unchanged while `ray_traced` is default.
    ///
    /// Their description's default is the default reflections, which switching them on takes. A
    /// reflecting environment round-trips through its value, every field included. Leaving
    /// `ray_traced` false hashes identically to the prior three-field layout, while setting it
    /// true changes the digest.
    #[test]
    fn reflections_reflect_whole() {
        use crate::reflect::Reflect;

        #[derive(Clone, Copy, Component)]
        #[reflect(name = "Reflected")]
        struct Before {
            distance: f32,
            thickness: f32,
            max_roughness: f32,
        }

        #[derive(Clone, Copy, Component)]
        #[reflect(name = "Reflected")]
        struct After {
            reflections: Reflections,
        }

        assert_eq!(described_default::<Reflections>(), Reflections::default());
        assert!(!Reflections::default().ray_traced);
        let glossy = Environment {
            reflections: Some(Reflections {
                distance: 30.0,
                thickness: 0.5,
                max_roughness: 0.4,
                ray_traced: true,
            }),
            ..Environment::default()
        };
        let made = Environment::from_value(&glossy.to_value());
        assert_eq!(made.expect("made"), glossy);
        let plain = Environment::from_value(&Environment::default().to_value());
        assert_eq!(plain.expect("made").reflections, None);

        let hash_of = |spawn: &dyn Fn(&mut World)| {
            let mut world = World::seeded(5);
            spawn(&mut world);
            world.hash().content
        };
        let before = hash_of(&|world| {
            world.spawn(Before {
                distance: 30.0,
                thickness: 0.5,
                max_roughness: 0.4,
            });
        });
        let screen_space = hash_of(&|world| {
            world.spawn(After {
                reflections: Reflections {
                    distance: 30.0,
                    thickness: 0.5,
                    max_roughness: 0.4,
                    ray_traced: false,
                },
            });
        });
        let ray_traced = hash_of(&|world| {
            world.spawn(After {
                reflections: Reflections {
                    distance: 30.0,
                    thickness: 0.5,
                    max_roughness: 0.4,
                    ray_traced: true,
                },
            });
        });
        assert_eq!(screen_space, before, "ray_traced: false preserves digest");
        assert_ne!(ray_traced, before, "ray_traced: true changes digest");
    }

    /// An auto exposure reflects whole.
    ///
    /// Its description's default is its default, which switching it on takes. An adapting
    /// environment round-trips through its value.
    #[test]
    fn auto_exposure_reflects_whole() {
        use crate::reflect::Reflect;

        assert_eq!(described_default::<AutoExposure>(), AutoExposure::default());
        let adapting = Environment {
            auto_exposure: Some(AutoExposure {
                min: -3.0,
                max: 14.0,
                compensation: 0.5,
                speed_up: 2.5,
                speed_down: 0.75,
                low_percentile: 0.2,
                high_percentile: 0.95,
            }),
            ..Environment::default()
        };
        let made = Environment::from_value(&adapting.to_value()).expect("made");
        assert_eq!(made, adapting);
        assert_eq!(Environment::default().auto_exposure, None);
    }

    /// An atmosphere reflects whole.
    ///
    /// Its description's default is Earth's, which switching the sky to it takes. An environment
    /// with one round-trips through its value.
    #[test]
    fn an_atmosphere_reflects_whole() {
        use gg_core::math::Vec3;

        use crate::reflect::Reflect;

        assert_eq!(described_default::<Atmosphere>(), Atmosphere::EARTH);
        let aired = Environment {
            sky: Sky::Atmosphere(Atmosphere {
                rayleigh: Vec3::new(1.0, 2.0, 3.0),
                mie: 20.0,
                mie_absorption: 0.3,
                mie_anisotropy: 0.6,
                ozone: Vec3::new(0.1, 0.2, 0.3),
                ground_albedo: Vec3::splat(0.4),
                altitude: 300.0,
                sun_size: 0.02,
            }),
            ..Environment::default()
        };
        let made = Environment::from_value(&aired.to_value()).expect("made");
        assert_eq!(made, aired);
    }

    /// The camera's effects reflect whole.
    ///
    /// Their descriptions' defaults are their defaults, which switching them on takes. An
    /// environment with all of them round-trips through its value.
    #[test]
    fn the_cameras_effects_reflect_whole() {
        use crate::reflect::Reflect;
        use gg_renderer::TiltShift;

        assert_eq!(described_default::<DepthOfField>(), DepthOfField::default());
        assert_eq!(described_default::<TiltShift>(), TiltShift::default());
        assert_eq!(described_default::<MotionBlur>(), MotionBlur::default());
        assert_eq!(described_default::<Lens>(), Lens::NONE);
        let filmed = Environment {
            depth_of_field: Some(DepthOfField {
                focus_distance: 7.5,
                f_number: 2.8,
                tilt_shift: Some(TiltShift {
                    center: 0.6,
                    band: 0.25,
                    blur: 0.015,
                }),
            }),
            motion_blur: Some(MotionBlur { shutter: 0.25 }),
            lens: Lens {
                vignette: 0.4,
                chromatic_aberration: 1.5,
                grain: 0.1,
            },
            ..Environment::default()
        };
        let made = Environment::from_value(&filmed.to_value());
        assert_eq!(made.expect("made"), filmed);
        let plain = Environment::from_value(&Environment::default().to_value()).expect("made");
        assert_eq!(
            (plain.depth_of_field, plain.motion_blur, plain.lens),
            (None, None, Lens::NONE)
        );
    }

    /// An environment hands the renderer its image sky at its luminance and rotation, or its
    /// atmosphere. It never hands both, and hands neither without a sky.
    #[test]
    fn an_environment_hands_the_renderer_its_image_sky_or_its_atmosphere() {
        let with = |sky| Environment {
            sky,
            sky_luminance: 8000.0,
            sky_rotation: 1.5,
            ..Environment::default()
        };
        let image = with(Sky::Image(gg_renderer::Texture::WHITE));
        let shown = gg_renderer::SkyImage {
            texture: gg_renderer::Texture::WHITE,
            luminance: 8000.0,
            rotation: 1.5,
        };
        assert_eq!((image.sky(), image.atmosphere()), (Some(shown), None));
        let hazy = Atmosphere {
            mie: 20.0,
            altitude: 300.0,
            ..Atmosphere::EARTH
        };
        let aired = with(Sky::Atmosphere(hazy));
        assert_eq!((aired.sky(), aired.atmosphere()), (None, Some(hazy)));
        let clear = Environment::default();
        assert_eq!((clear.sky(), clear.atmosphere()), (None, None));
    }

    /// Of several environments, the view renders with the lowest ID's and warns of the tie.
    ///
    /// With no environment, the view has none.
    #[test]
    fn the_lowest_ids_environment_is_seen() {
        let mut world = World::default();
        world.register::<Environment>().expect("described");
        let mut warned = None;
        let seen = |world: &World, warned: &mut _| seen(world, None, |_| false, warned);
        assert_eq!(seen(&world, &mut warned), None);
        let dim = Environment {
            exposure: 7.0,
            tonemapper: Tonemapper::Agx,
            ..Environment::default()
        };
        let first = world.spawn(dim);
        assert_eq!(seen(&world, &mut warned), Some(dim));
        assert_eq!(warned, None);
        let second = world.spawn(Environment::default());
        let [first, second] = [first, second].map(|entity| world.id(entity).expect("alive"));
        let lowest = first.min(second);
        let expected = if lowest == first {
            dim
        } else {
            Environment::default()
        };
        assert_eq!(seen(&world, &mut warned), Some(expected));
        assert_eq!(warned, Some((lowest, 2)));
    }

    /// A camera's own environment applies while the view sees through it, over the world's.
    ///
    /// Another camera's never applies, nor ties with the world's. Through a camera without one,
    /// or none, the view uses the world's.
    #[test]
    fn a_cameras_own_environment_is_seen_through_it() {
        let mut world = World::default();
        world.register::<Environment>().expect("described");
        let at = |exposure| Environment {
            exposure,
            ..Environment::default()
        };
        let _worlds = world.spawn(at(15.0));
        let graded = world.spawn(at(7.0));
        let other = world.spawn(at(4.0));
        let plain = world.spawn(());
        let cameras = [graded, other, plain];
        let is_camera = |entity| cameras.contains(&entity);
        let mut warned = None;
        let mut through = |camera| seen(&world, camera, is_camera, &mut warned);
        assert_eq!(through(Some(graded)), Some(at(7.0)));
        assert_eq!(through(Some(other)), Some(at(4.0)));
        assert_eq!(through(Some(plain)), Some(at(15.0)));
        assert_eq!(through(None), Some(at(15.0)));
        assert_eq!(warned, None, "cameras' don't tie with the world's");
    }
}
