//! The blurred view kept from an earlier frame, as behind a pause menu that holds the world still.
//!
//! Frames draw a blurred view ([`RenderData::view_blur`]) until nothing it's drawn from has changed
//! for [`settled_after`] frames. Later frames show it as the last of those left it, and run only the
//! canvas's pass and those after it. The graph holds the rest ([`Graph::held`]), so the frame that
//! draws the view again finds every image and buffer.
//!
//! - Only a blurred view is kept. A sharp one would show the noise of the frame it stopped at.
//! - What accumulates over frames goes by the frames that drew, as [`KeptView::shown`] counts the
//!   rest. So antialiasing, ambient occlusion, reflections, motion blur and the fog's volume go on
//!   where they were.
//! - What reads more than the view's colors draws the view: a pick, an outline, a view mode, a list
//!   of the frame's images, and a lit sprite on the canvas.
//!
//! [`Graph::held`]: gg_gpu::Graph::held

use gg_core::math::DVec3;

use crate::{
    AmbientOcclusion, Antialiasing, Atmosphere, AutoExposure, BounceLight, ColorGrading,
    DepthOfField, Draws, Fog, Lens, MotionBlur, Reflections, RenderData, RenderLight,
    ShadowQuality, SkyImage, Tonemapper, Viewpoint,
};

/// How many frames in a row draw a view of its own size from the same inputs before it's kept.
///
/// Antialiasing takes 4% of each frame where a pixel is still. A reflected pixel settles through
/// two such stages in a row, because the rays read the view as the last frame resolved it. So after
/// `n` frames, `0.96^n + n * 0.04 * 0.96^(n - 1)` of the old color is left: 27% at 64 frames and
/// 3.4% at 128, where one stage left 7% at 64. The blur averages that over its width. Ambient
/// occlusion settles sooner. So do the exposure and an image sky's sun, read back two frames later.
const SETTLED: u32 = 128;

/// As [`SETTLED`], of a view drawn at `scale` of its size.
///
/// Below 1, antialiasing takes a drawn pixel's light by how near it lands to the shown pixel, so a
/// shown pixel takes the scale squared as much a frame. At half, reflections went on brightening by
/// up to 7 levels past 128 frames.
fn settled_after(scale: f32) -> u32 {
    let scale = scale.clamp(0.25, 1.0);
    (SETTLED as f32 / (scale * scale)).ceil() as u32
}

/// What the view's colors are drawn from, besides the lights, the draws and the uploads.
///
/// A field that's NaN is never the same, so such a view is never kept.
#[derive(Clone, Copy, PartialEq)]
struct Inputs {
    clear_color: [f32; 4],
    tonemapper: Tonemapper,
    antialiasing: Antialiasing,
    render_scale: f32,
    exposure: f32,
    emission_luminance: Option<f32>,
    auto_exposure: Option<AutoExposure>,
    from_viewport: bool,
    time: f32,
    sky: Option<SkyImage>,
    bloom: f32,
    color_grading: ColorGrading,
    ambient_occlusion: Option<AmbientOcclusion>,
    bounce_light: Option<BounceLight>,
    fog: Option<Fog>,
    reflections: Option<Reflections>,
    atmosphere: Option<Atmosphere>,
    depth_of_field: Option<DepthOfField>,
    motion_blur: Option<MotionBlur>,
    shadow_quality: ShadowQuality,
    lens: Lens,
    view_blur: f32,
    size: [u32; 2],
    viewpoint: Viewpoint,
    origin: DVec3,
}

impl Inputs {
    /// `data`'s, or `None` for a frame whose view can't be kept, whatever the next one's is.
    fn of(data: &RenderData<'_>) -> Option<Self> {
        // Every field is named, so that one added is either compared here or left out on purpose.
        let &RenderData {
            clear_color,
            tonemapper,
            antialiasing,
            render_scale,
            exposure,
            emission_luminance,
            auto_exposure,
            from_viewport,
            time,
            sky,
            bloom,
            color_grading,
            ambient_occlusion,
            bounce_light,
            fog,
            reflections,
            atmosphere,
            depth_of_field,
            motion_blur,
            shadow_quality,
            lens,
            view_blur,
            viewport,
            viewpoint,
            origin,
            cut,
            jumped,
            view_mode,
            pixels,
            // It changes the scale that the view is drawn at, which its blur hides.
            frame_time: _,
            // Compared apart.
            lights: _,
            draws: _,
            uploads: _,
            // What comes after the view's colors reads these.
            display: _,
            canvas: _,
            picks: _,
            read_picks: _,
            outline: _,
            read_view: _,
            list_images: _,
        } = data;
        let drawn = view_blur > 0.0
            && !viewport.size.contains(&0)
            && !cut
            && !jumped
            && view_mode.is_none()
            && pixels.is_none();
        drawn.then_some(Self {
            clear_color,
            tonemapper,
            antialiasing,
            render_scale,
            exposure,
            emission_luminance,
            auto_exposure,
            from_viewport,
            time,
            sky,
            bloom,
            color_grading,
            ambient_occlusion,
            bounce_light,
            fog,
            reflections,
            atmosphere,
            depth_of_field,
            motion_blur,
            shadow_quality,
            lens,
            view_blur,
            size: viewport.size,
            viewpoint,
            origin,
        })
    }
}

/// What the last frame's view was drawn from, and for how many frames.
#[derive(Default)]
pub(crate) struct KeptView {
    inputs: Option<Inputs>,
    /// Copies of the lights and draws, once a frame's `inputs` were the last's. So a view that's
    /// blurred while its time goes on copies nothing.
    copies: Option<(Vec<RenderLight>, Draws)>,
    /// The frames in a row that drew the view from all of these.
    drawn: u32,
    shown: u64,
}

impl KeptView {
    /// Takes what the next frame's view is drawn from: `data`, relative to its origin. `changed`
    /// says whether the frame's uploads change anything, or earlier ones are still on their way.
    /// `scale` is what the last frame drew the view at, below `data`'s where frames keep to a time.
    ///
    /// Returns whether the view has settled: the last [`settled_after`] frames that drew it drew it
    /// from the same.
    pub(crate) fn settled(&mut self, data: &RenderData<'_>, scale: f32, changed: bool) -> bool {
        let inputs = Inputs::of(data).filter(|_| !changed);
        if inputs.is_none() || inputs != self.inputs {
            *self = Self {
                inputs,
                shown: self.shown,
                ..Self::default()
            };
            return false;
        }
        let (lights, draws) = self.copies.get_or_insert_default();
        if lights == data.lights && draws.same(data.draws) {
            return self.drawn >= settled_after(scale);
        }
        lights.clear();
        lights.extend_from_slice(data.lights);
        draws.copy_from(data.draws);
        self.drawn = 0;
        false
    }

    /// Notes that a frame submitted drew the view.
    pub(crate) fn drew(&mut self) {
        self.drawn = self.drawn.saturating_add(1);
    }

    /// Notes that a frame submitted showed the view as kept.
    pub(crate) fn showed(&mut self) {
        self.shown += 1;
    }

    /// How many frames have shown the view as kept, rather than drawn it.
    pub(crate) fn shown(&self) -> u64 {
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{Mat4, Vec3};

    use super::*;
    use crate::{
        Births, Bursts, Channel, DisplayOutput, Emission, EmitterShape, Particles, Pixels,
        RenderLightKind, Shaders, Sprite, Uploads, ViewMode, Viewport,
    };

    /// A change to a frame's data.
    type Change = for<'a> fn(RenderData<'a>) -> RenderData<'a>;

    const LIGHT: RenderLight = RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Y,
        color: Vec3::ONE,
        range: None,
        shadow_distance: None,
        size: 0.0,
    };

    /// A frame of `draws` and [`LIGHT`], blurred.
    fn frame<'a>(uploads: &'a mut Uploads, draws: &'a Draws, canvas: &'a Draws) -> RenderData<'a> {
        RenderData {
            clear_color: [0.0; 4],
            tonemapper: Tonemapper::None,
            display: DisplayOutput::default(),
            antialiasing: Antialiasing::Taa,
            render_scale: 1.0,
            frame_time: None,
            exposure: 1.0,
            emission_luminance: None,
            auto_exposure: None,
            from_viewport: false,
            time: 1.0,
            lights: &[LIGHT],
            sky: None,
            atmosphere: None,
            bloom: 0.0,
            color_grading: ColorGrading::IDENTITY,
            ambient_occlusion: None,
            bounce_light: None,
            fog: None,
            reflections: None,
            depth_of_field: None,
            motion_blur: None,
            shadow_quality: ShadowQuality::default(),
            lens: Lens::NONE,
            view_blur: 1.0,
            viewport: Viewport {
                origin: [0, 0],
                size: [64, 32],
            },
            viewpoint: Viewpoint::default(),
            origin: DVec3::ZERO,
            cut: false,
            jumped: false,
            uploads,
            draws,
            canvas,
            picks: &[],
            read_picks: true,
            outline: None,
            read_view: false,
            list_images: false,
            pixels: None,
            view_mode: None,
        }
    }

    fn sprite_at(x: f32) -> Draws {
        let mut draws = Draws::default();
        let at = Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        draws.push_sprite(at, Sprite::default());
        draws
    }

    /// A view settles once [`SETTLED`] frames have drawn it from the same, or 4 times as many at half
    /// its size, and starts over as any of its inputs changes, both from the first and back to it.
    #[test]
    fn a_view_settles_again_after_each_change() {
        let (draws, canvas) = (sprite_at(0.0), Draws::default());
        let mut uploads = Uploads::default();
        let mut kept = KeptView::default();
        // The frames drawn before the view settles.
        let mut settle = |kept: &mut KeptView, change: Change| {
            for drawn in 0..SETTLED * 5 {
                let data = change(frame(&mut uploads, &draws, &canvas));
                if kept.settled(&data, data.render_scale, false) {
                    return Some(drawn);
                }
                kept.drew();
            }
            None
        };
        let same: Change = |data| data;
        // The first frame finds the inputs new, and the next copies the draws.
        assert_eq!(settle(&mut kept, same), Some(SETTLED + 1));
        assert_eq!(settle(&mut kept, same), Some(0));
        // What's after the view's colors.
        let over: [Change; 4] = [
            |data| RenderData {
                display: DisplayOutput {
                    brightness: 2.0,
                    ..data.display
                },
                ..data
            },
            |data| RenderData {
                canvas: data.draws,
                ..data
            },
            |data| RenderData {
                read_view: true,
                ..data
            },
            |data| RenderData {
                viewport: Viewport {
                    origin: [3, 4],
                    ..data.viewport
                },
                ..data
            },
        ];
        for (i, change) in over.into_iter().enumerate() {
            assert_eq!(settle(&mut kept, change), Some(0), "change {i}");
        }
        let under: [Change; 26] = [
            |data| RenderData {
                clear_color: [0.1; 4],
                ..data
            },
            |data| RenderData {
                tonemapper: Tonemapper::PbrNeutral,
                ..data
            },
            |data| RenderData {
                antialiasing: Antialiasing::Smaa,
                ..data
            },
            |data| RenderData {
                render_scale: 0.5,
                ..data
            },
            |data| RenderData {
                exposure: 2.0,
                ..data
            },
            |data| RenderData {
                emission_luminance: Some(2.0),
                ..data
            },
            |data| RenderData {
                auto_exposure: Some(AutoExposure::default()),
                ..data
            },
            |data| RenderData {
                from_viewport: true,
                ..data
            },
            |data| RenderData { time: 2.0, ..data },
            |data| RenderData {
                lights: &[LIGHT, LIGHT],
                ..data
            },
            |data| RenderData { bloom: 0.1, ..data },
            |data| RenderData {
                color_grading: ColorGrading {
                    saturation: 0.5,
                    ..ColorGrading::IDENTITY
                },
                ..data
            },
            |data| RenderData {
                ambient_occlusion: Some(AmbientOcclusion::default()),
                ..data
            },
            |data| RenderData {
                bounce_light: Some(BounceLight::default()),
                ..data
            },
            |data| RenderData {
                fog: Some(Fog::default()),
                ..data
            },
            |data| RenderData {
                reflections: Some(Reflections::default()),
                ..data
            },
            |data| RenderData {
                atmosphere: Some(Atmosphere::default()),
                ..data
            },
            |data| RenderData {
                depth_of_field: Some(DepthOfField::default()),
                ..data
            },
            |data| RenderData {
                motion_blur: Some(MotionBlur::default()),
                ..data
            },
            |data| RenderData {
                lens: Lens {
                    vignette: 0.5,
                    ..Lens::NONE
                },
                ..data
            },
            |data| RenderData {
                view_blur: 0.9,
                ..data
            },
            |data| RenderData {
                viewport: Viewport {
                    size: [32, 32],
                    ..data.viewport
                },
                ..data
            },
            |data| RenderData {
                viewpoint: Viewpoint {
                    position: DVec3::X,
                    ..data.viewpoint
                },
                ..data
            },
            |data| RenderData {
                origin: DVec3::X,
                ..data
            },
            |data| RenderData {
                draws: data.canvas,
                ..data
            },
            |data| RenderData {
                sky: Some(SkyImage {
                    texture: crate::Texture::WHITE,
                    luminance: 1.0,
                    rotation: 0.0,
                }),
                ..data
            },
        ];
        for (i, change) in under.into_iter().enumerate() {
            // Draws alone are compared with the copies there are.
            let scale = change(frame(&mut Uploads::default(), &draws, &canvas)).render_scale;
            let drawn = |frames| [Some(frames), Some(frames + 1)];
            let after = settle(&mut kept, change);
            assert!(
                drawn(settled_after(scale)).contains(&after),
                "change {i}: {after:?}"
            );
            let back = settle(&mut kept, same);
            assert!(
                drawn(SETTLED).contains(&back),
                "back from change {i}: {back:?}"
            );
        }
        let never: [Change; 7] = [
            |data| RenderData {
                view_blur: 0.0,
                ..data
            },
            |data| RenderData { cut: true, ..data },
            |data| RenderData {
                jumped: true,
                ..data
            },
            |data| RenderData {
                time: f32::NAN,
                ..data
            },
            |data| RenderData {
                view_mode: Some(ViewMode::Shading(Channel::Normal)),
                ..data
            },
            |data| RenderData {
                pixels: Some(Pixels {
                    size: [1, 1],
                    bytes: None,
                    at: [0, 0],
                    shown: [1, 1],
                }),
                ..data
            },
            |data| RenderData {
                viewport: Viewport {
                    size: [0, 32],
                    ..data.viewport
                },
                ..data
            },
        ];
        for (i, change) in never.into_iter().enumerate() {
            assert_eq!(settle(&mut kept, change), None, "change {i}");
        }
    }

    /// An upload and a frame that bears particles each start the view over. So does a frame that
    /// moves a draw, though it draws as many.
    #[test]
    fn uploads_births_and_moved_draws_unsettle_a_view() {
        let (still, moved, none) = (sprite_at(0.0), sprite_at(1.0), Draws::default());
        let mut kept = KeptView::default();
        let mut uploads = Uploads::default();
        fn settle(kept: &mut KeptView, draws: &Draws, none: &Draws) {
            let mut uploads = Uploads::default();
            for _ in 0..=SETTLED {
                kept.settled(&frame(&mut uploads, draws, none), 1.0, false);
                kept.drew();
            }
            assert!(kept.settled(&frame(&mut uploads, draws, none), 1.0, false));
        }
        settle(&mut kept, &still, &none);
        assert!(!kept.settled(&frame(&mut uploads, &still, &none), 1.0, true));
        settle(&mut kept, &still, &none);
        assert!(!kept.settled(&frame(&mut uploads, &moved, &none), 1.0, false));

        let emitting = |births| {
            let at = Mat4::IDENTITY;
            let mut draws = Draws::default();
            draws.push_particles(Particles {
                id: 1,
                fresh: false,
                most: 8,
                now: 1.0,
                tick: 0.1,
                births: Births {
                    count: births,
                    ..Births::none(at)
                },
                bursts: Bursts::none(at),
                emission: Emission {
                    shape: EmitterShape::Point,
                    speed: [0.0; 2],
                    lifetime: [1.0; 2],
                    spin: [0.0; 2],
                    acceleration: Vec3::ZERO,
                    drag: 0.0,
                    size: [1.0; 2],
                    color: [gg_core::math::Vec4::ONE; 2],
                    texture: None,
                    cells: [1, 1],
                    additive: false,
                    lit: false,
                    stretch: 0.0,
                    softness: 0.0,
                },
            });
            draws
        };
        settle(&mut kept, &emitting(0), &none);
        let bearing = emitting(1);
        let mut uploads = Uploads::default();
        for _ in 0..SETTLED * 2 {
            assert!(!kept.settled(&frame(&mut uploads, &bearing, &none), 1.0, false));
            kept.drew();
        }
    }

    /// Lit sprites are found among unlit ones, and other draws' parameters aren't read as sprites.
    #[test]
    fn lit_sprites_are_found_on_a_canvas() {
        let mut shaders = Shaders::default();
        let mut canvas = sprite_at(0.0);
        canvas.push_circle(&mut shaders, Mat4::IDENTITY, crate::Circle::default());
        assert!(!canvas.has_lit_sprites());
        let lit = Sprite {
            lit: true,
            ..Sprite::default()
        };
        canvas.push_sprite(Mat4::IDENTITY, Sprite::default());
        canvas.push_sprite(Mat4::IDENTITY, lit);
        assert!(canvas.has_lit_sprites());
    }
}
