//! What a frame does with the game's view, decided from its data and what the renderer knows, with
//! no effects.

use crate::{Antialiasing, Outline, Projection, RenderData, ViewMode};

/// What a frame shows as the game's view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shows {
    /// Nothing: the view has no area, or shows pixels that no frame has written at their size.
    Nothing,
    /// [`RenderData::pixels`], through a texture.
    Pixels,
    /// The blurred colors an earlier frame left ([`kept_view`](crate::kept_view)).
    Kept,
    /// The view, rendered.
    View,
}

/// What the renderer knows before a frame decides, besides the frame's data.
#[derive(Clone, Copy)]
pub(super) struct Facts {
    /// What the view renders at before upscaling (`upscale::rendered`). The caller works it out
    /// first, because `kept_held` depends on the scale.
    pub(super) rendered: [u32; 2],
    /// The view has settled ([`KeptView::settled`](crate::kept_view::KeptView::settled)). It never
    /// settles while pixels are asked for, which `decide` asserts in debug builds rather than
    /// ranking a kept view against pixels.
    pub(super) settled: bool,
    /// The frames hold the kept view's colors, at the view's size and scale.
    pub(super) kept_held: bool,
    /// Picks wait for their IDs.
    pub(super) picks_waiting: bool,
    /// The pixels asked for come with the frame, or a frame wrote them at their size.
    pub(super) pixels_shown: bool,
    /// The UI paints the view among its shapes. The UI comes to the frame apart from its data.
    pub(super) ui_paints_view: bool,
    /// The renderer traces paths ([`Tracing`](crate::Tracing)).
    pub(super) traces: bool,
    /// The output shows HDR.
    pub(super) hdr_output: bool,
}

/// What a frame does with the game's view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Decided<'a> {
    pub(super) shows: Shows,
    /// Whether the view renders below its own size without TAA, so its colors are upscaled before
    /// its canvas. TAA resolves them at the view's size instead.
    pub(super) upscaled: bool,
    /// TAA, SMAA or neither, as the data asks, where the view renders.
    pub(super) antialiasing: Antialiasing,
    /// Whether a pass after the canvas reads the view's IDs: the picks', the outline's or a
    /// non-path-traced view mode's.
    pub(super) ids_read: bool,
    /// Whether the frame reads picks, because some wait.
    pub(super) picks_read: bool,
    /// The image the view shows in place of its light, if it renders.
    pub(super) image_shown: Option<&'a str>,
    /// The sample cap per pixel when the view renders paths traced; `None` accumulates without a
    /// cap (up to `u32::MAX`) or when not path tracing.
    pub(super) samples: Option<u32>,
    /// The most a path bounces; 0 without paths traced.
    pub(super) bounces: u32,
    /// Whether the view shows paths traced: `Some(true)` if the renderer traces.
    pub(super) path_traced: Option<bool>,
    /// Whether the view skips its raster passes because paths traced show in its place and nothing
    /// reads IDs.
    pub(super) raster_skipped: bool,
    /// Whether the view runs only minimal raster passes to populate IDs for picks or an outline
    /// while paths traced show in its place.
    pub(super) ids_only: bool,
    /// Whether the view retains bounce light probe atlases and AO radius capping for this frame.
    ///
    /// True in perspective non-path-traced views with positive bounce light, including shading
    /// channels that skip probe updates (so `gg pixel` and editor channel peeks preserve warm
    /// probes and `Channel::Occlusion` matches the lit frame's AO cap).
    pub(super) bounce_retained: bool,
    /// Whether the frame dispatches bounce light probe updates and binds probes to shading.
    pub(super) bounce_active: bool,
    /// Whether the frame keeps the view tonemapped in 8-bit sRGB: for a read back, and for an SDR
    /// output's outline, or UI that paints the view among its shapes.
    pub(super) sdr_kept: bool,
    /// Whether the frame keeps the view tonemapped in floats: for an HDR output's outline, or UI
    /// that paints the view.
    pub(super) hdr_kept: bool,
}

/// Decides what the frame does with the game's view from `data` and `facts`.
pub(super) fn decide<'a>(data: &RenderData<'a>, facts: Facts) -> Decided<'a> {
    debug_assert!(
        !(facts.settled && data.pixels.is_some()),
        "a view never settles while it shows pixels"
    );
    let [width, height] = data.viewport.size;
    let has_view = width > 0 && height > 0;
    let picks_read = data.read_picks && facts.picks_waiting;
    let outlined = data.outline.as_ref().is_some_and(Outline::shows);
    // A view showing its kept colors draws none of its own, so nothing it would draw may differ:
    // no picks, outline, view mode or image list, and no lit sprites on the canvas, which read the
    // view's light.
    let kept = facts.settled
        && !picks_read
        && !outlined
        && data.view_mode.is_none()
        && !data.list_images
        && !data.canvas.has_lit_sprites()
        && facts.kept_held;
    let shows = if kept {
        Shows::Kept
    } else if has_view && data.pixels.is_none() {
        Shows::View
    } else if facts.pixels_shown {
        Shows::Pixels
    } else {
        Shows::Nothing
    };
    let renders = shows == Shows::View;
    let (path_traced, samples, bounces) = match data.view_mode {
        Some(ViewMode::PathTraced { samples, bounces }) if renders => {
            (Some(facts.traces), samples, bounces)
        }
        _ => (None, None, 0),
    };
    let ids_read = renders
        && (picks_read
            || outlined
            || (data.view_mode.is_some() && path_traced.is_none())
            || (data.list_images && path_traced.is_none()));
    let raster_skipped = path_traced.is_some() && !picks_read && !outlined;
    let ids_only = path_traced.is_some() && (picks_read || outlined);
    let mode_uses_bounce = match data.view_mode {
        Some(ViewMode::Shading(channel)) => channel.uses_bounce_light(),
        Some(ViewMode::PathTraced { .. }) => false,
        None | Some(ViewMode::Image(_)) => true,
    };
    let perspective = matches!(data.viewpoint.projection, Projection::Perspective { .. });
    let bounce_retained = renders
        && path_traced.is_none()
        && perspective
        && data.bounce_light.is_some_and(|light| light.lights());
    let bounce_active = bounce_retained && mode_uses_bounce;
    // The view's tonemapped image is kept only for what reads it after the tonemapping: the
    // outline, a read back, and a UI painting the view among its shapes. Otherwise the frame pass
    // tonemaps the view as it draws it. An HDR output shows the image in floats. A read back is
    // SDR's, so there it has an image of its own, and what's shown stays HDR.
    let composed = outlined || facts.ui_paints_view;
    Decided {
        shows,
        upscaled: renders
            && path_traced.is_none()
            && facts.rendered != data.viewport.size
            && data.antialiasing != Antialiasing::Taa,
        antialiasing: if renders && path_traced.is_none() {
            data.antialiasing
        } else {
            Antialiasing::None
        },
        ids_read,
        picks_read,
        image_shown: match data.view_mode {
            Some(ViewMode::Image(name)) if renders => Some(name),
            _ => None,
        },
        samples,
        bounces,
        path_traced,
        raster_skipped,
        ids_only,
        bounce_retained,
        bounce_active,
        sdr_kept: data.read_view || (composed && !facts.hdr_output),
        hdr_kept: composed && facts.hdr_output,
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Mat4, Vec4};

    use super::*;
    use crate::{
        BounceLight, Channel, ColorGrading, DisplayOutput, Draws, Lens, Pixels, ShadowQuality,
        Sprite, Tonemapper, Uploads, Viewpoint, Viewport,
    };

    /// A change to a frame's data.
    type Change = for<'a> fn(RenderData<'a>) -> RenderData<'a>;

    const SAME: Change = |data| data;

    /// What the renderer knows of a frame that renders its view at its own size.
    const DRAWN: Facts = Facts {
        rendered: [64, 32],
        settled: false,
        kept_held: false,
        picks_waiting: false,
        pixels_shown: false,
        ui_paints_view: false,
        traces: true,
        hdr_output: false,
    };

    /// The same of a frame whose view has settled, with its colors kept.
    const SETTLED: Facts = Facts {
        settled: true,
        kept_held: true,
        ..DRAWN
    };

    const OUTLINE: Outline<'static> = Outline {
        ids: &[1],
        color: Vec4::ONE,
        width: 2.0,
    };

    /// A frame of `canvas` and no draws, in a view 64 by 32, antialiased temporally.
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
            lights: &[],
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
            read_picks: false,
            outline: None,
            read_view: false,
            list_images: false,
            pixels: None,
            view_mode: None,
        }
    }

    /// What `read` takes of what `facts` decide of [`frame`]'s data on `canvas`, as `change`
    /// changes it.
    fn decided<T>(
        canvas: &Draws,
        change: Change,
        facts: Facts,
        read: impl FnOnce(Decided<'_>) -> T,
    ) -> T {
        let (mut uploads, draws) = (Uploads::default(), Draws::default());
        read(decide(&change(frame(&mut uploads, &draws, canvas)), facts))
    }

    /// What the view shows, its canvas empty.
    fn shows(change: Change, facts: Facts) -> Shows {
        decided(&Draws::default(), change, facts, |decided| decided.shows)
    }

    /// A view without an area.
    fn flat(data: RenderData<'_>) -> RenderData<'_> {
        let viewport = Viewport {
            origin: [0, 0],
            size: [64, 0],
        };
        RenderData { viewport, ..data }
    }

    /// A settled view shows its kept colors unless a pass after the canvas reads its IDs, its
    /// canvas has lit sprites, or the frames no longer hold the colors.
    #[test]
    fn a_settled_view_shows_its_kept_colors_while_nothing_it_draws_could_differ() {
        assert_eq!(shows(SAME, SETTLED), Shows::Kept);
        assert_eq!(shows(SAME, DRAWN), Shows::View);
        let unheld = Facts {
            kept_held: false,
            ..SETTLED
        };
        assert_eq!(shows(SAME, unheld), Shows::View);
        // Lit sprites read the view's light.
        let mut lit = Draws::default();
        let sprite = Sprite {
            lit: true,
            ..Sprite::default()
        };
        lit.push_sprite(Mat4::IDENTITY, sprite);
        assert_eq!(
            decided(&lit, SAME, SETTLED, |decided| decided.shows),
            Shows::View
        );
        let reads_ids: [Change; 3] = [
            |data| RenderData {
                outline: Some(OUTLINE),
                ..data
            },
            |data| RenderData {
                view_mode: Some(ViewMode::Shading(Channel::Normal)),
                ..data
            },
            |data| RenderData {
                list_images: true,
                ..data
            },
        ];
        for change in reads_ids {
            assert_eq!(shows(change, SETTLED), Shows::View);
        }
        let picking: Change = |data| RenderData {
            read_picks: true,
            ..data
        };
        assert_eq!(shows(picking, SETTLED), Shows::Kept, "no picks wait");
        let waiting = Facts {
            picks_waiting: true,
            ..SETTLED
        };
        let read = |decided: Decided<'_>| (decided.shows, decided.picks_read, decided.ids_read);
        assert_eq!(
            decided(&Draws::default(), picking, waiting, read),
            (Shows::View, true, true)
        );
    }

    /// A view without an area renders nothing, and pixels show in its place once there are some
    /// to show.
    #[test]
    fn pixels_and_a_view_without_an_area_render_nothing() {
        assert_eq!(shows(flat, DRAWN), Shows::Nothing);
        let showing: Change = |data| RenderData {
            pixels: Some(Pixels {
                size: [2, 2],
                bytes: None,
                at: [0, 0],
                shown: [2, 2],
            }),
            ..data
        };
        assert_eq!(shows(showing, DRAWN), Shows::Nothing, "none written");
        let shown = Facts {
            pixels_shown: true,
            ..DRAWN
        };
        assert_eq!(shows(showing, shown), Shows::Pixels);
    }

    /// Only a view that renders is antialiased, upscaled, or shows an image or paths traced in
    /// place of its light. Only a view without TAA is upscaled: TAA resolves at the view's size.
    #[test]
    fn only_a_view_that_renders_is_antialiased_upscaled_or_shown_otherwise() {
        let none = Draws::default();
        let antialiasing = |change, facts| decided(&none, change, facts, |d| d.antialiasing);
        let smaa: Change = |data| RenderData {
            antialiasing: Antialiasing::Smaa,
            ..data
        };
        assert_eq!(antialiasing(SAME, DRAWN), Antialiasing::Taa);
        assert_eq!(antialiasing(smaa, DRAWN), Antialiasing::Smaa);
        assert_eq!(antialiasing(SAME, SETTLED), Antialiasing::None);
        assert_eq!(antialiasing(smaa, SETTLED), Antialiasing::None);

        let upscaled = |change, facts| decided(&none, change, facts, |d| d.upscaled);
        let below = Facts {
            rendered: [32, 16],
            ..DRAWN
        };
        let unaliased: Change = |data| RenderData {
            antialiasing: Antialiasing::None,
            ..data
        };
        assert!(!upscaled(unaliased, DRAWN));
        assert!(upscaled(unaliased, below));
        assert!(upscaled(smaa, below));
        assert!(!upscaled(SAME, below), "TAA resolves at the view's size");
        let kept = Facts {
            settled: true,
            kept_held: true,
            ..below
        };
        assert!(!upscaled(unaliased, kept));

        let modes = |change, facts| {
            decided(&none, change, facts, |d| {
                (d.image_shown.map(str::to_owned), d.samples, d.path_traced)
            })
        };
        const IMAGE: Change = |data| RenderData {
            view_mode: Some(ViewMode::Image("view depth")),
            ..data
        };
        const TRACED: Change = |data| RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(4),
                bounces: 8,
            }),
            ..data
        };
        const UNBOUNDED: Change = |data| RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: None,
                bounces: 8,
            }),
            ..data
        };
        let untraced = Facts {
            traces: false,
            ..DRAWN
        };
        assert_eq!(
            modes(IMAGE, DRAWN),
            (Some("view depth".to_owned()), None, None)
        );
        assert_eq!(modes(TRACED, DRAWN), (None, Some(4), Some(true)));
        assert_eq!(modes(TRACED, untraced), (None, Some(4), Some(false)));
        assert_eq!(modes(UNBOUNDED, DRAWN), (None, None, Some(true)));
        assert_eq!(modes(UNBOUNDED, untraced), (None, None, Some(false)));
        assert_eq!(modes(SAME, DRAWN), (None, None, None));
        let unseen: [Change; 3] = [
            |data| IMAGE(flat(data)),
            |data| TRACED(flat(data)),
            |data| UNBOUNDED(flat(data)),
        ];
        for change in unseen {
            assert_eq!(modes(change, DRAWN), (None, None, None));
        }
    }

    /// The view is kept tonemapped only for what reads it after the tonemapping: in 8-bit sRGB for
    /// a read back and an SDR output, in floats for an HDR output.
    #[test]
    fn the_tonemapped_view_is_kept_for_what_reads_it_after() {
        let none = Draws::default();
        let kept = |change, facts| decided(&none, change, facts, |d| (d.sdr_kept, d.hdr_kept));
        let hdr = Facts {
            hdr_output: true,
            ..DRAWN
        };
        let read: Change = |data| RenderData {
            read_view: true,
            ..data
        };
        let outlined: Change = |data| RenderData {
            outline: Some(OUTLINE),
            ..data
        };
        let painted = Facts {
            ui_paints_view: true,
            ..DRAWN
        };
        let painted_hdr = Facts {
            hdr_output: true,
            ..painted
        };
        assert_eq!(kept(SAME, DRAWN), (false, false));
        assert_eq!(kept(SAME, hdr), (false, false));
        assert_eq!(kept(read, DRAWN), (true, false));
        assert_eq!(kept(read, hdr), (true, false));
        assert_eq!(kept(outlined, DRAWN), (true, false));
        assert_eq!(kept(outlined, hdr), (false, true));
        assert_eq!(kept(SAME, painted), (true, false));
        assert_eq!(kept(SAME, painted_hdr), (false, true));
    }

    /// A path-traced view skips its raster passes unless picks or an outline read its IDs, when it
    /// runs only minimal ID passes. Listing images does not force raster passes during path
    /// tracing.
    #[test]
    fn path_traced_skips_raster_unless_ids_are_read() {
        let none = Draws::default();
        const TRACED: Change = |data| RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(4),
                bounces: 8,
            }),
            ..data
        };
        let flags = |change, facts| {
            decided(&none, change, facts, |d| {
                (d.shows, d.ids_read, d.raster_skipped, d.ids_only)
            })
        };
        assert_eq!(flags(TRACED, DRAWN), (Shows::View, false, true, false));
        assert_eq!(flags(TRACED, SETTLED), (Shows::View, false, true, false));
        const UNBOUNDED: Change = |data| RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: None,
                bounces: 8,
            }),
            ..data
        };
        assert_eq!(flags(UNBOUNDED, DRAWN), (Shows::View, false, true, false));
        let untraced = Facts {
            traces: false,
            ..DRAWN
        };
        assert_eq!(flags(TRACED, untraced), (Shows::View, false, true, false));

        // Listing images does not read IDs or force raster passes while path tracing.
        let listing: Change = |data| RenderData {
            list_images: true,
            ..TRACED(data)
        };
        assert_eq!(flags(listing, DRAWN), (Shows::View, false, true, false));

        // Picks force minimal ID passes only when some are waiting.
        let picking: Change = |data| RenderData {
            read_picks: true,
            ..TRACED(data)
        };
        assert_eq!(flags(picking, DRAWN), (Shows::View, false, true, false));
        let waiting = Facts {
            picks_waiting: true,
            ..DRAWN
        };
        assert_eq!(flags(picking, waiting), (Shows::View, true, false, true));

        // Outlines force minimal ID passes.
        let outlined: Change = |data| RenderData {
            outline: Some(OUTLINE),
            ..TRACED(data)
        };
        assert_eq!(flags(outlined, DRAWN), (Shows::View, true, false, true));
        let both: Change = |data| RenderData {
            read_picks: true,
            outline: Some(OUTLINE),
            ..TRACED(data)
        };
        assert_eq!(flags(both, waiting), (Shows::View, true, false, true));

        // A zero-area path-traced view renders nothing.
        let flat_traced: Change = |data| TRACED(flat(data));
        assert_eq!(
            flags(flat_traced, DRAWN),
            (Shows::Nothing, false, false, false)
        );

        // Path tracing never upscales or antialiases, even below native scale.
        let below = Facts {
            rendered: [32, 16],
            ..DRAWN
        };
        let unaliased_traced: Change = |data| RenderData {
            antialiasing: Antialiasing::None,
            ..TRACED(data)
        };
        assert_eq!(
            decided(&none, unaliased_traced, below, |d| (
                d.upscaled,
                d.antialiasing
            )),
            (false, Antialiasing::None)
        );
        assert_eq!(
            decided(&none, TRACED, below, |d| (d.upscaled, d.antialiasing)),
            (false, Antialiasing::None)
        );

        // Non-path-traced view modes and image listing still read IDs and run full raster.
        let shading: Change = |data| RenderData {
            view_mode: Some(ViewMode::Shading(Channel::Normal)),
            ..data
        };
        let list_only: Change = |data| RenderData {
            list_images: true,
            ..data
        };
        assert_eq!(flags(shading, DRAWN), (Shows::View, true, false, false));
        assert_eq!(flags(list_only, DRAWN), (Shows::View, true, false, false));
    }

    /// Bounce light runs only in rendered perspective views whose mode actually reads it.
    #[test]
    fn bounce_light_is_gated_by_view_mode_and_path_tracing() {
        let none = Draws::default();
        let active = |change, facts| decided(&none, change, facts, |d| d.bounce_active);
        const BOUNCED: Change = |data| RenderData {
            viewpoint: Viewpoint {
                projection: Projection::Perspective {
                    fov: 1.0,
                    near: 0.1,
                },
                ..data.viewpoint
            },
            bounce_light: Some(BounceLight::default()),
            ..data
        };
        assert!(!active(SAME, DRAWN), "off without BounceLight");
        assert!(active(BOUNCED, DRAWN), "active in normal perspective view");
        assert!(!active(BOUNCED, SETTLED), "off when showing kept view");
        assert!(
            !active(|data| flat(BOUNCED(data)), DRAWN),
            "off with zero-area viewport"
        );
        let ortho: Change = |data| RenderData {
            viewpoint: Viewpoint {
                projection: Projection::Orthographic {
                    height: 10.0,
                    near: -10.0,
                    far: 10.0,
                },
                ..data.viewpoint
            },
            ..BOUNCED(data)
        };
        assert!(!active(ortho, DRAWN), "off under orthographic projection");
        let zero_spacing: Change = |data| RenderData {
            bounce_light: Some(BounceLight { spacing: 0.0 }),
            ..BOUNCED(data)
        };
        assert!(!active(zero_spacing, DRAWN), "off for non-positive spacing");

        // Disabled while path tracing (whether or not the renderer traces).
        let traced: Change = |data| RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: Some(4),
                bounces: 8,
            }),
            ..BOUNCED(data)
        };
        assert!(!active(traced, DRAWN));
        assert!(!active(
            traced,
            Facts {
                traces: false,
                ..DRAWN
            }
        ));

        // Image inspection views render normally so debug images include bounce light.
        let image: Change = |data| RenderData {
            view_mode: Some(ViewMode::Image("view hdr")),
            ..BOUNCED(data)
        };
        assert!(active(image, DRAWN));

        // Shading channels gate bounce light by `Channel::uses_bounce_light`.
        let channels = [
            (Channel::BaseColor, false),
            (Channel::Normal, false),
            (Channel::VertexNormal, false),
            (Channel::Metallic, false),
            (Channel::Roughness, false),
            (Channel::Occlusion, true),
            (Channel::Emissive, false),
            (Channel::SpecularColor, false),
            (Channel::DirectLight, false),
            (Channel::SkyLight, true),
            (Channel::Reflection, false),
            (Channel::DiffuseLight, true),
            (Channel::SpecularLight, true),
            (Channel::BounceLight, true),
            (Channel::TracedReflection, false),
            (Channel::ReflectionRays, false),
        ];
        for (channel, want) in channels {
            let (mut uploads, draws) = (Uploads::default(), Draws::default());
            let data = RenderData {
                view_mode: Some(ViewMode::Shading(channel)),
                ..BOUNCED(frame(&mut uploads, &draws, &none))
            };
            let decided = decide(&data, DRAWN);
            assert!(
                decided.bounce_retained,
                "channel {channel:?} retains probes"
            );
            assert_eq!(decided.bounce_active, want, "channel {channel:?}");
        }
    }
}
