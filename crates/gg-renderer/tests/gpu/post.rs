//! GPU tests for tonemapping, bloom, color grading, dithering, HDR, blur, exposure, DoF, motion blur, and lens effects.

use std::cell::Cell;
use std::f32::consts::FRAC_PI_2;
use std::f32::consts::FRAC_PI_4;
use std::f32::consts::PI;
use std::f32::consts::SQRT_2;
use std::sync::Arc;

use gg_core::math;
use gg_core::math::DVec3;
use gg_core::math::Mat4;
use gg_core::math::Quat;
use gg_core::math::Vec2;
use gg_core::math::Vec3;
use gg_core::math::Vec4;
use gg_gpu::ColorSpace;
use gg_renderer::{
    AmbientOcclusion, Antialiasing, AutoExposure, Births, Bursts, ColorGrading, ColorVision,
    CutBefore, DepthOfField, DisplayOutput, Draws, EguiFrame, Emission, EmitterShape, Hdr, Lens,
    Material, MeshDraw, Mipmaps, MotionBlur, Outline, Panel, Particles, PixelPick, Projection,
    Reflections, RenderData, RenderLight, RenderLightKind, Renderer, Sampler, Shaders, SkyImage,
    Sprite, Texture, TiltShift, Tonemapper, UploadPath, ViewCallback, ViewMode, Viewpoint,
};

use crate::support::*;

/// Gray and orange from 0.05 to 16 times white through each tonemapper, against their reference.
/// Gray at 0.5 and 2 maps as each tonemapper's formula says. Only the reference checks AgX's gray.
pub(crate) fn tonemappers_match_their_reference() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 64;
    const BRIGHTNESS: [f32; 8] = [0.05, 0.18, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint::default();
    let mut draws = Draws::default();
    for (column, brightness) in (0..).zip(BRIGHTNESS) {
        let x = column as f32 - 3.5;
        for (y, color) in [(0.5, Vec3::ONE), (-0.5, Vec3::new(1.0, 0.35, 0.05))] {
            let at = Mat4::from_translation(Vec3::new(x, y, 0.0));
            draws.push(square, flat, at, (color * brightness).extend(1.0));
        }
    }
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Gray at 0.5 and at 2.
    let grays = [[80, 16], [144, 16]];
    // Stephen Hill's fit of ACES's transforms, whose matrices keep gray gray, of light 1/0.6 brighter.
    let aces = |v: f32| {
        let v = v / 0.6;
        (v * (v + 0.024_578_6) - 0.000_090_537) / (v * (0.983_729 * v + 0.432_951) + 0.238_081)
    };
    let mut rows = Vec::new();
    for tonemapper in [
        Tonemapper::None,
        Tonemapper::PbrNeutral,
        Tonemapper::Aces,
        Tonemapper::Agx,
        Tonemapper::Photographic,
    ] {
        let data = RenderData {
            tonemapper,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        // PBR Neutral takes 0.04 off, and rolls 1.96 off to 1 - 0.24² / (1.96 + 0.24 - 0.76).
        let expected = match tonemapper {
            Tonemapper::None => Some([0.5, 1.0]),
            Tonemapper::PbrNeutral => Some([0.46, 0.96]),
            Tonemapper::Aces => Some([aces(0.5), aces(2.0)]),
            Tonemapper::Agx => None,
            // From 0.444 up, it rolls off to 1.
            Tonemapper::Photographic => Some([0.4949, 0.8537]),
        };
        for (pixel, gray) in grays.into_iter().zip(expected.into_iter().flatten()) {
            let gray = encoded(gray);
            let got = pixel_at(&frame, WIDTH, pixel);
            assert!(
                close(got, [gray, gray, gray, 255]),
                "{tonemapper:?} maps gray to {got:?} at {pixel:?}, not {gray}"
            );
        }
        rows.extend(frame);
    }
    shut_down(renderer);
    compare("tonemappers", WIDTH, HEIGHT * 5, &rows);
}

/// Colors past a half float's most show as white through PBR Neutral, and NaN shows as black.
///
/// The colors are red, which may round to infinite, infinite red and infinite white. They show so
/// under each antialiasing, frame after frame. Except at the NaN square, no pixel is darker than
/// the clear color in a channel and brighter in none, like a pixel blended with NaN would be.
/// Beside the red, TAA's filter spreads some of the red's light. Those pixels are redder, and
/// darker in green and blue, which PBR Neutral takes more off.
pub(crate) fn colors_past_a_half_float_show_as_its_brightest() {
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 16;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint::default();
    let mut draws = Draws::default();
    let colors = [
        Vec3::new(1.0e6, 0.0, 0.0),
        Vec3::new(f32::INFINITY, 0.0, 0.0),
        Vec3::INFINITY,
        Vec3::NAN,
    ];
    for (x, color) in [-3.0, -1.0, 1.0, 3.0].into_iter().zip(colors) {
        let at = Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        draws.push(square, flat, at, color.extend(1.0));
    }
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let shown = [[255; 4], [255; 4], [255; 4], [0, 0, 0, 255]];
    for antialiasing in [Antialiasing::None, Antialiasing::Taa, Antialiasing::Smaa] {
        for frame in 0..4 {
            let data = RenderData {
                tonemapper: Tonemapper::PbrNeutral,
                antialiasing,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            let pixels = frame_pixels(&mut renderer);
            for (middle, color) in [[8, 8], [24, 8], [40, 8], [56, 8]].into_iter().zip(shown) {
                let got = pixel_at(&pixels, WIDTH, middle);
                assert!(
                    close(got, color),
                    "{antialiasing:?}, frame {frame}: {got:?} at {middle:?}, not {color:?}"
                );
            }
            // Pixels left of the NaN square and its neighbor, checked against the corner's clear
            // color.
            let clear = pixel_at(&pixels, WIDTH, [0, 0]);
            let dark = (0..HEIGHT)
                .flat_map(|y| (0..51).map(move |x| [x, y]))
                .map(|at| (at, pixel_at(&pixels, WIDTH, at)))
                .find(|(_, pixel)| {
                    let darker = |(&got, clear): (&u8, u8)| got < clear.saturating_sub(1);
                    let brighter = |(&got, clear): (&u8, u8)| got > clear.saturating_add(1);
                    pixel.iter().zip(clear).any(darker) && !pixel.iter().zip(clear).any(brighter)
                });
            assert!(
                dark.is_none(),
                "{antialiasing:?}, frame {frame}: {dark:?} is darker than the clear color, {clear:?}"
            );
        }
    }
    shut_down(renderer);
}

/// A bright square in the world blooms evenly and fades, and one on the canvas doesn't bloom.
///
/// The canvas draws after the bloom. Both hold with or without TAA. Without bloom, nothing spreads.
/// Where nothing reads the view after the bloom, the tonemapping blends the bloom in, as bloom's
/// own last pass does where a lens reads it after, graded or not.
/// No light passes the three levels' reach, 52.5 pixels in all:
///
/// - each downsample into level k adds 2^(k + 1) pixels (13 taps, 2 texels out);
/// - each upsample from level i + 1, and the final blend, adds 3.5 × 2^i (a bilinear tent 2 texels
///   out).
pub(crate) fn bloom_spreads_light_round_what_is_bright_and_no_further() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 128;
    // Pixels from the square's edges.
    const REACH: f32 = 52.5;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let bright = Vec4::new(64.0, 64.0, 64.0, 1.0);
    let mut draws = Draws::default();
    // Over pixels 63 and 64 each way.
    let at = Mat4::from_scale_rotation_translation(
        Vec3::new(2.0, 2.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(-64.0, 0.0, 0.0),
    );
    draws.push(square, flat, at, bright);
    // Over pixels 191 and 192 across and 63 and 64 down.
    let mut canvas = Draws::default();
    let on_canvas = Mat4::from_translation(Vec3::new(192.0, 64.0, 0.0))
        * Mat4::from_scale(Vec3::new(2.0, 2.0, 1.0));
    canvas.push_sprite(
        on_canvas,
        Sprite {
            color: bright,
            ..Sprite::default()
        },
    );
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let render =
        |renderer: &mut Renderer, stores: &mut Stores, bloom, antialiasing, grading, lens| {
            let mut pixels = Vec::new();
            // Enough frames for TAA's history to settle.
            for _ in 0..16 {
                let data = RenderData {
                    bloom,
                    antialiasing,
                    color_grading: grading,
                    lens,
                    canvas: &canvas,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(renderer, data);
                pixels = frame_pixels(renderer);
            }
            pixels
        };
    let background = [CLEAR[0], CLEAR[1], CLEAR[2]].map(encoded);
    let background = [background[0], background[1], background[2], 255];
    let red = |pixels: &[u8], at: [u32; 2]| pixel_at(pixels, WIDTH, at)[0];
    // Red `d` pixels right, left, below and above the square.
    let around = |pixels: &[u8], d: u32| {
        [
            red(pixels, [64 + d, 64]),
            red(pixels, [63 - d, 64]),
            red(pixels, [64, 64 + d]),
            red(pixels, [64, 63 - d]),
        ]
    };
    let plain = ColorGrading::IDENTITY;
    let graded = ColorGrading {
        temperature: 0.35,
        contrast: 1.15,
        saturation: 1.25,
        ..plain
    };
    // A lens that changes no color by a level, which keeps bloom's last pass.
    let barely_lensed = Lens {
        vignette: 1.0e-7,
        ..Lens::NONE
    };
    // How many bytes of two frames differ by more than a level.
    let differing =
        |a: &[u8], b: &[u8]| a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 1).count();
    let unbloomed = render(
        &mut renderer,
        &mut stores,
        0.0,
        Antialiasing::None,
        plain,
        Lens::NONE,
    );
    for d in [2, 8] {
        assert!(
            close(pixel_at(&unbloomed, WIDTH, [64 + d, 64]), background),
            "without bloom, the square's light spreads {d} pixels"
        );
    }
    let bloomed = render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::None,
        plain,
        Lens::NONE,
    );
    let by_its_pass = render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::None,
        plain,
        barely_lensed,
    );
    assert_eq!(
        differing(&bloomed, &by_its_pass),
        0,
        "the tonemapping blends the bloom in unlike bloom's last pass"
    );
    let graded_late = render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::None,
        graded,
        Lens::NONE,
    );
    let graded_by_pass = render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::None,
        graded,
        barely_lensed,
    );
    assert_eq!(
        differing(&graded_late, &graded_by_pass),
        0,
        "graded, the tonemapping blends the bloom in unlike bloom's last pass"
    );
    let mut nearer = u8::MAX;
    for d in [2, 4, 8, 16, 24] {
        let light = around(&bloomed, d);
        assert!(
            light.iter().all(|&l| l.abs_diff(light[0]) <= 1),
            "the square's light {d} pixels away isn't the same each way: {light:?}"
        );
        assert!(
            light[0] > background[0] && light[0] < nearer,
            "the square's light {d} pixels away is {}, not between the background's {} and \
             {nearer} nearer",
            light[0],
            background[0]
        );
        nearer = light[0];
    }
    // Whether pixel `at` overlaps the reach round the square, on pixels 63 and 64.
    let reached = |at: u32| (at + 1) as f32 > 63.0 - REACH && (at as f32) < 65.0 + REACH;
    for y in 0..HEIGHT {
        for x in 0..WIDTH * 5 / 8 {
            let got = pixel_at(&bloomed, WIDTH, [x, y]);
            assert!(
                (reached(x) && reached(y)) || close(got, background),
                "the square's light reaches ({x}, {y}), past the levels' reach: {got:?}"
            );
        }
    }
    let canvas_light = |pixels: &[u8]| {
        for (x, y) in [(194, 64), (189, 64), (192, 67), (192, 60), (200, 64)] {
            let got = pixel_at(pixels, WIDTH, [x, y]);
            assert!(
                close(got, background),
                "the canvas's square blooms to ({x}, {y}): {got:?}"
            );
        }
        assert_eq!(red(pixels, [192, 64]), 255, "the canvas's square shows");
    };
    canvas_light(&bloomed);
    let antialiased = render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::Taa,
        plain,
        Lens::NONE,
    );
    canvas_light(&antialiased);
    // Frames without TAA start the next TAA's history afresh, as they started this one's.
    render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::None,
        plain,
        Lens::NONE,
    );
    let by_its_pass = render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::Taa,
        plain,
        barely_lensed,
    );
    assert_eq!(
        differing(&antialiased, &by_its_pass),
        0,
        "antialiased, the tonemapping blends the bloom in unlike bloom's last pass"
    );
    render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::None,
        graded,
        Lens::NONE,
    );
    let graded_taa_late = render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::Taa,
        graded,
        Lens::NONE,
    );
    render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::None,
        graded,
        Lens::NONE,
    );
    let graded_taa_by_pass = render(
        &mut renderer,
        &mut stores,
        0.25,
        Antialiasing::Taa,
        graded,
        barely_lensed,
    );
    assert_eq!(
        differing(&graded_taa_late, &graded_taa_by_pass),
        0,
        "antialiased and graded, the tonemapping blends the bloom in unlike bloom's last pass"
    );
    let light = around(&antialiased, 8);
    assert!(
        light.iter().all(|&l| l > background[0]),
        "antialiased, the square's light doesn't spread: {light:?}"
    );
    shut_down(renderer);
    compare("bloom", WIDTH, HEIGHT, &bloomed);
}

/// A lone pixel of 65,504 blooms under half as much as a 4 by 4 square of the same light.
///
/// The bloom is measured 6 to 24 pixels out. Karis's average weighs the first downsample's boxes by
/// 1 / (1 + luminance), so a firefly doesn't bloom into a blot.
pub(crate) fn a_lone_bright_pixel_blooms_less_than_a_square_of_its_light() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // A unit to a pixel, from the view's middle.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: SIZE as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let brightest = 65_504.0;
    // A square `side` pixels a side round `middle`, holding `brightest` in all.
    let lit = |side: f32, middle: Vec2| {
        let mut draws = Draws::default();
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(side, side, 1.0),
            Quat::IDENTITY,
            middle.extend(0.0),
        );
        let color = Vec3::splat(brightest / (side * side)).extend(1.0);
        draws.push(square, flat, at, color);
        draws
    };
    let viewport = filling([SIZE, SIZE]);
    let background = decoded(encoded(CLEAR[0]));
    let mut spread = |draws: &Draws| {
        settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
        let data = RenderData {
            bloom: 0.0005,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        let mut light = 0.0;
        for y in 0..SIZE {
            for x in 0..SIZE {
                let far = x.abs_diff(64).max(y.abs_diff(64));
                if (6..=24).contains(&far) {
                    light += decoded(pixel_at(&pixels, SIZE, [x, y])[0]) - background;
                }
            }
        }
        light
    };
    // Only pixel (64, 64), then pixels 62 to 65 each way.
    let lone = spread(&lit(1.0, Vec2::new(0.5, -0.5)));
    let patch = spread(&lit(4.0, Vec2::ZERO));
    shut_down(renderer);
    assert!(patch > 1.0, "the square's light hardly spreads: {patch}");
    assert!(
        lone < 0.5 * patch,
        "a lone pixel spreads {lone} of light, against {patch} from a square of its light"
    );
}

/// Color grading without a tonemapper, against its reference.
///
/// Each channel is within a step of `ColorGrading::graded`, which `color_grading.rs` checks. The
/// identity and a color grading a hair off change nothing. The canvas isn't graded.
pub(crate) fn color_grading_transforms_as_it_says() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 8;
    const COLORS: [Vec3; 16] = [
        Vec3::new(0.18, 0.18, 0.18),
        Vec3::new(0.5, 0.5, 0.5),
        Vec3::new(0.8, 0.1, 0.05),
        Vec3::new(0.1, 0.6, 0.2),
        Vec3::new(0.05, 0.1, 0.7),
        Vec3::new(0.9, 0.4, 0.1),
        Vec3::new(0.02, 0.01, 0.03),
        Vec3::new(0.9, 0.9, 0.6),
        Vec3::new(0.3, 0.05, 0.6),
        Vec3::new(0.65, 0.55, 0.05),
        Vec3::new(0.02, 0.4, 0.45),
        Vec3::new(0.33, 0.27, 0.21),
        Vec3::new(0.7, 0.02, 0.3),
        Vec3::new(0.12, 0.12, 0.35),
        Vec3::new(0.45, 0.8, 0.6),
        Vec3::new(0.004, 0.06, 0.01),
    ];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // A unit to a pixel, from the view's middle.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let mut draws = Draws::default();
    for (i, color) in COLORS.into_iter().enumerate() {
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(8.0, 8.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(i as f32 * 8.0 + 4.0 - WIDTH as f32 / 2.0, 0.0, 0.0),
        );
        draws.push(square, flat, at, color.extend(1.0));
    }
    // Red over the first square's top left 4 by 4, clear of its middle.
    let red = Vec4::new(0.8, 0.1, 0.05, 1.0);
    let mut canvas = Draws::default();
    let corner = Mat4::from_translation(Vec3::new(2.0, 6.0, 0.0))
        * Mat4::from_scale(Vec3::new(4.0, 4.0, 1.0));
    canvas.push_sprite(
        corner,
        Sprite {
            color: red,
            ..Sprite::default()
        },
    );
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut graded = |color_grading: ColorGrading, canvas: &Draws| {
        let data = RenderData {
            color_grading,
            canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let none = Draws::default();
    // Each square's middle pixel.
    let middles = |pixels: &[u8]| -> Vec<[u8; 4]> {
        (0..COLORS.len() as u32)
            .map(|i| pixel_at(pixels, WIDTH, [i * 8 + 4, 4]))
            .collect()
    };
    // Each square within a step of what `color_grading` makes of it on the CPU.
    let shows = |pixels: &[u8], what: &str, color_grading: ColorGrading| {
        for (got, color) in middles(pixels).into_iter().zip(COLORS) {
            let want = color_grading.graded(color).to_array().map(encoded);
            let near = (got.iter().zip(want)).all(|(&g, w)| g.abs_diff(w) <= 1);
            assert!(near, "{what} shows {color} as {got:?}, not {want:?}");
        }
    };
    let mut rows = Vec::new();
    let grades = [
        ("the identity", ColorGrading::IDENTITY),
        (
            "saturation 0",
            ColorGrading {
                saturation: 0.0,
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "saturation 2",
            ColorGrading {
                saturation: 2.0,
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "a slope of a half",
            ColorGrading {
                slope: Vec3::splat(0.5),
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "contrast 1.5",
            ColorGrading {
                contrast: 1.5,
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "ASC CDL",
            ColorGrading {
                slope: Vec3::new(0.8, 1.1, 0.9),
                offset: Vec3::new(0.05, 0.0, 0.02),
                power: Vec3::new(1.2, 0.9, 1.0),
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "a golden hour",
            ColorGrading {
                temperature: 0.35,
                tint: 0.05,
                contrast: 1.15,
                saturation: 1.25,
                slope: Vec3::new(1.05, 1.0, 0.95),
                offset: Vec3::new(0.0, 0.0, 0.01),
                power: Vec3::ONE,
            },
        ),
        (
            "the coolest and greenest white balance",
            ColorGrading {
                temperature: -1.0,
                tint: -1.0,
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "a warmer white balance",
            ColorGrading {
                temperature: 0.5,
                ..ColorGrading::IDENTITY
            },
        ),
    ];
    for (what, color_grading) in grades {
        let pixels = graded(color_grading, &none);
        shows(&pixels, what, color_grading);
        rows.push(pixels);
    }
    let ungraded = &rows[0];
    for (got, color) in middles(ungraded).into_iter().zip(COLORS) {
        let want = color.to_array().map(encoded);
        let near = (got.iter().zip(want)).all(|(&g, w)| g.abs_diff(w) <= 1);
        assert!(near, "ungraded, {color} shows as {got:?}, not {want:?}");
    }
    for got in middles(&rows[1]) {
        assert!(got[0] == got[1] && got[1] == got[2], "{got:?} isn't gray");
    }
    let [r, _, b, _] = middles(&rows[8])[0];
    assert!(
        r > b + 4,
        "a warmer white balance makes mid gray {r} red and {b} blue"
    );
    let nearly = graded(
        ColorGrading {
            contrast: 1.0 + 1.0e-6,
            ..ColorGrading::IDENTITY
        },
        &none,
    );
    let differs = (nearly.iter().zip(ungraded)).filter(|(a, b)| a.abs_diff(**b) > 1);
    assert_eq!(
        differs.count(),
        0,
        "color grading a hair from the identity changes the view"
    );
    let gray_under_canvas = graded(
        ColorGrading {
            saturation: 0.0,
            ..ColorGrading::IDENTITY
        },
        &canvas,
    );
    let want = red.truncate().to_array().map(encoded);
    let got = pixel_at(&gray_under_canvas, WIDTH, [1, 1]);
    let near = (got.iter().zip(want)).all(|(&g, w)| g.abs_diff(w) <= 1);
    assert!(
        near,
        "the canvas's red is graded to {got:?}, not left {want:?}"
    );
    let [r, g, b, _] = middles(&gray_under_canvas)[0];
    assert!(r == g && g == b, "the world under the canvas isn't graded");

    // A taller view (>= 32 px) so bloom has levels for routing, TAA, view-mode and kept-view
    // checks.
    const TALL: u32 = 64;
    renderer.resize(WIDTH, TALL);
    let tall_viewport = filling([WIDTH, TALL]);
    let tall_viewpoint = pixel_viewpoint(TALL);
    let mut tall_draws = Draws::default();
    for (i, color) in COLORS.into_iter().enumerate() {
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(8.0, TALL as f32, 1.0),
            Quat::IDENTITY,
            Vec3::new(i as f32 * 8.0 + 4.0 - WIDTH as f32 / 2.0, 0.0, 0.0),
        );
        tall_draws.push(square, flat, at, color.extend(1.0));
    }
    let golden = grades[6].1;
    let differing =
        |a: &[u8], b: &[u8]| a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 1).count();

    // 1. Grading without bloom declares no bloom images.
    render_without_ui(
        &mut renderer,
        RenderData {
            color_grading: golden,
            list_images: true,
            ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
        },
    );
    assert!(
        !renderer
            .images()
            .iter()
            .any(|image| image.name == "bloom 1"),
        "grading without bloom declared bloom 1"
    );
    render_without_ui(
        &mut renderer,
        RenderData {
            bloom: 0.25,
            color_grading: golden,
            list_images: true,
            ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
        },
    );
    assert!(
        renderer
            .images()
            .iter()
            .any(|image| image.name == "bloom 1"),
        "grading with bloom at {WIDTH}x{TALL} should declare bloom 1"
    );

    // 2. Graded view with TAA (bloom 0.0 and bloom 0.25) matches CPU reference and non-late path.
    let mut taa_unbloomed = Vec::new();
    for _ in 0..16 {
        render_without_ui(
            &mut renderer,
            RenderData {
                antialiasing: Antialiasing::Taa,
                color_grading: golden,
                ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
            },
        );
        taa_unbloomed = frame_pixels(&mut renderer);
    }
    for (i, color) in COLORS.into_iter().enumerate() {
        let got = pixel_at(&taa_unbloomed, WIDTH, [i as u32 * 8 + 4, TALL / 2]);
        let want = golden.graded(color).to_array().map(encoded);
        let near = got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 1);
        assert!(
            near,
            "TAA graded without bloom shows {color} as {got:?}, not {want:?}"
        );
    }
    let barely_lensed = Lens {
        vignette: 1.0e-7,
        ..Lens::NONE
    };
    let mut render_taa_bloom = |lens: Lens| {
        // Reset TAA history first so both runs see identical jitter history.
        render_without_ui(
            &mut renderer,
            RenderData {
                antialiasing: Antialiasing::None,
                color_grading: golden,
                ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
            },
        );
        let mut pixels = Vec::new();
        for _ in 0..16 {
            render_without_ui(
                &mut renderer,
                RenderData {
                    antialiasing: Antialiasing::Taa,
                    bloom: 0.25,
                    color_grading: golden,
                    lens,
                    ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
                },
            );
            pixels = frame_pixels(&mut renderer);
        }
        pixels
    };
    let taa_bloom_late = render_taa_bloom(Lens::NONE);
    let taa_bloom_composite = render_taa_bloom(barely_lensed);
    assert_eq!(
        differing(&taa_bloom_late, &taa_bloom_composite),
        0,
        "TAA graded with bloom late path differs from composite path"
    );

    // 3. ViewMode::Image("view colors") on a graded frame shows ungraded pixels.
    render_without_ui(
        &mut renderer,
        RenderData {
            color_grading: golden,
            view_mode: Some(ViewMode::Image("view colors")),
            ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
        },
    );
    let view_colors = frame_pixels(&mut renderer);
    for (i, color) in COLORS.into_iter().enumerate() {
        let got = pixel_at(&view_colors, WIDTH, [i as u32 * 8 + 4, TALL / 2]);
        let want = color.to_array().map(encoded);
        let near = got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 1);
        assert!(
            near,
            "ViewMode::Image(\"view colors\") on a graded frame showed {color} as {got:?}, not \
             ungraded {want:?}"
        );
    }

    // 4. Graded view under view_blur kept across frames renders graded on both direct and
    // read-back tonemap paths.
    let desaturated = ColorGrading {
        saturation: 0.0,
        ..ColorGrading::IDENTITY
    };
    let before_kept = renderer.frames_kept();
    let mut drawn_blurred = Vec::new();
    for frame in 0..=SETTLED {
        render_without_ui(
            &mut renderer,
            RenderData {
                color_grading: desaturated,
                view_blur: 1.0,
                ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
            },
        );
        assert_eq!(
            renderer.frames_kept(),
            before_kept,
            "kept early at frame {frame}"
        );
        if frame == SETTLED {
            drawn_blurred = frame_pixels(&mut renderer);
        }
    }
    render_without_ui(
        &mut renderer,
        RenderData {
            color_grading: desaturated,
            view_blur: 1.0,
            ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
        },
    );
    assert!(
        renderer.frames_kept() > before_kept,
        "blurred graded view wasn't kept after settling"
    );
    let kept_blurred = frame_pixels(&mut renderer);
    assert_eq!(
        differing(&drawn_blurred, &kept_blurred),
        0,
        "kept graded blurred view differs from its drawn frame"
    );
    for pixel in kept_blurred.as_chunks::<4>().0 {
        assert!(
            pixel[0] == pixel[1] && pixel[1] == pixel[2],
            "kept blurred view wasn't graded to gray: {pixel:?}"
        );
    }
    // Also exercise the kept view's kept-SDR tonemap pass (`read_view: true`).
    let kept_before_read = renderer.frames_kept();
    render_without_ui(
        &mut renderer,
        RenderData {
            color_grading: desaturated,
            view_blur: 1.0,
            read_view: true,
            ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
        },
    );
    assert!(
        renderer.frames_kept() > kept_before_read,
        "read_view unsettled kept graded blurred view"
    );
    let kept_read = frame_pixels(&mut renderer);
    assert_eq!(
        differing(&kept_blurred, &kept_read),
        0,
        "kept graded blurred view with read_view differs from direct tonemap"
    );
    // Confirm the same blurred scene ungraded has colored pixels.
    render_without_ui(
        &mut renderer,
        RenderData {
            color_grading: ColorGrading::IDENTITY,
            view_blur: 1.0,
            ..stores.data(tall_viewport, tall_viewpoint, &tall_draws)
        },
    );
    let ungraded_blurred = frame_pixels(&mut renderer);
    assert!(
        ungraded_blurred
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0].abs_diff(p[2]) > 20),
        "ungraded blurred view had no colored pixels to distinguish grading"
    );

    shut_down(renderer);
    compare(
        "color_grading",
        WIDTH,
        HEIGHT * rows.len() as u32,
        &rows.concat(),
    );
}

/// PBR Neutral's dither breaks a gradient's bands and keeps its mean.
///
/// The gradient spans 2.3 steps of 8 bits. The dither makes many changes a row, not rounding's 2
/// band edges. It keeps each 16 columns' mean within a tenth of a step. Black and white stay exact.
pub(crate) fn dithering_keeps_a_gradients_mean_and_breaks_its_bands() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // A unit to a pixel, from the view's middle.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let shade = |x: u32| 0.2 + 0.01 * (x as f32 + 0.5) / WIDTH as f32;
    // The gradient, or what PBR Neutral makes of it: the gradient 0.04 less.
    let gradient = |less: f32| {
        let mut draws = Draws::default();
        for x in 0..WIDTH {
            let at = Mat4::from_scale_rotation_translation(
                Vec3::new(1.0, HEIGHT as f32, 1.0),
                Quat::IDENTITY,
                Vec3::new(x as f32 + 0.5 - WIDTH as f32 / 2.0, 0.0, 0.0),
            );
            draws.push(square, flat, at, Vec3::splat(shade(x) - less).extend(1.0));
        }
        draws
    };
    let (drawn, mapped) = (gradient(0.0), gradient(0.04));
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &drawn);
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &drawn)
    };
    render_without_ui(&mut renderer, data);
    let dithered = frame_pixels(&mut renderer);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &mapped));
    let rounded = frame_pixels(&mut renderer);
    // Black, and 65,504, which PBR Neutral rolls off to within a millionth of white.
    let mut ends = Draws::default();
    for (x, gray) in [(-0.25, 0.0), (0.25, 65_504.0)] {
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(WIDTH as f32 / 2.0, HEIGHT as f32, 1.0),
            Quat::IDENTITY,
            Vec3::new(x * WIDTH as f32, 0.0, 0.0),
        );
        ends.push(square, flat, at, Vec3::splat(gray).extend(1.0));
    }
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &ends)
    };
    render_without_ui(&mut renderer, data);
    let ended = frame_pixels(&mut renderer);
    shut_down(renderer);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let want = if x < WIDTH / 2 { 0 } else { 255 };
            let got = pixel_at(&ended, WIDTH, [x, y]);
            assert_eq!(got, [want, want, want, 255], "dithered at ({x}, {y})");
        }
    }
    // How often each row's gray changes.
    let changes = |pixels: &[u8]| -> Vec<usize> {
        let gray = |x, y| pixel_at(pixels, WIDTH, [x, y])[1];
        let row = |y| (1..WIDTH).filter(|&x| gray(x, y) != gray(x - 1, y)).count();
        (0..HEIGHT).map(row).collect()
    };
    // Rounded, a row changes only at its bands' 2 edges, where the GPU's rounding may waver
    // between pixels.
    let banded = changes(&rounded).into_iter().max().expect("rows");
    assert!(banded <= 6, "rounded, a row changes {banded} times");
    let least = changes(&dithered).into_iter().min().expect("rows");
    assert!(least > 64, "dithered, a row changes only {least} times");
    // The gradient in 8-bit steps, sRGB-encoded.
    let exact = |x: u32| level(shade(x) - 0.04);
    let mean_of = |pixels: &[u8], columns: std::ops::Range<u32>| {
        let sum: f32 = (columns.clone())
            .flat_map(|x| (0..HEIGHT).map(move |y| [x, y]))
            .map(|at| f32::from(pixel_at(pixels, WIDTH, at)[1]))
            .sum();
        sum / (columns.len() as u32 * HEIGHT) as f32
    };
    let mut rounding_strays = 0.0_f32;
    for start in (0..WIDTH).step_by(16) {
        let columns = start..start + 16;
        let want = columns.clone().map(exact).sum::<f32>() / 16.0;
        let got = mean_of(&dithered, columns.clone());
        assert!(
            (got - want).abs() < 0.1,
            "dithered, columns {columns:?} average {got}, not {want}"
        );
        rounding_strays = rounding_strays.max((mean_of(&rounded, columns) - want).abs());
    }
    assert!(
        rounding_strays > 0.2,
        "rounding keeps the mean within {rounding_strays}, which tells dithering nothing"
    );
}

/// A sprite of linear RGBA `color` on the canvas, over the pixels from `[x, y]`, the view's bottom
/// left first, `size` across and up.
fn canvas_sprite(canvas: &mut Draws, [x, y]: [f32; 2], size: [f32; 2], color: [f32; 4]) {
    let middle = Vec3::new(x + size[0] / 2.0, y + size[1] / 2.0, 0.0);
    let at = Mat4::from_translation(middle) * Mat4::from_scale(Vec3::new(size[0], size[1], 1.0));
    let color = Vec4::from(color);
    canvas.push_sprite(
        at,
        Sprite {
            color,
            ..Sprite::default()
        },
    );
}

/// Black is 0 to the bit, in SDR, scRGB and HDR10, whatever is set.
///
/// It's black in the view, under a half black canvas and under an opaque one, through each
/// tonemapper, brightness and color vision, blurred or not. An OLED display then turns it off.
pub(crate) fn black_stays_0_whatever_the_display_is_set_to() {
    const SIZE: [u32; 2] = [32, 16];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let draws = columns(&mut stores, SIZE, &[Vec3::ZERO]);
    let mut canvas = Draws::default();
    canvas_sprite(&mut canvas, [0.0, 0.0], [8.0, 16.0], [0.0, 0.0, 0.0, 1.0]);
    canvas_sprite(&mut canvas, [8.0, 0.0], [8.0, 16.0], [0.0, 0.0, 0.0, 0.5]);
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for space in [ColorSpace::Srgb, ColorSpace::ScRgb, ColorSpace::Hdr10] {
        renderer.set_offscreen_color_space(space);
        for tonemapper in Tonemapper::ALL {
            for brightness in [0.25, 1.0, 4.0] {
                for color_vision in ColorVision::ALL {
                    for view_blur in [0.0, 1.0] {
                        let display = DisplayOutput {
                            hdr: Some(Hdr::default()),
                            brightness,
                            color_vision,
                        };
                        let data = RenderData {
                            clear_color: [0.0, 0.0, 0.0, 1.0],
                            tonemapper,
                            display,
                            view_blur,
                            canvas: &canvas,
                            ..stores.data(viewport, viewpoint, &draws)
                        };
                        render_without_ui(&mut renderer, data);
                        let pixels = frame_pixels(&mut renderer);
                        let lit =
                            match space {
                                ColorSpace::Srgb => (pixels.as_chunks::<4>().0.iter())
                                    .any(|pixel| pixel[..3] != [0; 3]),
                                ColorSpace::ScRgb => (pixels.as_chunks::<8>().0.iter())
                                    .any(|pixel| pixel[..6] != [0; 6]),
                                // Alpha has the top 2 bits.
                                ColorSpace::Hdr10 => (pixels.as_chunks::<4>().0.iter())
                                    .any(|&pixel| u32::from_le_bytes(pixel) << 2 != 0),
                            };
                        assert!(
                            !lit,
                            "black isn't 0 in {space:?} through {tonemapper:?}, blurred by \
                             {view_blur}, with {display:?}"
                        );
                    }
                }
            }
        }
    }
    shut_down(renderer);
}

/// HDR shows SDR's mid-tones as SDR does, and rolls highlights off to the display's peak.
///
/// In scRGB and HDR10, at two paper whites and peaks:
///
/// - Up to each tonemapper's knee, gray shows as its SDR formula says, AgX's as its SDR frame.
/// - Past the knee, it brightens with the light, over SDR's. The brightest light reaches the peak,
///   and nothing of the view passes it.
/// - Without a tonemapper, light shows as drawn, up to the peak.
/// - The canvas's white shows at the paper white. What's brighter on it shows as bright as it's
///   drawn, past the peak too: a picture to set the peak by is brighter than the peak. SDR clamps
///   it at white.
pub(crate) fn hdr_keeps_sdrs_mid_tones_and_rolls_highlights_off_to_its_peak() {
    const GRAYS: [f32; 12] = [
        0.02, 0.05, 0.18, 0.5, 0.75, 1.0, 2.0, 4.0, 8.0, 16.0, 64.0, 65_504.0,
    ];
    const COLUMN: u32 = 8;
    const SIZE: [u32; 2] = [COLUMN * GRAYS.len() as u32, 16];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let draws = columns(&mut stores, SIZE, &GRAYS.map(Vec3::splat));
    // Along the bottom: white, then five times it.
    let mut canvas = Draws::default();
    canvas_sprite(&mut canvas, [0.0, 0.0], [16.0, 4.0], [1.0; 4]);
    canvas_sprite(&mut canvas, [16.0, 0.0], [16.0, 4.0], [5.0, 5.0, 5.0, 1.0]);
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut shown = |space, tonemapper, hdr| {
        renderer.set_offscreen_color_space(space);
        let data = RenderData {
            tonemapper,
            display: DisplayOutput {
                hdr: Some(hdr),
                ..DisplayOutput::default()
            },
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let light = frame_light(&mut renderer, space, hdr);
        let at = |x: u32, y: u32| light[(y * SIZE[0] + x) as usize];
        let grays: Vec<f32> = (0..GRAYS.len() as u32)
            .map(|i| {
                // The middle pixels' mean, as HDR10 is dithered.
                let pixels = (2..6).flat_map(|x| (2..10).map(move |y| [x, y]));
                let sum: f32 = pixels.map(|[x, y]| at(i * COLUMN + x, y).y).sum();
                sum / 32.0
            })
            .collect();
        (grays, [at(8, 14).y, at(24, 14).y])
    };
    let aces = |v: f32| {
        let v = v / 0.6;
        (v * (v + 0.024_578_6) - 0.000_090_537) / (v * (0.983_729 * v + 0.432_951) + 0.238_081)
    };
    let dim = Hdr {
        paper_white: 300.0,
        peak: 600.0,
        ..Hdr::default()
    };
    for hdr in [Hdr::default(), dim] {
        let headroom = hdr.peak / hdr.paper_white;
        for tonemapper in Tonemapper::ALL {
            let (sdr, clamped) = shown(ColorSpace::Srgb, tonemapper, hdr);
            assert_eq!(clamped, [1.0, 1.0], "SDR's canvas ends at white");
            for (space, tolerance) in [(ColorSpace::ScRgb, 0.002), (ColorSpace::Hdr10, 0.02)] {
                let what = format!("{space:?} through {tonemapper:?} with {hdr:?}");
                let (got, canvas) = shown(space, tonemapper, hdr);
                for (gray, (&got, &sdr)) in GRAYS.into_iter().zip(got.iter().zip(&sdr)) {
                    // What the tonemapper's formula shows the gray at, where this knows it.
                    let want = match tonemapper {
                        Tonemapper::PbrNeutral => {
                            let less = if gray < 0.08 {
                                gray - 6.25 * gray * gray
                            } else {
                                0.04
                            };
                            let (x, d) = (gray - less, headroom - 0.76);
                            let rolled = headroom - d * d / (x + d - 0.76);
                            Some(if x < 0.76 { x } else { rolled })
                        }
                        Tonemapper::Aces => (gray <= 0.6).then(|| aces(gray)),
                        Tonemapper::Agx => None,
                        Tonemapper::Photographic => {
                            let past = gray - 0.444;
                            let t = (gray / 0.2152).min(1.0);
                            let toe = 0.2152 * math::libm::powf(gray / 0.2152, 1.28);
                            Some(if past > 0.0 {
                                0.444 + past / (1.0 + past / (headroom - 0.444))
                            } else {
                                toe + (gray - toe) * t * t * (3.0 - 2.0 * t)
                            })
                        }
                        Tonemapper::None => Some(gray.min(headroom)),
                    };
                    if let Some(want) = want {
                        assert!(
                            (got - want).abs() <= tolerance * want + 1e-4,
                            "{what}: {gray} shows at {got} times white, not {want}"
                        );
                    } else if tonemapper == Tonemapper::Agx && gray <= 1.0 {
                        // SDR's frame is dithered in steps of 8 bits.
                        assert!(
                            (got - sdr).abs() <= 0.01 * sdr + 0.002,
                            "{what}: {gray} shows at {got} times white, and at {sdr} in SDR"
                        );
                    } else {
                        assert!(
                            got > sdr,
                            "{what}: {gray} shows at {got}, under SDR's {sdr}"
                        );
                    }
                }
                assert!(
                    got.is_sorted_by(|a, b| a < b) || tonemapper == Tonemapper::None,
                    "{what}: brighter light doesn't show brighter: {got:?}"
                );
                let most = got[GRAYS.len() - 1];
                // Two of HDR10's codes are 0.9% apart here. GPUs round light between them either
                // way.
                let over = match space {
                    ColorSpace::Hdr10 => 1.009,
                    _ => 1.005,
                };
                assert!(
                    (0.99 * headroom..=over * headroom).contains(&most),
                    "{what}: the brightest light shows at {most} times white, not {headroom}"
                );
                for (light, want) in canvas.into_iter().zip([1.0, 5.0]) {
                    assert!(
                        (light - want).abs() <= tolerance * want,
                        "{what}: the canvas's {want} shows at {light} times the paper white"
                    );
                }
            }
        }
    }
    shut_down(renderer);
}

/// Each color vision parts two colors its eye confuses, and leaves every gray as it is.
///
/// The colors are as far apart to that eye as Machado's matrices say. Grays stay to the bit in SDR
/// and scRGB, past white too.
pub(crate) fn color_visions_part_confused_colors_and_keep_grays() {
    const SIZE: [u32; 2] = [128, 16];
    // Machado, Oliveira and Fernandes's, as shaders/tonemap.slang has them, with a pair nearly
    // alike to each eye.
    let visions = [
        (
            ColorVision::Protanopia,
            [
                Vec3::new(0.152_286, 1.052_583, -0.204_868),
                Vec3::new(0.114_503, 0.786_281, 0.099_216),
                Vec3::new(-0.003_882, -0.048_116, 1.051_998),
            ],
            [Vec3::new(0.6, 0.15, 0.1), Vec3::new(0.25, 0.2, 0.1)],
        ),
        (
            ColorVision::Deuteranopia,
            [
                Vec3::new(0.367_322, 0.860_646, -0.227_968),
                Vec3::new(0.280_085, 0.672_501, 0.047_413),
                Vec3::new(-0.011_820, 0.042_940, 0.968_881),
            ],
            [Vec3::new(0.6, 0.15, 0.1), Vec3::new(0.0, 0.4, 0.075)],
        ),
        (
            ColorVision::Tritanopia,
            [
                Vec3::new(1.255_528, -0.076_749, -0.178_779),
                Vec3::new(-0.078_411, 0.930_809, 0.147_602),
                Vec3::new(0.004_733, 0.691_367, 0.303_900),
            ],
            [Vec3::new(0.1, 0.3, 0.7), Vec3::new(0.05, 0.375, 0.35)],
        ),
    ];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    // 0 to twice white, so half of them are past it.
    let grays: Vec<Vec3> = (0..64).map(|i| Vec3::splat(i as f32 / 31.5)).collect();
    let gray_draws = columns(&mut stores, SIZE, &grays);
    let pairs = visions.map(|(.., pair)| columns(&mut stores, SIZE, &pair));
    let hdr = Hdr::default();
    let mut show = |renderer: &mut Renderer, space, color_vision, draws: &Draws| {
        renderer.set_offscreen_color_space(space);
        settle(renderer, &mut stores, viewport, viewpoint, draws);
        let data = RenderData {
            display: DisplayOutput {
                hdr: Some(hdr),
                color_vision,
                ..DisplayOutput::default()
            },
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    };
    for space in [ColorSpace::Srgb, ColorSpace::ScRgb] {
        show(&mut renderer, space, ColorVision::Off, &gray_draws);
        let off = frame_pixels(&mut renderer);
        for (vision, ..) in visions {
            show(&mut renderer, space, vision, &gray_draws);
            let on = frame_pixels(&mut renderer);
            assert!(off == on, "{vision:?} changes grays in {space:?}");
        }
    }
    for ((vision, sees, pair), draws) in visions.into_iter().zip(&pairs) {
        let seen = |[a, b]: [Vec3; 2]| {
            let eye = |color: Vec3| Vec3::from(sees.map(|row| row.dot(color)));
            (eye(a) - eye(b)).length()
        };
        // The middles of the two columns.
        let mut shown = |vision| {
            show(&mut renderer, ColorSpace::Srgb, vision, draws);
            let light = frame_light(&mut renderer, ColorSpace::Srgb, hdr);
            [light[32], light[96]]
        };
        let off = shown(ColorVision::Off);
        assert!(
            (off[0] - pair[0]).length() < 0.01 && (off[1] - pair[1]).length() < 0.01,
            "off, {pair:?} shows as {off:?}"
        );
        let (before, after) = (seen(off), seen(shown(vision)));
        assert!(
            before < 0.07 && after > 0.25,
            "{vision:?}'s eye sees {pair:?} {before} apart uncorrected, and {after} corrected"
        );
    }
    shut_down(renderer);
}

/// The player's brightness bends the mid-tones, the view's and the canvas's alike.
///
/// - Each color's brightest channel is raised to 1 over it, and the hue stays.
/// - Black, white and HDR's light past white stay.
/// - A brightness of 1, or none that's finite, changes no byte under any tonemapper.
/// - A tool's view of an image shows without it.
pub(crate) fn brightness_bends_the_mid_tones_alone() {
    const SIZE: [u32; 2] = [128, 16];
    const COLUMN: u32 = 32;
    let brown = Vec3::new(0.4, 0.2, 0.1);
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let colors = [Vec3::ZERO, brown, Vec3::ONE, Vec3::splat(3.0)];
    let draws = columns(&mut stores, SIZE, &colors);
    // The view's brown, over the bottom of its black.
    let mut canvas = Draws::default();
    let [r, g, b] = brown.to_array();
    canvas_sprite(&mut canvas, [0.0, 0.0], [32.0, 4.0], [r, g, b, 1.0]);
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let hdr = Hdr::default();
    let mut render = |renderer: &mut Renderer, brightness, tonemapper, view_mode| {
        let data = RenderData {
            tonemapper,
            display: DisplayOutput {
                hdr: Some(hdr),
                brightness,
                ..DisplayOutput::default()
            },
            canvas: &canvas,
            view_mode,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
    };
    for (space, past) in [(ColorSpace::Srgb, 1.0), (ColorSpace::ScRgb, 3.0)] {
        renderer.set_offscreen_color_space(space);
        for brightness in [0.5, 1.0, 2.0] {
            render(&mut renderer, brightness, Tonemapper::None, None);
            let light = frame_light(&mut renderer, space, hdr);
            let at = |x: u32, y: u32| light[(y * SIZE[0] + x) as usize];
            let bent = brown * (math::libm::powf(0.4, 1.0 / brightness) / 0.4);
            let wants = [Vec3::ZERO, bent, Vec3::ONE, Vec3::splat(past)];
            let column = |i: usize| at(i as u32 * COLUMN + 16, 4);
            let shown = (wants.into_iter().enumerate())
                .map(|(i, want)| (column(i), want))
                .chain([(at(16, 14), bent)]);
            for (got, want) in shown {
                assert!(
                    (got - want).abs().max_element() <= 0.005 * past,
                    "at a brightness of {brightness}, {space:?} shows {got}, not {want}"
                );
            }
        }
    }
    renderer.set_offscreen_color_space(ColorSpace::Srgb);
    for tonemapper in Tonemapper::ALL {
        render(&mut renderer, 1.0, tonemapper, None);
        let unset = frame_pixels(&mut renderer);
        render(&mut renderer, f32::NAN, tonemapper, None);
        let nan = frame_pixels(&mut renderer);
        assert!(unset == nan, "{tonemapper:?} shows NaN's brightness");
        render(&mut renderer, 2.0, tonemapper, None);
        let brighter = frame_pixels(&mut renderer);
        assert!(unset != brighter, "{tonemapper:?} shows no brightness");
    }
    let image = Some(ViewMode::Image("view colors"));
    render(&mut renderer, 1.0, Tonemapper::None, image);
    let unset = frame_pixels(&mut renderer);
    render(&mut renderer, 2.0, Tonemapper::None, image);
    assert!(
        unset == frame_pixels(&mut renderer),
        "an image a tool reads shows the player's brightness"
    );
    shut_down(renderer);
}

/// A blurred view is out of focus: an edge spreads as a Gaussian does, as wide as asked.
///
/// - At each blur, the edge's spread is that share of a 40th of the view's shorter side, 6 pixels.
///   At 1, its profile is the Gaussian's, rising pixel by pixel without a step or a kink.
/// - Detail is gone rather than glowing: stripes of 4 pixels are even.
/// - An even color stays, and so does the canvas, sharp.
/// - 0, less and NaN change no byte, and make none of the blur's images.
/// - It holds under TAA at half the render scale, and is dithered without a tonemapper.
pub(crate) fn a_view_blur_is_a_soft_defocus() {
    const SIZE: [u32; 2] = [320, 240];
    const WIDEST: f32 = 6.0;
    // scRGB then holds light as it is.
    let hdr = Hdr {
        paper_white: ColorSpace::SCRGB_ONE,
        peak: 1_000.0,
        ..Hdr::default()
    };
    let display = DisplayOutput {
        hdr: Some(hdr),
        ..DisplayOutput::default()
    };
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    let edge = columns(&mut stores, SIZE, &[Vec3::ZERO, Vec3::splat(0.8)]);
    let stripes: Vec<Vec3> = (0..80).map(|i| Vec3::splat((i % 2) as f32)).collect();
    let stripes = columns(&mut stores, SIZE, &stripes);
    let even = columns(&mut stores, SIZE, &[Vec3::new(0.3, 0.5, 0.05)]);
    // Over the view's middle 8 pixels, along its bottom.
    let mut canvas = Draws::default();
    canvas_sprite(&mut canvas, [156.0, 0.0], [8.0, 8.0], [1.0; 4]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &even);
    renderer.set_offscreen_color_space(ColorSpace::ScRgb);
    let mut row = |renderer: &mut Renderer, draws: &Draws, view_blur, y: u32| -> Vec<Vec3> {
        let data = RenderData {
            display,
            view_blur,
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        let start = (y * SIZE[0]) as usize;
        frame_light(renderer, ColorSpace::ScRgb, hdr)[start..start + SIZE[0] as usize].to_vec()
    };
    // The blur weighs light by 1 over 1 plus its brightest channel, so the edge is even in that.
    let weighed = |light: f32| light / (1.0 + light);
    for blur in [0.1, 0.25, 0.5, 0.75, 1.0] {
        let shown = row(&mut renderer, &edge, blur, 100);
        let profile: Vec<f32> = shown
            .iter()
            .map(|light| weighed(light.y) / weighed(0.8))
            .collect();
        // Each step's share of the rise, at the boundary between two pixels.
        let steps: Vec<(f32, f32)> = (1..)
            .zip(profile.windows(2))
            .map(|(x, pair)| (x as f32, pair[1] - pair[0]))
            .collect();
        let risen: f32 = steps.iter().map(|(_, step)| step).sum();
        let middle: f32 = steps.iter().map(|(x, step)| x * step).sum::<f32>() / risen;
        let variance: f32 = (steps.iter())
            .map(|(x, step)| (x - middle) * (x - middle) * step)
            .sum::<f32>()
            / risen;
        let (got, want) = (math::libm::sqrtf(variance), blur * WIDEST);
        assert!(
            (got - want).abs() < 0.05 * want + 0.05 && (middle - 160.0).abs() < 0.05,
            "a blur of {blur} spreads the edge at {middle} by {got} pixels, not {want}"
        );
        assert!(
            steps.iter().all(|&(_, step)| step > -1e-3),
            "a blur of {blur} doesn't rise across the edge"
        );
        if blur == 1.0 {
            for (x, &got) in (0..).zip(&profile) {
                let deviations = (x as f32 + 0.5 - 160.0) / WIDEST;
                let want = 0.5 * (1.0 + math::libm::erff(deviations / SQRT_2));
                // Two levels' mix, which is near a Gaussian but not one.
                assert!(
                    (got - want).abs() < 0.03,
                    "the edge is {got} risen at {x}, not a Gaussian's {want}"
                );
            }
            // The Gaussian's slope turns by at most 0.24 over its variance, a pixel.
            let kink = (steps.windows(2))
                .map(|pair| (pair[1].1 - pair[0].1).abs())
                .fold(0.0, f32::max);
            assert!(
                kink < 0.02,
                "the edge's slope turns by {kink} within a pixel"
            );
        }
    }
    let striped = row(&mut renderer, &stripes, 1.0, 100);
    let inner = striped[40..280].iter().map(|light| light.y);
    let (least, most) = inner.fold((f32::MAX, f32::MIN), |(least, most), light| {
        (least.min(light), most.max(light))
    });
    assert!(
        most - least < 0.01,
        "blurred, stripes still range from {least} to {most}"
    );
    for (x, light) in row(&mut renderer, &even, 1.0, 100).into_iter().enumerate() {
        let want = Vec3::new(0.3, 0.5, 0.05);
        assert!(
            (light - want).abs().max_element() < 0.002,
            "blurred, {want} shows as {light} at {x}"
        );
    }
    let over = row(&mut renderer, &edge, 1.0, 236);
    for (x, light) in (150..170).zip(&over[150..170]) {
        let on_canvas = (156..164).contains(&x);
        assert_eq!(light.y == 1.0, on_canvas, "{light} on the canvas at {x}");
    }

    renderer.set_offscreen_color_space(ColorSpace::Srgb);
    let mut render = |renderer: &mut Renderer, view_blur, antialiasing, render_scale| {
        let data = RenderData {
            view_blur,
            antialiasing,
            render_scale,
            canvas: &canvas,
            list_images: true,
            ..stores.data(viewport, viewpoint, &edge)
        };
        render_without_ui(renderer, data);
        let blurs = (renderer.images().iter()).any(|image| image.name.starts_with("view blur"));
        (frame_pixels(renderer), blurs)
    };
    let (sharp, made) = render(&mut renderer, 0.0, Antialiasing::None, 1.0);
    assert!(!made, "a view without a blur makes the blur's images");
    for none in [-1.0, f32::NAN] {
        let (pixels, made) = render(&mut renderer, none, Antialiasing::None, 1.0);
        assert!(
            pixels == sharp && !made,
            "a blur of {none} changes the view"
        );
    }
    let (blurred, made) = render(&mut renderer, 1.0, Antialiasing::None, 1.0);
    assert!(made, "a blurred view makes the blur's images");
    let rows = |pixels: &[u8], y: u32| region(pixels, SIZE[0], [0, y], [SIZE[0], 1]);
    assert!(
        (100..104).any(|y| rows(&blurred, y) != rows(&blurred, y + 1)),
        "a blurred view isn't dithered without a tonemapper"
    );
    // At half the scale, the blur is the same share of the view.
    for _ in 0..8 {
        let (scaled, _) = render(&mut renderer, 1.0, Antialiasing::Taa, 0.5);
        for x in [100, 150, 160, 170, 220] {
            let (got, want) = (
                pixel_at(&scaled, SIZE[0], [x, 100]),
                pixel_at(&blurred, SIZE[0], [x, 100]),
            );
            assert!(
                got[1].abs_diff(want[1]) <= 6,
                "at half the scale, {got:?} at {x}, not {want:?}"
            );
        }
    }
    shut_down(renderer);
}

/// Without a tonemapper, what a translucent canvas covers is dithered, and flat colors aren't.
///
/// A gradient of the canvas's alpha over black, 13 steps of 8 bits wide, changes many times a row
/// rather than at its bands' edges, and keeps its mean. The bare view keeps its colors, and so does
/// an opaque canvas those of 8 bits.
pub(crate) fn a_translucent_canvas_is_dithered_without_a_tonemapper() {
    const SIZE: [u32; 2] = [256, 64];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    // Black above, where the gradient is. Gray along the bottom 16 rows.
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let gray = Vec4::new(0.2, 0.2, 0.2, 1.0);
    let bottom = Mat4::from_scale_rotation_translation(
        Vec3::new(256.0, 16.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.0, -24.0, 0.0),
    );
    draws.push(square, flat, bottom, gray);
    let alpha = |x: u32| 0.01 + 0.01 * (x as f32 + 0.5) / SIZE[0] as f32;
    let mut canvas = Draws::default();
    for x in 0..SIZE[0] {
        let color = [1.0, 1.0, 1.0, alpha(x)];
        canvas_sprite(&mut canvas, [x as f32, 32.0], [1.0, 32.0], color);
    }
    let light = decoded(124);
    let opaque = [light, light, light, 1.0];
    canvas_sprite(&mut canvas, [0.0, 16.0], [256.0, 16.0], opaque);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        clear_color: [0.0, 0.0, 0.0, 1.0],
        canvas: &canvas,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let pixels = frame_pixels(&mut renderer);
    shut_down(renderer);
    let at = |x, y| pixel_at(&pixels, SIZE[0], [x, y]);
    // Rows count from the top.
    for y in 0..32 {
        let changes = (1..SIZE[0]).filter(|&x| at(x, y) != at(x - 1, y)).count();
        assert!(changes > 64, "row {y} changes only {changes} times");
    }
    for start in (0..SIZE[0]).step_by(16) {
        let columns = start..start + 16;
        let exact = |x: u32| level(alpha(x));
        let want = columns.clone().map(exact).sum::<f32>() / 16.0;
        let sum: f32 = (columns.clone())
            .flat_map(|x| (0..32).map(move |y| [x, y]))
            .map(|[x, y]| f32::from(at(x, y)[1]))
            .sum();
        let got = sum / (16.0 * 32.0);
        assert!(
            (got - want).abs() < 0.1,
            "columns {columns:?} average {got}, not {want}"
        );
    }
    for y in 32..SIZE[1] {
        for x in 0..SIZE[0] {
            assert_eq!(at(x, y), [124, 124, 124, 255], "at ({x}, {y})");
        }
    }
}

/// A UI's dark shades have no bands: a panel's shade, a glow and a shadow, over daylight and over a
/// page that covers the view, in 8 bits and in HDR10, with a tonemapper and without.
///
/// - Each 8 columns average what the shade is there: to a tenth of a step in 8 bits, and to a fifth
///   in HDR10, which GPUs encode less exactly. A band is half a step off at its edges.
/// - The same page again is the same to the bit, so a still one doesn't crawl.
pub(crate) fn dark_shades_have_no_bands() {
    const SIZE: [u32; 2] = [1024, 256];
    const ACROSS: u32 = 8;
    const DAYLIGHT: f32 = 0.79;
    const PAGE: f32 = 0.006;
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    let draws = columns(&mut stores, SIZE, &[Vec3::splat(DAYLIGHT)]);
    let eased = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
    };
    let gray = |light: f32, alpha: f32| Vec3::splat(light).extend(alpha);
    let size = SIZE.map(|side| side as f32);
    // Taller than the view, so only its sides fade.
    let soft = |color: Vec4| Panel {
        softness: size[0] / 2.0,
        ..Panel::plain(Vec2::new(size[0], 8.0 * size[0]), color)
    };
    let across = |left: Vec4, right: Vec4| Panel::across(size.into(), left, right);
    let page = |light: f32| across(gray(light, 1.0), gray(light, 1.0));
    // How far in from the nearer side, of half the width.
    let inward = |x: f32| eased(2.0 * x.min(1.0 - x));
    // The panels of each shade, and its light a share of the way across, over daylight.
    type Light<'a> = &'a dyn Fn(f32, f32) -> f32;
    let shades: [(&str, Vec<Panel>, Light<'_>); 4] = [
        (
            "a shade over daylight",
            vec![across(gray(0.0, 1.0), gray(0.0, 0.9))],
            &|x, day| day * 0.1 * eased(x),
        ),
        (
            "a page's own shade",
            vec![across(gray(0.0, 1.0), gray(PAGE, 1.0))],
            &|x, _| PAGE * eased(x),
        ),
        (
            "a glow on a black page",
            vec![page(0.0), soft(gray(1.0, PAGE))],
            &|x, _| PAGE * inward(x),
        ),
        (
            "a shadow on a page",
            vec![page(PAGE), soft(gray(0.0, 1.0))],
            &|x, _| PAGE * (1.0 - inward(x)),
        ),
    ];
    let canvases: Vec<Draws> = (shades.iter())
        .map(|(_, panels, _)| {
            let mut canvas = Draws::default();
            let middle = Vec3::new(size[0] / 2.0, size[1] / 2.0, 0.0);
            for panel in panels {
                let at = Mat4::from_translation(middle);
                canvas.push_panel(&mut stores.shaders, at, panel);
            }
            canvas
        })
        .collect();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let hdr = Hdr::default();
    let spaces = [
        (ColorSpace::Srgb, 255.0, 0.1),
        (ColorSpace::Hdr10, 1023.0, 0.2),
    ];
    for (space, steps, tolerance) in spaces {
        renderer.set_offscreen_color_space(space);
        // What the output holds `light` as, in its steps.
        let encoded = |light: f32| match space {
            ColorSpace::Hdr10 => {
                let p = math::libm::powf(light * hdr.paper_white / 10_000.0, 0.159_301_76);
                let ratio = (0.835_937_5 + 18.851_563 * p) / (1.0 + 18.6875 * p);
                steps * math::libm::powf(ratio, 78.84375)
            }
            _ => steps * math::linear_to_srgb(light),
        };
        for tonemapper in [Tonemapper::None, Tonemapper::PbrNeutral] {
            let day = match tonemapper {
                Tonemapper::None => DAYLIGHT,
                _ => DAYLIGHT - 0.04,
            };
            for ((name, _, light), canvas) in shades.iter().zip(&canvases) {
                let mut render = || {
                    let data = RenderData {
                        tonemapper,
                        display: DisplayOutput {
                            hdr: Some(hdr),
                            ..DisplayOutput::default()
                        },
                        canvas,
                        ..stores.data(viewport, viewpoint, &draws)
                    };
                    render_without_ui(&mut renderer, data);
                    frame_pixels(&mut renderer)
                };
                let pixels = render();
                let what = format!("{name} in {space:?} through {tonemapper:?}");
                assert!(pixels == render(), "{what} changes as it rests");
                let held = |x: u32, y: u32| {
                    let pixel = pixel_at(&pixels, SIZE[0], [x, y]);
                    match space {
                        ColorSpace::Hdr10 => (u32::from_le_bytes(pixel) >> 10) & 1023,
                        _ => u32::from(pixel[1]),
                    }
                };
                let wanted = |x: u32| encoded(light((x as f32 + 0.5) / size[0], day));
                for start in (0..SIZE[0]).step_by(ACROSS as usize) {
                    let columns = start..start + ACROSS;
                    let want = columns.clone().map(wanted).sum::<f32>() / ACROSS as f32;
                    let at = columns.flat_map(|x| (0..SIZE[1]).map(move |y| (x, y)));
                    let sum: u32 = at.map(|(x, y)| held(x, y)).sum();
                    let got = sum as f32 / (ACROSS * SIZE[1]) as f32;
                    assert!(
                        (got - want).abs() < tolerance,
                        "{what} averages step {got} from column {start}, not {want}"
                    );
                }
            }
        }
    }
    shut_down(renderer);
}

/// How many frames draw a still blurred view of its own size before it's kept: `SETTLED` in
/// src/kept_view.rs.
const SETTLED: u64 = 128;

/// A world for the tests of kept views: a ball over a floor of mirrors, in a sun's shadow, with a
/// burst of particles, and everything that accumulates over frames.
struct Held {
    renderer: Renderer,
    stores: Stores,
    ball: MeshDraw,
    /// What every frame picks.
    picks: &'static [PixelPick],
    /// Whether frames meter their view for auto exposure, and reflect. [`Held::stream`] turns it off.
    metering: bool,
}

/// What a frame of [`Held`] shows.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HeldFrame {
    size: [u32; 2],
    /// The frame of the world's it's at, which moves the ball, the view and the particles.
    at: u32,
    view_blur: f32,
    render_scale: f32,
    display: DisplayOutput,
}

impl HeldFrame {
    fn first() -> Self {
        Self {
            size: [192, 128],
            at: 0,
            view_blur: 0.0,
            render_scale: 1.0,
            display: DisplayOutput::default(),
        }
    }
}

impl Held {
    fn new(picks: &'static [PixelPick]) -> Self {
        let [width, height] = HeldFrame::first().size;
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [128, 64], |x, y| {
            let shade = 0.2 + 0.6 * (x / 8 % 2) as f32;
            [shade, 0.5 * shade, 1.0 - y as f32 / 64.0]
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: Vec3::new(-0.4, -1.0, -0.3).normalize(),
            color: Vec3::splat(PI),
            range: None,
            shadow_distance: Some(20.0),
            size: 0.0,
        }];
        let square = model_square(&mut stores.meshes);
        let sphere = sphere(&mut stores.meshes, 0.5, 24, 48);
        let mut draw = |mesh, color, workflow| {
            let material = stores.materials.add(&Material {
                base_color: color,
                workflow,
                ..Material::default()
            });
            MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
        };
        let floor = draw(square, Vec4::new(0.9, 0.9, 0.9, 1.0), metallic(1.0, 0.1));
        let wall = draw(square, Vec4::new(0.1, 0.2, 0.85, 1.0), metallic(0.0, 0.5));
        let ball = draw(sphere, Vec4::new(0.8, 0.1, 0.1, 1.0), metallic(0.0, 0.4));
        let lying = Quat::from_rotation_x(-FRAC_PI_2);
        let lying =
            Mat4::from_scale_rotation_translation(Vec3::new(8.0, 8.0, 1.0), lying, Vec3::ZERO);
        stores.scene.set(0, lying, &floor, 1);
        let standing = Mat4::from_translation(Vec3::new(1.6, 0.8, -1.2));
        let standing = standing * Mat4::from_scale(Vec3::new(1.0, 1.6, 1.0));
        stores.scene.set(1, standing, &wall, 2);
        Self {
            renderer: renderer(width, height),
            stores,
            ball,
            picks,
            metering: true,
        }
    }

    /// Renders `frame` under `canvas`, or a square, and picks `picks` besides its own.
    fn render_over(&mut self, frame: HeldFrame, canvas: Option<&Draws>, picks: &[PixelPick]) {
        let HeldFrame {
            size,
            at,
            view_blur,
            render_scale,
            display,
        } = frame;
        let time = at as f32 / 60.0;
        let mut draws = Draws::default();
        draws.draw_scene();
        let rolling = Vec3::new(-1.2 + time, 0.5, -1.0);
        draws.push_draw(Mat4::from_translation(rolling), &self.ball, 3);
        let place = Mat4::from_translation(Vec3::new(0.6, 1.4, -0.5));
        draws.push_particles(Particles {
            id: 9,
            fresh: false,
            most: 64,
            now: f64::from(at),
            tick: 1.0 / 60.0,
            births: Births::none(place),
            bursts: Bursts {
                count: u32::from(at == 1),
                size: 40,
                time: 1.0,
                ..Bursts::none(place)
            },
            emission: Emission {
                shape: EmitterShape::Sphere { radius: 0.6 },
                speed: [0.1, 0.3],
                lifetime: [4.0; 2],
                spin: [0.0; 2],
                acceleration: Vec3::ZERO,
                drag: 0.0,
                size: [0.3; 2],
                color: [Vec4::new(0.9, 0.7, 0.1, 0.9); 2],
                texture: None,
                cells: [1, 1],
                additive: false,
                lit: false,
                stretch: 0.0,
                softness: 0.0,
            },
        });
        let mut square = Draws::default();
        canvas_sprite(
            &mut square,
            [20.0, 20.0],
            [40.0, 24.0],
            [0.9, 0.5, 0.1, 0.5],
        );
        let picks = [self.picks, picks].concat();
        let viewpoint = Viewpoint {
            position: DVec3::new(f64::from(time) * 0.5, 1.2, 4.0),
            rotation: Quat::from_rotation_x(-0.2),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        };
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            antialiasing: Antialiasing::Taa,
            auto_exposure: self.metering.then(|| AutoExposure {
                min: -4.0,
                ..AutoExposure::default()
            }),
            ambient_occlusion: Some(AmbientOcclusion::default()),
            reflections: self.metering.then(Reflections::default),
            motion_blur: Some(MotionBlur::default()),
            bloom: 0.1,
            time,
            view_blur,
            render_scale,
            display,
            canvas: canvas.unwrap_or(&square),
            picks: &picks,
            ..self.stores.data(filling(size), viewpoint, &draws)
        };
        render_without_ui(&mut self.renderer, data);
    }

    fn render(&mut self, frame: HeldFrame) {
        self.render_over(frame, None, &[]);
    }

    /// Renders `frame` until everything is drawable, in a multiple of 8 frames, without metering or
    /// reflections.
    ///
    /// Frames before that draw no world, and how many they are depends on when the assets stream
    /// in, which differs between worlds and runs. A world that metered them would start its
    /// exposure from a different mean, and its cycles of 8 frames, the antialiasing's offsets and
    /// the occlusion's noise, would start at a different frame, as would the 64 of the reflections'
    /// rays. So the worlds of a test stream first, and then meter and cycle alike.
    fn stream(&mut self, frame: HeldFrame) {
        self.metering = false;
        for drawn in 1..=200 {
            self.render(frame);
            self.pixels();
            if drawn % 8 == 0 && self.renderer.streaming().is_empty() {
                self.metering = true;
                return;
            }
        }
        panic!("the assets never streamed in");
    }

    /// Renders `frame`, and returns whether the view was kept for it.
    fn keeps(&mut self, frame: HeldFrame) -> bool {
        let before = self.renderer.frames_kept();
        self.render(frame);
        self.renderer.frames_kept() > before
    }

    fn pixels(&mut self) -> Vec<u8> {
        frame_pixels(&mut self.renderer)
    }
}

/// A blurred view whose inputs stay is kept, and shows as one that frames go on drawing.
///
/// Three renderers play [`Held`]'s world. Then it holds behind a blur. One renderer keeps the view
/// after [`SETTLED`] frames. The others never do, because they pick every frame. One of them goes
/// on drawing the held world. The other holds it only for the frames the first drew.
///
/// - Each frame kept shows within 3 levels of the one drawn.
/// - Once the world goes on, sharp, the first frame and those after are within 1 level of the
///   shorter pause's, but for a few pixels. So what accumulates over frames goes on as if the
///   frames kept hadn't been. A kept view holds its exposure's last metered mean, where a drawn one
///   re-meters its jittered frames, and antialiasing turns that difference of about 1e-5 into a few
///   levels on a few edge pixels.
/// - The frames kept let go of no memory, and those after take what the frames before the pause
///   took. A frame of a world that moves takes more than a still one: a scratch shadow map.
pub(crate) fn a_still_blurred_view_is_kept_and_goes_on_as_if_drawn() {
    const PLAYED: u32 = 24;
    // After the resume, the pixels that may be off by more than 1 level, and by how much. On an
    // RTX 4090 at most 2 pixels are off, by at most 3 levels. On an Apple M5 Max, by meshlets, 2
    // are, one of them by up to 6: the same pixel each frame, which is off by 5 with no light
    // casting shadows, and as much with the shadow maps kept as with each drawn afresh every
    // frame. A resume that loses what accumulates moves thousands of pixels.
    const RESUME_OFF: usize = 16;
    const RESUME_MOST: u8 = 8;
    // Past the frames after which a graph frees images left undeclared. Odd, because the images
    // that frames write and read by turns must go on in turn.
    const KEPT: u64 = 129;
    const PICK: &[PixelPick] = &[PixelPick {
        tag: 1,
        pixel: [0, 0],
    }];
    let (mut keeping, mut drawing) = (Held::new(&[]), Held::new(PICK));
    let mut shorter = Held::new(PICK);
    let mut frame = HeldFrame::first();
    for world in [&mut keeping, &mut drawing, &mut shorter] {
        world.stream(frame);
        for _ in 0..8 {
            world.render(frame);
        }
        assert!(world.renderer.streaming().is_empty());
        for at in 1..=PLAYED {
            world.render(HeldFrame { at, ..frame });
        }
    }
    let played = keeping.renderer.transient_bytes();
    (frame.at, frame.view_blur) = (PLAYED, 1.0);
    // The first frame finds that the blur changed, and the next copies the draws to compare with.
    for held in 0..=SETTLED {
        assert!(!keeping.keeps(frame), "kept after {held} frames");
        drawing.render(frame);
        shorter.render(frame);
    }
    let bytes = keeping.renderer.transient_bytes();
    for held in 0..KEPT {
        assert!(keeping.keeps(frame), "drawn after {held} frames kept");
        drawing.render(frame);
        let most = apart(&keeping.pixels(), &drawing.pixels());
        assert!(most <= 3, "{most} levels off after {held} frames kept");
        assert_eq!(keeping.renderer.transient_bytes(), bytes, "memory held");
    }
    assert_eq!(drawing.renderer.frames_kept(), 0, "a pick needs the IDs");
    frame.view_blur = 0.0;
    for after in 1..=24 {
        frame.at += 1;
        assert!(!keeping.keeps(frame), "kept, though the world goes on");
        shorter.render(frame);
        let (kept, drawn) = (keeping.pixels(), shorter.pixels());
        let most = apart(&kept, &drawn);
        let off = (kept.chunks(4).zip(drawn.chunks(4)))
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 1))
            .count();
        assert!(
            off <= RESUME_OFF && most <= RESUME_MOST,
            "frame {after} after: {off} pixels off by more than 1, the most {most} levels"
        );
        assert_eq!(keeping.renderer.transient_bytes(), played, "memory");
    }
    for world in [keeping, drawing, shorter] {
        shut_down(world.renderer);
    }
}

/// A kept view is drawn again for what would show otherwise, and only then.
///
/// src/kept_view.rs tests each input it compares. Here a renderer that keeps the view shows what
/// one that always draws it shows, within 3 levels, as these change behind the pause:
///
/// - the canvas, the display's brightness, and HDR: the view stays kept;
/// - a pick: one frame draws the view, answers as it should, and the next keeps it at once;
/// - the window's size, and the render scale: the view is drawn until it settles;
/// - a blur of 0, as a page of graphics settings asks for: every frame draws it.
pub(crate) fn a_kept_view_is_drawn_again_once_it_would_differ() {
    const PICK: PixelPick = PixelPick {
        tag: 1,
        pixel: [0, 0],
    };
    let hdr = Hdr::default();
    let (mut keeping, mut drawing) = (Held::new(&[]), Held::new(&[PICK]));
    let mut frame = HeldFrame {
        at: 8,
        view_blur: 1.0,
        ..HeldFrame::first()
    };
    for world in [&mut keeping, &mut drawing] {
        world.stream(HeldFrame { at: 0, ..frame });
        for at in 0..8 {
            world.render(HeldFrame { at, ..frame });
        }
    }
    // Renders the same in both until the first keeps the view, which takes `drawn` frames.
    let settle = |keeping: &mut Held, drawing: &mut Held, frame: HeldFrame, drawn: u64| {
        for i in 0..drawn {
            assert!(!keeping.keeps(frame), "{frame:?} kept after {i} frames");
            drawing.render(frame);
        }
        assert!(keeping.keeps(frame), "{frame:?} drawn after {drawn} frames");
        drawing.render(frame);
        let most = apart(&keeping.pixels(), &drawing.pixels());
        assert!(most <= 3, "{frame:?} is {most} levels off");
    };
    settle(&mut keeping, &mut drawing, frame, SETTLED + 1);
    let shown = keeping.pixels();

    // What's over the view.
    let mut canvas = Draws::default();
    canvas_sprite(&mut canvas, [0.0, 0.0], [96.0, 128.0], [0.1, 0.2, 0.7, 0.5]);
    let before = keeping.renderer.frames_kept();
    for world in [&mut keeping, &mut drawing] {
        world.render_over(frame, Some(&canvas), &[]);
    }
    assert_eq!(keeping.renderer.frames_kept(), before + 1, "another canvas");
    let most = apart(&keeping.pixels(), &drawing.pixels());
    assert!(most <= 3, "under another canvas, {most} levels off");
    assert!(apart(&keeping.pixels(), &shown) > 20, "the canvas shows");

    // The display.
    frame.display.brightness = 1.5;
    settle(&mut keeping, &mut drawing, frame, 0);
    frame.display.hdr = Some(hdr);
    for world in [&mut keeping, &mut drawing] {
        (world.renderer).set_offscreen_color_space(ColorSpace::ScRgb);
    }
    assert!(keeping.keeps(frame), "drawn again for HDR");
    drawing.render(frame);
    let [kept, drawn] = [&mut keeping, &mut drawing]
        .map(|world| frame_light(&mut world.renderer, ColorSpace::ScRgb, hdr));
    // In levels that go on past white, because the eye tells highlights apart no better than SDR's.
    let levels = |light: &Vec3| Vec3::from(light.to_array().map(level));
    let most = (kept.iter().zip(&drawn))
        .map(|(kept, drawn)| (levels(kept) - levels(drawn)).abs().max_element())
        .fold(0.0, f32::max);
    assert!(most <= 3.0, "in HDR, {most} levels off");
    assert!(
        kept.iter().any(|light| light.max_element() > 0.2),
        "the view shows"
    );
    frame.display = DisplayOutput::default();
    for world in [&mut keeping, &mut drawing] {
        (world.renderer).set_offscreen_color_space(ColorSpace::Srgb);
    }
    settle(&mut keeping, &mut drawing, frame, 0);

    // A pick on the canvas's sprite, and one on the floor.
    let before = keeping.renderer.frames_kept();
    let picks = [([30, 90], 0), ([96, 120], 1)];
    let picks: Vec<(PixelPick, u64)> = (1..)
        .zip(picks)
        .map(|(tag, (pixel, id))| (PixelPick { tag, pixel }, id))
        .collect();
    let asked: Vec<PixelPick> = picks.iter().map(|&(pick, _)| pick).collect();
    keeping.render_over(frame, None, &asked);
    assert_eq!(keeping.renderer.frames_kept(), before, "a pick draws");
    assert!(keeping.keeps(frame), "drawn again after a pick");
    assert!(keeping.keeps(frame), "drawn again after a pick");
    let expected: Vec<(u64, u64)> = picks.iter().map(|&(pick, id)| (pick.tag, id)).collect();
    assert_eq!(keeping.renderer.picked(), expected);

    // The view's size, and the size it renders at.
    for size in [[160, 120], [200, 140]] {
        frame.size = size;
        for world in [&mut keeping, &mut drawing] {
            world.renderer.resize(size[0], size[1]);
        }
        settle(&mut keeping, &mut drawing, frame, SETTLED + 1);
    }
    frame.render_scale = 0.5;
    settle(&mut keeping, &mut drawing, frame, 4 * SETTLED + 1);
    settle(&mut keeping, &mut drawing, frame, 0);

    // A page that shows the view sharp, then back.
    let sharp = HeldFrame {
        view_blur: 0.0,
        ..frame
    };
    for _ in 0..SETTLED + 8 {
        assert!(!keeping.keeps(sharp), "a sharp view kept");
    }
    for _ in 0..=4 * SETTLED {
        assert!(!keeping.keeps(frame), "kept as soon as it's blurred");
    }
    assert!(keeping.keeps(frame));
    shut_down(keeping.renderer);
    shut_down(drawing.renderer);
}

/// An HDR output keeps its highlights under an outline, in a UI that paints the view and as the
/// view is read back, and shows the UI at the paper white.
///
/// The view read back is SDR's, to the byte, outline and all.
pub(crate) fn an_hdr_output_shows_outlines_and_ui_and_reads_back_sdr() {
    const SIZE: [u32; 2] = [96, 64];
    let hdr = Hdr::default();
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    let mut draws = columns(&mut stores, SIZE, &[Vec3::splat(8.0), Vec3::splat(0.1)]);
    let sprite = Sprite {
        color: Vec4::new(0.1, 0.3, 0.2, 1.0),
        ..Sprite::default()
    };
    let place = Mat4::from_translation(Vec3::new(24.0, 0.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    draws.extend_sprites([(place, sprite, 7)].into_iter());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let outline = Outline {
        ids: &[7],
        color: Vec4::new(1.0, 1.0, 1.0, 1.0),
        width: 3.0,
    };
    // The view painted by the UI, then a white square over its right.
    let egui = egui::Context::default();
    let all = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(96.0, 64.0));
    let input = egui::RawInput {
        screen_rect: Some(all),
        ..Default::default()
    };
    let mut output = egui.run_ui(input, |ui| {
        let painter = ui.painter();
        painter.add(egui::PaintCallback {
            rect: all,
            callback: Arc::new(ViewCallback),
        });
        let square = egui::Rect::from_min_size(egui::pos2(80.0, 0.0), egui::vec2(16.0, 16.0));
        painter.rect_filled(square, 0.0, egui::Color32::WHITE);
    });
    let primitives = egui.tessellate(output.shapes, output.pixels_per_point);
    let pixels_per_point = output.pixels_per_point;
    let mut render = |renderer: &mut Renderer, outlined: bool, painted: bool, read_view| {
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            display: DisplayOutput {
                hdr: Some(hdr),
                ..DisplayOutput::default()
            },
            outline: outlined.then_some(outline),
            read_view,
            ..stores.data(viewport, viewpoint, &draws)
        };
        let ui = EguiFrame {
            primitives: if painted { &primitives } else { &[] },
            textures: &mut output.textures_delta,
            pixels_per_point,
        };
        assert!(
            renderer.render_with_ui(data, ui, &mut []).expect("a frame"),
            "an offscreen image can always be rendered into"
        );
    };
    render(&mut renderer, true, false, false);
    let sdr = frame_pixels(&mut renderer);
    // PBR Neutral rolls 7.96 off toward the headroom.
    let headroom = hdr.peak / hdr.paper_white;
    let d = headroom - 0.76;
    let highlight = headroom - d * d / (7.96 + d - 0.76);
    for (space, tolerance) in [(ColorSpace::ScRgb, 0.002), (ColorSpace::Hdr10, 0.03)] {
        renderer.set_offscreen_color_space(space);
        for outlined in [false, true] {
            for painted in [false, true] {
                for read_view in [false, true] {
                    let what = format!(
                        "{space:?}, outlined {outlined}, painted {painted}, read {read_view}"
                    );
                    render(&mut renderer, outlined, painted, read_view);
                    let light = frame_light(&mut renderer, space, hdr);
                    let at = |x: u32, y: u32| light[(y * SIZE[0] + x) as usize].y;
                    let near = |got: f32, want: f32| (got - want).abs() <= tolerance * want + 1e-3;
                    let got = at(16, 32);
                    assert!(
                        near(got, highlight),
                        "{what}: the highlight shows at {got} times white, not {highlight}"
                    );
                    // The outline's band, 2 pixels above the sprite.
                    let got = at(72, 22);
                    let want = if outlined { 1.0 } else { 0.06 };
                    assert!(near(got, want), "{what}: {got} in the outline, not {want}");
                    if painted {
                        let got = at(88, 8);
                        assert!(near(got, 1.0), "{what}: the UI's white shows at {got}");
                    }
                    let read = view_read(&renderer);
                    assert_eq!(read.is_some(), read_view, "{what}");
                    if let Some((size, pixels)) = read
                        && outlined
                    {
                        assert!(
                            size == SIZE && pixels == sdr,
                            "{what}: the view reads back other than SDR's"
                        );
                    }
                }
            }
        }
    }
    shut_down(renderer);
}

/// A uniform sky's exposure adapts frame by frame, with frames 0.1 s apart.
///
/// - The exposure is the one given until the first metering returns in frame 3. The metering puts
///   the exposure value 3 stops past the luminance's log2.
/// - The exposure value moves down 2 stops a second and up 4.
/// - Compensation takes effect in its own frame.
/// - With auto exposure off, the exposure is the one given.
///
/// Each frame's sky shows its luminance times the exposure.
pub(crate) fn exposure_adapts_frame_by_frame_from_a_bright_view_to_a_dark_one() {
    const SIZE: u32 = 32;
    const DT: f32 = 0.1;
    // The middles of two of the meter's bins, in eighths of a stop from 2^-12, 8 stops apart.
    const BRIGHT: f32 = 12.0625;
    const DARK: f32 = 4.0625;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [1.0; 3]);
    let lit = |stores: &mut Stores, log2: f32| {
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: math::libm::exp2f(log2),
            rotation: 0.0,
        });
    };
    lit(&mut stores, BRIGHT);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint::default();
    let draws = Draws::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let auto_exposure = AutoExposure {
        min: -6.0,
        max: 22.0,
        compensation: 0.0,
        speed_up: 4.0,
        speed_down: 2.0,
        low_percentile: 0.1,
        high_percentile: 0.9,
    };
    let given = gg_renderer::light_scale(10.0);
    let mut time = 0.0;
    // Checks a frame's exposure value against `expected`, and its sky against 2^`shown` times it.
    let mut frame = |stores: &mut Stores, auto_exposure, shown: f32, expected: f32| {
        time += DT;
        let data = RenderData {
            exposure: given,
            auto_exposure,
            time,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let exposure = renderer.exposure();
        let ev100 = -math::libm::log2f(1.2 * exposure);
        assert!(
            (ev100 - expected).abs() < 1e-3,
            "at {time}s, the exposure value is {ev100}, not {expected}"
        );
        let sky = (math::libm::exp2f(shown) * exposure).min(1.0);
        let pixel = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        let expected = encoded(sky);
        assert!(
            pixel[..3]
                .iter()
                .all(|&channel| channel.abs_diff(expected) <= 1),
            "at {time}s, the sky shows {pixel:?}, not {expected}"
        );
    };
    let on = Some(auto_exposure);
    for _ in 0..2 {
        frame(&mut stores, on, BRIGHT, 10.0);
    }
    let bright = BRIGHT + 3.0;
    for _ in 0..3 {
        frame(&mut stores, on, BRIGHT, bright);
    }
    lit(&mut stores, DARK);
    for _ in 0..2 {
        frame(&mut stores, on, DARK, bright);
    }
    let dark = DARK + 3.0;
    let mut expected = bright;
    while expected > dark {
        expected = (expected - auto_exposure.speed_down * DT).max(dark);
        frame(&mut stores, on, DARK, expected);
    }
    frame(&mut stores, on, DARK, dark);
    lit(&mut stores, BRIGHT);
    for _ in 0..2 {
        frame(&mut stores, on, BRIGHT, dark);
    }
    while expected < bright {
        expected = (expected + auto_exposure.speed_up * DT).min(bright);
        frame(&mut stores, on, BRIGHT, expected);
    }
    let brighter = Some(AutoExposure {
        compensation: 1.0,
        ..auto_exposure
    });
    for _ in 0..3 {
        frame(&mut stores, brighter, BRIGHT, bright - 1.0);
    }
    let narrower = Some(AutoExposure {
        low_percentile: 0.3,
        ..auto_exposure
    });
    frame(&mut stores, narrower, BRIGHT, bright);
    frame(&mut stores, None, BRIGHT, 10.0);
    shut_down(renderer);
}

/// Exposure meters a sky between its percentiles.
///
/// The sky is 8 stops brighter above the horizon than below, and adapts at once. The meter takes
/// the halves' mean, the bright half or the dark half, as its percentiles say. These change
/// nothing:
///
/// - a white canvas, drawn after the meter;
/// - TAA and SMAA, whose colors the meter reads;
/// - TAA upscaling from half the size, within 0.05 stops.
///
/// What's darker than the bins isn't metered.
pub(crate) fn exposure_meters_between_its_percentiles() {
    const SIZE: u32 = 32;
    // The middles of two of the meter's bins, 8 stops apart.
    const BRIGHT: f32 = 10.0625;
    const DARK: f32 = 2.0625;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let [bright, dark] = [BRIGHT, DARK].map(math::libm::exp2f);
    // Fine enough that the horizon's texels blend within no pixel.
    let size = [512, 256];
    let halves = sky_texture(&mut stores.textures, size, |_, y| {
        [if y < size[1] / 2 { bright } else { dark }; 3]
    });
    let black = sky_texture(&mut stores.textures, size, |_, y| {
        [if y < size[1] / 2 { 0.0 } else { dark }; 3]
    });
    let shown = |stores: &mut Stores, texture| {
        stores.sky = Some(SkyImage {
            texture,
            luminance: 1.0,
            rotation: 0.0,
        });
    };
    shown(&mut stores, black);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        projection: Projection::Perspective {
            fov: 1.5,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let draws = Draws::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    shown(&mut stores, halves);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let instant = AutoExposure {
        min: -6.0,
        max: 22.0,
        speed_up: 1000.0,
        speed_down: 1000.0,
        ..AutoExposure::default()
    };
    let mut time = 0.0;
    let none = Draws::default();
    // The third frame's exposure value, which the first's metering sets, and its middle pixel.
    let mut metered =
        |stores: &mut Stores, auto_exposure: AutoExposure, canvas: &Draws, antialiasing| {
            for _ in 0..3 {
                time += 0.1;
                let data = RenderData {
                    auto_exposure: Some(auto_exposure),
                    time,
                    canvas,
                    antialiasing,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            let ev100 = -math::libm::log2f(1.2 * renderer.exposure());
            let middle = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
            (ev100, middle)
        };
    let cases = [
        (0.1, 0.9, (BRIGHT + DARK) / 2.0),
        (0.6, 0.9, BRIGHT),
        (0.0, 0.4, DARK),
    ];
    for (low_percentile, high_percentile, mean) in cases {
        let auto_exposure = AutoExposure {
            low_percentile,
            high_percentile,
            ..instant
        };
        let (ev100, _) = metered(&mut stores, auto_exposure, &none, Antialiasing::None);
        // Exact log2 metering preserves both the RGBA16F sky texture's and the RGBA16F HDR
        // target's ~0.0007-stop quantization steps (especially under truncate-toward-zero stores).
        assert!(
            (ev100 - (mean + 3.0)).abs() < 2e-3,
            "between {low_percentile} and {high_percentile}, {ev100}, not {}",
            mean + 3.0
        );
    }
    // A white canvas over the view, drawn after the meter, isn't metered.
    let mut canvas = Draws::default();
    let whole = Mat4::from_scale_rotation_translation(
        Vec3::new(SIZE as f32, SIZE as f32, 1.0),
        Quat::IDENTITY,
        Vec3::new(SIZE as f32 / 2.0, SIZE as f32 / 2.0, 0.0),
    );
    canvas.push_sprite(whole, Sprite::default());
    let (ev100, pixel) = metered(&mut stores, instant, &canvas, Antialiasing::None);
    let mean = (BRIGHT + DARK) / 2.0;
    assert!(
        (ev100 - (mean + 3.0)).abs() < 2e-3,
        "under a canvas of white, {ev100}, not {}",
        mean + 3.0
    );
    assert_eq!(pixel, [255; 4], "the canvas shows over the view");
    let mut antialiased = [Antialiasing::Taa, Antialiasing::Smaa].map(|antialiasing| {
        let (ev100, _) = metered(&mut stores, instant, &none, antialiasing);
        assert!(
            (ev100 - (mean + 3.0)).abs() < 2e-3,
            "antialiased as {antialiasing:?}, {ev100}, not {}",
            mean + 3.0
        );
        ev100
    });
    antialiased.sort_by(f32::total_cmp);
    assert!(
        antialiased[1] - antialiased[0] < 1e-3,
        "temporally and by SMAA, {antialiased:?}"
    );
    shown(&mut stores, black);
    let (ev100, _) = metered(&mut stores, instant, &none, Antialiasing::None);
    assert!(
        (ev100 - (DARK + 3.0)).abs() < 2e-3,
        "under a black sky, {ev100}, not {}",
        DARK + 3.0
    );
    // Drawn at half the size and upscaled by TAA, the meter reads the whole view. Metering the
    // bright quarter at its top left would read 4 stops more.
    shown(&mut stores, halves);
    for _ in 0..3 {
        time += 0.1;
        let data = RenderData {
            auto_exposure: Some(instant),
            time,
            antialiasing: Antialiasing::Taa,
            render_scale: 0.5,
            ..stores.data(viewport, viewpoint, &none)
        };
        render_without_ui(&mut renderer, data);
    }
    let upscaled = -math::libm::log2f(1.2 * renderer.exposure());
    assert!(
        (upscaled - (mean + 3.0)).abs() < 0.05,
        "TAA upscaling from half the size meters {upscaled}, not {}",
        mean + 3.0
    );
    shut_down(renderer);
}

/// A viewport's exposure adapts apart from the game's own.
///
/// The game's view sees a bright sky and a tool's viewport sees a dark one, both adapting at once.
/// Each settles at its own sky's exposure. A frame of the game's view during the viewport's, like a
/// capture, takes the game's exposure. That frame's metering, two frames later, leaves the
/// viewport's alone.
pub(crate) fn a_viewports_exposure_adapts_apart_from_the_games_own() {
    const SIZE: u32 = 32;
    // The middles of two of the meter's bins, 8 stops apart.
    const BRIGHT: f32 = 12.0625;
    const DARK: f32 = 4.0625;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [1.0; 3]);
    let lit = |stores: &mut Stores, log2: f32| {
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: math::libm::exp2f(log2),
            rotation: 0.0,
        });
    };
    lit(&mut stores, BRIGHT);
    let viewport = filling([SIZE, SIZE]);
    let draws = Draws::default();
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        Viewpoint::default(),
        &draws,
    );
    let instant = AutoExposure {
        min: -6.0,
        max: 22.0,
        speed_up: 1000.0,
        speed_down: 1000.0,
        ..AutoExposure::default()
    };
    let mut time = 0.0;
    // A frame's exposure value and sky pixel, the viewport's if `from_viewport`.
    let mut frame = |stores: &mut Stores, from_viewport: bool| {
        time += 0.1;
        lit(stores, if from_viewport { DARK } else { BRIGHT });
        let data = RenderData {
            exposure: gg_renderer::light_scale(10.0),
            auto_exposure: Some(instant),
            from_viewport,
            time,
            ..stores.data(viewport, Viewpoint::default(), &draws)
        };
        render_without_ui(&mut renderer, data);
        let ev100 = -math::libm::log2f(1.2 * renderer.exposure());
        let pixel = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        (ev100, pixel)
    };
    let near = |got: f32, want: f32| (got - want).abs() < 1e-3;
    for _ in 0..4 {
        frame(&mut stores, false);
    }
    let (own, shown) = frame(&mut stores, false);
    assert!(
        near(own, BRIGHT + 3.0),
        "the game's own view settles at {own}"
    );
    for _ in 0..4 {
        frame(&mut stores, true);
    }
    let (viewed, _) = frame(&mut stores, true);
    assert!(near(viewed, DARK + 3.0), "the viewport settles at {viewed}");
    let (captured, pixel) = frame(&mut stores, false);
    assert!(
        near(captured, own),
        "a frame of the game's own view takes {captured}, not {own}"
    );
    assert!(
        close(pixel, shown),
        "it shows the sky as {pixel:?}, not {shown:?}"
    );
    for i in 0..3 {
        let (after, _) = frame(&mut stores, true);
        assert!(
            near(after, viewed),
            "{i} frames on, the viewport takes {after}, not {viewed}"
        );
    }
    shut_down(renderer);
}

/// An exposure jump under TAA leaves no ghost.
///
/// The sky is fine checkers a hundredfold apart. At such contrast, TAA's clip passes much history.
/// The exposure is held at a quarter of its settled value, then adapts. The third frame jumps 4
/// times brighter, yet lands as near the settled view as settled frames do. The resolve must scale
/// its history by the change, or it ghosts.
pub(crate) fn an_exposure_jump_under_antialiasing_leaves_no_ghost() {
    const SIZE: u32 = 32;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [256, 128], |x, y| {
        [if (x + y) % 2 == 0 { 1.0 } else { 0.01 }; 3]
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 4000.0,
        rotation: 0.0,
    });
    let viewport = filling([SIZE, SIZE]);
    // About a texel a pixel.
    let viewpoint = Viewpoint {
        projection: Projection::Perspective {
            fov: 0.8,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let draws = Draws::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut time = 0.0;
    let mut frame = |stores: &mut Stores, exposure: f32, auto_exposure: Option<AutoExposure>| {
        time += 0.1;
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            exposure,
            auto_exposure,
            time,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        (frame_pixels(&mut renderer), renderer.exposure())
    };
    let adapting = Some(AutoExposure::default());
    let given = gg_renderer::light_scale(12.0);
    let mut last = frame(&mut stores, given, adapting);
    let mut before = last.clone();
    for _ in 0..40 {
        before = last;
        last = frame(&mut stores, given, adapting);
    }
    let (settled, adapted) = last;
    let still = linear_distance(&before.0, &settled);
    for _ in 0..30 {
        frame(&mut stores, adapted / 4.0, None);
    }
    for _ in 0..2 {
        frame(&mut stores, adapted / 4.0, adapting);
    }
    let (jumped, exposure) = frame(&mut stores, adapted / 4.0, adapting);
    let ratio = exposure / adapted;
    assert!(
        (ratio - 1.0).abs() < 0.02,
        "it jumped to {ratio} of what it settled at"
    );
    let ghost = linear_distance(&jumped, &settled);
    assert!(
        ghost < 2.0 * still + 0.002,
        "the frame of the jump is {ghost} from what it settled at, one settled frame {still} from \
         the one before"
    );
    shut_down(renderer);
}

/// A sprite's new frame under TAA shows within a few frames, as a flipbook's does.
///
/// The sprite is stripes 2 pixels wide, settled under TAA, then swapped for the stripes between.
/// Each pixel's 3 by 3 neighborhood spans black and white, so the clip keeps the old stripes. The
/// sprite marks its pixels as covered, so they take half of each frame: 6 frames on, each stripe
/// shows its new color. A still pixel's share, 0.04, would leave most of the old.
pub(crate) fn a_sprites_new_frame_under_antialiasing_leaves_no_ghost() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 24 pixels a unit.
    let viewpoint = Viewpoint::default();
    let stripes = |first: u8| -> Vec<u8> {
        let texel = |i: u8| if i % 2 == first { 255 } else { 0 };
        (0..8)
            .flat_map(|i| [texel(i), texel(i), texel(i), 255])
            .collect()
    };
    let mut add = |name: &str, first| {
        let texture = stores
            .textures
            .add(name, [8, 1], stripes(first), Mipmaps::None);
        let texture = texture.expect("a texture");
        Sprite {
            texture: Some(texture),
            sampler: Sampler::NearestClamp,
            ..Sprite::default()
        }
    };
    let [before, after] = [add("before", 0), add("after", 1)];
    // 16 pixels across and down, its edges on pixels' edges: 2 pixels a texel.
    let place = Mat4::from_scale(Vec3::new(16.0 / 24.0, 16.0 / 24.0, 1.0));
    let drawn = |sprite| {
        let mut draws = Draws::default();
        draws.push_sprite(place, sprite);
        draws
    };
    let [before, after] = [drawn(before), drawn(after)];
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &before);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &after);
    let mut frame = |stores: &mut Stores, draws: &Draws| {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    for _ in 0..40 {
        frame(&mut stores, &before);
    }
    let mut shown = Vec::new();
    for _ in 0..6 {
        shown = frame(&mut stores, &after);
    }
    let mut settled = Vec::new();
    for _ in 0..40 {
        settled = frame(&mut stores, &after);
    }
    // The stripes' pixels on the sprite's middle row, against the new stripes settled.
    let row = |frame: &[u8]| -> Vec<u8> {
        (16..32)
            .map(|column| pixel_at(frame, SIZE, [column, 24])[0])
            .collect()
    };
    let (shown, settled) = (row(&shown), row(&settled));
    let off = shown.iter().zip(&settled).map(|(a, b)| a.abs_diff(*b));
    assert!(
        off.max() < Some(24),
        "6 frames on, the row shows {shown:?}; settled, {settled:?}"
    );
    shut_down(renderer);
}

/// A 4 by 4 checker of a face's skin and outline, cut, sampled nearest, for the cut sprite tests
/// under TAA.
fn face_checker(stores: &mut Stores) -> Texture {
    let texels: Vec<u8> = (0..16)
        .flat_map(|i| match (i % 4 + i / 4) % 2 {
            0 => [240, 192, 150, 255],
            _ => [30, 24, 34, 255],
        })
        .collect();
    let texture = stores
        .textures
        .add("face checker", [4, 4], &texels, Mipmaps::None);
    texture.expect("a texture")
}

/// The most any channel of any pixel changes from frame to frame over `frames` frames.
fn most_change(frames: usize, mut frame: impl FnMut() -> Vec<u8>) -> u8 {
    let mut last = frame();
    let mut most = 0;
    for _ in 1..frames {
        let next = frame();
        let change = last.iter().zip(&next).map(|(a, b)| a.abs_diff(*b)).max();
        most = most.max(change.unwrap_or(0));
        last = next;
    }
    most
}

/// A still cut sprite of crisp pixel art settles under TAA, as a model does: its frames stop
/// changing.
///
/// Its texels are 5.4 pixels across, so their edges fall within pixels and the view's offsets move
/// them. Drawn with its frame before, TAA keeps it steady without taking half of each frame. Drawn
/// without, its edges shimmer for the offsets' first cycle, then settle too: the walking traveler's
/// face in the showcase's diorama.
pub(crate) fn a_still_cut_sprite_settles_under_antialiasing() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 24 pixels a unit.
    let viewpoint = Viewpoint::default();
    let viewport = filling([SIZE, SIZE]);
    let texture = face_checker(&mut stores);
    let sprite = Sprite {
        texture: Some(texture),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let place = Mat4::from_scale_rotation_translation(
        Vec3::new(0.9, 0.9, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.013, -0.021, 0.0),
    );
    let before = CutBefore {
        transform: place,
        shown: (sprite.texture, sprite.rect),
    };
    let mut early = Vec::new();
    let mut settled = Vec::new();
    for tracked in [Some(before), None] {
        let mut draws = Draws::default();
        let drawn = [(place, sprite, 1, tracked)];
        draws.extend_cut_sprites(&mut stores.shaders, drawn.into_iter());
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let mut frame = || {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            frame_pixels(&mut renderer)
        };
        // The first frames of the first cycle build a history, the rest of it measures shimmer, and
        // a still pixel holds what the offsets drew from then on.
        for _ in 0..3 {
            frame();
        }
        early.push(most_change(5, &mut frame));
        settled.push(most_change(40, &mut frame));
    }
    shut_down(renderer);
    let [early_tracked, early_untracked] = [early[0], early[1]];
    let [settled_tracked, settled_untracked] = [settled[0], settled[1]];
    assert!(
        early_untracked > 20,
        "without its frame before, it changes by only {early_untracked} in its first cycle: the test \
         can't see shimmer"
    );
    assert!(
        early_tracked < early_untracked,
        "with its frame before, it changed by {early_tracked} in its first cycle, and by \
         {early_untracked} without"
    );
    assert!(
        settled_tracked <= 2,
        "settled, a tracked channel still changes by {settled_tracked} from frame to frame"
    );
    assert!(
        settled_untracked <= 2,
        "settled, an untracked still channel still changes by {settled_untracked} from frame to \
         frame"
    );
}

/// A cut sprite that hops a texel lands whole under TAA, from where its frame before drew it: the
/// frame it lands in is as it settles there, with no ghost of where it was.
pub(crate) fn a_hopping_cut_sprite_lands_without_a_ghost() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 24 pixels a unit: 16 pixels across, 4 a texel, on pixels' edges.
    let viewpoint = Viewpoint::default();
    let viewport = filling([SIZE, SIZE]);
    let texture = face_checker(&mut stores);
    let sprite = Sprite {
        texture: Some(texture),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let at = |pixels: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(16.0 / 24.0, 16.0 / 24.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(pixels / 24.0, 0.0, 0.0),
        )
    };
    let draws = |shaders: &mut Shaders, now: Mat4, was: Mat4| {
        let mut draws = Draws::default();
        let before = CutBefore {
            transform: was,
            shown: (sprite.texture, sprite.rect),
        };
        let drawn = [(now, sprite, 1, Some(before))];
        draws.extend_cut_sprites(shaders, drawn.into_iter());
        draws
    };
    // 2 texels to the right.
    let [from, to] = [at(-4.0), at(4.0)];
    let shaders = &mut stores.shaders;
    let still = draws(shaders, from, from);
    let (landing, landed) = (draws(shaders, to, from), draws(shaders, to, to));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &still);
    let mut frame = |stores: &mut Stores, draws: &Draws| {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    for _ in 0..40 {
        frame(&mut stores, &still);
    }
    let first = frame(&mut stores, &landing);
    let mut settled = Vec::new();
    for _ in 0..40 {
        settled = frame(&mut stores, &landed);
    }
    shut_down(renderer);
    // Pixels a channel of which is off by more than a tenth. A pixel's width of the hop's trailing
    // edge may blend, where the clip keeps both sides.
    let off = (first.chunks(4).zip(settled.chunks(4)))
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 25))
        .count();
    assert!(
        off <= 16,
        "{off} pixels of the frame it lands in are off from where it settles"
    );
}

/// A cut sprite's new cell under TAA shows within a few frames, against the old cell its frame
/// before shows, as a blended sprite's new frame does.
///
/// As [`a_sprites_new_frame_under_antialiasing_leaves_no_ghost`], with the stripes two cells of a
/// sheet. The texels that changed take half of each frame for the 6 frames the old cell is shown;
/// a still pixel's share, 0.04, would leave most of the old.
pub(crate) fn a_cut_sprites_new_cell_under_antialiasing_leaves_no_ghost() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 24 pixels a unit.
    let viewpoint = Viewpoint::default();
    // Two cells of 8 by 1 texels: stripes, then the stripes between.
    let texel = |i: u8, first: u8| if i % 2 == first { 255 } else { 0 };
    let cells: Vec<u8> = (0..16)
        .flat_map(|i| {
            let shade = texel(i % 8, i / 8);
            [shade, shade, shade, 255]
        })
        .collect();
    let sheet = stores.textures.add("cells", [16, 1], &cells, Mipmaps::None);
    let sheet = sheet.expect("a texture");
    let cell = |at: f32| [Vec2::new(at / 2.0, 0.0), Vec2::new((at + 1.0) / 2.0, 1.0)];
    let sprite = Sprite {
        texture: Some(sheet),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    // 16 pixels across and down, its edges on pixels' edges: 2 pixels a texel.
    let place = Mat4::from_scale(Vec3::new(16.0 / 24.0, 16.0 / 24.0, 1.0));
    let drawn = |shaders: &mut Shaders, now: f32, was: f32| {
        let mut draws = Draws::default();
        let before = CutBefore {
            transform: place,
            shown: (Some(sheet), cell(was)),
        };
        let shown = Sprite {
            rect: cell(now),
            ..sprite
        };
        let drawn = [(place, shown, 1, Some(before))];
        draws.extend_cut_sprites(shaders, drawn.into_iter());
        draws
    };
    let shaders = &mut stores.shaders;
    let before = drawn(shaders, 0.0, 0.0);
    let (changing, after) = (drawn(shaders, 1.0, 0.0), drawn(shaders, 1.0, 1.0));
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &before);
    let mut frame = |stores: &mut Stores, draws: &Draws| {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    for _ in 0..40 {
        frame(&mut stores, &before);
    }
    let mut shown = Vec::new();
    for _ in 0..6 {
        shown = frame(&mut stores, &changing);
    }
    let mut settled = Vec::new();
    for _ in 0..40 {
        settled = frame(&mut stores, &after);
    }
    shut_down(renderer);
    // The stripes' pixels on the sprite's middle row, against the new stripes settled.
    let row = |frame: &[u8]| -> Vec<u8> {
        (16..32)
            .map(|column| pixel_at(frame, SIZE, [column, 24])[0])
            .collect()
    };
    let (shown, settled) = (row(&shown), row(&settled));
    let off = shown.iter().zip(&settled).map(|(a, b)| a.abs_diff(*b));
    assert!(
        off.max() < Some(24),
        "6 frames on, the row shows {shown:?}; settled, {settled:?}"
    );
}

/// A pixel-art cut sprite gliding smoothly at a sub-pixel speed under TAA holds its crisp dark eye
/// steady in width and position instead of pulsing and wobbling on Halton jitter.
///
/// Reproduces the showcase diorama's walking traveler: 1 texel spans 5.33 screen pixels and moves
/// 0.53 pixels a frame (240 Hz pace). Raw nearest sampling aliases against TAA's sub-pixel jitter
/// and swings the 3x3 clip box every frame; band-limited sharp-bilinear filtering keeps texel
/// interiors crisp while smoothing texel boundaries across one screen pixel.
pub(crate) fn a_moving_pixel_art_cut_sprite_glides_without_flicker_under_taa() {
    const SIZE: u32 = 64;
    const PX_PER_UNIT: f32 = 32.0;
    const TEXEL_PX: f32 = 16.0 / 3.0;
    const STEP_PX: f32 = 0.53;
    const FRAMES: usize = 36;
    const WARMUP: usize = 16;

    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint::default();
    let viewport = filling([SIZE, SIZE]);
    let texels: Vec<u8> = (0..25)
        .flat_map(|i| {
            if i == 12 {
                [30, 24, 34, 255]
            } else {
                [240, 192, 150, 255]
            }
        })
        .collect();
    let face = stores
        .textures
        .add("face eye", [5, 5], &texels, Mipmaps::None)
        .expect("a texture");
    let sprite = Sprite {
        texture: Some(face),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let span = 5.0 * TEXEL_PX / PX_PER_UNIT;
    let place = |x_px: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(span, span, 1.0),
            Quat::IDENTITY,
            Vec3::new(x_px / PX_PER_UNIT, 0.0, 0.0),
        )
    };
    let mut widths = Vec::new();
    let mut centroids = Vec::new();
    let mut prev_transform = place(-12.0);
    let mut min_eye_r = u8::MAX;
    let mut max_skin_r = 0u8;

    for i in 0..FRAMES {
        let x_px = -12.0 + i as f32 * STEP_PX;
        let now = place(x_px);
        let before = (i > 0).then_some(CutBefore {
            transform: prev_transform,
            shown: (sprite.texture, sprite.rect),
        });
        prev_transform = now;
        let mut draws = Draws::default();
        draws.extend_cut_sprites(&mut stores.shaders, [(now, sprite, 1, before)].into_iter());
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if i >= WARMUP {
            let pixels = frame_pixels(&mut renderer);
            let center_x = (SIZE as f32 * 0.5 + x_px).round() as i32;
            let lo = (center_x - 10).max(0) as u32;
            let hi = (center_x + 10).min(SIZE as i32 - 1) as u32;
            let mut sum_w = 0.0f32;
            let mut sum_xw = 0.0f32;
            for x in lo..=hi {
                let r = pixel_at(&pixels, SIZE, [x, SIZE / 2])[0];
                min_eye_r = min_eye_r.min(r);
                max_skin_r = max_skin_r.max(r);
                let w = ((240.0 - f32::from(r)) / (240.0 - 30.0)).clamp(0.0, 1.0);
                sum_w += w;
                sum_xw += x as f32 * w;
            }
            widths.push(sum_w);
            centroids.push(sum_xw / sum_w.max(1e-6));
        }
    }
    shut_down(renderer);

    let min_w = widths.iter().copied().fold(f32::INFINITY, f32::min);
    let max_w = widths.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let width_swing = max_w - min_w;
    let max_step_err = centroids
        .windows(2)
        .map(|w| ((w[1] - w[0]) - STEP_PX).abs())
        .fold(0.0f32, f32::max);
    assert!(
        min_eye_r <= 45 && max_skin_r >= 230,
        "eye interior blurred: min_eye_r={min_eye_r}, max_skin_r={max_skin_r}"
    );
    assert!(
        width_swing <= 0.25,
        "eye width pulsed by {width_swing:.3} px ({min_w:.3}..{max_w:.3}, widths={widths:.2?})"
    );
    assert!(
        max_step_err <= 0.15,
        "eye centroid wobbled by {max_step_err:.3} px from {STEP_PX} px/frame (centroids={centroids:.2?})"
    );
}

/// A lit scene and an unlit square adapt as the lights drop 8 stops, against a reference.
///
/// The reference holds four frames:
///
/// - settled;
/// - the drop;
/// - a second later, at 4 stops a second;
/// - settled again, within a step of 8 bits of the first.
///
/// The unlit square never changes. A frame at the settled exposure, not adapting, matches.
pub(crate) fn auto_exposed_frames_match_their_reference() {
    const SIZE: u32 = 64;
    const DT: f32 = 0.1;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, y| {
        if y < 16 {
            [0.6, 0.8, 1.0]
        } else {
            [0.3, 0.25, 0.2]
        }
    });
    let at = |stores: &mut Stores, darker: f32| {
        let dimmed = math::libm::exp2f(-darker);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 4000.0 * dimmed,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            color: Vec3::splat(100_000.0 * dimmed),
            ..sun(Vec3::new(1.0, -2.0, -1.0), None)
        }];
    };
    at(&mut stores, 0.0);
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 16, 32);
    let mut draws = Draws::default();
    let mut drawn = |stores: &mut Stores, mesh, color: Vec4, unlit, at: Mat4| {
        let material = stores.materials.add(&Material {
            base_color: color,
            workflow: metallic(0.0, 0.6),
            unlit,
            ..Material::default()
        });
        let draw = MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(at, &draw, 0);
    };
    drawn(
        &mut stores,
        square,
        Vec4::ONE,
        false,
        facing_up(8.0, Vec3::ZERO),
    );
    for (x, color) in [
        (-1.2, [0.9; 3]),
        (0.0, [0.8, 0.1, 0.1]),
        (1.2, [0.1, 0.2, 0.8]),
    ] {
        let color = Vec3::from(color).extend(1.0);
        let at = Mat4::from_translation(Vec3::new(x, 0.5, 0.0));
        drawn(&mut stores, ball, color, false, at);
    }
    let orange = Vec4::new(0.8, 0.4, 0.1, 1.0);
    let over = Mat4::from_scale_rotation_translation(
        Vec3::splat(0.6),
        Quat::IDENTITY,
        Vec3::new(0.0, 1.8, 0.5),
    );
    drawn(&mut stores, square, orange, true, over);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 5.0),
        rotation: Quat::from_rotation_x(-0.3),
        projection: Projection::Perspective {
            fov: 0.9,
            near: 0.1,
        },
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let auto_exposure = AutoExposure {
        speed_down: 4.0,
        ..AutoExposure::default()
    };
    let mut time = 0.0;
    let mut frame = |stores: &mut Stores| {
        time += DT;
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            exposure: gg_renderer::light_scale(15.0),
            auto_exposure: Some(auto_exposure),
            time,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        (frame_pixels(&mut renderer), renderer.exposure())
    };
    let (bright, bright_exposure) = settled(&mut stores, &mut frame);
    at(&mut stores, 8.0);
    let (first, _) = frame(&mut stores);
    for _ in 1..10 {
        frame(&mut stores);
    }
    let (second, _) = frame(&mut stores);
    let (dark, dark_exposure) = settled(&mut stores, &mut frame);
    let stops = math::libm::log2f(dark_exposure / bright_exposure);
    assert!((stops - 8.0).abs() < 1e-3, "settled {stops} stops apart");
    let unlit = pixel_of(viewpoint, [SIZE, SIZE], Vec3::new(0.0, 1.8, 0.5));
    let shown = pixel_at(&bright, SIZE, unlit);
    for frame in [&first, &second, &dark] {
        let pixel = pixel_at(frame, SIZE, unlit);
        assert_eq!(
            pixel, shown,
            "the unlit square shows otherwise at another exposure"
        );
    }
    let floor = pixel_of(viewpoint, [SIZE, SIZE], Vec3::new(2.5, 0.0, 1.5));
    let [lit, dimmed] = [&bright, &first].map(|frame| decoded(pixel_at(frame, SIZE, floor)[1]));
    assert!(
        dimmed < lit / 8.0,
        "the floor shows {dimmed} 8 stops darker, against {lit}"
    );
    let apart = (bright.iter().zip(&dark))
        .filter(|(a, b)| a.abs_diff(**b) > 1)
        .count();
    assert_eq!(apart, 0, "settled lit 8 stops darker, it shows otherwise");
    let unadapted = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        exposure: dark_exposure,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, unadapted);
    assert!(
        frame_pixels(&mut renderer) == dark,
        "adapting shows otherwise than the exposure"
    );
    let frames = side_by_side_of(&[&bright, &first, &second, &dark], SIZE, SIZE);
    shut_down(renderer);
    compare("auto_exposure", SIZE * 4, SIZE, &frames);
}

/// A still view on a histogram bin boundary settles without cycling between adjacent bins.
///
/// The uniform sky sits at 2^12 cd/m², placing every pixel squarely on the boundary between bins
/// 191 and 192 (`stops * PER_STOP == 192.0`) for a target EV100 of 15.0. With 80×80 = 6,400
/// pixels, sub-bin fractional sums also carry past 2^32 whenever fp16 rounding lands in bin 191.
/// After settling, the final 10 frames stay within 0.002 stops of 15.0, move less than 0.002 stops
/// between consecutive frames (against the 0.125-stop jump of midpoint binning), and produce
/// identical 8-bit pixels.
pub fn auto_exposure_does_not_cycle_on_a_histogram_bin_boundary() {
    const SIZE: u32 = 80;
    const DT: f32 = 0.1;
    const SETTLING: usize = 30;
    const CHECKED: usize = 10;
    // 2^12 cd/m²: (12 - (-12)) * 8 = 192.0, the exact edge between bins 191 and 192.
    const LOG2_LUMINANCE: f32 = 12.0;
    const EXPECTED_EV: f32 = LOG2_LUMINANCE + 3.0;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: math::libm::exp2f(LOG2_LUMINANCE),
        rotation: 0.0,
    });
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint::default();
    let draws = Draws::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let auto_exposure = Some(AutoExposure::default());
    let given = gg_renderer::light_scale(10.0);
    let mut time = 0.0;
    let mut render_frame = |stores: &mut Stores, read: bool| {
        time += DT;
        let data = RenderData {
            exposure: given,
            auto_exposure,
            time,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let exposure = renderer.exposure();
        let ev100 = -math::libm::log2f(1.2 * exposure);
        let pixels = read.then(|| frame_pixels(&mut renderer));
        (ev100, exposure, pixels)
    };
    for _ in 0..SETTLING {
        render_frame(&mut stores, false);
    }
    let mut min_ev = f32::INFINITY;
    let mut max_ev = f32::NEG_INFINITY;
    let mut prev: Option<(f32, Vec<u8>)> = None;
    for i in 0..CHECKED {
        let (ev100, exposure, pixels) = render_frame(&mut stores, true);
        let pixels = pixels.expect("checked frame pixels");
        assert!(
            (ev100 - EXPECTED_EV).abs() < 2e-3,
            "settled frame {i}: EV100 is {ev100}, not {EXPECTED_EV}"
        );
        let expected_pixel = encoded((math::libm::exp2f(LOG2_LUMINANCE) * exposure).min(1.0));
        let middle = pixel_at(&pixels, SIZE, [SIZE / 2, SIZE / 2]);
        assert!(
            middle[..3]
                .iter()
                .all(|&channel| channel.abs_diff(expected_pixel) <= 1),
            "settled frame {i}: sky shows {middle:?}, not {expected_pixel}"
        );
        if let Some((prev_ev, prev_pixels)) = &prev {
            let delta = (ev100 - prev_ev).abs();
            assert!(
                delta < 2e-3,
                "settled frame {i} jumped {delta} stops from {prev_ev} to {ev100}"
            );
            let diff = apart(prev_pixels, &pixels);
            assert_eq!(
                diff, 0,
                "settled frame {i} changed pixels by {diff} levels ({prev_ev} -> {ev100})"
            );
        }
        min_ev = min_ev.min(ev100);
        max_ev = max_ev.max(ev100);
        prev = Some((ev100, pixels));
    }
    let spread = max_ev - min_ev;
    assert!(
        spread < 2e-3,
        "settled EV100 spread {spread} stops across {CHECKED} frames ({min_ev}..={max_ev})"
    );
    shut_down(renderer);
}

/// The depth of field tests' scene, and each square's middle.
///
/// Squares sit at 2, 4 and 8 over stripes at 12, seen through 20° vertically (a 68 mm lens on
/// full frame).
pub(crate) struct FocusScene {
    pub(crate) draws: Draws,
    pub(crate) viewpoint: Viewpoint,
    pub(crate) near: Vec3,
    pub(crate) focused: Vec3,
    pub(crate) far: Vec3,
    /// A second scene in the same view: a red square at 2 and beside it a yellow one at `past`,
    /// over white.
    ///
    /// The yellow square sits just past the focus (a 2.5-pixel circle), within the tiles the red
    /// square's circle reaches. The white is at 200.
    pub(crate) beside: Draws,
    pub(crate) past: Vec3,
}

/// `FocusScene`: red, green and blue squares, each over the next one's left edge.
pub(crate) fn focus_scene(stores: &mut Stores) -> FocusScene {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint {
        projection: Projection::Perspective {
            fov: math::to_radians(20.0),
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let (near, focused, far) = (
        Vec3::new(-0.195, 0.03, -2.0),
        Vec3::new(0.0, 0.0, -4.0),
        Vec3::new(0.78, -0.1, -8.0),
    );
    let mut draws = Draws::default();
    let placed = |at: Vec3, side: f32| {
        Mat4::from_scale_rotation_translation(Vec3::new(side, side, 1.0), Quat::IDENTITY, at)
    };
    draws.push(
        square,
        flat,
        placed(near, 0.2),
        Vec4::new(0.9, 0.1, 0.1, 1.0),
    );
    draws.push(
        square,
        flat,
        placed(focused, 0.5),
        Vec4::new(0.1, 0.8, 0.2, 1.0),
    );
    draws.push(
        square,
        flat,
        placed(far, 0.8),
        Vec4::new(0.1, 0.2, 0.9, 1.0),
    );
    for stripe in -40..40 {
        let at = Vec3::new(0.05 + 0.1 * stripe as f32, 0.0, -12.0);
        let at =
            Mat4::from_scale_rotation_translation(Vec3::new(0.1, 5.0, 1.0), Quat::IDENTITY, at);
        let shade = if stripe % 2 == 0 { 0.6 } else { 0.05 };
        draws.push(square, flat, at, Vec4::new(shade, shade, shade, 1.0));
    }
    // 2.5 = 6.3 (1 - 4 / 6.63), of what's infinitely far's 6.3 pixels; 154 pixels a unit there.
    let past = Vec3::new(-0.208, 0.0, -6.63);
    let mut beside = Draws::default();
    let red = Vec4::new(0.9, 0.1, 0.1, 1.0);
    beside.push(square, flat, placed(Vec3::new(-0.137, 0.0, -2.0), 0.1), red);
    beside.push(
        square,
        flat,
        placed(past, 0.13),
        Vec4::new(1.0, 0.9, 0.0, 1.0),
    );
    beside.push(
        square,
        flat,
        placed(Vec3::new(0.0, 0.0, -200.0), 200.0),
        Vec4::ONE,
    );
    FocusScene {
        draws,
        viewpoint,
        near,
        focused,
        far,
        beside,
        past,
    }
}

/// Depth of field blurs [`focus_scene`] where it is off the focus.
///
/// The focus is at 4 through f/1.4, with circles up to 7.2 pixels (6.3 at infinity).
///
/// - What is in focus stays sharp.
/// - What is nearer spreads and fades in from its edge.
/// - What is farther blurs.
/// - A larger circle behind never spreads past a nearer one's.
///
/// TAA and SMAA blur alike; temporal CoC resolution keeps focused edges stable under TAA and TAAU.
/// f/1000, an orthographic projection and the canvas blur nothing.
pub(crate) fn depth_of_field_blurs_what_is_off_its_focus() {
    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 360;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = focus_scene(&mut stores);
    // A white canvas square, 8 pixels from the bottom left.
    let mut canvas = Draws::default();
    let placed = Mat4::from_translation(Vec3::new(16.0, 16.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    canvas.push_sprite(placed, Sprite::default());
    let viewport = filling(size);
    let viewpoint = scene.viewpoint;
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &scene.draws,
    );
    let focus = DepthOfField {
        focus_distance: 4.0,
        f_number: 1.4,
        tilt_shift: None,
    };
    // Every frame drawn: one, or under TAA, enough to settle and a cycle of the offsets after.
    let mut frames = |depth_of_field, viewpoint, antialiasing| {
        let count = if antialiasing == Antialiasing::Taa {
            24
        } else {
            1
        };
        let mut drawn = Vec::new();
        for _ in 0..count {
            let data = RenderData {
                depth_of_field,
                antialiasing,
                canvas: &canvas,
                ..stores.data(viewport, viewpoint, &scene.draws)
            };
            render_without_ui(&mut renderer, data);
            drawn.push(frame_pixels(&mut renderer));
        }
        drawn
    };
    let last = |mut drawn: Vec<Vec<u8>>| drawn.pop().expect("a frame");
    let sharp = last(frames(None, viewpoint, Antialiasing::None));
    let blurred = last(frames(Some(focus), viewpoint, Antialiasing::None));
    let still = DepthOfField {
        f_number: 1000.0,
        ..focus
    };
    assert!(
        last(frames(Some(still), viewpoint, Antialiasing::None)) == sharp,
        "a focus that blurs nothing changes the view"
    );
    let flat = Viewpoint {
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.0,
            far: 20.0,
        },
        ..viewpoint
    };
    assert!(
        last(frames(Some(focus), flat, Antialiasing::None))
            == last(frames(None, flat, Antialiasing::None)),
        "depth of field under an orthographic projection changes the view"
    );
    let antialiased_frames = frames(Some(focus), viewpoint, Antialiasing::Taa);
    let antialiased = antialiased_frames.last().expect("a frame").clone();
    let antialiased_sharp_frames = frames(None, viewpoint, Antialiasing::Taa);
    let antialiased_sharp = antialiased_sharp_frames.last().expect("a frame").clone();
    let smaa = last(frames(Some(focus), viewpoint, Antialiasing::Smaa));
    let smaa_sharp = last(frames(None, viewpoint, Antialiasing::Smaa));
    let data = RenderData {
        depth_of_field: Some(focus),
        ..stores.data(viewport, viewpoint, &scene.beside)
    };
    render_without_ui(&mut renderer, data);
    let beside = frame_pixels(&mut renderer);
    // Under TAAU (render_scale = 0.5, 32 Halton offsets), warm up past a full offset cycle, then
    // measure across 32 frames to verify temporal CoC resolution holds edge shimmer down here too.
    let mut taau_frames = |depth_of_field| {
        const WARMUP: usize = 40;
        const MEASURE: usize = 32;
        for i in 0..WARMUP {
            let data = RenderData {
                depth_of_field,
                antialiasing: Antialiasing::Taa,
                render_scale: 0.5,
                cut: i == 0,
                canvas: &canvas,
                ..stores.data(viewport, viewpoint, &scene.draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let mut drawn = Vec::with_capacity(MEASURE);
        for _ in 0..MEASURE {
            let data = RenderData {
                depth_of_field,
                antialiasing: Antialiasing::Taa,
                render_scale: 0.5,
                canvas: &canvas,
                ..stores.data(viewport, viewpoint, &scene.draws)
            };
            render_without_ui(&mut renderer, data);
            drawn.push(frame_pixels(&mut renderer));
        }
        drawn
    };
    let taau_focused_frames = taau_frames(Some(focus));
    let taau_sharp_frames = taau_frames(None);
    // Cut and toggle smoke frames: verify CoC history reset, release, and re-prepare cleanly under
    // Vulkan synchronization validation.
    for (depth_of_field, cut) in [(Some(focus), true), (None, false), (Some(focus), false)] {
        let data = RenderData {
            depth_of_field,
            antialiasing: Antialiasing::Taa,
            render_scale: 0.5,
            cut,
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &scene.draws)
        };
        render_without_ui(&mut renderer, data);
    }
    shut_down(renderer);
    // 5 pixels into the yellow square, twice its circle, there's no blue. The white behind (a
    // 6.2-pixel circle) stops at its own, even though the red's widens the gather
    // there to 3.6 texels.
    let [x, y] = pixel_of(viewpoint, size, scene.past + Vec3::new(0.065, 0.0, 0.0));
    let inside = pixel_at(&beside, WIDTH, [x - 5, y]);
    assert!(
        inside[2] <= 8,
        "the white behind the square just past the focus spreads 5 pixels into it: {inside:?}"
    );
    // Under TAA and TAAU, temporal CoC resolution keeps focused square edges within 3 levels of
    // the unfocused baseline across a full offset cycle.
    let [gx, gy] = pixel_of(viewpoint, size, scene.focused);
    let spread = |drawn: &[Vec<u8>], window: usize, p: [u32; 2]| {
        let cycle = drawn[drawn.len() - window..]
            .iter()
            .map(|frame| pixel_at(frame, WIDTH, p));
        let (least, most) = cycle.fold(([u8::MAX; 4], [0; 4]), |(least, most), pixel| {
            (
                std::array::from_fn(|c| least[c].min(pixel[c])),
                std::array::from_fn(|c| most[c].max(pixel[c])),
            )
        });
        (0..3).map(|c| most[c] - least[c]).max().expect("channels")
    };
    let across = (gy - 68..gy - 59).map(|y| [gx + 20, y]);
    let across = across.chain((gy + 59..gy + 68).map(|y| [gx + 20, y]));
    for p in across.chain((gx + 59..gx + 68).map(|x| [x, gy])) {
        let (focused, unfocused) = (
            spread(&antialiased_frames, 8, p),
            spread(&antialiased_sharp_frames, 8, p),
        );
        assert!(
            focused <= unfocused + 3,
            "antialiased, the edge in focus at {p:?} moves {focused} over the offsets' cycle, \
             against {unfocused} without depth of field"
        );
        let (focused, unfocused) = (
            spread(&taau_focused_frames, 32, p),
            spread(&taau_sharp_frames, 32, p),
        );
        // Upscaled TAAU allows +5 (vs +3 native) for hardware fp16 rounding variance across the
        // 32-offset cycle (still ~8x tighter than the ~40-level shimmer without temporal CoC).
        assert!(
            focused <= unfocused + 5,
            "at render_scale 0.5, the edge in focus at {p:?} moves {focused} over 32 frames, \
             against {unfocused} without depth of field"
        );
    }
    let at = |pixels: &[u8], [x, y]: [u32; 2]| pixel_at(pixels, WIDTH, [x, y]);
    let differs =
        |a: [u8; 4], b: [u8; 4], by: u8| a.iter().zip(b).any(|(&a, b)| a.abs_diff(b) > by);
    // The green square, 128 pixels round its middle, is as sharp as without depth of field, except
    // where the red's blur reaches.
    let [gx, gy] = pixel_of(viewpoint, size, scene.focused);
    for y in gy - 62..gy + 62 {
        for x in gx - 34..gx + 63 {
            let (got, want) = (at(&blurred, [x, y]), at(&sharp, [x, y]));
            assert!(
                !differs(got, want, 2),
                "the square in focus at ({x}, {y}) is {got:?}, not {want:?}"
            );
            let (got, want) = (at(&antialiased, [x, y]), at(&antialiased_sharp, [x, y]));
            assert!(
                !differs(got, want, 2),
                "antialiased, the square in focus at ({x}, {y}) is {got:?}, not {want:?}"
            );
            let (got, want) = (at(&smaa, [x, y]), at(&smaa_sharp, [x, y]));
            assert!(
                !differs(got, want, 2),
                "by SMAA, the square in focus at ({x}, {y}) is {got:?}, not {want:?}"
            );
        }
    }
    // The red square, 102 pixels round its middle: its light reaches 2 pixels out from its left
    // and top edges, is less 2 in, and reaches 4 pixels into the green.
    let [rx, ry] = pixel_of(viewpoint, size, scene.near);
    let redness = |pixels: &[u8], p| {
        let [r, g, ..] = at(pixels, p);
        i32::from(r) - i32::from(g)
    };
    for (outside, inside) in [
        ([rx - 53, ry], [rx - 49, ry]),
        ([rx, ry - 53], [rx, ry - 49]),
    ] {
        assert!(
            redness(&blurred, outside) > redness(&sharp, outside) + 30,
            "the red square's light doesn't spread out to {outside:?}: {:?} against {:?}",
            at(&blurred, outside),
            at(&sharp, outside)
        );
        assert!(
            redness(&smaa, outside) > redness(&smaa_sharp, outside) + 30,
            "by SMAA, the red square's light doesn't spread out to {outside:?}"
        );
        assert!(
            redness(&blurred, inside) + 20 < redness(&sharp, inside),
            "the red square at {inside:?} doesn't fade toward its edge: {:?} against {:?}",
            at(&blurred, inside),
            at(&sharp, inside)
        );
    }
    let over = [rx + 55, ry];
    assert!(
        redness(&blurred, over) > redness(&sharp, over) + 20,
        "the red square's light doesn't spread over the square in focus at {over:?}: {:?} against \
         {:?}",
        at(&blurred, over),
        at(&sharp, over)
    );
    // The blue square, 102 pixels round its middle: its last pixel and the second past it blur.
    let [bx, by] = pixel_of(viewpoint, size, scene.far);
    for p in [[bx + 51, by], [bx + 53, by]] {
        assert!(
            differs(at(&blurred, p), at(&sharp, p), 20),
            "the blue square's edge doesn't blur at {p:?}: {:?}",
            at(&blurred, p)
        );
    }
    // 4 pixels in from its right edge, past its own circle, the blue square stays blue. The
    // stripes' larger circle doesn't spread over it.
    let inside = [bx + 47, by];
    assert!(
        !differs(at(&blurred, inside), at(&sharp, inside), 8),
        "the stripes behind the blue square spread over it to {inside:?}: {:?}",
        at(&blurred, inside)
    );
    // Along a row below the squares, the stripes' least and most come nearer.
    let contrast = |pixels: &[u8]| {
        let row = (0..WIDTH).map(|x| at(pixels, [x, HEIGHT - 40])[1]);
        let (least, most) = row.fold((u8::MAX, 0), |(l, m), v| (l.min(v), m.max(v)));
        most - least
    };
    assert!(
        contrast(&blurred) + 30 < contrast(&sharp),
        "the stripes keep their contrast: {} against {}",
        contrast(&blurred),
        contrast(&sharp)
    );
    let on_canvas = |pixels: &[u8]| region(pixels, WIDTH, [8, HEIGHT - 24], [16, 16]);
    assert!(on_canvas(&blurred) == on_canvas(&sharp), "the canvas blurs");
    compare("depth_of_field", WIDTH, HEIGHT, &blurred);
}

/// A tilt-shift blurs the rows past its band, the more the farther, alike above and below, without
/// perspective.
///
/// Stripes 6 pixels wide fill the view, the left half nearer than the right. The band is the
/// middle fifth.
///
/// - Rows in the band are as sharp as without depth of field.
/// - Rows past it lose contrast, more at the view's edges than near the band.
/// - Rows as far above as below blur alike, as do the near stripes and the far ones.
pub(crate) fn tilt_shift_blurs_the_rows_past_its_band() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 240;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // 60 pixels a unit.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: 0.0,
            far: 20.0,
        },
        ..Viewpoint::default()
    };
    let mut draws = Draws::default();
    for stripe in -30..30 {
        let z = if stripe < 0 { -2.0 } else { -12.0 };
        let at = Vec3::new(0.05 + 0.1 * stripe as f32, 0.0, z);
        let at =
            Mat4::from_scale_rotation_translation(Vec3::new(0.1, 5.0, 1.0), Quat::IDENTITY, at);
        let shade = if stripe % 2 == 0 { 0.6 } else { 0.05 };
        draws.push(square, flat, at, Vec4::new(shade, shade, shade, 1.0));
    }
    let viewport = filling(size);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let sharp = frame_pixels(&mut renderer);
    let focus = DepthOfField {
        tilt_shift: Some(TiltShift {
            center: 0.5,
            band: 0.2,
            blur: 0.02,
        }),
        ..DepthOfField::default()
    };
    let data = RenderData {
        depth_of_field: Some(focus),
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let blurred = frame_pixels(&mut renderer);
    shut_down(renderer);
    // A row's least and most green, over the left half or the right.
    let contrast = |pixels: &[u8], y: u32, right: bool| {
        let xs = if right { 180..300 } else { 20..140 };
        let row = xs.map(|x| pixel_at(pixels, WIDTH, [x, y])[1]);
        let (least, most) = row.fold((u8::MAX, 0), |(l, m), v| (l.min(v), m.max(v)));
        i32::from(most - least)
    };
    for y in [100, 120, 140] {
        assert!(
            region(&blurred, WIDTH, [0, y], [WIDTH, 1])
                == region(&sharp, WIDTH, [0, y], [WIDTH, 1]),
            "row {y} in the band blurs"
        );
    }
    let full = contrast(&sharp, 10, false);
    for right in [false, true] {
        let (top, near_top) = (contrast(&blurred, 10, right), contrast(&blurred, 50, right));
        let (bottom, near_bottom) = (
            contrast(&blurred, 229, right),
            contrast(&blurred, 189, right),
        );
        assert!(
            top + 30 < near_top && near_top + 20 < full,
            "{top} at the top, {near_top} near the band, {full} unblurred"
        );
        assert!(
            (top - bottom).abs() <= 4 && (near_top - near_bottom).abs() <= 4,
            "{top} and {near_top} above, {bottom} and {near_bottom} below"
        );
    }
    assert!(
        (contrast(&blurred, 10, false) - contrast(&blurred, 10, true)).abs() <= 4,
        "the near stripes blur unlike the far"
    );
    compare("tilt_shift", WIDTH, HEIGHT, &blurred);
}

/// Out-of-focus bright points spread into even, round discs with crisp edges at 1080p and 4K.
///
/// Renders 320×1080 (scale 2, 21.6 px circle) and 160×2160 (scale 4, 43.2 px circle) views focused
/// at 2 m through f/1.4, with three bright points at 49.9 m over a black plane at 50 m, plus a
/// small square and a white square at the focus:
///
/// - Each disc conserves its square's light within 6%, spreads under 0.15 inside 0.8 of its circle
///   with no pixel under half the mean, spills under 3% past its circle + 4 px, and has its
///   half-maximum within 2 px of its circle.
/// - The square at the focus stays sharp, and no halo exceeds 2 sRGB levels past 3 texels + 2 px
///   outside the white square.
/// - `depth of field prefiltered` scales to 160×540 and 40×540, and 320×1080 matches `bokeh`.
pub(crate) fn depth_of_field_spreads_bright_points_into_even_discs() {
    let fov = math::to_radians(20.0);
    let tan_half = math::libm::tanf(fov * 0.5);
    let viewpoint = Viewpoint {
        projection: Projection::Perspective { fov, near: 0.1 },
        ..Viewpoint::default()
    };
    let focus = DepthOfField {
        focus_distance: 2.0,
        f_number: 1.4,
        tilt_shift: None,
    };
    // scRGB with headroom 125 holds the unblurred 40-nit squares and blurred discs unclipped.
    let hdr = Hdr {
        paper_white: ColorSpace::SCRGB_ONE,
        peak: 10_000.0,
        ..Hdr::default()
    };
    let display = DisplayOutput {
        hdr: Some(hdr),
        ..DisplayOutput::default()
    };
    let placed = |d: f32, dx_1080: f32, y_1080: f32, side_1080: f32| {
        let world_per_px = 2.0 * d * tan_half / 1080.0;
        let center = Vec3::new(dx_1080 * world_per_px, (540.0 - y_1080) * world_per_px, -d);
        let side = side_1080 * world_per_px;
        Mat4::from_scale_rotation_translation(Vec3::new(side, side, 1.0), Quat::IDENTITY, center)
    };
    // Three bright squares down the middle column, 4 circles apart, covering different sub-texel
    // alignments in both 1080p (scale 2) and 2160p (scale 4).
    const POINTS: [(f32, f32); 3] = [(0.0, 172.0), (1.0, 259.0), (0.0, 345.0)];
    let mut reference = None;

    for (width, height, scale) in [(320u32, 1080u32, 2u32), (160u32, 2160u32, 4u32)] {
        let size = [width, height];
        let mut renderer = renderer(width, height);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let mut draws = Draws::default();
        // Black plane at 50 m covering the view; past 4.6 m every circle hits the 2% cap.
        draws.push(
            square,
            flat,
            Mat4::from_scale_rotation_translation(
                Vec3::new(100.0, 100.0, 1.0),
                Quat::IDENTITY,
                Vec3::new(0.0, 0.0, -50.0),
            ),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        );
        for &(dx, y) in &POINTS {
            draws.push(
                square,
                flat,
                placed(49.9, dx, y, 2.0),
                Vec4::new(40.0, 40.0, 40.0, 1.0),
            );
        }
        // A 2×2 (1080p) / 4×4 (2160p) square and a white square at the 2 m focus plane.
        draws.push(
            square,
            flat,
            placed(2.0, 1.0, 605.0, 2.0),
            Vec4::new(0.8, 0.8, 0.8, 1.0),
        );
        draws.push(square, flat, placed(2.0, 0.0, 840.0, 32.0), Vec4::ONE);

        let viewport = filling(size);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let black = [0.0, 0.0, 0.0, 1.0];
        renderer.set_offscreen_color_space(ColorSpace::ScRgb);
        let sharp_data = RenderData {
            clear_color: black,
            display,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, sharp_data);
        let sharp_light = frame_light(&mut renderer, ColorSpace::ScRgb, hdr);

        let blurred_data = RenderData {
            clear_color: black,
            display,
            depth_of_field: Some(focus),
            list_images: true,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, blurred_data);
        let prefiltered = (renderer.images().iter())
            .find(|image| image.name == "depth of field prefiltered")
            .map(|image| image.size);
        assert_eq!(
            prefiltered,
            Some([width / scale, height / scale]),
            "at {width}x{height}, depth of field prefiltered's size"
        );
        let blurred_light = frame_light(&mut renderer, ColorSpace::ScRgb, hdr);

        renderer.set_offscreen_color_space(ColorSpace::Srgb);
        let sharp_srgb_data = RenderData {
            clear_color: black,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, sharp_srgb_data);
        let sharp_srgb = frame_pixels(&mut renderer);

        let blurred_srgb_data = RenderData {
            clear_color: black,
            depth_of_field: Some(focus),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, blurred_srgb_data);
        let blurred_srgb = frame_pixels(&mut renderer);
        shut_down(renderer);

        if height == 1080 {
            reference = Some(blurred_srgb.clone());
        }

        let circle = 0.02 * height as f32;
        let mult = height / 1080;
        let light_at = |buf: &[Vec3], x: u32, y: u32| buf[(y * width + x) as usize].y;
        let max_r = 1.75 * circle;
        let window = max_r.floor() as i32;

        for (index, &(dx_1080, y_1080)) in POINTS.iter().enumerate() {
            let approx_x = (width as f32 * 0.5 + dx_1080 * mult as f32).round() as i32;
            let approx_y = (y_1080 * mult as f32).round() as i32;
            let x_lo = (approx_x - window).max(0) as u32;
            let x_hi = (approx_x + window).min(width as i32 - 1) as u32;
            let y_lo = (approx_y - window).max(0) as u32;
            let y_hi = (approx_y + window).min(height as i32 - 1) as u32;

            let mut source_light = 0.0_f32;
            let mut sum_x = 0.0_f32;
            let mut sum_y = 0.0_f32;
            for y in y_lo..=y_hi {
                for x in x_lo..=x_hi {
                    let v = light_at(&sharp_light, x, y);
                    if v > 0.0 {
                        source_light += v;
                        sum_x += (x as f32 + 0.5) * v;
                        sum_y += (y as f32 + 0.5) * v;
                    }
                }
            }
            assert!(
                source_light > 100.0,
                "at {width}x{height}, disc {index} source light is {source_light}"
            );
            let (cx, cy) = (sum_x / source_light, sum_y / source_light);

            let bins = (max_r.ceil() as usize) + 2;
            let mut bin_sum = vec![0.0_f32; bins];
            let mut bin_r_sum = vec![0.0_f32; bins];
            let mut bin_count = vec![0u32; bins];
            let mut disc_light = 0.0_f32;
            let mut spill = 0.0_f32;
            let mut inside = Vec::new();
            for y in y_lo..=y_hi {
                for x in x_lo..=x_hi {
                    let r = math::libm::hypotf((x as f32 + 0.5) - cx, (y as f32 + 0.5) - cy);
                    if r > max_r {
                        continue;
                    }
                    let v = light_at(&blurred_light, x, y);
                    disc_light += v;
                    if r <= 0.8 * circle {
                        inside.push(v);
                    }
                    if r > circle + 4.0 {
                        spill += v;
                    }
                    let bin = r.floor() as usize;
                    if bin < bins {
                        bin_sum[bin] += v;
                        bin_r_sum[bin] += r;
                        bin_count[bin] += 1;
                    }
                }
            }

            let energy_err = (disc_light - source_light).abs() / source_light;
            assert!(
                energy_err <= 0.06,
                "at {width}x{height}, disc {index} holds {disc_light} against {source_light} \
                 (error {:.1}%)",
                energy_err * 100.0
            );

            let mean = inside.iter().sum::<f32>() / inside.len() as f32;
            let variance =
                inside.iter().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / inside.len() as f32;
            let spread = variance.sqrt() / mean;
            let least = inside.iter().copied().fold(f32::INFINITY, f32::min);
            assert!(
                spread < 0.15,
                "at {width}x{height}, disc {index} interior spread is {spread:.3} (mean {mean:.4})"
            );
            assert!(
                least >= 0.5 * mean,
                "at {width}x{height}, disc {index} minimum inside is {least:.4} against mean \
                 {mean:.4}"
            );

            let spill_share = spill / disc_light;
            assert!(
                spill_share < 0.03,
                "at {width}x{height}, disc {index} spills {:.2}% past circle + 4 px",
                spill_share * 100.0
            );

            let profile: Vec<(f32, f32)> = (0..bins)
                .filter(|&b| bin_count[b] > 0)
                .map(|b| {
                    let count = bin_count[b] as f32;
                    (bin_r_sum[b] / count, bin_sum[b] / count)
                })
                .collect();
            let half_max = profile
                .windows(2)
                .find_map(|pair| {
                    let ((r0, m0), (r1, m1)) = (pair[0], pair[1]);
                    (r0 >= 0.5 * circle && m0 >= 0.5 * mean && m1 < 0.5 * mean)
                        .then(|| r0 + (m0 - 0.5 * mean) / (m0 - m1) * (r1 - r0))
                })
                .unwrap_or_else(|| {
                    panic!("at {width}x{height}, disc {index} never drops below half-maximum")
                });
            assert!(
                (half_max - circle).abs() <= 2.0,
                "at {width}x{height}, disc {index} half-maximum is at {half_max:.2} px, not \
                 {circle:.2} px"
            );
        }

        // Small focus square stays sharp inside its pixels and confined within its pixels ±1
        // (and zero past half a reduced texel of composite upsample).
        let focus_x = (width as i32) / 2 + mult as i32;
        let focus_y = (605 * mult) as i32;
        let focus_span = (16 * mult) as i32;
        let fx_lo = (focus_x - focus_span).max(0) as u32;
        let fx_hi = (focus_x + focus_span).min(width as i32 - 1) as u32;
        let fy_lo = (focus_y - focus_span).max(0) as u32;
        let fy_hi = (focus_y + focus_span).min(height as i32 - 1) as u32;
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (u32::MAX, 0u32, u32::MAX, 0u32);
        for y in fy_lo..=fy_hi {
            for x in fx_lo..=fx_hi {
                if light_at(&sharp_light, x, y) > 0.1 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        assert!(min_x <= max_x && min_y <= max_y, "focus square rendered");
        let upsample_pad = scale / 2;
        for y in fy_lo..=fy_hi {
            for x in fx_lo..=fx_hi {
                let sharp = light_at(&sharp_light, x, y);
                let blurred = light_at(&blurred_light, x, y);
                if (min_x..=max_x).contains(&x) && (min_y..=max_y).contains(&y) {
                    assert!(
                        (blurred - sharp).abs() < 1e-3,
                        "at {width}x{height}, focus square at ({x}, {y}) is {blurred}, not {sharp}"
                    );
                } else if x < min_x.saturating_sub(upsample_pad)
                    || x > max_x + upsample_pad
                    || y < min_y.saturating_sub(upsample_pad)
                    || y > max_y + upsample_pad
                {
                    assert!(
                        blurred < 0.01,
                        "at {width}x{height}, focus square spills to ({x}, {y}): {blurred}"
                    );
                } else if x < min_x.saturating_sub(1)
                    || x > max_x + 1
                    || y < min_y.saturating_sub(1)
                    || y > max_y + 1
                {
                    assert!(
                        blurred < 0.2,
                        "at {width}x{height}, focus square leaks past ±1 px at ({x}, {y}): \
                         {blurred}"
                    );
                }
            }
        }

        // White focus square leaves no halo past 3 texels + 2 px (8 px at 1080p, 14 px at 2160p).
        let wy_lo = 840 * mult - 48 * mult;
        let wy_hi = 840 * mult + 48 * mult;
        let (mut wmin_x, mut wmax_x, mut wmin_y, mut wmax_y) = (u32::MAX, 0u32, u32::MAX, 0u32);
        for y in wy_lo..=wy_hi {
            for x in 0..width {
                if pixel_at(&sharp_srgb, width, [x, y])[0] > 200 {
                    wmin_x = wmin_x.min(x);
                    wmax_x = wmax_x.max(x);
                    wmin_y = wmin_y.min(y);
                    wmax_y = wmax_y.max(y);
                }
            }
        }
        assert!(
            wmin_x <= wmax_x && wmin_y <= wmax_y,
            "white square rendered"
        );
        let margin = 3 * scale + 2;
        for y in wy_lo..=wy_hi {
            for x in 0..width {
                let outside = x + margin <= wmin_x
                    || x >= wmax_x + margin
                    || y + margin <= wmin_y
                    || y >= wmax_y + margin;
                if outside {
                    let got = pixel_at(&blurred_srgb, width, [x, y]);
                    assert!(
                        got[0] <= 2 && got[1] <= 2 && got[2] <= 2,
                        "at {width}x{height}, white square halos at ({x}, {y}): {got:?}"
                    );
                }
            }
        }
    }

    compare("bokeh", 320, 1080, &reference.expect("320x1080 frame"));
}

/// Motion blur smears a moving plate and a turning camera's view.
///
/// An unlit plate sits over stripes. The shutter is open half the frame, and tiles of 6 pixels cap
/// the blur.
///
/// - A moving plate blurs only at its side edges.
/// - A turning camera blurs all but the plate's top edge.
/// - A cut, like one from a tool's look, blurs only the plate's own motion. So does a jump.
///
/// The canvas never blurs, and TAA and SMAA blur alike. The moving and turning frames are compared
/// with their reference.
pub(crate) fn motion_blur_smears_what_moves_and_the_turning_camera() {
    const WIDTH: u32 = 384;
    const HEIGHT: u32 = 216;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let plate = model_square(&mut stores.meshes);
    let material = stores.materials.add(&Material {
        base_color: Vec4::new(0.95, 0.75, 0.2, 1.0),
        workflow: metallic(0.0, 0.7),
        ..Material::default()
    });
    let draw = MeshDraw::with_material(plate, material, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.draw_scene();
    for stripe in -30..30 {
        let at = Vec3::new(0.1 + 0.2 * stripe as f32, 0.0, -10.0);
        let at =
            Mat4::from_scale_rotation_translation(Vec3::new(0.2, 12.0, 1.0), Quat::IDENTITY, at);
        let shade = if stripe % 2 == 0 { 0.5 } else { 0.05 };
        draws.push(square, flat, at, Vec4::new(shade, shade, shade * 1.2, 1.0));
    }
    // A white canvas square, 8 pixels from the bottom left.
    let mut canvas = Draws::default();
    let placed = Mat4::from_translation(Vec3::new(16.0, 16.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    canvas.push_sprite(placed, Sprite::default());
    let viewport = filling(size);
    let seen = |turn: f32| Viewpoint {
        rotation: Quat::from_rotation_y(math::to_radians(turn)),
        projection: Projection::Perspective {
            fov: FRAC_PI_4,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, -4.0));
    stores.scene.set(0, at(0.0), &draw, 1);
    settle(&mut renderer, &mut stores, viewport, seen(0.0), &draws);
    let blur = MotionBlur { shutter: 0.5 };
    // The last of 4 frames, cut to if `cut`, or jumped to if `leapt`.
    let leapt = Cell::new(false);
    let mut render =
        |x: &dyn Fn(f32) -> f32, turn: &dyn Fn(f32) -> f32, motion_blur, antialiasing, cut| {
            let mut pixels = Vec::new();
            for frame in 0..4 {
                stores.scene.set(0, at(x(frame as f32)), &draw, 1);
                let data = RenderData {
                    motion_blur,
                    antialiasing,
                    canvas: &canvas,
                    cut: cut && frame == 3,
                    jumped: leapt.get() && frame == 3,
                    ..stores.data(viewport, seen(turn(frame as f32)), &draws)
                };
                render_without_ui(&mut renderer, data);
                pixels = frame_pixels(&mut renderer);
            }
            pixels
        };
    let none = Antialiasing::None;
    let (moving, still) = (|frame: f32| 0.3 * frame - 0.45, |_| 0.45);
    let (turning, facing) = (|frame: f32| 4.0 * frame - 6.0, |_| 6.0);
    let sharp = render(&moving, &|_| 0.0, None, none, false);
    let blurred = render(&moving, &|_| 0.0, Some(blur), none, false);
    assert!(
        render(&still, &|_| 0.0, Some(blur), none, false)
            == render(&still, &|_| 0.0, None, none, false),
        "motion blur changes a view where nothing moves"
    );
    let turned_sharp = render(&still, &turning, None, none, false);
    let turned = render(&still, &turning, Some(blur), none, false);
    let unturned = render(&still, &facing, Some(blur), none, false);
    // In a frame cut to, the turn is a jump and blurs nothing. The plate's own motion still blurs.
    let jumped = render(&still, &turning, Some(blur), none, true);
    let moved_jumped = render(&moving, &turning, Some(blur), none, true);
    leapt.set(true);
    let leapt_to = render(&still, &turning, Some(blur), none, false);
    leapt.set(false);
    let moved_turned_sharp = render(&moving, &turning, None, none, false);
    let antialiased = render(&moving, &|_| 0.0, Some(blur), Antialiasing::Taa, false);
    let antialiased_sharp = render(&moving, &|_| 0.0, None, Antialiasing::Taa, false);
    let smaa = render(&moving, &|_| 0.0, Some(blur), Antialiasing::Smaa, false);
    let smaa_sharp = render(&moving, &|_| 0.0, None, Antialiasing::Smaa, false);
    shut_down(renderer);
    assert!(
        jumped == turned_sharp,
        "a camera cut to blurs by its jump from the frame before"
    );
    assert!(
        leapt_to == turned_sharp,
        "a camera that jumped blurs by its jump from the frame before"
    );
    let pixel = |pixels: &[u8], [x, y]: [u32; 2]| pixel_at(pixels, WIDTH, [x, y]);
    let differs =
        |a: [u8; 4], b: [u8; 4], by: u8| a.iter().zip(b).any(|(&a, b)| a.abs_diff(b) > by);
    // The plate, 0.45 right of the middle at the last frame, spans 65 pixels each way. A pixel past
    // its side edges, over 40 rows, the blurred frame differs from sharp by a tenth on average in
    // linear light. That is past the filter's jitter.
    let [px, py] = pixel_of(seen(0.0), size, Vec3::new(0.45, 0.0, -4.0));
    let apart = |a: &[u8], b: &[u8], x: u32| {
        let rows = py - 20..py + 20;
        let sum: f32 = (rows.clone())
            .map(|y| {
                let (a, b) = (pixel(a, [x, y]), pixel(b, [x, y]));
                (0..3)
                    .map(|c| (decoded(a[c]) - decoded(b[c])).abs())
                    .sum::<f32>()
                    / 3.0
            })
            .sum();
        sum / rows.len() as f32
    };
    for x in [px - 34, px + 34] {
        let blurs = apart(&blurred, &sharp, x);
        assert!(blurs > 0.1, "the moving plate's edge blurs {blurs} at {x}");
        let blurs = apart(&antialiased, &antialiased_sharp, x);
        assert!(
            blurs > 0.1,
            "antialiased, the moving plate's edge blurs {blurs} at {x}"
        );
        let blurs = apart(&smaa, &smaa_sharp, x);
        assert!(
            blurs > 0.1,
            "by SMAA, the moving plate's edge blurs {blurs} at {x}"
        );
    }
    for p in [[px, py - 34], [px, py - 30], [px, py + 30], [px, py + 34]] {
        assert!(
            !differs(pixel(&blurred, p), pixel(&sharp, p), 4),
            "the moving plate's top or bottom edge blurs at {p:?}: {:?} against {:?}",
            pixel(&blurred, p),
            pixel(&sharp, p)
        );
    }
    // Far from the plate's tiles, the stripes stand still and are as they were.
    let corner = |pixels: &[u8]| region(pixels, WIDTH, [0, 0], [96, 64]);
    assert!(
        corner(&blurred) == corner(&sharp),
        "what stands still far from the moving plate blurs"
    );
    // The same holds by SMAA, which draws no offset.
    assert!(
        corner(&smaa) == corner(&smaa_sharp),
        "by SMAA, what stands still far from the moving plate blurs"
    );
    // In a frame cut to while turning, the moving plate still blurs by its own motion. The far
    // stripes don't blur.
    let edge = |x: f32| pixel_of(seen(6.0), size, Vec3::new(x, 0.0, -4.0))[0];
    for x in [edge(-0.05) - 1, edge(0.95) + 1] {
        let blurs = apart(&moved_jumped, &moved_turned_sharp, x);
        assert!(
            blurs > 0.1,
            "cut to, the moving plate's edge blurs {blurs} at {x}"
        );
    }
    assert!(
        corner(&moved_jumped) == corner(&moved_turned_sharp),
        "cut to, what stands still far from the moving plate blurs"
    );
    let on_canvas = |pixels: &[u8]| region(pixels, WIDTH, [8, HEIGHT - 24], [16, 16]);
    assert!(
        on_canvas(&blurred) == on_canvas(&sharp) && on_canvas(&turned) == on_canvas(&sharp),
        "the canvas blurs"
    );
    // The stripes' contrast along a row above the plate, right of where they end.
    let contrast = |pixels: &[u8]| {
        let row = (WIDTH / 4..WIDTH).map(|x| pixel(pixels, [x, 20])[1]);
        let (least, most) = row.fold((u8::MAX, 0), |(l, m), v| (l.min(v), m.max(v)));
        most - least
    };
    assert!(
        contrast(&turned) + 40 < contrast(&turned_sharp),
        "the stripes keep their contrast as the camera turns: {} against {}",
        contrast(&turned),
        contrast(&turned_sharp)
    );
    assert!(
        contrast(&unturned) == contrast(&turned_sharp),
        "the stripes blur where the camera stands still"
    );
    // 3 pixels inside the plate's top edge, nothing changes. 3 pixels above, none of its red shows.
    let top = pixel_of(seen(6.0), size, Vec3::new(0.45, 0.5, -4.0));
    let (inside, above) = ([top[0], top[1] + 3], [top[0], top[1] - 3]);
    assert!(
        !differs(pixel(&turned, inside), pixel(&turned_sharp, inside), 4),
        "the plate's top edge blurs into it as the camera turns about its up, at {inside:?}"
    );
    let [r, _, b, _] = pixel(&turned, above);
    assert!(
        r < b + 10,
        "the plate's top edge blurs past it as the camera turns about its up, at {above:?}"
    );
    compare(
        "motion_blur",
        WIDTH * 2,
        HEIGHT,
        &side_by_side_of(&[&blurred, &turned], WIDTH, HEIGHT),
    );
}

/// A lens vignettes, fringes and grains the view, without a tonemapper.
///
/// - The vignette follows the cos⁴ law, `(1 + (r / R)²)⁻²`, where R is the corners' distance.
/// - Chromatic aberration moves red out and blue in by 4% of the distance from the middle.
/// - Grain is at most a fifth, its deviation within a tenth of the triangular law's. Each frame
///   has its own grain, and the grain is alike across renderers.
///
/// The canvas shows as drawn, also over grain 1 on light of 65,504.
pub(crate) fn lenses_vignette_fringe_and_grain_the_view() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 144;
    let size = [WIDTH, HEIGHT];
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling(size);
    // From the view's top left, a unit to a pixel.
    let rectangle = |min: [f32; 2], max: [f32; 2]| {
        let middle = Vec2::new(min[0] + max[0], min[1] + max[1]) * 0.5;
        let at = Vec3::new(
            middle.x - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - middle.y,
            0.0,
        );
        let side = Vec3::new(max[0] - min[0], max[1] - min[1], 1.0);
        Mat4::from_scale_rotation_translation(side, Quat::IDENTITY, at)
    };
    let white = Vec4::ONE;
    // A white canvas square, 8 pixels from the bottom left.
    let mut canvas = Draws::default();
    let placed = Mat4::from_translation(Vec3::new(16.0, 16.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    canvas.push_sprite(placed, Sprite::default());
    // Renders `frames` frames from a renderer of its own, uploading through the graphics queue.
    // That queue's copies are drawable at once, so frame numbers, and so the grain, match each run.
    let render_as =
        |draw: &dyn Fn(&mut Stores) -> Draws, clear: f32, lens, frames: usize, antialiasing| {
            let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(UploadPath::GraphicsQueue));
            let mut stores = Stores::default();
            let draws = draw(&mut stores);
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            let mut drawn = Vec::new();
            for _ in 0..frames {
                let data = RenderData {
                    clear_color: [clear, clear, clear, 1.0],
                    lens,
                    antialiasing,
                    canvas: &canvas,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
                drawn.push(frame_pixels(&mut renderer));
            }
            shut_down(renderer);
            drawn
        };
    let render = |draw: &dyn Fn(&mut Stores) -> Draws, clear, lens, frames| {
        render_as(draw, clear, lens, frames, Antialiasing::None)
    };
    let nothing = |_: &mut Stores| Draws::default();
    let flat = |stores: &mut Stores| {
        let flat = flat_shader(&mut stores.shaders);
        (flat, square(&mut stores.meshes))
    };
    let on_canvas = |pixels: &[u8]| region(pixels, WIDTH, [8, HEIGHT - 24], [16, 16]);
    let canvas_white = vec![255; 16 * 16 * 4];
    let vignetted = Lens {
        vignette: 1.0,
        ..Lens::NONE
    };
    let vignette = render(&nothing, 0.5, vignetted, 1).remove(0);
    // The same holds antialiased. The lens then reads what the resolve writes for the frame after,
    // or what SMAA blends.
    let antialiased = render_as(&nothing, 0.5, vignetted, 4, Antialiasing::Taa).remove(3);
    let smaa = render_as(&nothing, 0.5, vignetted, 1, Antialiasing::Smaa).remove(0);
    for [x, y] in [
        [0, 0],
        [255, 143],
        [128, 72],
        [40, 100],
        [200, 20],
        [128, 0],
    ] {
        let middle = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - Vec2::new(128.0, 72.0);
        let away = middle.length() / Vec2::new(128.0, 72.0).length();
        let lit = 1.0 / (1.0 + away * away);
        let want = encoded(0.5 * lit * lit);
        for (frame, way) in [
            (&vignette, "drawn"),
            (&antialiased, "antialiased"),
            (&smaa, "by SMAA"),
        ] {
            let got = pixel_at(frame, WIDTH, [x, y]);
            assert!(
                (0..3).all(|c| got[c].abs_diff(want) <= 1),
                "{way}, the vignette makes ({x}, {y}) {got:?}, not {want}"
            );
        }
    }
    for frame in [&vignette, &antialiased, &smaa] {
        assert!(on_canvas(frame) == canvas_white, "the canvas is vignetted");
    }
    let fringed = Lens {
        chromatic_aberration: 4.0,
        ..Lens::NONE
    };
    let bar = |stores: &mut Stores| {
        let (flat, square) = flat(stores);
        let mut draws = Draws::default();
        draws.push(square, flat, rectangle([16.0, 16.0], [64.0, 48.0]), white);
        draws
    };
    let fringe = render(&bar, 0.0, fringed, 1).remove(0);
    let at = |[x, y]: [u32; 2]| pixel_at(&fringe, WIDTH, [x, y]);
    let [r, g, b, _] = at([13, 32]);
    assert!(
        r > 200 && g < 30 && b < 30,
        "out from the left edge, {:?}",
        [r, g, b]
    );
    let [r, g, b, _] = at([65, 32]);
    assert!(
        b > 200 && r < 30 && g < 30,
        "out from the right edge, {:?}",
        [r, g, b]
    );
    assert!(
        at([40, 32]).iter().all(|&c| c > 240),
        "within, {:?}",
        at([40, 32])
    );
    assert!(on_canvas(&fringe) == canvas_white, "the canvas is fringed");
    let grained = Lens {
        grain: 0.2,
        ..Lens::NONE
    };
    let grain = render(&nothing, 0.5, grained, 2);
    let again = render(&nothing, 0.5, grained, 2);
    assert!(
        grain == again,
        "the grain of a frame's number differs from run to run"
    );
    assert!(
        grain[0] != grain[1],
        "the grain is the same from frame to frame"
    );
    let light: Vec<f32> = (grain[1].as_chunks::<4>().0.iter())
        .map(|pixel| decoded(pixel[1]))
        .collect();
    let mean = light.iter().sum::<f32>() / light.len() as f32;
    assert!((mean - 0.5).abs() < 0.005, "the grain's mean is {mean}");
    // Only the canvas's pixels stray, because the canvas keeps its white.
    let canvas_pixels = 16 * 16;
    let strays = light
        .iter()
        .filter(|&&l| !(0.39..=0.61).contains(&l))
        .count();
    assert!(
        strays <= canvas_pixels,
        "{strays} pixels stray past a fifth of the gray's light"
    );
    // Off the canvas, the deviation is the triangular law's, √(1/6), times the grain's most,
    // 0.5 × 0.2. Rounding to 8 bits, about a hundredth of it, can't cross the bound. Half or twice
    // the grain would.
    let gray: Vec<f32> = (light.iter().enumerate())
        .filter(|&(i, _)| {
            let (x, y) = (i as u32 % WIDTH, i as u32 / WIDTH);
            !((8..24).contains(&x) && (HEIGHT - 24..HEIGHT - 8).contains(&y))
        })
        .map(|(_, &l)| l)
        .collect();
    let count = gray.len() as f32;
    let middle = gray.iter().sum::<f32>() / count;
    let squares: f32 = gray.iter().map(|&l| (l - middle) * (l - middle)).sum();
    let deviation = (squares / count).sqrt();
    let law = 0.5 * 0.2 * (1.0f32 / 6.0).sqrt();
    assert!(
        (deviation / law - 1.0).abs() < 0.1,
        "the grain's standard deviation is {deviation}, against the triangular law's {law}"
    );
    assert!(
        on_canvas(&grain[1]) == canvas_white,
        "the canvas is grained"
    );
    // Grain keeps light of a half float's most at that most. Otherwise the canvas would blend over
    // infinities into NaN, and NaN shows black.
    let brightest = Lens {
        grain: 1.0,
        ..Lens::NONE
    };
    let bright = render(&nothing, 65_504.0, brightest, 1).remove(0);
    assert!(
        on_canvas(&bright) == canvas_white,
        "the canvas over grained light at a half float's brightest isn't white"
    );
    let all = Lens {
        vignette: 0.6,
        chromatic_aberration: 2.0,
        grain: 0.1,
    };
    let squares = |stores: &mut Stores| {
        let (flat, square) = flat(stores);
        let mut draws = Draws::default();
        for [x, y] in [
            [24.0, 20.0],
            [216.0, 20.0],
            [24.0, 108.0],
            [216.0, 108.0],
            [120.0, 56.0],
        ] {
            draws.push(square, flat, rectangle([x, y], [x + 16.0, y + 16.0]), white);
        }
        draws
    };
    let together = render(&squares, 0.3, all, 1).remove(0);
    compare("lens", WIDTH, HEIGHT, &together);
}

/// Auto-exposure meters only lit pixels (`ImageKind::Lit`, `SV_Target3`).
///
/// 1. A 100% unlit view (bright unlit sprites, unlit model, bright clear color) produces zero
///    exposure drift from its starting `EV100 = 12.0` across 30 frames.
/// 2. A mostly-unlit view (85% bright unlit sprites and unlit model over a 15% lit patch at
///    `EV100 = 10.0`) settles within 0.15 stops of the lit patch's exposure, matching the
///    overlay-free control at both native resolution and `render_scale = 0.75` under TAA.
/// 3. A patch that gives off as much light as the lit one reflects is metered as it is.
pub(crate) fn auto_exposure_meters_only_lit_pixels() {
    const SIZE: u32 = 128;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint::default();
    let quad = |cx: f32, cy: f32, w: f32, h: f32, z: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(w, h, 1.0),
            Quat::IDENTITY,
            Vec3::new(cx, cy, z),
        )
    };
    let auto_exposure = AutoExposure {
        min: 0.0,
        max: 18.0,
        compensation: 0.0,
        speed_up: 100.0,
        speed_down: 100.0,
        low_percentile: 0.1,
        high_percentile: 0.9,
    };

    // 1. 100% unlit scene: bright unlit sprite + bright unlit model + bright clear color.
    {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let unlit_mat = stores.materials.add(&Material {
            base_color: Vec4::new(20.0, 20.0, 20.0, 1.0),
            unlit: true,
            ..Material::default()
        });
        let unlit_model =
            MeshDraw::with_material(square, unlit_mat, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_sprite(
            quad(-0.65, 0.0, 0.7, 2.0, 0.0),
            Sprite {
                color: Vec4::new(50.0, 50.0, 50.0, 1.0),
                ..Sprite::default()
            },
        );
        draws.push_draw(quad(0.05, 0.0, 0.7, 2.0, -0.2), &unlit_model, 0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let starting_scale = gg_renderer::light_scale(12.0);
        let mut first = None;
        let mut time = 0.0;
        for frame in 0..30 {
            time += 0.1;
            let data = RenderData {
                clear_color: [0.8, 0.8, 0.8, 1.0],
                exposure: starting_scale,
                auto_exposure: Some(auto_exposure),
                time,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            let got = renderer.exposure();
            let anchor = *first.get_or_insert(got);
            assert!(
                (got - starting_scale).abs() <= starting_scale * 1e-5,
                "frame {frame}: unlit scene exposure {got} drifted from starting {starting_scale}"
            );
            assert_eq!(
                got, anchor,
                "frame {frame}: unlit scene exposure drifted from {anchor} to {got}"
            );
        }
        shut_down(renderer);
    }

    // 2. Mostly-unlit view: 15.2% lit patch at EV100 = 10.0 (128 cd/m^2) + 84.8% bright unlit
    // sprites and model, verified against an overlay-free control and at 0.75x TAA.
    let settle_ev = |glowing: bool,
                     with_overlays: bool,
                     antialiasing: Antialiasing,
                     render_scale: f32|
     -> f32 {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores {
            lights: vec![RenderLight {
                color: Vec3::splat(128.0 * PI),
                ..sun(Vec3::NEG_Z, None)
            }],
            ..Stores::default()
        };
        let square = model_square(&mut stores.meshes);
        let [base_color, emissive] = if glowing {
            [Vec4::W, Vec4::ONE]
        } else {
            [Vec4::ONE, Vec4::W]
        };
        let lit_mat = stores.materials.add(&Material {
            base_color,
            emissive: emissive.truncate(),
            workflow: metallic(0.0, 1.0),
            specular: 0.0,
            ..Material::default()
        });
        let lit_patch =
            MeshDraw::with_material(square, lit_mat, &stores.materials, &mut stores.shaders);
        let unlit_mat = stores.materials.add(&Material {
            base_color: Vec4::new(200.0, 200.0, 200.0, 1.0),
            unlit: true,
            ..Material::default()
        });
        let unlit_model =
            MeshDraw::with_material(square, unlit_mat, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        // 15.2% lit patch: x in [-1.0, -0.22], y in [-1.0, -0.22].
        draws.push_draw(quad(-0.61, -0.61, 0.78, 0.78, -0.5), &lit_patch, 0);
        if with_overlays {
            // 61.0% bright unlit sprite: x in [-0.22, 1.0], y in [-1.0, 1.0].
            draws.push_sprite(
                quad(0.39, 0.0, 1.22, 2.0, 0.0),
                Sprite {
                    color: Vec4::new(200.0, 200.0, 200.0, 1.0),
                    ..Sprite::default()
                },
            );
            // 23.8% bright unlit surface: x in [-1.0, -0.22], y in [-0.22, 1.0].
            draws.push_draw(quad(-0.61, 0.39, 0.78, 1.22, -0.2), &unlit_model, 0);
        }
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);

        let mut time = 0.0;
        for _ in 0..16 {
            time += 0.1;
            let data = RenderData {
                clear_color: [0.0, 0.0, 0.0, 1.0],
                exposure: gg_renderer::light_scale(14.0),
                emission_luminance: Some(128.0),
                auto_exposure: Some(auto_exposure),
                antialiasing,
                render_scale,
                time,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let ev100 = -math::libm::log2f(1.2 * renderer.exposure());
        shut_down(renderer);
        ev100
    };

    let control_ev = settle_ev(false, false, Antialiasing::None, 1.0);
    let overlay_ev = settle_ev(false, true, Antialiasing::None, 1.0);
    let scaled_taa_ev = settle_ev(false, true, Antialiasing::Taa, 0.75);
    let glowing_ev = settle_ev(true, false, Antialiasing::None, 1.0);
    assert!(
        (control_ev - 10.0).abs() < 0.05,
        "lit patch control settled at EV100 {control_ev}, not 10.0"
    );
    assert!(
        (glowing_ev - 10.0).abs() < 0.05,
        "a patch giving off 128 cd/m² settled at EV100 {glowing_ev}, not 10.0"
    );
    assert!(
        (overlay_ev - 10.0).abs() < 0.15 && (overlay_ev - control_ev).abs() < 0.15,
        "mostly-unlit view settled at EV100 {overlay_ev}, expected within 0.15 stops of 10.0 / \
         control {control_ev}"
    );
    assert!(
        (scaled_taa_ev - 10.0).abs() < 0.15 && (scaled_taa_ev - control_ev).abs() < 0.15,
        "mostly-unlit 0.75x TAA view settled at EV100 {scaled_taa_ev}, expected within 0.15 stops \
         of 10.0 / control {control_ev}"
    );
}
